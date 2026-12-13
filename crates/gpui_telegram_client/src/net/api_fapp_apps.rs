//! Typed HTTP client methods for the canonical Fabushi Installable Mini-App (`.fapp`)
//! server API (`/api/v1/fabushi/apps/*`).

use crate::client::TelegramClient;
use crate::net::http_client::{HttpClient, HttpClientError};
use crate::net::http_helpers::{decode_json_response, extract_api_error, percent_encode_rfc3986};
use gpui_telegram_proto::miniapp_auth_payments_contracts::{
    MiniAppEntitlementIssueRequest, MiniAppEntitlementResponse,
};
use gpui_telegram_proto::miniapp_package_contracts::{
    AppCatalogItemDto, AppCatalogResponse, AppPlatform, AppSyncDeltaBatch, AppTrustTier,
    FABUSHI_FAPP_MIME_TYPE, InstalledAppsStateResponse, PersonalWebShortcutDto,
    PersonalWebShortcutsResponse, PublishAppPackageResponse, UpsertInstalledAppsRequest,
    UpsertPersonalWebShortcutRequest, normalize_miniapp_category,
};
use gpui_telegram_proto::miniapp_submission_contracts::{
    AdminReviewDecisionRequest, AdminReviewDecisionResponse, AdminReviewQueueResponse,
    AppAuditLogResponse, CreateDomainChallengeRequest, DomainChallengeDto,
    DomainOwnershipDisputeRequest, DomainOwnershipDisputeResponse, ManageSubmissionStatusRequest,
    ManageSubmissionStatusResponse, MyAppSubmissionsResponse, MyVerifiedDomainsResponse,
    ReportAppRequest, ReportAppResponse, SubmitStoreAppRequest, SubmitStoreAppResponse,
    VerifyDomainChallengeRequest, VerifyDomainChallengeResponse,
};
use reqwest::{Method, header};
use sha2::{Digest, Sha256};

/// HTTP response header carrying the canonical lowercase hex SHA-256 of a `.fapp` archive.
pub const HEADER_FABUSHI_PACKAGE_SHA256: &str = "x-fabushi-package-sha256";

/// HTTP response header carrying the canonical lowercase hex SHA-256 of a directly streamed asset.
pub const HEADER_FABUSHI_ASSET_SHA256: &str = "x-fabushi-asset-sha256";

/// Optional HTTP response header carrying the resolved archive-relative path of a streamed asset.
pub const HEADER_FABUSHI_ASSET_PATH: &str = "x-fabushi-asset-path";

/// Maximum compressed `.fapp` archive size (64 MiB, aligned with Contract #6).
pub const MAX_FAPP_PACKAGE_BYTES: usize = 64 * 1024 * 1024;

/// Maximum single directly streamed `.fapp` asset size (16 MiB).
pub const MAX_FAPP_STREAM_ASSET_BYTES: usize = 16 * 1024 * 1024;

/// Maximum `.fapp` archive size eligible for single-RTT full package fetch in Swipe Feed (16 MiB).
pub const MAX_FAPP_SINGLE_RTT_PACKAGE_BYTES: usize = 16 * 1024 * 1024;

/// Result of a conditional HTTP GET request sent with `If-None-Match`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConditionalFetch<T> {
    /// Server returned `304 Not Modified`; caller's locally cached entry remains valid.
    NotModified { etag: Option<String> },
    /// Server returned `200 OK` with a fresh payload.
    Modified(T),
}

/// Optional query parameters for `GET /api/v1/fabushi/apps/catalog`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FappCatalogQuery {
    pub q: Option<String>,
    pub category: Option<String>,
    pub platform: Option<AppPlatform>,
    pub trust_tier: Option<AppTrustTier>,
}

/// Verified binary payload returned by `GET /api/v1/fabushi/apps/packages/{app_id}/{version}.fapp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedFappPackage {
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub etag: Option<String>,
    pub content_type: Option<String>,
}

/// Directly streamed single asset returned by
/// `GET /api/v1/fabushi/apps/stream/{app_id}/{version}[/{rel_path}]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamedFappAsset {
    pub bytes: Vec<u8>,
    pub content_type: String,
    pub etag: Option<String>,
    pub sha256: Option<String>,
    pub rel_path: String,
}

pub(crate) fn validate_fapp_app_id(raw: &str) -> Result<&str, HttpClientError> {
    let app_id = raw.trim();
    let valid_len = (3..=96).contains(&app_id.len()) && !app_id.contains("..");
    let mut parts = app_id.split('.');
    let first_ok = parts.next().is_some_and(|seg| {
        let mut chars = seg.chars();
        !seg.ends_with('-')
            && chars.next().is_some_and(|c| c.is_ascii_lowercase())
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    });
    let rest: Vec<&str> = parts.collect();
    let rest_ok = !rest.is_empty()
        && rest.iter().all(|seg| {
            let mut chars = seg.chars();
            !seg.ends_with('-')
                && chars
                    .next()
                    .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        });
    if !valid_len || !first_ok || !rest_ok {
        return Err(HttpClientError::Api {
            status: 400,
            message: format!(
                "Invalid .fapp app_id '{app_id}': expected reverse-DNS identifier (e.g. com.fabushi.global-dharma)"
            ),
        });
    }
    Ok(app_id)
}

fn normalize_fapp_version(raw: &str) -> Result<&str, HttpClientError> {
    let trimmed = raw.trim();
    let version = trimmed
        .strip_suffix(".zip")
        .or_else(|| trimmed.strip_suffix(".fapp"))
        .unwrap_or(trimmed);
    let chars_ok = version
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'));
    if version.is_empty()
        || version.len() > 128
        || version.starts_with('.')
        || version.ends_with('.')
        || version.contains("..")
        || !chars_ok
    {
        return Err(HttpClientError::Api {
            status: 400,
            message: format!("Invalid .fapp package version '{raw}'"),
        });
    }
    Ok(version)
}

pub(crate) fn digest_to_hex_lower(digest: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(digest.len() * 2);
    for &b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub(crate) fn eq_hex_constant_time(a: &str, b: &str) -> bool {
    let a_lower = a.trim().to_ascii_lowercase();
    let b_lower = b.trim().to_ascii_lowercase();
    if a_lower.len() != b_lower.len() {
        return false;
    }
    let diff = a_lower
        .bytes()
        .zip(b_lower.bytes())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y));
    diff == 0
}

fn parse_expected_sha256_header(
    headers: &header::HeaderMap,
    header_name: &str,
    display_name: &str,
) -> Result<Option<String>, HttpClientError> {
    let mut all = headers.get_all(header_name).iter();
    let Some(first) = all.next() else {
        return Ok(None);
    };
    if all.next().is_some() {
        return Err(HttpClientError::Api {
            status: 502,
            message: format!("Duplicate {display_name} response headers"),
        });
    }
    let raw = first.to_str().map_err(|_| HttpClientError::Api {
        status: 502,
        message: format!("Malformed non-UTF8 {display_name} response header"),
    })?;
    let normalized = raw.trim().to_ascii_lowercase();
    if normalized.len() != 64 || !normalized.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(HttpClientError::Api {
            status: 502,
            message: format!("Malformed {display_name} response header (expected 64 hex chars)"),
        });
    }
    Ok(Some(normalized))
}

pub(crate) fn parse_expected_package_sha256(
    headers: &header::HeaderMap,
) -> Result<Option<String>, HttpClientError> {
    parse_expected_sha256_header(
        headers,
        HEADER_FABUSHI_PACKAGE_SHA256,
        "X-Fabushi-Package-Sha256",
    )
}

pub(crate) fn parse_expected_asset_sha256(
    headers: &header::HeaderMap,
) -> Result<Option<String>, HttpClientError> {
    parse_expected_sha256_header(
        headers,
        HEADER_FABUSHI_ASSET_SHA256,
        "X-Fabushi-Asset-Sha256",
    )
}

fn normalize_stream_asset_rel_path(raw: &str) -> Result<String, HttpClientError> {
    let trimmed = raw.trim().trim_start_matches('/');
    if trimmed.is_empty()
        || trimmed.len() > 512
        || trimmed.contains('\0')
        || trimmed.contains('\\')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(HttpClientError::Api {
            status: 400,
            message: format!("Invalid .fapp stream asset path '{raw}'"),
        });
    }
    let mut clean_segments = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(HttpClientError::Api {
                status: 400,
                message: format!("Invalid .fapp stream asset path segment in '{raw}'"),
            });
        }
        clean_segments.push(seg);
    }
    Ok(clean_segments.join("/"))
}

pub(crate) fn normalize_catalog_category_filter(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lowered = trimmed.to_lowercase();
    if matches!(lowered.as_str(), "all" | "全部") {
        return None;
    }
    Some(normalize_miniapp_category(trimmed))
}

pub(crate) fn build_fapp_catalog_path(
    query: &FappCatalogQuery,
    distribution_kind: Option<&str>,
) -> String {
    let mut params = Vec::new();
    if let Some(q) = query.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        params.push(format!("q={}", percent_encode_rfc3986(q)));
    }
    if let Some(cat) = normalize_catalog_category_filter(query.category.as_deref()) {
        params.push(format!("category={}", percent_encode_rfc3986(&cat)));
    }
    if let Some(platform) = query.platform {
        params.push(format!("platform={}", platform.as_str()));
    }
    if let Some(tier) = query.trust_tier {
        params.push(format!("trustTier={}", tier.as_str()));
    }
    if let Some(kind) = distribution_kind.map(str::trim).filter(|s| !s.is_empty()) {
        params.push(format!("distributionKind={}", percent_encode_rfc3986(kind)));
    }
    if params.is_empty() {
        "/api/v1/fabushi/apps/catalog".to_string()
    } else {
        format!("/api/v1/fabushi/apps/catalog?{}", params.join("&"))
    }
}

pub(crate) fn validate_fapp_path_token<'a>(
    raw: &'a str,
    label: &str,
) -> Result<&'a str, HttpClientError> {
    let token = raw.trim();
    let valid = !token.is_empty()
        && token.len() <= 128
        && !token.contains("..")
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if !valid {
        return Err(HttpClientError::Api {
            status: 400,
            message: format!(
                "Invalid {label} '{token}': expected 1..=128 ASCII [a-zA-Z0-9._-] characters without '..'"
            ),
        });
    }
    Ok(token)
}

pub(crate) fn build_fapp_admin_review_queue_path(status: Option<&str>) -> String {
    match status.map(str::trim).filter(|s| !s.is_empty()) {
        Some(st) => format!(
            "/api/v1/fabushi/apps/admin/review-queue?status={}",
            percent_encode_rfc3986(st)
        ),
        None => "/api/v1/fabushi/apps/admin/review-queue".to_string(),
    }
}

/// Maximum download attempts for transient `.fapp` transport/stream/gateway failures.
const FAPP_DOWNLOAD_MAX_ATTEMPTS: usize = 3;

/// Async backoff delays (milliseconds) between `.fapp` download retry attempts.
const FAPP_DOWNLOAD_RETRY_BACKOFFS_MS: [u64; 2] = [200, 600];

fn is_retryable_fapp_download_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 429 | 502 | 503 | 504)
}

fn is_retryable_fapp_download_reqwest_error(err: &reqwest::Error) -> bool {
    err.is_body()
        || err.is_decode()
        || err.is_timeout()
        || err.is_connect()
        || (err.is_request() && !err.is_builder() && !err.is_redirect())
}

fn normalize_if_none_match(raw: Option<&str>) -> Result<Option<String>, HttpClientError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.len() > 512 || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(HttpClientError::Api {
            status: 400,
            message: "Invalid If-None-Match ETag header value".to_string(),
        });
    }
    Ok(Some(trimmed.to_string()))
}

impl HttpClient {
    async fn request_json_if_modified<T: serde::de::DeserializeOwned + Send + 'static>(
        &self,
        path: &str,
        token: Option<&str>,
        if_none_match: Option<&str>,
    ) -> Result<ConditionalFetch<(T, Option<String>)>, HttpClientError> {
        let inm = normalize_if_none_match(if_none_match)?;
        let client = self.client.clone();
        let url = self.endpoint_url(path);
        let bearer = token.map(str::to_string);
        self.run_on_tokio(async move {
            let mut req = client.get(&url);
            if let Some(ref tok) = bearer {
                req = req.bearer_auth(tok);
            }
            if let Some(ref tag) = inm {
                req = req.header(header::IF_NONE_MATCH, tag);
            }
            let resp = req.send().await?;
            let status = resp.status();
            let etag = resp
                .headers()
                .get(header::ETAG)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            if status == reqwest::StatusCode::NOT_MODIFIED && inm.is_some() {
                return Ok(ConditionalFetch::NotModified {
                    etag: etag.or(inm),
                });
            }
            let text = resp.text().await?;
            let decoded: T = decode_json_response(status, text)?;
            Ok(ConditionalFetch::Modified((decoded, etag)))
        })
        .await
    }

    /// Lists installable `.fapp` catalog entries via `GET /api/v1/fabushi/apps/catalog`.
    pub async fn list_fapp_catalog(
        &self,
        token: Option<&str>,
        query: &FappCatalogQuery,
    ) -> Result<AppCatalogResponse, HttpClientError> {
        self.list_fapp_catalog_filtered(token, query, None).await
    }

    /// Lists installable `.fapp` and `hostedUrl` catalog entries via
    /// `GET /api/v1/fabushi/apps/catalog`, optionally filtered by `distributionKind`.
    pub async fn list_fapp_catalog_filtered(
        &self,
        token: Option<&str>,
        query: &FappCatalogQuery,
        distribution_kind: Option<&str>,
    ) -> Result<AppCatalogResponse, HttpClientError> {
        let path = build_fapp_catalog_path(query, distribution_kind);
        self.request_json(Method::GET, &path, token, None::<&()>)
            .await
    }

    /// Revalidates `GET /api/v1/fabushi/apps/catalog` with an optional `If-None-Match` ETag,
    /// returning [`ConditionalFetch::NotModified`] on HTTP `304`.
    pub async fn list_fapp_catalog_if_modified(
        &self,
        token: Option<&str>,
        query: &FappCatalogQuery,
        distribution_kind: Option<&str>,
        if_none_match: Option<&str>,
    ) -> Result<ConditionalFetch<(AppCatalogResponse, Option<String>)>, HttpClientError> {
        let path = build_fapp_catalog_path(query, distribution_kind);
        self.request_json_if_modified(&path, token, if_none_match)
            .await
    }

    /// Fetches a single `.fapp` catalog detail (manifest + version list + sha256) via
    /// `GET /api/v1/fabushi/apps/catalog/{app_id}`.
    pub async fn get_fapp_catalog_item(
        &self,
        token: Option<&str>,
        app_id: &str,
    ) -> Result<AppCatalogItemDto, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        let path = format!(
            "/api/v1/fabushi/apps/catalog/{}",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::GET, &path, token, None::<&()>)
            .await
    }

    /// Revalidates `GET /api/v1/fabushi/apps/catalog/{app_id}` (manifest + versions + sha256)
    /// using an optional `If-None-Match` ETag, returning [`ConditionalFetch::NotModified`] on `304`.
    pub async fn get_fapp_catalog_item_if_modified(
        &self,
        token: Option<&str>,
        app_id: &str,
        if_none_match: Option<&str>,
    ) -> Result<ConditionalFetch<(AppCatalogItemDto, Option<String>)>, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        let path = format!(
            "/api/v1/fabushi/apps/catalog/{}",
            percent_encode_rfc3986(app_id)
        );
        self.request_json_if_modified(&path, token, if_none_match)
            .await
    }

    /// Downloads a `.fapp` archive via `GET /api/v1/fabushi/apps/packages/{app_id}/{version}.fapp`,
    /// enforcing the 64 MiB hard cap via bounded chunked streaming and failing closed on
    /// malformed or mismatched `X-Fabushi-Package-Sha256` headers (constant-time comparison).
    pub async fn download_fapp_package(
        &self,
        token: Option<&str>,
        app_id: &str,
        version: &str,
    ) -> Result<DownloadedFappPackage, HttpClientError> {
        self.download_fapp_package_with_limit(token, app_id, version, MAX_FAPP_PACKAGE_BYTES)
            .await
    }

    /// Downloads or revalidates a `.fapp` archive using `If-None-Match`, returning
    /// [`ConditionalFetch::NotModified`] on HTTP `304 Not Modified` without transferring bytes.
    pub async fn download_fapp_package_if_modified(
        &self,
        token: Option<&str>,
        app_id: &str,
        version: &str,
        if_none_match: Option<&str>,
    ) -> Result<ConditionalFetch<DownloadedFappPackage>, HttpClientError> {
        self.download_fapp_package_conditional_with_limit(
            token,
            app_id,
            version,
            MAX_FAPP_PACKAGE_BYTES,
            if_none_match,
        )
        .await
    }

    /// Single-RTT multi-file `.fapp` package fetch bounded to [`MAX_FAPP_SINGLE_RTT_PACKAGE_BYTES`]
    /// (`16 MiB`) with optional `If-None-Match` (`304 Not Modified`) revalidation.
    pub async fn download_fapp_package_for_single_rtt(
        &self,
        token: Option<&str>,
        app_id: &str,
        version: &str,
        if_none_match: Option<&str>,
    ) -> Result<ConditionalFetch<DownloadedFappPackage>, HttpClientError> {
        self.download_fapp_package_conditional_with_limit(
            token,
            app_id,
            version,
            MAX_FAPP_SINGLE_RTT_PACKAGE_BYTES,
            if_none_match,
        )
        .await
    }

    async fn download_fapp_package_with_limit(
        &self,
        token: Option<&str>,
        app_id: &str,
        version: &str,
        max_bytes: usize,
    ) -> Result<DownloadedFappPackage, HttpClientError> {
        match self
            .download_fapp_package_conditional_with_limit(token, app_id, version, max_bytes, None)
            .await?
        {
            ConditionalFetch::Modified(pkg) => Ok(pkg),
            ConditionalFetch::NotModified { .. } => Err(HttpClientError::Api {
                status: 502,
                message: "Unexpected 304 Not Modified without If-None-Match header".to_string(),
            }),
        }
    }

    async fn download_fapp_package_conditional_with_limit(
        &self,
        token: Option<&str>,
        app_id: &str,
        version: &str,
        max_bytes: usize,
        if_none_match: Option<&str>,
    ) -> Result<ConditionalFetch<DownloadedFappPackage>, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        let version = normalize_fapp_version(version)?;
        let inm = normalize_if_none_match(if_none_match)?;
        let path = format!(
            "/api/v1/fabushi/apps/packages/{}/{}.zip",
            percent_encode_rfc3986(app_id),
            percent_encode_rfc3986(version)
        );
        let client = self.client.clone();
        let url = self.endpoint_url(&path);
        let bearer = token.map(str::to_string);
        self.run_on_tokio(async move {
            for attempt in 0..FAPP_DOWNLOAD_MAX_ATTEMPTS {
                let can_retry = attempt + 1 < FAPP_DOWNLOAD_MAX_ATTEMPTS;
                // `.fapp` packages are already ZIP-compressed archives; send `Accept-Encoding: identity`
                // so intermediate proxies/CDNs do not re-compress or corrupt gzip transfer framing.
                let mut req = client
                    .get(&url)
                    .header(header::ACCEPT, FABUSHI_FAPP_MIME_TYPE)
                    .header(header::ACCEPT_ENCODING, "identity");
                if let Some(ref tok) = bearer {
                    req = req.bearer_auth(tok);
                }
                if let Some(ref tag) = inm {
                    req = req.header(header::IF_NONE_MATCH, tag);
                }
                let mut resp = match req.send().await {
                    Ok(resp) => resp,
                    Err(err) => {
                        if can_retry && is_retryable_fapp_download_reqwest_error(&err) {
                            let delay_ms = FAPP_DOWNLOAD_RETRY_BACKOFFS_MS
                                .get(attempt)
                                .copied()
                                .unwrap_or(600);
                            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                            continue;
                        }
                        return Err(HttpClientError::Network(err));
                    }
                };
                let status = resp.status();
                if status == reqwest::StatusCode::NOT_MODIFIED && inm.is_some() {
                    let etag = resp
                        .headers()
                        .get(header::ETAG)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string)
                        .or(inm);
                    return Ok(ConditionalFetch::NotModified { etag });
                }
                if !status.is_success() {
                    const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
                    let mut err_buf = Vec::new();
                    while let Ok(Some(chunk)) = resp.chunk().await {
                        let take = MAX_ERROR_BODY_BYTES.saturating_sub(err_buf.len());
                        if take == 0 {
                            break;
                        }
                        err_buf.extend_from_slice(&chunk[..chunk.len().min(take)]);
                        if err_buf.len() >= MAX_ERROR_BODY_BYTES {
                            break;
                        }
                    }
                    let text = String::from_utf8_lossy(&err_buf);
                    if can_retry && is_retryable_fapp_download_status(status) {
                        let delay_ms = FAPP_DOWNLOAD_RETRY_BACKOFFS_MS
                            .get(attempt)
                            .copied()
                            .unwrap_or(600);
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                        continue;
                    }
                    return Err(extract_api_error(status, &text));
                }
                if let Some(content_len) = resp.content_length() {
                    if content_len > max_bytes as u64 {
                        return Err(HttpClientError::Api {
                            status: 413,
                            message: format!(
                                "Downloaded .fapp Content-Length ({content_len} bytes) exceeds limit of {max_bytes} bytes"
                            ),
                        });
                    }
                }
                let expected_sha = parse_expected_package_sha256(resp.headers())?;
                let etag = resp
                    .headers()
                    .get(header::ETAG)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let content_type = resp
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);

                let initial_cap = resp
                    .content_length()
                    .and_then(|n| usize::try_from(n).ok())
                    .map(|n| n.min(max_bytes).min(1024 * 1024))
                    .unwrap_or(0);
                let mut bytes = Vec::with_capacity(initial_cap);
                let mut hasher = Sha256::new();
                let mut stream_err: Option<reqwest::Error> = None;
                loop {
                    match resp.chunk().await {
                        Ok(Some(chunk)) => {
                            if bytes.len().saturating_add(chunk.len()) > max_bytes {
                                return Err(HttpClientError::Api {
                                    status: 413,
                                    message: format!(
                                        "Downloaded .fapp stream exceeds limit of {max_bytes} bytes"
                                    ),
                                });
                            }
                            hasher.update(&chunk);
                            bytes.extend_from_slice(&chunk);
                        }
                        Ok(None) => break,
                        Err(err) => {
                            stream_err = Some(err);
                            break;
                        }
                    }
                }
                if let Some(err) = stream_err {
                    if can_retry && is_retryable_fapp_download_reqwest_error(&err) {
                        let delay_ms = FAPP_DOWNLOAD_RETRY_BACKOFFS_MS
                            .get(attempt)
                            .copied()
                            .unwrap_or(600);
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                        continue;
                    }
                    return Err(HttpClientError::Network(err));
                }
                let actual_sha = digest_to_hex_lower(&hasher.finalize());
                if let Some(expected) = expected_sha {
                    if !eq_hex_constant_time(&actual_sha, &expected) {
                        return Err(HttpClientError::Api {
                            status: 502,
                            message: format!(
                                "Downloaded .fapp SHA-256 mismatch (header={expected}, actual={actual_sha})"
                            ),
                        });
                    }
                }
                return Ok(ConditionalFetch::Modified(DownloadedFappPackage {
                    bytes,
                    sha256: actual_sha,
                    etag,
                    content_type,
                }));
            }
            unreachable!("FAPP_DOWNLOAD_MAX_ATTEMPTS >= 1 always returns inside loop")
        })
        .await
    }

    /// Streams a single uncompressed/gzip-encoded asset directly from
    /// `GET /api/v1/fabushi/apps/stream/{app_id}/{version}[/{rel_path}]` without downloading or
    /// unzipping the full `.fapp` archive.
    ///
    /// - Allows standard HTTP `gzip` streaming compression (unlike `.fapp` ZIP downloads).
    /// - Returns `Ok(None)` on HTTP `404` / `405` / `501` so callers cleanly fall back to
    ///   RAM-mounted `.fapp` archives on older servers.
    /// - Enforces a `16 MiB` bounded streaming cap, bounded 3-attempt retry on transient
    ///   `429`/`502`/`503`/`504` and transport/body/decode errors, and constant-time verification
    ///   against `X-Fabushi-Asset-Sha256` when supplied.
    pub async fn fetch_fapp_stream_asset(
        &self,
        token: Option<&str>,
        app_id: &str,
        version: &str,
        rel_path: Option<&str>,
    ) -> Result<Option<StreamedFappAsset>, HttpClientError> {
        self.fetch_fapp_stream_asset_with_limit(
            token,
            app_id,
            version,
            rel_path,
            MAX_FAPP_STREAM_ASSET_BYTES,
        )
        .await
    }

    /// Revalidates a streamed `.fapp` asset with an optional `If-None-Match` ETag, returning:
    /// - `Ok(Some(ConditionalFetch::NotModified { etag }))` on `304 Not Modified`
    /// - `Ok(Some(ConditionalFetch::Modified(asset)))` on `200 OK`
    /// - `Ok(None)` on `404`/`405`/`501` (graceful fallback on older servers)
    pub async fn fetch_fapp_stream_asset_if_modified(
        &self,
        token: Option<&str>,
        app_id: &str,
        version: &str,
        rel_path: Option<&str>,
        if_none_match: Option<&str>,
    ) -> Result<Option<ConditionalFetch<StreamedFappAsset>>, HttpClientError> {
        self.fetch_fapp_stream_asset_conditional_with_limit(
            token,
            app_id,
            version,
            rel_path,
            MAX_FAPP_STREAM_ASSET_BYTES,
            if_none_match,
        )
        .await
    }

    async fn fetch_fapp_stream_asset_with_limit(
        &self,
        token: Option<&str>,
        app_id: &str,
        version: &str,
        rel_path: Option<&str>,
        max_bytes: usize,
    ) -> Result<Option<StreamedFappAsset>, HttpClientError> {
        match self
            .fetch_fapp_stream_asset_conditional_with_limit(
                token, app_id, version, rel_path, max_bytes, None,
            )
            .await?
        {
            Some(ConditionalFetch::Modified(asset)) => Ok(Some(asset)),
            None => Ok(None),
            Some(ConditionalFetch::NotModified { .. }) => Err(HttpClientError::Api {
                status: 502,
                message: "Unexpected 304 Not Modified without If-None-Match header".to_string(),
            }),
        }
    }

    async fn fetch_fapp_stream_asset_conditional_with_limit(
        &self,
        token: Option<&str>,
        app_id: &str,
        version: &str,
        rel_path: Option<&str>,
        max_bytes: usize,
        if_none_match: Option<&str>,
    ) -> Result<Option<ConditionalFetch<StreamedFappAsset>>, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        let version = normalize_fapp_version(version)?;
        let inm = normalize_if_none_match(if_none_match)?;
        let normalized_rel = match rel_path.map(|s| s.trim().trim_start_matches('/')) {
            None | Some("") => None,
            Some(non_empty) => Some(normalize_stream_asset_rel_path(non_empty)?),
        };
        let path = match normalized_rel.as_deref() {
            Some(rel) => {
                let encoded_rel = rel
                    .split('/')
                    .map(percent_encode_rfc3986)
                    .collect::<Vec<_>>()
                    .join("/");
                format!(
                    "/api/v1/fabushi/apps/stream/{}/{}/{encoded_rel}",
                    percent_encode_rfc3986(app_id),
                    percent_encode_rfc3986(version)
                )
            }
            None => format!(
                "/api/v1/fabushi/apps/stream/{}/{}",
                percent_encode_rfc3986(app_id),
                percent_encode_rfc3986(version)
            ),
        };
        let client = self.client.clone();
        let url = self.endpoint_url(&path);
        let bearer = token.map(str::to_string);
        self.run_on_tokio(async move {
            for attempt in 0..FAPP_DOWNLOAD_MAX_ATTEMPTS {
                let can_retry = attempt + 1 < FAPP_DOWNLOAD_MAX_ATTEMPTS;
                // Intentionally allow default reqwest gzip streaming compression for HTML/JS/CSS.
                let mut req = client.get(&url);
                if let Some(ref tok) = bearer {
                    req = req.bearer_auth(tok);
                }
                if let Some(ref tag) = inm {
                    req = req.header(header::IF_NONE_MATCH, tag);
                }
                let mut resp = match req.send().await {
                    Ok(resp) => resp,
                    Err(err) => {
                        if can_retry && is_retryable_fapp_download_reqwest_error(&err) {
                            let delay_ms = FAPP_DOWNLOAD_RETRY_BACKOFFS_MS
                                .get(attempt)
                                .copied()
                                .unwrap_or(600);
                            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                            continue;
                        }
                        return Err(HttpClientError::Network(err));
                    }
                };
                let status = resp.status();
                if status == reqwest::StatusCode::NOT_MODIFIED && inm.is_some() {
                    let etag = resp
                        .headers()
                        .get(header::ETAG)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string)
                        .or(inm);
                    return Ok(Some(ConditionalFetch::NotModified { etag }));
                }
                if matches!(status.as_u16(), 404 | 405 | 501) {
                    return Ok(None);
                }
                if !status.is_success() {
                    const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
                    let mut err_buf = Vec::new();
                    while let Ok(Some(chunk)) = resp.chunk().await {
                        let take = MAX_ERROR_BODY_BYTES.saturating_sub(err_buf.len());
                        if take == 0 {
                            break;
                        }
                        err_buf.extend_from_slice(&chunk[..chunk.len().min(take)]);
                        if err_buf.len() >= MAX_ERROR_BODY_BYTES {
                            break;
                        }
                    }
                    let text = String::from_utf8_lossy(&err_buf);
                    if can_retry && is_retryable_fapp_download_status(status) {
                        let delay_ms = FAPP_DOWNLOAD_RETRY_BACKOFFS_MS
                            .get(attempt)
                            .copied()
                            .unwrap_or(600);
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                        continue;
                    }
                    return Err(extract_api_error(status, &text));
                }
                if let Some(content_len) = resp.content_length() {
                    if content_len > max_bytes as u64 {
                        return Err(HttpClientError::Api {
                            status: 413,
                            message: format!(
                                "Streamed .fapp asset Content-Length ({content_len} bytes) exceeds limit of {max_bytes} bytes"
                            ),
                        });
                    }
                }
                let expected_sha = parse_expected_asset_sha256(resp.headers())?;
                let etag = resp
                    .headers()
                    .get(header::ETAG)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let resolved_rel_path = normalized_rel.clone().unwrap_or_else(|| {
                    resp.headers()
                        .get(HEADER_FABUSHI_ASSET_PATH)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|raw| normalize_stream_asset_rel_path(raw).ok())
                        .unwrap_or_else(|| "ui/web/index.html".to_string())
                });
                let content_type = resp
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        let lower = resolved_rel_path.to_ascii_lowercase();
                        if lower.ends_with(".html") || lower.ends_with(".htm") {
                            "text/html; charset=utf-8".to_string()
                        } else {
                            "application/octet-stream".to_string()
                        }
                    });

                let initial_cap = resp
                    .content_length()
                    .and_then(|n| usize::try_from(n).ok())
                    .map(|n| n.min(max_bytes).min(1024 * 1024))
                    .unwrap_or(0);
                let mut bytes = Vec::with_capacity(initial_cap);
                let mut hasher = Sha256::new();
                let mut stream_err: Option<reqwest::Error> = None;
                loop {
                    match resp.chunk().await {
                        Ok(Some(chunk)) => {
                            if bytes.len().saturating_add(chunk.len()) > max_bytes {
                                return Err(HttpClientError::Api {
                                    status: 413,
                                    message: format!(
                                        "Streamed .fapp asset exceeds limit of {max_bytes} bytes"
                                    ),
                                });
                            }
                            hasher.update(&chunk);
                            bytes.extend_from_slice(&chunk);
                        }
                        Ok(None) => break,
                        Err(err) => {
                            stream_err = Some(err);
                            break;
                        }
                    }
                }
                if let Some(err) = stream_err {
                    if can_retry && is_retryable_fapp_download_reqwest_error(&err) {
                        let delay_ms = FAPP_DOWNLOAD_RETRY_BACKOFFS_MS
                            .get(attempt)
                            .copied()
                            .unwrap_or(600);
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                        continue;
                    }
                    return Err(HttpClientError::Network(err));
                }
                let actual_sha = digest_to_hex_lower(&hasher.finalize());
                if let Some(expected) = expected_sha {
                    if !eq_hex_constant_time(&actual_sha, &expected) {
                        return Err(HttpClientError::Api {
                            status: 502,
                            message: format!(
                                "Streamed .fapp asset SHA-256 mismatch (header={expected}, actual={actual_sha})"
                            ),
                        });
                    }
                }
                return Ok(Some(ConditionalFetch::Modified(StreamedFappAsset {
                    bytes,
                    content_type,
                    etag,
                    sha256: Some(actual_sha),
                    rel_path: resolved_rel_path,
                })));
            }
            unreachable!("FAPP_DOWNLOAD_MAX_ATTEMPTS >= 1 always returns inside loop")
        })
        .await
    }

    /// Publishes a verified `.fapp` archive via `POST /api/v1/fabushi/apps/packages`.
    pub async fn publish_fapp_package(
        &self,
        token: &str,
        fapp_bytes: &[u8],
    ) -> Result<PublishAppPackageResponse, HttpClientError> {
        if fapp_bytes.is_empty() {
            return Err(HttpClientError::Api {
                status: 400,
                message: "Cannot publish an empty .fapp archive".to_string(),
            });
        }
        if fapp_bytes.len() > MAX_FAPP_PACKAGE_BYTES {
            return Err(HttpClientError::Api {
                status: 413,
                message: format!(
                    "Cannot publish .fapp archive ({} bytes exceeds limit of {MAX_FAPP_PACKAGE_BYTES} bytes)",
                    fapp_bytes.len()
                ),
            });
        }
        let client = self.client.clone();
        let url = self.endpoint_url("/api/v1/fabushi/apps/packages");
        let bearer = token.to_string();
        let payload = fapp_bytes.to_vec();
        self.run_on_tokio(async move {
            let resp = client
                .post(&url)
                .bearer_auth(&bearer)
                .header(header::CONTENT_TYPE, FABUSHI_FAPP_MIME_TYPE)
                .body(payload)
                .send()
                .await?;
            let status = resp.status();
            let text = resp.text().await?;
            decode_json_response(status, text)
        })
        .await
    }

    /// Fetches the user's cross-device desired installed-apps state via
    /// `GET /api/v1/fabushi/apps/installed`.
    pub async fn get_installed_fapp_apps(
        &self,
        token: &str,
    ) -> Result<InstalledAppsStateResponse, HttpClientError> {
        self.request_json(
            Method::GET,
            "/api/v1/fabushi/apps/installed",
            Some(token),
            None::<&()>,
        )
        .await
    }

    /// Upserts desired installed-apps state via `PUT /api/v1/fabushi/apps/installed`.
    pub async fn upsert_installed_fapp_apps(
        &self,
        token: &str,
        req: &UpsertInstalledAppsRequest,
    ) -> Result<InstalledAppsStateResponse, HttpClientError> {
        self.request_json(
            Method::PUT,
            "/api/v1/fabushi/apps/installed",
            Some(token),
            Some(req),
        )
        .await
    }

    /// Tombstones an app in the user's desired installed-apps state via
    /// `DELETE /api/v1/fabushi/apps/installed/{app_id}`.
    pub async fn delete_installed_fapp_app(
        &self,
        token: &str,
        app_id: &str,
    ) -> Result<InstalledAppsStateResponse, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        let path = format!(
            "/api/v1/fabushi/apps/installed/{}",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::DELETE, &path, Some(token), None::<&()>)
            .await
    }

    /// Pulls incremental `storage.sync` LWW deltas via
    /// `GET /api/v1/fabushi/apps/{app_id}/sync?sinceRev=<u64>`.
    pub async fn pull_fapp_sync_deltas(
        &self,
        token: &str,
        app_id: &str,
        since_rev: u64,
    ) -> Result<AppSyncDeltaBatch, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        let path = format!(
            "/api/v1/fabushi/apps/{}/sync?sinceRev={since_rev}",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    /// Pushes and LWW-merges `storage.sync` deltas via `POST /api/v1/fabushi/apps/{app_id}/sync`.
    pub async fn push_fapp_sync_deltas(
        &self,
        token: &str,
        app_id: &str,
        batch: &AppSyncDeltaBatch,
    ) -> Result<AppSyncDeltaBatch, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        let path = format!(
            "/api/v1/fabushi/apps/{}/sync",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::POST, &path, Some(token), Some(batch))
            .await
    }

    /// Submits a dual-track MiniApp (`.fapp` bundle or `hostedUrl` website) with its
    /// deterministic Stage-1 preflight report and Ed25519-signed Stage-2 local official AI review
    /// attestation via `POST /api/v1/fabushi/apps/submissions`.
    pub async fn submit_fapp_store_submission(
        &self,
        token: &str,
        req: &SubmitStoreAppRequest,
    ) -> Result<SubmitStoreAppResponse, HttpClientError> {
        const MAX_BASE64_FAPP_LEN: usize = (MAX_FAPP_PACKAGE_BYTES / 3 + 1) * 4;
        if let Some(ref encoded) = req.fapp_package_base64 {
            if encoded.len() > MAX_BASE64_FAPP_LEN {
                return Err(HttpClientError::Api {
                    status: 413,
                    message: format!(
                        "Encoded .fapp submission exceeds limit of {MAX_FAPP_PACKAGE_BYTES} raw bytes"
                    ),
                });
            }
        }
        self.request_json(
            Method::POST,
            "/api/v1/fabushi/apps/submissions",
            Some(token),
            Some(req),
        )
        .await
    }

    /// Lists the authenticated publisher's MiniApp store submissions via
    /// `GET /api/v1/fabushi/apps/submissions/mine`.
    pub async fn list_my_fapp_submissions(
        &self,
        token: &str,
    ) -> Result<MyAppSubmissionsResponse, HttpClientError> {
        self.request_json(
            Method::GET,
            "/api/v1/fabushi/apps/submissions/mine",
            Some(token),
            None::<&()>,
        )
        .await
    }

    /// Unpublishes a publisher-owned MiniApp via `POST /api/v1/fabushi/apps/{app_id}/unpublish`.
    pub async fn unpublish_fapp_app(
        &self,
        token: &str,
        app_id: &str,
        reason: Option<&str>,
    ) -> Result<ManageSubmissionStatusResponse, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        let path = format!(
            "/api/v1/fabushi/apps/{}/unpublish",
            percent_encode_rfc3986(app_id)
        );
        let body = ManageSubmissionStatusRequest {
            reason: reason
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        };
        self.request_json(Method::POST, &path, Some(token), Some(&body))
            .await
    }

    /// Republishes a previously unpublished MiniApp via
    /// `POST /api/v1/fabushi/apps/{app_id}/republish`.
    pub async fn republish_fapp_app(
        &self,
        token: &str,
        app_id: &str,
    ) -> Result<ManageSubmissionStatusResponse, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        let path = format!(
            "/api/v1/fabushi/apps/{}/republish",
            percent_encode_rfc3986(app_id)
        );
        let body = ManageSubmissionStatusRequest::default();
        self.request_json(Method::POST, &path, Some(token), Some(&body))
            .await
    }

    /// Files an abuse or safety report against a published MiniApp via
    /// `POST /api/v1/fabushi/apps/{app_id}/report`.
    pub async fn report_fapp_app(
        &self,
        token: &str,
        app_id: &str,
        req: &ReportAppRequest,
    ) -> Result<ReportAppResponse, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        if req.reason.trim().is_empty() {
            return Err(HttpClientError::Api {
                status: 400,
                message: "Report reason cannot be empty".to_string(),
            });
        }
        let path = format!(
            "/api/v1/fabushi/apps/{}/report",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    /// Creates (or retrieves an active) domain ownership verification challenge via
    /// `POST /api/v1/fabushi/apps/domain-challenges`.
    pub async fn create_fapp_domain_challenge(
        &self,
        token: &str,
        host_or_url: &str,
    ) -> Result<DomainChallengeDto, HttpClientError> {
        let host_or_url = host_or_url.trim();
        if host_or_url.is_empty() {
            return Err(HttpClientError::Api {
                status: 400,
                message: "Domain host or URL cannot be empty".to_string(),
            });
        }
        let body = CreateDomainChallengeRequest {
            host_or_url: host_or_url.to_string(),
        };
        self.request_json(
            Method::POST,
            "/api/v1/fabushi/apps/domain-challenges",
            Some(token),
            Some(&body),
        )
        .await
    }

    /// Triggers live SSRF-hardened domain ownership verification via
    /// `POST /api/v1/fabushi/apps/domain-challenges/{challenge_id}/verify`.
    ///
    /// When `method` is `None` or blank, sends `"auto"` so the server probes `.well-known` text,
    /// `.well-known` JSON, DNS TXT, and HTML `<meta>` sequentially.
    pub async fn verify_fapp_domain_challenge(
        &self,
        token: &str,
        challenge_id: &str,
        method: Option<&str>,
    ) -> Result<VerifyDomainChallengeResponse, HttpClientError> {
        let challenge_id = validate_fapp_path_token(challenge_id, "challenge_id")?;
        let resolved_method = method
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("auto")
            .to_string();
        let path = format!(
            "/api/v1/fabushi/apps/domain-challenges/{}/verify",
            percent_encode_rfc3986(challenge_id)
        );
        let body = VerifyDomainChallengeRequest {
            method: resolved_method,
        };
        self.request_json(Method::POST, &path, Some(token), Some(&body))
            .await
    }

    /// Lists the authenticated user's verified domains via `GET /api/v1/fabushi/apps/domains/mine`.
    pub async fn list_my_fapp_verified_domains(
        &self,
        token: &str,
    ) -> Result<MyVerifiedDomainsResponse, HttpClientError> {
        self.request_json(
            Method::GET,
            "/api/v1/fabushi/apps/domains/mine",
            Some(token),
            None::<&()>,
        )
        .await
    }

    /// Files a verified domain-owner ownership dispute against a squatted/unauthorized listing via
    /// `POST /api/v1/fabushi/apps/disputes/domain-ownership`.
    pub async fn submit_fapp_domain_ownership_dispute(
        &self,
        token: &str,
        req: &DomainOwnershipDisputeRequest,
    ) -> Result<DomainOwnershipDisputeResponse, HttpClientError> {
        let _ = validate_fapp_path_token(&req.challenge_id, "challenge_id")?;
        if req.reason.trim().is_empty() {
            return Err(HttpClientError::Api {
                status: 400,
                message: "Domain ownership dispute reason cannot be empty".to_string(),
            });
        }
        self.request_json(
            Method::POST,
            "/api/v1/fabushi/apps/disputes/domain-ownership",
            Some(token),
            Some(req),
        )
        .await
    }

    /// Lists submissions in the moderator human review queue via
    /// `GET /api/v1/fabushi/apps/admin/review-queue` (with optional `?status=...`).
    pub async fn list_fapp_admin_review_queue(
        &self,
        token: &str,
        status: Option<&str>,
    ) -> Result<AdminReviewQueueResponse, HttpClientError> {
        let path = build_fapp_admin_review_queue_path(status);
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    /// Submits a human moderator decision (`approve`, `request_changes`, `reject`, `suspend`, `revoke`)
    /// via `POST /api/v1/fabushi/apps/admin/{app_id}/decision`.
    pub async fn submit_fapp_admin_review_decision(
        &self,
        token: &str,
        app_id: &str,
        req: &AdminReviewDecisionRequest,
    ) -> Result<AdminReviewDecisionResponse, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        if req.decision.trim().is_empty() {
            return Err(HttpClientError::Api {
                status: 400,
                message: "Moderator review decision cannot be empty".to_string(),
            });
        }
        let path = format!(
            "/api/v1/fabushi/apps/admin/{}/decision",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    /// Fetches the immutable moderation & verification audit log for an app via
    /// `GET /api/v1/fabushi/apps/admin/{app_id}/audit-log`.
    pub async fn get_fapp_app_audit_log(
        &self,
        token: &str,
        app_id: &str,
    ) -> Result<AppAuditLogResponse, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        let path = format!(
            "/api/v1/fabushi/apps/admin/{}/audit-log",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    /// Lists the authenticated user's private personal web shortcuts via
    /// `GET /api/v1/fabushi/apps/shortcuts`.
    pub async fn list_personal_web_shortcuts(
        &self,
        token: &str,
    ) -> Result<PersonalWebShortcutsResponse, HttpClientError> {
        self.request_json(
            Method::GET,
            "/api/v1/fabushi/apps/shortcuts",
            Some(token),
            None::<&()>,
        )
        .await
    }

    /// Creates or updates a private personal web shortcut via
    /// `PUT /api/v1/fabushi/apps/shortcuts/{shortcut_id}`.
    pub async fn upsert_personal_web_shortcut(
        &self,
        token: &str,
        shortcut_id: &str,
        req: &UpsertPersonalWebShortcutRequest,
    ) -> Result<PersonalWebShortcutDto, HttpClientError> {
        let shortcut_id = validate_fapp_path_token(shortcut_id, "shortcut_id")?;
        if req.title.trim().is_empty() {
            return Err(HttpClientError::Api {
                status: 400,
                message: "Personal web shortcut title cannot be empty".to_string(),
            });
        }
        if req.url.trim().is_empty() {
            return Err(HttpClientError::Api {
                status: 400,
                message: "Personal web shortcut URL cannot be empty".to_string(),
            });
        }
        let path = format!(
            "/api/v1/fabushi/apps/shortcuts/{}",
            percent_encode_rfc3986(shortcut_id)
        );
        self.request_json(Method::PUT, &path, Some(token), Some(req))
            .await
    }

    /// Deletes a private personal web shortcut via
    /// `DELETE /api/v1/fabushi/apps/shortcuts/{shortcut_id}`.
    pub async fn delete_personal_web_shortcut(
        &self,
        token: &str,
        shortcut_id: &str,
    ) -> Result<(), HttpClientError> {
        let shortcut_id = validate_fapp_path_token(shortcut_id, "shortcut_id")?;
        let path = format!(
            "/api/v1/fabushi/apps/shortcuts/{}",
            percent_encode_rfc3986(shortcut_id)
        );
        self.request_empty(Method::DELETE, &path, Some(token), None::<&()>)
            .await
    }

    /// Evaluates authoritative entitlement and mints an ES256 signed offline lease JWT via
    /// `POST /api/v1/fabushi/apps/{app_id}/entitlement`.
    pub async fn issue_miniapp_entitlement(
        &self,
        token: &str,
        app_id: &str,
        req: &MiniAppEntitlementIssueRequest,
    ) -> Result<MiniAppEntitlementResponse, HttpClientError> {
        let app_id = validate_fapp_app_id(app_id)?;
        let path = format!(
            "/api/v1/fabushi/apps/{}/entitlement",
            percent_encode_rfc3986(app_id)
        );
        self.request_json(Method::POST, &path, Some(token), Some(req))
            .await
    }

    /// Fetches the server's active P-256 ES256 public JWK Set via `GET /.well-known/jwks.json`.
    pub async fn fetch_miniapp_jwks(&self) -> Result<serde_json::Value, HttpClientError> {
        self.request_json(Method::GET, "/.well-known/jwks.json", None, None::<&()>)
            .await
    }
}

impl TelegramClient {
    pub async fn list_fapp_catalog(
        &self,
        query: &FappCatalogQuery,
    ) -> Result<AppCatalogResponse, HttpClientError> {
        let tok = self.token();
        self.http_client
            .list_fapp_catalog(tok.as_deref(), query)
            .await
    }

    pub async fn list_fapp_catalog_filtered(
        &self,
        query: &FappCatalogQuery,
        distribution_kind: Option<&str>,
    ) -> Result<AppCatalogResponse, HttpClientError> {
        let tok = self.token();
        self.http_client
            .list_fapp_catalog_filtered(tok.as_deref(), query, distribution_kind)
            .await
    }

    pub async fn list_fapp_catalog_if_modified(
        &self,
        query: &FappCatalogQuery,
        distribution_kind: Option<&str>,
        if_none_match: Option<&str>,
    ) -> Result<ConditionalFetch<(AppCatalogResponse, Option<String>)>, HttpClientError> {
        let tok = self.token();
        self.http_client
            .list_fapp_catalog_if_modified(tok.as_deref(), query, distribution_kind, if_none_match)
            .await
    }

    pub async fn get_fapp_catalog_item(
        &self,
        app_id: &str,
    ) -> Result<AppCatalogItemDto, HttpClientError> {
        let tok = self.token();
        self.http_client
            .get_fapp_catalog_item(tok.as_deref(), app_id)
            .await
    }

    pub async fn get_fapp_catalog_item_if_modified(
        &self,
        app_id: &str,
        if_none_match: Option<&str>,
    ) -> Result<ConditionalFetch<(AppCatalogItemDto, Option<String>)>, HttpClientError> {
        let tok = self.token();
        self.http_client
            .get_fapp_catalog_item_if_modified(tok.as_deref(), app_id, if_none_match)
            .await
    }

    pub async fn download_fapp_package(
        &self,
        app_id: &str,
        version: &str,
    ) -> Result<DownloadedFappPackage, HttpClientError> {
        let tok = self.token();
        self.http_client
            .download_fapp_package(tok.as_deref(), app_id, version)
            .await
    }

    pub async fn download_fapp_package_if_modified(
        &self,
        app_id: &str,
        version: &str,
        if_none_match: Option<&str>,
    ) -> Result<ConditionalFetch<DownloadedFappPackage>, HttpClientError> {
        let tok = self.token();
        self.http_client
            .download_fapp_package_if_modified(tok.as_deref(), app_id, version, if_none_match)
            .await
    }

    pub async fn download_fapp_package_for_single_rtt(
        &self,
        app_id: &str,
        version: &str,
        if_none_match: Option<&str>,
    ) -> Result<ConditionalFetch<DownloadedFappPackage>, HttpClientError> {
        let tok = self.token();
        self.http_client
            .download_fapp_package_for_single_rtt(tok.as_deref(), app_id, version, if_none_match)
            .await
    }

    pub async fn fetch_fapp_stream_asset(
        &self,
        app_id: &str,
        version: &str,
        rel_path: Option<&str>,
    ) -> Result<Option<StreamedFappAsset>, HttpClientError> {
        let tok = self.token();
        self.http_client
            .fetch_fapp_stream_asset(tok.as_deref(), app_id, version, rel_path)
            .await
    }

    pub async fn fetch_fapp_stream_asset_if_modified(
        &self,
        app_id: &str,
        version: &str,
        rel_path: Option<&str>,
        if_none_match: Option<&str>,
    ) -> Result<Option<ConditionalFetch<StreamedFappAsset>>, HttpClientError> {
        let tok = self.token();
        self.http_client
            .fetch_fapp_stream_asset_if_modified(
                tok.as_deref(),
                app_id,
                version,
                rel_path,
                if_none_match,
            )
            .await
    }

    pub async fn publish_fapp_package(
        &self,
        fapp_bytes: &[u8],
    ) -> Result<PublishAppPackageResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .publish_fapp_package(&token, fapp_bytes)
            .await
    }

    pub async fn get_installed_fapp_apps(
        &self,
    ) -> Result<InstalledAppsStateResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client.get_installed_fapp_apps(&token).await
    }

    pub async fn upsert_installed_fapp_apps(
        &self,
        req: &UpsertInstalledAppsRequest,
    ) -> Result<InstalledAppsStateResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .upsert_installed_fapp_apps(&token, req)
            .await
    }

    pub async fn delete_installed_fapp_app(
        &self,
        app_id: &str,
    ) -> Result<InstalledAppsStateResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .delete_installed_fapp_app(&token, app_id)
            .await
    }

    pub async fn pull_fapp_sync_deltas(
        &self,
        app_id: &str,
        since_rev: u64,
    ) -> Result<AppSyncDeltaBatch, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .pull_fapp_sync_deltas(&token, app_id, since_rev)
            .await
    }

    pub async fn push_fapp_sync_deltas(
        &self,
        app_id: &str,
        batch: &AppSyncDeltaBatch,
    ) -> Result<AppSyncDeltaBatch, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .push_fapp_sync_deltas(&token, app_id, batch)
            .await
    }

    pub async fn submit_fapp_store_submission(
        &self,
        req: &SubmitStoreAppRequest,
    ) -> Result<SubmitStoreAppResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .submit_fapp_store_submission(&token, req)
            .await
    }

    pub async fn list_my_fapp_submissions(
        &self,
    ) -> Result<MyAppSubmissionsResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client.list_my_fapp_submissions(&token).await
    }

    pub async fn unpublish_fapp_app(
        &self,
        app_id: &str,
        reason: Option<&str>,
    ) -> Result<ManageSubmissionStatusResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .unpublish_fapp_app(&token, app_id, reason)
            .await
    }

    pub async fn republish_fapp_app(
        &self,
        app_id: &str,
    ) -> Result<ManageSubmissionStatusResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client.republish_fapp_app(&token, app_id).await
    }

    pub async fn report_fapp_app(
        &self,
        app_id: &str,
        req: &ReportAppRequest,
    ) -> Result<ReportAppResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client.report_fapp_app(&token, app_id, req).await
    }

    pub async fn create_fapp_domain_challenge(
        &self,
        host_or_url: &str,
    ) -> Result<DomainChallengeDto, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .create_fapp_domain_challenge(&token, host_or_url)
            .await
    }

    pub async fn verify_fapp_domain_challenge(
        &self,
        challenge_id: &str,
        method: Option<&str>,
    ) -> Result<VerifyDomainChallengeResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .verify_fapp_domain_challenge(&token, challenge_id, method)
            .await
    }

    pub async fn list_my_fapp_verified_domains(
        &self,
    ) -> Result<MyVerifiedDomainsResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .list_my_fapp_verified_domains(&token)
            .await
    }

    pub async fn submit_fapp_domain_ownership_dispute(
        &self,
        req: &DomainOwnershipDisputeRequest,
    ) -> Result<DomainOwnershipDisputeResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .submit_fapp_domain_ownership_dispute(&token, req)
            .await
    }

    pub async fn list_fapp_admin_review_queue(
        &self,
        status: Option<&str>,
    ) -> Result<AdminReviewQueueResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .list_fapp_admin_review_queue(&token, status)
            .await
    }

    pub async fn submit_fapp_admin_review_decision(
        &self,
        app_id: &str,
        req: &AdminReviewDecisionRequest,
    ) -> Result<AdminReviewDecisionResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .submit_fapp_admin_review_decision(&token, app_id, req)
            .await
    }

    pub async fn get_fapp_app_audit_log(
        &self,
        app_id: &str,
    ) -> Result<AppAuditLogResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .get_fapp_app_audit_log(&token, app_id)
            .await
    }

    pub async fn list_personal_web_shortcuts(
        &self,
    ) -> Result<PersonalWebShortcutsResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client.list_personal_web_shortcuts(&token).await
    }

    pub async fn upsert_personal_web_shortcut(
        &self,
        shortcut_id: &str,
        req: &UpsertPersonalWebShortcutRequest,
    ) -> Result<PersonalWebShortcutDto, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .upsert_personal_web_shortcut(&token, shortcut_id, req)
            .await
    }

    pub async fn delete_personal_web_shortcut(
        &self,
        shortcut_id: &str,
    ) -> Result<(), HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .delete_personal_web_shortcut(&token, shortcut_id)
            .await
    }

    pub async fn issue_miniapp_entitlement(
        &self,
        app_id: &str,
        req: &MiniAppEntitlementIssueRequest,
    ) -> Result<MiniAppEntitlementResponse, HttpClientError> {
        let token = self.require_token()?;
        self.http_client
            .issue_miniapp_entitlement(&token, app_id, req)
            .await
    }

    pub async fn fetch_miniapp_jwks(&self) -> Result<serde_json::Value, HttpClientError> {
        self.http_client.fetch_miniapp_jwks().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::http::{HeaderValue, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::get;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn validate_fapp_app_id_and_version_reject_malformed_inputs() {
        assert_eq!(
            validate_fapp_app_id("com.fabushi.global-dharma").unwrap(),
            "com.fabushi.global-dharma"
        );
        assert_eq!(
            validate_fapp_app_id("app.v2.zen-1").unwrap(),
            "app.v2.zen-1"
        );
        for bad in [
            "",
            "a",
            "single",
            "Com.Fabushi.App",
            "com.fabushi.trailing-",
            "com.-leading.app",
            "com..double",
            "com.fabushi/evil",
            "1bad.start",
            &format!("com.{}", "a".repeat(95)),
        ] {
            assert!(
                validate_fapp_app_id(bad).is_err(),
                "expected app_id `{bad}` to be rejected"
            );
        }

        assert_eq!(normalize_fapp_version("1.4.0").unwrap(), "1.4.0");
        assert_eq!(normalize_fapp_version("1.4.0.fapp").unwrap(), "1.4.0");
        assert_eq!(
            normalize_fapp_version("2.0.0-rc.1+build.7.fapp").unwrap(),
            "2.0.0-rc.1+build.7"
        );
        for bad_ver in [
            "",
            ".fapp",
            "../1.0.0",
            "1.0.0/evil",
            "1.0.0\\evil",
            ".1.0.0",
            "1.0.0.",
            "1.0.0?foo=1",
            &"1".repeat(129),
        ] {
            assert!(
                normalize_fapp_version(bad_ver).is_err(),
                "expected version `{bad_ver}` to be rejected"
            );
        }
    }

    #[test]
    fn eq_hex_constant_time_and_sha_header_parser_fail_closed() {
        let valid_sha = digest_to_hex_lower(&Sha256::digest(b"hello-fapp"));
        assert!(eq_hex_constant_time(&valid_sha, &valid_sha));
        assert!(eq_hex_constant_time(&valid_sha, &valid_sha.to_uppercase()));
        let mut flipped = valid_sha.clone();
        flipped.pop();
        flipped.push(if valid_sha.ends_with('0') { '1' } else { '0' });
        assert!(!eq_hex_constant_time(&valid_sha, &flipped));
        let first_flipped = format!(
            "{}{}",
            if valid_sha.starts_with('0') { '1' } else { '0' },
            &valid_sha[1..]
        );
        assert!(!eq_hex_constant_time(&valid_sha, &first_flipped));
        assert!(!eq_hex_constant_time(&valid_sha, &valid_sha[..63]));

        // Absent header -> Ok(None)
        let empty_headers = header::HeaderMap::new();
        assert_eq!(parse_expected_package_sha256(&empty_headers).unwrap(), None);

        // Valid 64-hex header -> Ok(Some(lowercase))
        let mut ok_headers = header::HeaderMap::new();
        ok_headers.insert(
            HEADER_FABUSHI_PACKAGE_SHA256,
            header::HeaderValue::from_str(&valid_sha.to_uppercase()).unwrap(),
        );
        assert_eq!(
            parse_expected_package_sha256(&ok_headers).unwrap(),
            Some(valid_sha.clone())
        );

        // Non-UTF8 header -> fail closed (502)
        let mut non_utf8 = header::HeaderMap::new();
        non_utf8.insert(
            HEADER_FABUSHI_PACKAGE_SHA256,
            header::HeaderValue::from_bytes(&[0xFF, 0xFE, b'a', b'b']).unwrap(),
        );
        match parse_expected_package_sha256(&non_utf8) {
            Err(HttpClientError::Api { status: 502, .. }) => {}
            other => panic!("expected 502 for non-UTF8 SHA header, got {other:?}"),
        }

        // Malformed / non-64-hex header -> fail closed (502)
        for bad in ["", "abc123", &"z".repeat(64)] {
            let mut h = header::HeaderMap::new();
            h.insert(
                HEADER_FABUSHI_PACKAGE_SHA256,
                header::HeaderValue::from_str(bad).unwrap(),
            );
            match parse_expected_package_sha256(&h) {
                Err(HttpClientError::Api { status: 502, .. }) => {}
                other => panic!("expected 502 for malformed SHA `{bad}`, got {other:?}"),
            }
        }

        // Duplicate headers -> fail closed (502)
        let mut dup = header::HeaderMap::new();
        dup.append(
            HEADER_FABUSHI_PACKAGE_SHA256,
            header::HeaderValue::from_str(&valid_sha).unwrap(),
        );
        dup.append(
            HEADER_FABUSHI_PACKAGE_SHA256,
            header::HeaderValue::from_str(&valid_sha).unwrap(),
        );
        match parse_expected_package_sha256(&dup) {
            Err(HttpClientError::Api { status: 502, .. }) => {}
            other => panic!("expected 502 for duplicate SHA headers, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn publish_fapp_package_rejects_empty_and_oversized_upfront() {
        let client = HttpClient::new("http://127.0.0.1:1".to_string());
        match client.publish_fapp_package("tok", &[]).await {
            Err(HttpClientError::Api { status: 400, .. }) => {}
            other => panic!("expected 400 on empty publish payload, got {other:?}"),
        }
        let oversized = vec![0u8; MAX_FAPP_PACKAGE_BYTES + 1];
        match client.publish_fapp_package("tok", &oversized).await {
            Err(HttpClientError::Api { status: 413, .. }) => {}
            other => panic!("expected 413 on oversized publish payload, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn download_fapp_package_enforces_sha256_and_64mib_caps() {
        let payload = b"PK\x03\x04mock-fapp-archive-bytes".to_vec();
        let valid_sha = digest_to_hex_lower(&Sha256::digest(&payload));

        let p_ok = payload.clone();
        let sha_ok = valid_sha.clone();
        let p_bad = payload.clone();
        let p_non_utf8 = payload.clone();
        let p_short = payload.clone();

        let router = Router::new()
            .route(
                "/api/v1/fabushi/apps/packages/com.example.ok/1.0.0.zip",
                get(move || {
                    let body = p_ok.clone();
                    let sha = sha_ok.clone();
                    async move {
                        let mut resp = (StatusCode::OK, body).into_response();
                        resp.headers_mut().insert(
                            HEADER_FABUSHI_PACKAGE_SHA256,
                            HeaderValue::from_str(&sha).unwrap(),
                        );
                        resp.headers_mut().insert(
                            axum::http::header::ETAG,
                            HeaderValue::from_str(&format!("\"{sha}\"")).unwrap(),
                        );
                        resp
                    }
                }),
            )
            .route(
                "/api/v1/fabushi/apps/packages/com.example.mismatch/1.0.0.zip",
                get(move || {
                    let body = p_bad.clone();
                    async move {
                        let mut resp = (StatusCode::OK, body).into_response();
                        resp.headers_mut().insert(
                            HEADER_FABUSHI_PACKAGE_SHA256,
                            HeaderValue::from_static(
                                "0000000000000000000000000000000000000000000000000000000000000000",
                            ),
                        );
                        resp
                    }
                }),
            )
            .route(
                "/api/v1/fabushi/apps/packages/com.example.nonutf8/1.0.0.zip",
                get(move || {
                    let body = p_non_utf8.clone();
                    async move {
                        let mut resp = (StatusCode::OK, body).into_response();
                        resp.headers_mut().insert(
                            HEADER_FABUSHI_PACKAGE_SHA256,
                            HeaderValue::from_bytes(&[0xFF, 0xFE, 0xFD]).unwrap(),
                        );
                        resp
                    }
                }),
            )
            .route(
                "/api/v1/fabushi/apps/packages/com.example.malformed/1.0.0.zip",
                get(move || {
                    let body = p_short.clone();
                    async move {
                        let mut resp = (StatusCode::OK, body).into_response();
                        resp.headers_mut().insert(
                            HEADER_FABUSHI_PACKAGE_SHA256,
                            HeaderValue::from_static("not-a-sha256"),
                        );
                        resp
                    }
                }),
            )
            .route(
                "/api/v1/fabushi/apps/packages/com.example.stream/1.0.0.zip",
                get(|| async { (StatusCode::OK, vec![b'x'; 2048]).into_response() }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = HttpClient::new(format!("http://{addr}"));

        // 1. Valid archive + matching SHA-256 succeeds.
        let ok = client
            .download_fapp_package(None, "com.example.ok", "1.0.0")
            .await
            .expect("valid download");
        assert_eq!(ok.bytes, payload);
        assert_eq!(ok.sha256, valid_sha);

        // 2. Mismatched, non-UTF8, and malformed SHA-256 headers all fail closed with 502.
        for bad_app in [
            "com.example.mismatch",
            "com.example.nonutf8",
            "com.example.malformed",
        ] {
            match client.download_fapp_package(None, bad_app, "1.0.0").await {
                Err(HttpClientError::Api { status: 502, .. }) => {}
                other => panic!("expected 502 for `{bad_app}`, got {other:?}"),
            }
        }

        // 3. Streaming body exceeding byte cap fails closed with 413.
        match client
            .download_fapp_package_with_limit(None, "com.example.stream", "1.0.0", 1024)
            .await
        {
            Err(HttpClientError::Api { status: 413, .. }) => {}
            other => panic!("expected 413 on stream overflow, got {other:?}"),
        }

        // 4. Content-Length > 64 MiB fails closed immediately with 413 (no OOM allocation).
        let raw_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let raw_addr = raw_listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = raw_listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {FABUSHI_FAPP_MIME_TYPE}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    MAX_FAPP_PACKAGE_BYTES + 1
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.flush().await;
            }
        });
        let raw_client = HttpClient::new(format!("http://{raw_addr}"));
        match raw_client
            .download_fapp_package(None, "com.example.huge", "1.0.0")
            .await
        {
            Err(HttpClientError::Api { status: 413, .. }) => {}
            other => panic!("expected 413 on >64 MiB Content-Length, got {other:?}"),
        }

        // 5. Chunked response without Content-Length exceeding max_bytes fails closed inside chunk loop with 413.
        let chunk_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let chunk_addr = chunk_listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = chunk_listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let header_block = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {FABUSHI_FAPP_MIME_TYPE}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(header_block.as_bytes()).await;
                // Send two 600-byte chunks (1200 bytes > 1024-byte cap).
                let chunk_data = vec![b'z'; 600];
                for _ in 0..2 {
                    let _ = stream.write_all(b"258\r\n").await;
                    let _ = stream.write_all(&chunk_data).await;
                    let _ = stream.write_all(b"\r\n").await;
                }
                let _ = stream.write_all(b"0\r\n\r\n").await;
                let _ = stream.flush().await;
            }
        });
        let chunk_client = HttpClient::new(format!("http://{chunk_addr}"));
        match chunk_client
            .download_fapp_package_with_limit(None, "com.example.chunked", "1.0.0", 1024)
            .await
        {
            Err(HttpClientError::Api {
                status: 413,
                message,
            }) => {
                assert!(
                    message.contains("stream exceeds limit"),
                    "expected chunk-loop cap message, got: {message}"
                );
            }
            other => panic!("expected 413 on chunked stream overflow, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn dual_track_submission_and_management_routes_roundtrip() {
        use axum::Json;
        use axum::extract::Query;
        use axum::http::HeaderMap;
        use axum::routing::post;
        use gpui_telegram_proto::miniapp_package_contracts::{
            AppDistributionKind, AppSourceTrack, FabushiAppManifestV1, HostedWebAppSpec,
            HostedWebBridgeMode, HostedWebEmbeddability, HostedWebOwnershipMode,
        };
        use gpui_telegram_proto::miniapp_submission_contracts::{
            LocalAiReviewAttestationDto, MyAppSubmissionItemDto, PreflightReportDto,
            ReviewDecisionDto, ReviewDimensionScoresDto, ReviewTokenUsageDto, ReviewVerdictDto,
        };
        use std::collections::HashMap;

        let router = Router::new()
            .route(
                "/api/v1/fabushi/apps/catalog",
                get(|Query(params): Query<HashMap<String, String>>| async move {
                    assert_eq!(
                        params.get("distributionKind").map(String::as_str),
                        Some("hostedUrl")
                    );
                    assert_eq!(params.get("q").map(String::as_str), Some("sarvakosa"));
                    Json(AppCatalogResponse {
                        schema_version: 1,
                        etag: "\"etag-1\"".to_string(),
                        items: vec![AppCatalogItemDto {
                            id: "web.thirdparty.com.sarvakosa".to_string(),
                            slug: "sarvakosa-com".to_string(),
                            name: "Sarvakosa".to_string(),
                            version: "1.0.0".to_string(),
                            distribution_kind: AppDistributionKind::HostedUrl,
                            status: "published".to_string(),
                            ..AppCatalogItemDto::default()
                        }],
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/apps/submissions",
                post(
                    |headers: HeaderMap, Json(body): Json<SubmitStoreAppRequest>| async move {
                        assert_eq!(
                            headers
                                .get(axum::http::header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok()),
                            Some("Bearer tok-sub")
                        );
                        assert_eq!(body.distribution_kind, AppDistributionKind::HostedUrl);
                        assert_eq!(body.source_track, AppSourceTrack::ThirdPartyUrl);
                        assert_eq!(body.manifest.id, "web.thirdparty.com.sarvakosa");
                        Json(SubmitStoreAppResponse {
                            app_id: body.manifest.id,
                            slug: body.manifest.slug,
                            version: body.manifest.version,
                            distribution_kind: body.distribution_kind,
                            status: "published".to_string(),
                            trust_tier: AppTrustTier::Community,
                            content_sha256: body.preflight_report.content_sha256,
                            review_score: body.review_attestation.verdict.overall_score,
                            rubric_version: body.review_attestation.rubric_version,
                            deep_link: "fabushi://apps/sarvakosa-com".to_string(),
                            audit_id: "audit-42".to_string(),
                            published_at: "2026-12-06T18:20:00Z".to_string(),
                            message: "Published".to_string(),
                        })
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/apps/submissions/mine",
                get(|headers: HeaderMap| async move {
                    assert_eq!(
                        headers
                            .get(axum::http::header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok()),
                        Some("Bearer tok-sub")
                    );
                    Json(MyAppSubmissionsResponse {
                        items: vec![MyAppSubmissionItemDto {
                            app_id: "web.thirdparty.com.sarvakosa".to_string(),
                            slug: "sarvakosa-com".to_string(),
                            name: "Sarvakosa".to_string(),
                            description: "Dictionary".to_string(),
                            version: "1.0.0".to_string(),
                            category: "reference".to_string(),
                            distribution_kind: AppDistributionKind::HostedUrl,
                            trust_tier: AppTrustTier::Community,
                            status: "published".to_string(),
                            launch_url: Some("https://sarvakosa.com/".to_string()),
                            icon_url: None,
                            review_score: Some(92),
                            rubric_version: Some("fabushi.review.v1".to_string()),
                            review_summary: Some("Passed".to_string()),
                            install_count: 3,
                            created_at: "2026-12-06T18:20:00Z".to_string(),
                            updated_at: "2026-12-06T18:20:00Z".to_string(),
                            active_stable_version: Some("1.0.0".to_string()),
                            active_beta_version: None,
                            head_rev_id: None,
                            repository_url: None,
                            allow_remix: false,
                            versions: vec!["1.0.0".to_string()],
                            ..MyAppSubmissionItemDto::default()
                        }],
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/apps/web.thirdparty.com.sarvakosa/unpublish",
                post(|Json(body): Json<ManageSubmissionStatusRequest>| async move {
                    assert_eq!(body.reason.as_deref(), Some("maintenance"));
                    Json(ManageSubmissionStatusResponse {
                        app_id: "web.thirdparty.com.sarvakosa".to_string(),
                        status: "unpublished".to_string(),
                        message: "Unpublished".to_string(),
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/apps/web.thirdparty.com.sarvakosa/republish",
                post(|Json(_body): Json<ManageSubmissionStatusRequest>| async move {
                    Json(ManageSubmissionStatusResponse {
                        app_id: "web.thirdparty.com.sarvakosa".to_string(),
                        status: "published".to_string(),
                        message: "Republished".to_string(),
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/apps/web.thirdparty.com.sarvakosa/report",
                post(|Json(body): Json<ReportAppRequest>| async move {
                    assert_eq!(body.reason, "phishing");
                    Json(ReportAppResponse {
                        app_id: "web.thirdparty.com.sarvakosa".to_string(),
                        reported: true,
                        quarantined: false,
                        report_count: 1,
                        message: "Reported".to_string(),
                    })
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = HttpClient::new(format!("http://{addr}"));
        let catalog = client
            .list_fapp_catalog_filtered(
                None,
                &FappCatalogQuery {
                    q: Some("sarvakosa".to_string()),
                    ..FappCatalogQuery::default()
                },
                Some("hostedUrl"),
            )
            .await
            .expect("filtered catalog");
        assert_eq!(catalog.items.len(), 1);
        assert_eq!(
            catalog.items[0].distribution_kind,
            AppDistributionKind::HostedUrl
        );

        let submit_req = SubmitStoreAppRequest {
            distribution_kind: AppDistributionKind::HostedUrl,
            manifest: FabushiAppManifestV1 {
                id: "web.thirdparty.com.sarvakosa".to_string(),
                slug: "sarvakosa-com".to_string(),
                name: "Sarvakosa".to_string(),
                version: "1.0.0".to_string(),
                description: "Reference Buddhist dictionary".to_string(),
                distribution_kind: AppDistributionKind::HostedUrl,
                hosted_web: Some(HostedWebAppSpec {
                    launch_url: "https://sarvakosa.com/".to_string(),
                    canonical_origin: "https://sarvakosa.com".to_string(),
                    allowed_nav_origins: vec!["https://sarvakosa.com".to_string()],
                    ownership_mode: HostedWebOwnershipMode::ThirdPartyDirectory,
                    attribution_text: "Third-party website hosted at sarvakosa.com".to_string(),
                    icon_url: None,
                    cover_image_url: None,
                    theme_color: None,
                    pwa_manifest_url: None,
                    embeddability: HostedWebEmbeddability::default(),
                    bridge_injection: HostedWebBridgeMode::None,
                }),
                ..FabushiAppManifestV1::default()
            },
            fapp_package_base64: None,
            preflight_report: PreflightReportDto {
                passed: true,
                distribution_kind: AppDistributionKind::HostedUrl,
                content_sha256: "a".repeat(64),
                report_hash: "b".repeat(64),
                blockers: Vec::new(),
                warnings: Vec::new(),
                inspected_files: vec!["https://sarvakosa.com/".to_string()],
                estimated_input_tokens: 1200,
                estimated_output_tokens: 300,
                summary: "Passed".to_string(),
            },
            review_attestation: LocalAiReviewAttestationDto {
                rubric_version: "fabushi.review.v1".to_string(),
                rubric_prompt_sha256: "c".repeat(64),
                content_sha256: "a".repeat(64),
                provider_name: "anthropic".to_string(),
                model_id: "claude-sonnet-4".to_string(),
                token_usage: ReviewTokenUsageDto {
                    input_tokens: 1100,
                    output_tokens: 280,
                    total_tokens: 1380,
                },
                stage1_report_hash: "b".repeat(64),
                verdict: ReviewVerdictDto {
                    decision: ReviewDecisionDto::Approve,
                    rubric_version: "fabushi.review.v1".to_string(),
                    content_sha256: "a".repeat(64),
                    dimensions: ReviewDimensionScoresDto {
                        security_malware: 95,
                        privacy_permissions: 100,
                        content_legal_safety: 94,
                        functionality_renderability: 90,
                        metadata_store_quality: 88,
                        url_web_safety: 92,
                    },
                    overall_score: 92,
                    blocking_issues: Vec::new(),
                    warnings: Vec::new(),
                    summary: "Clean reference website".to_string(),
                    fix_hints: Vec::new(),
                },
                reviewed_at: "2026-12-06T18:19:00Z".to_string(),
                client_version: "2.8.0".to_string(),
                publisher_public_key_hex: "d".repeat(64),
                attestation_signature_hex: "e".repeat(128),
            },
            source_track: AppSourceTrack::ThirdPartyUrl,
            source_rev_id: None,
            channel: None,
            upgrade_diff_summary: None,
            visibility: gpui_telegram_proto::moderation_contracts::ContentVisibility::Public,
        };

        let sub_resp = client
            .submit_fapp_store_submission("tok-sub", &submit_req)
            .await
            .expect("submit");
        assert_eq!(sub_resp.status, "published");
        assert_eq!(sub_resp.review_score, 92);

        let mine = client
            .list_my_fapp_submissions("tok-sub")
            .await
            .expect("mine");
        assert_eq!(mine.items.len(), 1);
        assert_eq!(mine.items[0].app_id, "web.thirdparty.com.sarvakosa");

        let unpub = client
            .unpublish_fapp_app("tok-sub", "web.thirdparty.com.sarvakosa", Some("maintenance"))
            .await
            .expect("unpublish");
        assert_eq!(unpub.status, "unpublished");

        let repub = client
            .republish_fapp_app("tok-sub", "web.thirdparty.com.sarvakosa")
            .await
            .expect("republish");
        assert_eq!(repub.status, "published");

        let rep = client
            .report_fapp_app(
                "tok-sub",
                "web.thirdparty.com.sarvakosa",
                &ReportAppRequest {
                    reason: "phishing".to_string(),
                    detail: Some("redirect".to_string()),
                },
            )
            .await
            .expect("report");
        assert!(rep.reported);
        assert_eq!(rep.report_count, 1);

        // Upfront client-side validation rejects empty report reason and invalid app_id.
        match client
            .report_fapp_app(
                "tok-sub",
                "web.thirdparty.com.sarvakosa",
                &ReportAppRequest {
                    reason: "   ".to_string(),
                    detail: None,
                },
            )
            .await
        {
            Err(HttpClientError::Api { status: 400, .. }) => {}
            other => panic!("expected 400 on empty report reason, got {other:?}"),
        }
        match client
            .unpublish_fapp_app("tok-sub", "Bad/AppId", None)
            .await
        {
            Err(HttpClientError::Api { status: 400, .. }) => {}
            other => panic!("expected 400 on malformed app_id, got {other:?}"),
        }
    }

    #[test]
    fn fapp_catalog_query_normalizes_category_and_skips_all() {
        for omitted in [
            None,
            Some(""),
            Some("   "),
            Some("all"),
            Some("ALL"),
            Some("全部"),
            Some(" 全部 "),
        ] {
            assert_eq!(
                normalize_catalog_category_filter(omitted),
                None,
                "expected category `{omitted:?}` to be omitted"
            );
            let path = build_fapp_catalog_path(
                &FappCatalogQuery {
                    category: omitted.map(str::to_string),
                    ..FappCatalogQuery::default()
                },
                None,
            );
            assert_eq!(path, "/api/v1/fabushi/apps/catalog");
        }

        for (raw, canonical) in [
            ("game", "game"),
            ("Games", "game"),
            (" gaming ", "game"),
            ("游戏", "game"),
            ("小游戏", "game"),
            ("arcade", "game"),
            ("puzzle", "game"),
            ("Utilities", "tool"),
            ("工具", "tool"),
            ("AI 助手", "ai"),
            ("Productivity", "productivity"),
            ("wellness", "wellness"),
        ] {
            assert_eq!(
                normalize_catalog_category_filter(Some(raw)).as_deref(),
                Some(canonical),
                "expected `{raw}` to normalize to `{canonical}`"
            );
            let path = build_fapp_catalog_path(
                &FappCatalogQuery {
                    category: Some(raw.to_string()),
                    ..FappCatalogQuery::default()
                },
                None,
            );
            assert_eq!(
                path,
                format!("/api/v1/fabushi/apps/catalog?category={canonical}")
            );
        }

        let combined = build_fapp_catalog_path(
            &FappCatalogQuery {
                q: Some("snake game".to_string()),
                category: Some("小游戏".to_string()),
                platform: None,
                trust_tier: Some(AppTrustTier::Community),
            },
            Some("fappBundle"),
        );
        assert_eq!(
            combined,
            "/api/v1/fabushi/apps/catalog?q=snake%20game&category=game&trustTier=community&distributionKind=fappBundle"
        );
    }

    #[test]
    fn admin_review_queue_path_and_path_token_validation() {
        assert_eq!(
            build_fapp_admin_review_queue_path(None),
            "/api/v1/fabushi/apps/admin/review-queue"
        );
        assert_eq!(
            build_fapp_admin_review_queue_path(Some("   ")),
            "/api/v1/fabushi/apps/admin/review-queue"
        );
        assert_eq!(
            build_fapp_admin_review_queue_path(Some("pending_admin_review")),
            "/api/v1/fabushi/apps/admin/review-queue?status=pending_admin_review"
        );
        assert_eq!(
            validate_fapp_path_token("chg_0123abcd", "challenge_id").unwrap(),
            "chg_0123abcd"
        );
        assert_eq!(
            validate_fapp_path_token("sc-sarvakosa.1", "shortcut_id").unwrap(),
            "sc-sarvakosa.1"
        );
        for bad in ["", "   ", "../evil", "a/b", "a?b=1", "a#frag", "a b", &"x".repeat(129)] {
            assert!(
                validate_fapp_path_token(bad, "token").is_err(),
                "expected `{bad}` to be rejected"
            );
        }
    }

    #[tokio::test]
    async fn domain_verification_moderation_and_shortcuts_routes_roundtrip() {
        use axum::Json;
        use axum::extract::{Path as AxumPath, Query};
        use axum::http::HeaderMap;
        use axum::routing::{post, put};
        use gpui_telegram_proto::miniapp_submission_contracts::{
            AdminReviewQueueItemDto, DomainChallengeProofInstructionsDto, ModerationAuditEntryDto,
            VerifiedDomainDto,
        };
        use std::collections::HashMap;

        let router = Router::new()
            .route(
                "/api/v1/fabushi/apps/domain-challenges",
                post(
                    |headers: HeaderMap, Json(body): Json<CreateDomainChallengeRequest>| async move {
                        assert_eq!(
                            headers
                                .get(axum::http::header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok()),
                            Some("Bearer tok-gov")
                        );
                        assert_eq!(body.host_or_url, "https://sarvakosa.com/");
                        Json(DomainChallengeDto {
                            challenge_id: "chg_0123456789abcdef0123456789abcdef".to_string(),
                            normalized_host: "sarvakosa.com".to_string(),
                            token: "fabushi-site-verification=v1.chg_0123.mac".to_string(),
                            status: "pending".to_string(),
                            method: None,
                            expires_at: "2026-12-12T07:00:00Z".to_string(),
                            verified_at: None,
                            reverify_due_at: None,
                            instructions: DomainChallengeProofInstructionsDto {
                                well_known_txt_url:
                                    "https://sarvakosa.com/.well-known/fabushi-site-verification.txt"
                                        .to_string(),
                                well_known_json_url:
                                    "https://sarvakosa.com/.well-known/fabushi-site-verification.json"
                                        .to_string(),
                                dns_txt_host: "_fabushi-verify.sarvakosa.com".to_string(),
                                dns_txt_apex_host: "sarvakosa.com".to_string(),
                                html_meta_tag:
                                    "<meta name=\"fabushi-site-verification\" content=\"fabushi-site-verification=v1.chg_0123.mac\">"
                                        .to_string(),
                            },
                        })
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/apps/domain-challenges/{challenge_id}/verify",
                post(
                    |AxumPath(challenge_id): AxumPath<String>,
                     headers: HeaderMap,
                     Json(body): Json<VerifyDomainChallengeRequest>| async move {
                        assert_eq!(
                            headers
                                .get(axum::http::header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok()),
                            Some("Bearer tok-gov")
                        );
                        assert_eq!(challenge_id, "chg_0123456789abcdef0123456789abcdef");
                        assert!(matches!(body.method.as_str(), "auto" | "well_known_file"));
                        Json(VerifyDomainChallengeResponse {
                            verified: true,
                            challenge_id,
                            normalized_host: "sarvakosa.com".to_string(),
                            method: body.method,
                            verified_at: "2026-12-09T07:10:00Z".to_string(),
                            reverify_due_at: "2027-03-09T07:10:00Z".to_string(),
                            resolved_ips: vec!["93.184.216.34".to_string()],
                            probe_target:
                                "https://sarvakosa.com/.well-known/fabushi-site-verification.txt"
                                    .to_string(),
                            message: "Domain ownership verified".to_string(),
                        })
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/apps/domains/mine",
                get(|headers: HeaderMap| async move {
                    assert_eq!(
                        headers
                            .get(axum::http::header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok()),
                        Some("Bearer tok-gov")
                    );
                    Json(MyVerifiedDomainsResponse {
                        domains: vec![VerifiedDomainDto {
                            normalized_host: "sarvakosa.com".to_string(),
                            owner_user_id: 42,
                            challenge_id: "chg_0123456789abcdef0123456789abcdef".to_string(),
                            method: "well_known_file".to_string(),
                            status: "active".to_string(),
                            verified_at: "2026-12-09T07:10:00Z".to_string(),
                            reverify_due_at: "2027-03-09T07:10:00Z".to_string(),
                        }],
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/apps/disputes/domain-ownership",
                post(
                    |headers: HeaderMap, Json(body): Json<DomainOwnershipDisputeRequest>| async move {
                        assert_eq!(
                            headers
                                .get(axum::http::header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok()),
                            Some("Bearer tok-gov")
                        );
                        assert_eq!(body.challenge_id, "chg_0123456789abcdef0123456789abcdef");
                        assert_eq!(body.reason, "owner_dispute");
                        Json(DomainOwnershipDisputeResponse {
                            dispute_id: "disp_01".to_string(),
                            app_id: "web.thirdparty.com.sarvakosa".to_string(),
                            normalized_host: "sarvakosa.com".to_string(),
                            app_status: "suspended".to_string(),
                            frozen: true,
                            message: "Listing suspended pending arbitration".to_string(),
                        })
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/apps/admin/review-queue",
                get(
                    |headers: HeaderMap, Query(params): Query<HashMap<String, String>>| async move {
                        assert_eq!(
                            headers
                                .get(axum::http::header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok()),
                            Some("Bearer tok-admin")
                        );
                        let status = params
                            .get("status")
                            .cloned()
                            .unwrap_or_else(|| "pending_admin_review".to_string());
                        Json(AdminReviewQueueResponse {
                            items: vec![AdminReviewQueueItemDto {
                                app_id: "web.thirdparty.com.sarvakosa".to_string(),
                                slug: "sarvakosa-com".to_string(),
                                name: "Sarvakosa".to_string(),
                                version: "1.0.0".to_string(),
                                status,
                                publisher_user_id: 42,
                                publisher_username: Some("dharma_dev".to_string()),
                                domain_verified: true,
                                verified_domain: Some("sarvakosa.com".to_string()),
                                ai_advisory_score: Some(94),
                                ai_advisory_verdict: Some("approve".to_string()),
                                submitted_at: "2026-12-09T07:15:00Z".to_string(),
                                updated_at: "2026-12-09T07:15:00Z".to_string(),
                                ..AdminReviewQueueItemDto::default()
                            }],
                            total: 1,
                        })
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/apps/admin/{app_id}/decision",
                post(
                    |AxumPath(app_id): AxumPath<String>,
                     headers: HeaderMap,
                     Json(body): Json<AdminReviewDecisionRequest>| async move {
                        assert_eq!(
                            headers
                                .get(axum::http::header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok()),
                            Some("Bearer tok-admin")
                        );
                        assert_eq!(app_id, "web.thirdparty.com.sarvakosa");
                        assert_eq!(body.decision, "approve");
                        Json(AdminReviewDecisionResponse {
                            app_id,
                            version: "1.0.0".to_string(),
                            previous_status: "pending_admin_review".to_string(),
                            status: "published".to_string(),
                            reviewed_by_user_id: 1,
                            reviewed_at: "2026-12-09T07:20:00Z".to_string(),
                            audit_id: "aud_99".to_string(),
                            message: "Approved and published".to_string(),
                        })
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/apps/admin/{app_id}/audit-log",
                get(|AxumPath(app_id): AxumPath<String>, headers: HeaderMap| async move {
                    assert_eq!(
                        headers
                            .get(axum::http::header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok()),
                        Some("Bearer tok-admin")
                    );
                    Json(AppAuditLogResponse {
                        app_id: app_id.clone(),
                        entries: vec![ModerationAuditEntryDto {
                            audit_id: "aud_99".to_string(),
                            app_id,
                            version: Some("1.0.0".to_string()),
                            actor_user_id: 1,
                            actor_role: "admin".to_string(),
                            action: "approve".to_string(),
                            from_status: Some("pending_admin_review".to_string()),
                            to_status: Some("published".to_string()),
                            reason_codes: Vec::new(),
                            notes: Some("Domain proof verified".to_string()),
                            details_json: None,
                            created_at: "2026-12-09T07:20:00Z".to_string(),
                        }],
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/apps/shortcuts",
                get(|headers: HeaderMap| async move {
                    assert_eq!(
                        headers
                            .get(axum::http::header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok()),
                        Some("Bearer tok-gov")
                    );
                    Json(PersonalWebShortcutsResponse {
                        shortcuts: vec![PersonalWebShortcutDto {
                            shortcut_id: "sc-sarvakosa".to_string(),
                            title: "Sarvakosa".to_string(),
                            url: "https://sarvakosa.com/".to_string(),
                            canonical_origin: "https://sarvakosa.com".to_string(),
                            icon_url: None,
                            icon_emoji: Some("🌐".to_string()),
                            category: "reference".to_string(),
                            description: "Personal bookmark".to_string(),
                            pinned: true,
                            created_at_ms: 1_700_000_000_000,
                            updated_at_ms: 1_700_000_000_000,
                        }],
                    })
                }),
            )
            .route(
                "/api/v1/fabushi/apps/shortcuts/{shortcut_id}",
                put(
                    |AxumPath(shortcut_id): AxumPath<String>,
                     headers: HeaderMap,
                     Json(body): Json<UpsertPersonalWebShortcutRequest>| async move {
                        assert_eq!(
                            headers
                                .get(axum::http::header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok()),
                            Some("Bearer tok-gov")
                        );
                        assert_eq!(shortcut_id, "sc-sarvakosa");
                        Json(PersonalWebShortcutDto {
                            shortcut_id,
                            title: body.title,
                            url: body.url,
                            canonical_origin: "https://sarvakosa.com".to_string(),
                            icon_url: body.icon_url,
                            icon_emoji: body.icon_emoji,
                            category: body.category.unwrap_or_else(|| "web".to_string()),
                            description: body.description.unwrap_or_default(),
                            pinned: body.pinned.unwrap_or(false),
                            created_at_ms: 1_700_000_000_000,
                            updated_at_ms: 1_700_000_000_001,
                        })
                    },
                )
                .delete(
                    |AxumPath(shortcut_id): AxumPath<String>, headers: HeaderMap| async move {
                        assert_eq!(
                            headers
                                .get(axum::http::header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok()),
                            Some("Bearer tok-gov")
                        );
                        Json(serde_json::json!({ "ok": true, "shortcut_id": shortcut_id }))
                    },
                ),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = HttpClient::new(format!("http://{addr}"));

        // 1. Domain challenge creation + verification (explicit + auto) + list mine.
        let chg = client
            .create_fapp_domain_challenge("tok-gov", "https://sarvakosa.com/")
            .await
            .expect("create domain challenge");
        assert_eq!(chg.normalized_host, "sarvakosa.com");
        assert_eq!(chg.status, "pending");

        let verified_auto = client
            .verify_fapp_domain_challenge("tok-gov", &chg.challenge_id, None)
            .await
            .expect("verify auto");
        assert!(verified_auto.verified);
        assert_eq!(verified_auto.method, "auto");

        let verified_wk = client
            .verify_fapp_domain_challenge("tok-gov", &chg.challenge_id, Some("well_known_file"))
            .await
            .expect("verify well_known_file");
        assert!(verified_wk.verified);
        assert_eq!(verified_wk.method, "well_known_file");

        let domains = client
            .list_my_fapp_verified_domains("tok-gov")
            .await
            .expect("list domains");
        assert_eq!(domains.domains.len(), 1);
        assert_eq!(domains.domains[0].normalized_host, "sarvakosa.com");

        // 2. Domain ownership dispute.
        let dispute = client
            .submit_fapp_domain_ownership_dispute(
                "tok-gov",
                &DomainOwnershipDisputeRequest {
                    challenge_id: chg.challenge_id.clone(),
                    reason: "owner_dispute".to_string(),
                    detail: Some("I control sarvakosa.com".to_string()),
                },
            )
            .await
            .expect("submit dispute");
        assert!(dispute.frozen);
        assert_eq!(dispute.app_status, "suspended");

        // 3. Admin review queue + decision + audit log.
        let queue = client
            .list_fapp_admin_review_queue("tok-admin", Some("pending_admin_review"))
            .await
            .expect("review queue");
        assert_eq!(queue.total, 1);
        assert_eq!(queue.items[0].verified_domain.as_deref(), Some("sarvakosa.com"));

        let dec = client
            .submit_fapp_admin_review_decision(
                "tok-admin",
                "web.thirdparty.com.sarvakosa",
                &AdminReviewDecisionRequest {
                    decision: "approve".to_string(),
                    reason_codes: Vec::new(),
                    notes: Some("Domain proof verified".to_string()),
                    version: None,
                },
            )
            .await
            .expect("review decision");
        assert_eq!(dec.status, "published");
        assert_eq!(dec.previous_status, "pending_admin_review");

        let audit = client
            .get_fapp_app_audit_log("tok-admin", "web.thirdparty.com.sarvakosa")
            .await
            .expect("audit log");
        assert_eq!(audit.entries.len(), 1);
        assert_eq!(audit.entries[0].action, "approve");

        // 4. Personal private web shortcuts CRUD.
        let upserted = client
            .upsert_personal_web_shortcut(
                "tok-gov",
                "sc-sarvakosa",
                &UpsertPersonalWebShortcutRequest {
                    shortcut_id: Some("sc-sarvakosa".to_string()),
                    title: "Sarvakosa".to_string(),
                    url: "https://sarvakosa.com/".to_string(),
                    icon_url: None,
                    icon_emoji: Some("🌐".to_string()),
                    category: Some("reference".to_string()),
                    description: Some("Personal bookmark".to_string()),
                    pinned: Some(true),
                },
            )
            .await
            .expect("upsert shortcut");
        assert_eq!(upserted.shortcut_id, "sc-sarvakosa");
        assert!(upserted.pinned);

        let shortcuts = client
            .list_personal_web_shortcuts("tok-gov")
            .await
            .expect("list shortcuts");
        assert_eq!(shortcuts.shortcuts.len(), 1);

        client
            .delete_personal_web_shortcut("tok-gov", "sc-sarvakosa")
            .await
            .expect("delete shortcut");

        // 5. Upfront validation rejects empty/malformed inputs with 400.
        assert!(matches!(
            client.create_fapp_domain_challenge("tok-gov", "   ").await,
            Err(HttpClientError::Api { status: 400, .. })
        ));
        assert!(matches!(
            client.verify_fapp_domain_challenge("tok-gov", "../bad", None).await,
            Err(HttpClientError::Api { status: 400, .. })
        ));
        assert!(matches!(
            client
                .submit_fapp_admin_review_decision(
                    "tok-admin",
                    "Bad/Id",
                    &AdminReviewDecisionRequest {
                        decision: "approve".to_string(),
                        ..AdminReviewDecisionRequest::default()
                    },
                )
                .await,
            Err(HttpClientError::Api { status: 400, .. })
        ));
        assert!(matches!(
            client
                .upsert_personal_web_shortcut(
                    "tok-gov",
                    "sc-bad",
                    &UpsertPersonalWebShortcutRequest {
                        title: "   ".to_string(),
                        url: "https://example.com".to_string(),
                        ..UpsertPersonalWebShortcutRequest::default()
                    },
                )
                .await,
            Err(HttpClientError::Api { status: 400, .. })
        ));
        assert!(matches!(
            client.delete_personal_web_shortcut("tok-gov", "bad/id").await,
            Err(HttpClientError::Api { status: 400, .. })
        ));
    }

    #[tokio::test]
    async fn download_fapp_package_sends_identity_encoding_and_retries_transient_errors() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        assert!(is_retryable_fapp_download_status(StatusCode::TOO_MANY_REQUESTS));
        assert!(is_retryable_fapp_download_status(StatusCode::BAD_GATEWAY));
        assert!(is_retryable_fapp_download_status(StatusCode::SERVICE_UNAVAILABLE));
        assert!(is_retryable_fapp_download_status(StatusCode::GATEWAY_TIMEOUT));
        for non_retryable in [
            StatusCode::BAD_REQUEST,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
            StatusCode::PAYLOAD_TOO_LARGE,
        ] {
            assert!(
                !is_retryable_fapp_download_status(non_retryable),
                "expected {non_retryable} not to be retried"
            );
        }

        let payload = b"PK\x03\x04verified-retry-fapp-archive-payload".to_vec();
        let valid_sha = digest_to_hex_lower(&Sha256::digest(&payload));

        let attempts = Arc::new(AtomicUsize::new(0));
        let identity_header_seen = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let attempts_srv = Arc::clone(&attempts);
        let identity_srv = Arc::clone(&identity_header_seen);
        let payload_srv = payload.clone();
        let sha_srv = valid_sha.clone();
        tokio::spawn(async move {
            for _ in 0..FAPP_DOWNLOAD_MAX_ATTEMPTS {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut req_buf = Vec::new();
                let mut tmp = [0u8; 1024];
                while req_buf.len() < 8192 {
                    match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            req_buf.extend_from_slice(&tmp[..n]);
                            if req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let req_text = String::from_utf8_lossy(&req_buf).to_ascii_lowercase();
                if req_text.contains("accept-encoding: identity") {
                    identity_srv.fetch_add(1, Ordering::SeqCst);
                }

                let idx = attempts_srv.fetch_add(1, Ordering::SeqCst);
                match idx {
                    0 => {
                        let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 11\r\nConnection: close\r\n\r\nretry later";
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.flush().await;
                    }
                    1 => {
                        // Declare a 500-byte body then abruptly close after 4 bytes to trigger a real
                        // mid-stream `error decoding response body` error in reqwest.
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {FABUSHI_FAPP_MIME_TYPE}\r\nContent-Length: 500\r\nConnection: close\r\n\r\nPK\x03\x04"
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.flush().await;
                    }
                    _ => {
                        let header_block = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {FABUSHI_FAPP_MIME_TYPE}\r\nContent-Length: {}\r\n{HEADER_FABUSHI_PACKAGE_SHA256}: {sha_srv}\r\nConnection: close\r\n\r\n",
                            payload_srv.len()
                        );
                        let _ = stream.write_all(header_block.as_bytes()).await;
                        let _ = stream.write_all(&payload_srv).await;
                        let _ = stream.flush().await;
                    }
                }
            }
        });

        let client = HttpClient::new(format!("http://{addr}"));
        let downloaded = client
            .download_fapp_package(None, "com.example.retry", "1.0.0")
            .await
            .expect("download should succeed on 3rd attempt after 503 and truncated stream");
        assert_eq!(downloaded.bytes, payload);
        assert_eq!(downloaded.sha256, valid_sha);
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        assert_eq!(
            identity_header_seen.load(Ordering::SeqCst),
            3,
            "every .fapp download attempt must send Accept-Encoding: identity"
        );

        // 404 client error must NEVER be retried.
        let not_found_hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&not_found_hits);
        let router = Router::new().route(
            "/api/v1/fabushi/apps/packages/com.example.missing/1.0.0.zip",
            get(move || {
                let hits = Arc::clone(&hits_srv);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::NOT_FOUND, "not found").into_response()
                }
            }),
        );
        let nf_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let nf_addr = nf_listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(nf_listener, router).await;
        });
        let nf_client = HttpClient::new(format!("http://{nf_addr}"));
        match nf_client
            .download_fapp_package(None, "com.example.missing", "1.0.0")
            .await
        {
            Err(HttpClientError::Api { status: 404, .. }) => {}
            other => panic!("expected 404 on missing package, got {other:?}"),
        }
        assert_eq!(
            not_found_hits.load(Ordering::SeqCst),
            1,
            "404 client errors must not be retried"
        );
    }

    #[tokio::test]
    async fn fetch_fapp_stream_asset_streams_verifies_sha256_retries_and_falls_back_on_404_405_501()
    {
        use axum::http::HeaderMap;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let index_html = b"<!doctype html><html><body><canvas id=\"c\"></canvas></body></html>".to_vec();
        let index_sha = digest_to_hex_lower(&Sha256::digest(&index_html));
        let shader_src = b"void main() { gl_FragColor = vec4(1.0); }".to_vec();
        let shader_sha = digest_to_hex_lower(&Sha256::digest(&shader_src));

        let idx_body = index_html.clone();
        let idx_sha_srv = index_sha.clone();
        let sub_body = shader_src.clone();
        let sub_sha_srv = shader_sha.clone();
        let mismatch_hits = Arc::new(AtomicUsize::new(0));
        let mismatch_hits_srv = Arc::clone(&mismatch_hits);
        let fallback_hits = Arc::new(AtomicUsize::new(0));
        let fallback_hits_srv = Arc::clone(&fallback_hits);
        let retry_hits = Arc::new(AtomicUsize::new(0));
        let retry_hits_srv = Arc::clone(&retry_hits);
        let retry_body = index_html.clone();
        let retry_sha = index_sha.clone();

        let router = Router::new()
            .route(
                "/api/v1/fabushi/apps/stream/com.example.stream/1.0.0",
                get(move |headers: HeaderMap| {
                    let body = idx_body.clone();
                    let sha = idx_sha_srv.clone();
                    async move {
                        let accept_enc = headers
                            .get(axum::http::header::ACCEPT_ENCODING)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        assert!(
                            !accept_enc.eq_ignore_ascii_case("identity"),
                            "stream endpoint must allow gzip compression, got Accept-Encoding={accept_enc}"
                        );
                        let mut resp = (StatusCode::OK, body).into_response();
                        resp.headers_mut().insert(
                            axum::http::header::CONTENT_TYPE,
                            HeaderValue::from_static("text/html; charset=utf-8"),
                        );
                        resp.headers_mut().insert(
                            axum::http::header::ETAG,
                            HeaderValue::from_static("\"pkgsha:ui/web/index.html\""),
                        );
                        resp.headers_mut().insert(
                            HEADER_FABUSHI_ASSET_SHA256,
                            HeaderValue::from_str(&sha).unwrap(),
                        );
                        resp.headers_mut().insert(
                            HEADER_FABUSHI_ASSET_PATH,
                            HeaderValue::from_static("ui/web/index.html"),
                        );
                        resp
                    }
                }),
            )
            .route(
                "/api/v1/fabushi/apps/stream/com.example.stream/1.0.0/assets/shader.glsl",
                get(move || {
                    let body = sub_body.clone();
                    let sha = sub_sha_srv.clone();
                    async move {
                        let mut resp = (StatusCode::OK, body).into_response();
                        resp.headers_mut().insert(
                            axum::http::header::CONTENT_TYPE,
                            HeaderValue::from_static("text/plain; charset=utf-8"),
                        );
                        resp.headers_mut().insert(
                            HEADER_FABUSHI_ASSET_SHA256,
                            HeaderValue::from_str(&sha).unwrap(),
                        );
                        resp
                    }
                }),
            )
            .route(
                "/api/v1/fabushi/apps/stream/com.example.badsha/1.0.0",
                get(move || {
                    let hits = Arc::clone(&mismatch_hits_srv);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        let mut resp = (StatusCode::OK, b"tampered-html".to_vec()).into_response();
                        resp.headers_mut().insert(
                            HEADER_FABUSHI_ASSET_SHA256,
                            HeaderValue::from_static(
                                "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
                            ),
                        );
                        resp
                    }
                }),
            )
            .route(
                "/api/v1/fabushi/apps/stream/com.example.old404/1.0.0",
                get({
                    let hits = Arc::clone(&fallback_hits_srv);
                    move || {
                        let hits = Arc::clone(&hits);
                        async move {
                            hits.fetch_add(1, Ordering::SeqCst);
                            (StatusCode::NOT_FOUND, "no stream route").into_response()
                        }
                    }
                }),
            )
            .route(
                "/api/v1/fabushi/apps/stream/com.example.old405/1.0.0",
                get({
                    let hits = Arc::clone(&fallback_hits_srv);
                    move || {
                        let hits = Arc::clone(&hits);
                        async move {
                            hits.fetch_add(1, Ordering::SeqCst);
                            (StatusCode::METHOD_NOT_ALLOWED, "method not allowed").into_response()
                        }
                    }
                }),
            )
            .route(
                "/api/v1/fabushi/apps/stream/com.example.old501/1.0.0",
                get({
                    let hits = Arc::clone(&fallback_hits_srv);
                    move || {
                        let hits = Arc::clone(&hits);
                        async move {
                            hits.fetch_add(1, Ordering::SeqCst);
                            (StatusCode::NOT_IMPLEMENTED, "not implemented").into_response()
                        }
                    }
                }),
            )
            .route(
                "/api/v1/fabushi/apps/stream/com.example.flaky/1.0.0",
                get(move || {
                    let hits = Arc::clone(&retry_hits_srv);
                    let body = retry_body.clone();
                    let sha = retry_sha.clone();
                    async move {
                        if hits.fetch_add(1, Ordering::SeqCst) == 0 {
                            return (StatusCode::SERVICE_UNAVAILABLE, "transient").into_response();
                        }
                        let mut resp = (StatusCode::OK, body).into_response();
                        resp.headers_mut().insert(
                            axum::http::header::CONTENT_TYPE,
                            HeaderValue::from_static("text/html; charset=utf-8"),
                        );
                        resp.headers_mut().insert(
                            HEADER_FABUSHI_ASSET_SHA256,
                            HeaderValue::from_str(&sha).unwrap(),
                        );
                        resp
                    }
                }),
            )
            .route(
                "/api/v1/fabushi/apps/stream/com.example.big/1.0.0",
                get(|| async { (StatusCode::OK, vec![b'a'; 2048]).into_response() }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = HttpClient::new(format!("http://{addr}"));

        // 1. 200 streamed entry asset + SHA-256 verification.
        let streamed_index = client
            .fetch_fapp_stream_asset(None, "com.example.stream", "1.0.0", None)
            .await
            .expect("stream index ok")
            .expect("expected Some(StreamedFappAsset)");
        assert_eq!(streamed_index.bytes, index_html);
        assert_eq!(streamed_index.content_type, "text/html; charset=utf-8");
        assert_eq!(
            streamed_index.etag.as_deref(),
            Some("\"pkgsha:ui/web/index.html\"")
        );
        assert_eq!(streamed_index.sha256.as_deref(), Some(index_sha.as_str()));
        assert_eq!(streamed_index.rel_path, "ui/web/index.html");

        // 2. 200 streamed sub-asset with explicit rel_path.
        let streamed_sub = client
            .fetch_fapp_stream_asset(
                None,
                "com.example.stream",
                "1.0.0",
                Some("assets/shader.glsl"),
            )
            .await
            .expect("stream sub-asset ok")
            .expect("expected Some(StreamedFappAsset)");
        assert_eq!(streamed_sub.bytes, shader_src);
        assert_eq!(streamed_sub.content_type, "text/plain; charset=utf-8");
        assert_eq!(streamed_sub.sha256.as_deref(), Some(shader_sha.as_str()));
        assert_eq!(streamed_sub.rel_path, "assets/shader.glsl");

        // 3. SHA-256 mismatch fails closed immediately with 502 (zero retries).
        match client
            .fetch_fapp_stream_asset(None, "com.example.badsha", "1.0.0", None)
            .await
        {
            Err(HttpClientError::Api { status: 502, .. }) => {}
            other => panic!("expected 502 on asset SHA-256 mismatch, got {other:?}"),
        }
        assert_eq!(mismatch_hits.load(Ordering::SeqCst), 1);

        // 4. 404 / 405 / 501 return Ok(None) immediately for graceful RAM-mount fallback.
        for old_app in [
            "com.example.old404",
            "com.example.old405",
            "com.example.old501",
        ] {
            let res = client
                .fetch_fapp_stream_asset(None, old_app, "1.0.0", None)
                .await
                .expect("graceful fallback must not error");
            assert_eq!(res, None, "expected Ok(None) fallback for {old_app}");
        }
        assert_eq!(fallback_hits.load(Ordering::SeqCst), 3);

        // 5. Transient 503 retries cleanly and succeeds on attempt 2.
        let recovered = client
            .fetch_fapp_stream_asset(None, "com.example.flaky", "1.0.0", None)
            .await
            .expect("flaky stream recovers")
            .expect("expected Some(StreamedFappAsset)");
        assert_eq!(recovered.bytes, index_html);
        assert_eq!(retry_hits.load(Ordering::SeqCst), 2);

        // 6. Enforces bounded byte cap with 413 and rejects traversal rel_path with 400.
        match client
            .fetch_fapp_stream_asset_with_limit(None, "com.example.big", "1.0.0", None, 1024)
            .await
        {
            Err(HttpClientError::Api { status: 413, .. }) => {}
            other => panic!("expected 413 on oversized streamed asset, got {other:?}"),
        }
        match client
            .fetch_fapp_stream_asset(None, "com.example.stream", "1.0.0", Some("../etc/passwd"))
            .await
        {
            Err(HttpClientError::Api { status: 400, .. }) => {}
            other => panic!("expected 400 on traversal rel_path, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn conditional_etag_304_revalidation_for_packages_streams_and_catalog() {
        use axum::Json;
        use axum::http::HeaderMap;

        let pkg_bytes = b"PK\x03\x04single-rtt-fapp-archive".to_vec();
        let pkg_sha = digest_to_hex_lower(&Sha256::digest(&pkg_bytes));
        let pkg_etag = format!("\"{pkg_sha}\"");
        let stream_bytes = b"<!doctype html><html><body>scene</body></html>".to_vec();
        let stream_sha = digest_to_hex_lower(&Sha256::digest(&stream_bytes));
        let stream_etag = format!("\"{pkg_sha}:ui/web/index.html\"");
        let catalog_etag = "\"fapp-catalog-abc123\"".to_string();
        let item_etag = "\"fapp-item-def456\"".to_string();

        let pkg_bytes_srv = pkg_bytes.clone();
        let pkg_sha_srv = pkg_sha.clone();
        let pkg_etag_srv = pkg_etag.clone();
        let stream_bytes_srv = stream_bytes.clone();
        let stream_sha_srv = stream_sha.clone();
        let stream_etag_srv = stream_etag.clone();
        let catalog_etag_srv = catalog_etag.clone();
        let item_etag_srv = item_etag.clone();

        let router = Router::new()
            .route(
                "/api/v1/fabushi/apps/packages/com.example.lantern/1.0.0.zip",
                get(move |headers: HeaderMap| {
                    let bytes = pkg_bytes_srv.clone();
                    let sha = pkg_sha_srv.clone();
                    let etag = pkg_etag_srv.clone();
                    async move {
                        if headers
                            .get(axum::http::header::IF_NONE_MATCH)
                            .and_then(|v| v.to_str().ok())
                            == Some(etag.as_str())
                        {
                            let mut resp = StatusCode::NOT_MODIFIED.into_response();
                            resp.headers_mut().insert(
                                axum::http::header::ETAG,
                                HeaderValue::from_str(&etag).unwrap(),
                            );
                            return resp;
                        }
                        let mut resp = (StatusCode::OK, bytes).into_response();
                        resp.headers_mut().insert(
                            axum::http::header::ETAG,
                            HeaderValue::from_str(&etag).unwrap(),
                        );
                        resp.headers_mut().insert(
                            HEADER_FABUSHI_PACKAGE_SHA256,
                            HeaderValue::from_str(&sha).unwrap(),
                        );
                        resp
                    }
                }),
            )
            .route(
                "/api/v1/fabushi/apps/stream/com.example.lantern/1.0.0",
                get(move |headers: HeaderMap| {
                    let bytes = stream_bytes_srv.clone();
                    let sha = stream_sha_srv.clone();
                    let etag = stream_etag_srv.clone();
                    async move {
                        if headers
                            .get(axum::http::header::IF_NONE_MATCH)
                            .and_then(|v| v.to_str().ok())
                            == Some(etag.as_str())
                        {
                            let mut resp = StatusCode::NOT_MODIFIED.into_response();
                            resp.headers_mut().insert(
                                axum::http::header::ETAG,
                                HeaderValue::from_str(&etag).unwrap(),
                            );
                            return resp;
                        }
                        let mut resp = (StatusCode::OK, bytes).into_response();
                        resp.headers_mut().insert(
                            axum::http::header::CONTENT_TYPE,
                            HeaderValue::from_static("text/html; charset=utf-8"),
                        );
                        resp.headers_mut().insert(
                            axum::http::header::ETAG,
                            HeaderValue::from_str(&etag).unwrap(),
                        );
                        resp.headers_mut().insert(
                            HEADER_FABUSHI_ASSET_SHA256,
                            HeaderValue::from_str(&sha).unwrap(),
                        );
                        resp
                    }
                }),
            )
            .route(
                "/api/v1/fabushi/apps/catalog",
                get(move |headers: HeaderMap| {
                    let etag = catalog_etag_srv.clone();
                    async move {
                        if headers
                            .get(axum::http::header::IF_NONE_MATCH)
                            .and_then(|v| v.to_str().ok())
                            == Some(etag.as_str())
                        {
                            let mut resp = StatusCode::NOT_MODIFIED.into_response();
                            resp.headers_mut().insert(
                                axum::http::header::ETAG,
                                HeaderValue::from_str(&etag).unwrap(),
                            );
                            return resp;
                        }
                        let mut resp = Json(AppCatalogResponse {
                            schema_version: 1,
                            etag: etag.clone(),
                            items: Vec::new(),
                        })
                        .into_response();
                        resp.headers_mut().insert(
                            axum::http::header::ETAG,
                            HeaderValue::from_str(&etag).unwrap(),
                        );
                        resp
                    }
                }),
            )
            .route(
                "/api/v1/fabushi/apps/catalog/com.example.lantern",
                get(move |headers: HeaderMap| {
                    let etag = item_etag_srv.clone();
                    async move {
                        if headers
                            .get(axum::http::header::IF_NONE_MATCH)
                            .and_then(|v| v.to_str().ok())
                            == Some(etag.as_str())
                        {
                            let mut resp = StatusCode::NOT_MODIFIED.into_response();
                            resp.headers_mut().insert(
                                axum::http::header::ETAG,
                                HeaderValue::from_str(&etag).unwrap(),
                            );
                            return resp;
                        }
                        let mut resp = Json(AppCatalogItemDto {
                            id: "com.example.lantern".to_string(),
                            slug: "lantern".to_string(),
                            name: "Lantern".to_string(),
                            version: "1.0.0".to_string(),
                            status: "published".to_string(),
                            ..AppCatalogItemDto::default()
                        })
                        .into_response();
                        resp.headers_mut().insert(
                            axum::http::header::ETAG,
                            HeaderValue::from_str(&etag).unwrap(),
                        );
                        resp
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = HttpClient::new(format!("http://{addr}"));

        // 1. `.fapp` single-RTT download -> 200 Modified, then 304 NotModified on matching ETag.
        let pkg_fresh = client
            .download_fapp_package_for_single_rtt(None, "com.example.lantern", "1.0.0", None)
            .await
            .expect("initial single-rtt download");
        let ConditionalFetch::Modified(pkg) = pkg_fresh else {
            panic!("expected Modified on initial package fetch");
        };
        assert_eq!(pkg.bytes, pkg_bytes);
        assert_eq!(pkg.etag.as_deref(), Some(pkg_etag.as_str()));

        let pkg_revalidated = client
            .download_fapp_package_if_modified(
                None,
                "com.example.lantern",
                "1.0.0",
                Some(pkg_etag.as_str()),
            )
            .await
            .expect("304 revalidation");
        assert_eq!(
            pkg_revalidated,
            ConditionalFetch::NotModified {
                etag: Some(pkg_etag)
            }
        );

        // 2. Streamed asset -> 200 Modified, then 304 NotModified on matching ETag.
        let st_fresh = client
            .fetch_fapp_stream_asset_if_modified(None, "com.example.lantern", "1.0.0", None, None)
            .await
            .expect("initial stream fetch")
            .expect("Some stream");
        let ConditionalFetch::Modified(st) = st_fresh else {
            panic!("expected Modified on initial stream fetch");
        };
        assert_eq!(st.bytes, stream_bytes);
        assert_eq!(st.etag.as_deref(), Some(stream_etag.as_str()));

        let st_revalidated = client
            .fetch_fapp_stream_asset_if_modified(
                None,
                "com.example.lantern",
                "1.0.0",
                None,
                Some(stream_etag.as_str()),
            )
            .await
            .expect("stream 304")
            .expect("Some stream 304");
        assert_eq!(
            st_revalidated,
            ConditionalFetch::NotModified {
                etag: Some(stream_etag)
            }
        );

        // 3. Catalog list & manifest item -> 200 Modified, then 304 NotModified.
        let cat_fresh = client
            .list_fapp_catalog_if_modified(None, &FappCatalogQuery::default(), None, None)
            .await
            .expect("catalog 200");
        assert!(matches!(cat_fresh, ConditionalFetch::Modified((_, Some(ref t))) if t == &catalog_etag));
        let cat_304 = client
            .list_fapp_catalog_if_modified(
                None,
                &FappCatalogQuery::default(),
                None,
                Some(&catalog_etag),
            )
            .await
            .expect("catalog 304");
        assert_eq!(
            cat_304,
            ConditionalFetch::NotModified {
                etag: Some(catalog_etag)
            }
        );

        let item_fresh = client
            .get_fapp_catalog_item_if_modified(None, "com.example.lantern", None)
            .await
            .expect("item 200");
        assert!(matches!(item_fresh, ConditionalFetch::Modified((ref dto, Some(ref t))) if dto.id == "com.example.lantern" && t == &item_etag));
        let item_304 = client
            .get_fapp_catalog_item_if_modified(None, "com.example.lantern", Some(&item_etag))
            .await
            .expect("item 304");
        assert_eq!(
            item_304,
            ConditionalFetch::NotModified {
                etag: Some(item_etag)
            }
        );

        // 4. Reject control characters in If-None-Match fail-closed (400).
        assert!(matches!(
            client
                .download_fapp_package_if_modified(
                    None,
                    "com.example.lantern",
                    "1.0.0",
                    Some("\"bad\r\nX-Injected: 1\""),
                )
                .await,
            Err(HttpClientError::Api { status: 400, .. })
        ));
    }
}
