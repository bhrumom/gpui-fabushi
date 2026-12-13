//! Canonical HTTP routes for the Fabushi Dual-Track Mini-App (`.fapp` & `hostedUrl`) ecosystem:
//! - `GET  /api/v1/fabushi/apps/catalog`
//! - `GET  /api/v1/fabushi/apps/catalog/{app_id}`
//! - `POST /api/v1/fabushi/apps/submissions` (AuthBearer)
//! - `GET  /api/v1/fabushi/apps/submissions/mine` (AuthBearer)
//! - `POST /api/v1/fabushi/apps/{app_id}/unpublish` (AuthBearer)
//! - `POST /api/v1/fabushi/apps/{app_id}/republish` (AuthBearer)
//! - `POST /api/v1/fabushi/apps/{app_id}/report` (AuthBearer)
//! - `GET  /api/v1/fabushi/apps/packages/{app_id}/{version_fapp}`
//! - `POST /api/v1/fabushi/apps/packages` (AuthBearer)
//! - `GET  /api/v1/fabushi/apps/installed` (AuthBearer)
//! - `PUT  /api/v1/fabushi/apps/installed` (AuthBearer)
//! - `DELETE /api/v1/fabushi/apps/installed/{app_id}` (AuthBearer)
//! - `GET  /api/v1/fabushi/apps/{app_id}/sync?sinceRev=<u64>` (AuthBearer)
//! - `POST /api/v1/fabushi/apps/{app_id}/sync` (AuthBearer)

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Json, Response},
    routing::{delete, get, post},
};
use base64::Engine as _;
use chrono::{Duration, Utc};
use fabushi_harness::apps::{
    AppDistributionKind as HarnessDistributionKind, AppReviewBadgeSpec as HarnessReviewBadgeSpec,
    AppSourceTrack as HarnessSourceTrack, AppStoreListingSpec as HarnessStoreListingSpec,
    FabushiAppManifestV1 as HarnessManifest, FappVerificationPolicy,
    HostedWebBridgeMode as HarnessBridgeMode, HostedWebOwnershipMode as HarnessOwnershipMode,
    LocalAiReviewAttestation, MAX_FAPP_COMPRESSED_BYTES, OFFICIAL_REVIEW_MAX_ATTESTATION_AGE_SECS,
    PackageError, PreflightError, ReviewDecision, SemVer, SubmissionGateError, SubmissionGateInput,
    WebInspectError, WebsiteInspectionReport, canonicalize_verifiable_domain,
    compute_hosted_url_content_sha256, evaluate_submission_gate, extract_single_zip_entry_bounded,
    generate_ed25519_keypair, infer_mime_type, inspect_and_verify_fapp, is_apex_www_counterpart,
    is_valid_app_id, normalize_plugin_archive_for_store_publish, normalize_public_https_url,
    run_preflight_fapp, run_preflight_hosted_url, sha256_hex, validate_manifest,
    validate_safe_archive_rel_path, verify_bytes_sha256_ct, verify_review_attestation,
    verifying_key_from_hex,
};
use fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID;
use gpui_telegram_proto::miniapp_package_contracts::{
    AppCatalogItemDto, AppCatalogResponse, AppCatalogVersionSummary, AppDistributionKind,
    AppPlatform, AppReviewBadgeSpec, AppSourceTrack, AppSyncDeltaBatch, AppTrustTier,
    FABUSHI_FAPP_MIME_TYPE, FABUSHI_HOST_API_VERSION, FabushiAppManifestV1,
    PublishAppPackageResponse, UpsertInstalledAppsRequest, miniapp_category_matches_filter,
    normalize_miniapp_category,
};
use gpui_telegram_proto::miniapp_repo_contracts::MiniAppReleaseChannel;
use gpui_telegram_proto::miniapp_submission_contracts::{
    LocalAiReviewAttestationDto, ManageSubmissionStatusRequest, ManageSubmissionStatusResponse,
    MyAppSubmissionsResponse, ReportAppRequest, ReportAppResponse, SubmitStoreAppRequest,
    SubmitStoreAppResponse,
};
use parking_lot::Mutex;
use serde::Deserialize;
use subtle::ConstantTimeEq;

use crate::db::fapp_domain_verify_store::NewModerationAuditEntry;
use crate::db::fapp_repo_store::AppRepoCatalogMetadata;
use crate::db::fapp_store::{
    APP_STATUS_PUBLISHED, APP_STATUS_QUARANTINED, APP_STATUS_REVOKED, APP_STATUS_SUSPENDED,
    APP_STATUS_UNPUBLISHED, FappPackageMeta, FappStoreError, MAX_DAILY_NEW_APP_SUBMISSIONS,
    MAX_DAILY_UPDATE_SUBMISSIONS, NewFappPackage, NewReviewAudit, NewStoreSubmission,
    bump_fapp_catalog_mutation_epoch, ms_to_rfc3339, parse_trust_tier,
};
use crate::routes::actions::OptionalAuth;
use crate::routes::err_resp;
use crate::routes::hermes::caller_is_admin;
use crate::server::{AppState, AuthBearer};

/// Response header exposing the lowercase hex SHA-256 digest of a `.fapp` archive.
pub const HEADER_FABUSHI_PACKAGE_SHA256: &str = "x-fabushi-package-sha256";
/// Response header exposing the lowercase hex SHA-256 digest of a directly streamed asset.
pub const HEADER_FABUSHI_ASSET_SHA256: &str = "x-fabushi-asset-sha256";
/// Response header exposing the resolved in-archive relative path of a directly streamed asset.
pub const HEADER_FABUSHI_ASSET_PATH: &str = "x-fabushi-asset-path";
const MAX_SYNC_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_MANAGE_BODY_BYTES: usize = 64 * 1024;
const MAX_COVER_ASSET_BYTES: u64 = 8 * 1024 * 1024;
const MAX_STREAM_ASSET_BYTES: usize = 16 * 1024 * 1024;
const MAX_BASE64_FAPP_LEN: usize = (MAX_FAPP_COMPRESSED_BYTES / 3 + 1) * 4;
const MAX_SUBMISSION_BODY_BYTES: usize = MAX_BASE64_FAPP_LEN + 2 * 1024 * 1024;
const IMMUTABLE_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";
const CATALOG_CACHE_CONTROL: &str = "public, max-age=60";
const COVER_CACHE_CONTROL: &str = "public, max-age=3600";
const PRIVATE_NO_STORE_CACHE_CONTROL: &str = "private, no-store";

const SERVER_COVER_CACHE_MAX_ENTRIES: usize = 256;
const SERVER_COVER_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;
const SERVER_BLOB_CACHE_MAX_ENTRIES: usize = 192;
const SERVER_BLOB_CACHE_MAX_BYTES: usize = 48 * 1024 * 1024;
const SERVER_STREAM_CACHE_MAX_ENTRIES: usize = 512;
const SERVER_STREAM_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;
const SERVER_CATALOG_CACHE_MAX_ENTRIES: usize = 32;
const SERVER_CATALOG_CACHE_MAX_BYTES: usize = 8 * 1024 * 1024;

struct ServerLruEntry<V> {
    value: V,
    size_bytes: usize,
    tick: u64,
}

struct ServerBytesLru<K, V> {
    entries: HashMap<K, ServerLruEntry<V>>,
    total_bytes: usize,
    tick: u64,
    max_entries: usize,
    max_bytes: usize,
}

impl<K: Eq + std::hash::Hash + Clone, V: Clone> ServerBytesLru<K, V> {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            total_bytes: 0,
            tick: 0,
            max_entries,
            max_bytes,
        }
    }

    fn get(&mut self, key: &K) -> Option<V> {
        let next = self.tick.wrapping_add(1);
        self.tick = next;
        let entry = self.entries.get_mut(key)?;
        entry.tick = next;
        Some(entry.value.clone())
    }

    fn insert(&mut self, key: K, value: V, size_bytes: usize) {
        if size_bytes > self.max_bytes {
            return;
        }
        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.size_bytes);
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= self.max_entries
                || self.total_bytes.saturating_add(size_bytes) > self.max_bytes)
        {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.tick)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.size_bytes);
            }
        }
        let next = self.tick.wrapping_add(1);
        self.tick = next;
        self.total_bytes = self.total_bytes.saturating_add(size_bytes);
        self.entries.insert(
            key,
            ServerLruEntry {
                value,
                size_bytes,
                tick: next,
            },
        );
    }
}

#[derive(Clone)]
struct CachedCoverEntry {
    bytes: Bytes,
    mime: &'static str,
    etag: String,
}

#[derive(Clone)]
struct CachedStreamAssetEntry {
    bytes: Bytes,
    mime: &'static str,
    sha256: String,
    etag: String,
    rel_path: String,
}

type CoverCacheKey = (String, String, String, String);
type StreamAssetCacheKey = (String, String, String, String);
type BlobCacheKey = (String, String, String);
type CatalogCacheKey = (String, String);

fn server_cover_cache() -> &'static Mutex<ServerBytesLru<CoverCacheKey, CachedCoverEntry>> {
    static CACHE: OnceLock<Mutex<ServerBytesLru<CoverCacheKey, CachedCoverEntry>>> =
        OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(ServerBytesLru::new(
            SERVER_COVER_CACHE_MAX_ENTRIES,
            SERVER_COVER_CACHE_MAX_BYTES,
        ))
    })
}

fn server_package_blob_cache() -> &'static Mutex<ServerBytesLru<BlobCacheKey, Bytes>> {
    static CACHE: OnceLock<Mutex<ServerBytesLru<BlobCacheKey, Bytes>>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(ServerBytesLru::new(
            SERVER_BLOB_CACHE_MAX_ENTRIES,
            SERVER_BLOB_CACHE_MAX_BYTES,
        ))
    })
}

fn server_stream_asset_cache()
-> &'static Mutex<ServerBytesLru<StreamAssetCacheKey, CachedStreamAssetEntry>> {
    static CACHE: OnceLock<Mutex<ServerBytesLru<StreamAssetCacheKey, CachedStreamAssetEntry>>> =
        OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(ServerBytesLru::new(
            SERVER_STREAM_CACHE_MAX_ENTRIES,
            SERVER_STREAM_CACHE_MAX_BYTES,
        ))
    })
}

fn server_catalog_cache() -> &'static Mutex<ServerBytesLru<CatalogCacheKey, (Bytes, String)>> {
    static CACHE: OnceLock<Mutex<ServerBytesLru<CatalogCacheKey, (Bytes, String)>>> =
        OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(ServerBytesLru::new(
            SERVER_CATALOG_CACHE_MAX_ENTRIES,
            SERVER_CATALOG_CACHE_MAX_BYTES,
        ))
    })
}

/// High-risk capabilities on community `.fapp` bundles that require manual administrator approval.
const HIGH_RISK_COMMUNITY_CAPABILITIES: &[&str] = &[
    "payments",
    "vault.secrets",
    "chat.sendMessage",
    "ai.invoke",
];

#[cfg(test)]
pub(crate) type HostedUrlProbeFn =
    Arc<dyn Fn(String) -> Result<WebsiteInspectionReport, WebInspectError> + Send + Sync>;

#[cfg(test)]
tokio::task_local! {
    pub(crate) static TEST_HOSTED_URL_PROBE: HostedUrlProbeFn;
}

async fn probe_hosted_website_live(url: &str) -> Result<WebsiteInspectionReport, WebInspectError> {
    #[cfg(test)]
    {
        if let Ok(hook) = TEST_HOSTED_URL_PROBE.try_with(Arc::clone) {
            return hook(url.to_string());
        }
    }
    fabushi_harness::apps::inspect_website_url(url).await
}

/// Query filters accepted by `GET /api/v1/fabushi/apps/catalog`.
#[derive(Debug, Default, Deserialize)]
pub struct AppsCatalogQuery {
    pub q: Option<String>,
    pub category: Option<String>,
    pub platform: Option<String>,
    #[serde(alias = "trustTier", alias = "trust_tier")]
    pub trust_tier: Option<String>,
    #[serde(alias = "distributionKind", alias = "distribution_kind")]
    pub distribution_kind: Option<String>,
    pub channel: Option<String>,
    #[serde(alias = "hasUi", alias = "has_ui")]
    pub has_ui: Option<bool>,
    #[serde(alias = "swipeFeed", alias = "swipe_feed")]
    pub swipe_feed: Option<bool>,
}

/// Query parameters accepted by `GET /api/v1/fabushi/apps/catalog/{app_id}`.
#[derive(Debug, Default, Deserialize)]
pub struct AppCatalogDetailQuery {
    pub channel: Option<String>,
}

/// Query parameters accepted by `GET /api/v1/fabushi/apps/{app_id}/sync`.
#[derive(Debug, Default, Deserialize)]
pub struct AppSyncPullQuery {
    #[serde(default, alias = "sinceRev", alias = "since_rev")]
    pub since_rev: u64,
}

/// Builds the Axum router mounting all canonical `/api/v1/fabushi/apps/*` routes.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/fabushi/apps/catalog", get(apps_catalog_list))
        .route(
            "/api/v1/fabushi/apps/catalog/{app_id}",
            get(apps_catalog_get),
        )
        .route(
            "/api/v1/fabushi/apps/submissions",
            post(apps_submissions_create).layer(DefaultBodyLimit::max(MAX_SUBMISSION_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/submissions/mine",
            get(apps_submissions_mine),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/unpublish",
            post(apps_submission_unpublish).layer(DefaultBodyLimit::max(MAX_MANAGE_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/republish",
            post(apps_submission_republish).layer(DefaultBodyLimit::max(MAX_MANAGE_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/report",
            post(apps_submission_report).layer(DefaultBodyLimit::max(MAX_MANAGE_BODY_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/packages",
            post(apps_packages_publish).layer(DefaultBodyLimit::max(MAX_FAPP_COMPRESSED_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/packages/{app_id}/cover",
            get(apps_packages_cover),
        )
        .route(
            "/api/v1/fabushi/apps/packages/{app_id}/{version_fapp}",
            get(apps_packages_download),
        )
        .route(
            "/api/v1/fabushi/apps/stream/{app_id}/{version}",
            get(apps_stream_index),
        )
        .route(
            "/api/v1/fabushi/apps/stream/{app_id}/{version}/{*rel_path}",
            get(apps_stream_asset),
        )
        .route(
            "/api/v1/fabushi/apps/installed",
            get(apps_installed_get)
                .put(apps_installed_put)
                .layer(DefaultBodyLimit::max(1024 * 1024)),
        )
        .route(
            "/api/v1/fabushi/apps/installed/{app_id}",
            delete(apps_installed_delete),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/sync",
            get(apps_sync_pull)
                .post(apps_sync_push)
                .layer(DefaultBodyLimit::max(MAX_SYNC_BODY_BYTES)),
        )
}

const ADHOC_WEBAPP_CATEGORY: &str = "__bot_inline_webapp__";

fn normalize_catalog_category(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed == ADHOC_WEBAPP_CATEGORY {
        return ADHOC_WEBAPP_CATEGORY.to_string();
    }
    normalize_miniapp_category(trimmed)
}

fn package_download_url(app_id: &str, version: &str) -> String {
    format!("/api/v1/fabushi/apps/packages/{app_id}/{version}.zip")
}

fn normalize_etag(tag: &str) -> &str {
    tag.trim()
        .trim_start_matches("W/")
        .trim_start_matches("w/")
        .trim()
}

fn if_none_match_matches(headers: &HeaderMap, etag: &str) -> bool {
    let Some(raw) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let target = normalize_etag(etag);
    raw.split(',')
        .any(|candidate| candidate.trim() == "*" || normalize_etag(candidate) == target)
}

fn parse_platform_filter(raw: &str) -> Option<AppPlatform> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "desktop" => Some(AppPlatform::Desktop),
        "ios" => Some(AppPlatform::Ios),
        "android" => Some(AppPlatform::Android),
        "web" => Some(AppPlatform::Web),
        "extension" => Some(AppPlatform::Extension),
        _ => None,
    }
}

fn parse_trust_tier_filter(raw: &str) -> Option<AppTrustTier> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "official" => Some(AppTrustTier::Official),
        "verified" => Some(AppTrustTier::Verified),
        "community" => Some(AppTrustTier::Community),
        "localdev" | "local_dev" | "local-dev" => Some(AppTrustTier::LocalDev),
        _ => None,
    }
}

fn parse_distribution_kind_filter(raw: &str) -> Option<AppDistributionKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "hostedurl" | "hosted_url" | "hosted-url" => Some(AppDistributionKind::HostedUrl),
        "fappbundle" | "fapp_bundle" | "fapp-bundle" | "fapp" => {
            Some(AppDistributionKind::FappBundle)
        }
        _ => None,
    }
}

fn sort_versions_desc(versions: &mut [FappPackageMeta]) {
    versions.sort_by(|a, b| {
        let va = SemVer::parse(&a.version);
        let vb = SemVer::parse(&b.version);
        vb.cmp(&va)
            .then_with(|| b.published_at_ms.cmp(&a.published_at_ms))
            .then_with(|| b.version.cmp(&a.version))
    });
}

fn extract_review_badge(
    latest: &FappPackageMeta,
    manifest: &FabushiAppManifestV1,
) -> Option<AppReviewBadgeSpec> {
    if let Some(badge) = manifest.listing.as_ref().and_then(|l| l.review_badge.clone()) {
        return Some(badge);
    }
    if let Some(raw) = latest.review_attestation_json.as_deref() {
        if let Ok(att) = serde_json::from_str::<LocalAiReviewAttestationDto>(raw) {
            return Some(AppReviewBadgeSpec {
                rubric_version: att.rubric_version,
                overall_score: att.verdict.overall_score,
                reviewed_at: att.reviewed_at,
                reviewer_model: att.model_id,
            });
        }
    }
    if let (Some(rubric), Some(score)) = (&latest.rubric_version, latest.review_score) {
        return Some(AppReviewBadgeSpec {
            rubric_version: rubric.clone(),
            overall_score: score,
            reviewed_at: latest.updated_at.clone(),
            reviewer_model: String::new(),
        });
    }
    None
}

fn parse_catalog_channel(raw: Option<&str>) -> MiniAppReleaseChannel {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(val) => val.parse().unwrap_or(MiniAppReleaseChannel::Stable),
        None => MiniAppReleaseChannel::Stable,
    }
}

fn build_catalog_item(
    mut versions: Vec<FappPackageMeta>,
    include_details: bool,
    repo_meta: Option<&AppRepoCatalogMetadata>,
    requested_channel: MiniAppReleaseChannel,
    publisher_profiles: &HashMap<i64, (Option<String>, Option<String>)>,
) -> Option<AppCatalogItemDto> {
    if versions.is_empty() {
        return None;
    }
    sort_versions_desc(&mut versions);
    let total_installs: u64 = versions
        .iter()
        .fold(0u64, |acc, v| acc.saturating_add(v.install_count));

    let active_stable = repo_meta
        .and_then(|m| m.active_stable_version.as_deref())
        .filter(|sv| versions.iter().any(|v| v.version == *sv));
    let active_beta = repo_meta
        .and_then(|m| m.active_beta_version.as_deref())
        .filter(|bv| versions.iter().any(|v| v.version == *bv));

    let (selected_idx, resolved_channel) = match requested_channel {
        MiniAppReleaseChannel::Beta => {
            if let Some(bv) = active_beta {
                if let Some(idx) = versions.iter().position(|v| v.version == bv) {
                    (idx, MiniAppReleaseChannel::Beta)
                } else {
                    (0, MiniAppReleaseChannel::Stable)
                }
            } else if let Some(sv) = active_stable {
                let idx = versions.iter().position(|v| v.version == sv).unwrap_or(0);
                (idx, MiniAppReleaseChannel::Stable)
            } else {
                (0, MiniAppReleaseChannel::Stable)
            }
        }
        MiniAppReleaseChannel::Stable => {
            if let Some(sv) = active_stable {
                let idx = versions.iter().position(|v| v.version == sv).unwrap_or(0);
                (idx, MiniAppReleaseChannel::Stable)
            } else {
                (0, MiniAppReleaseChannel::Stable)
            }
        }
    };

    let latest = &versions[selected_idx];
    let manifest: FabushiAppManifestV1 = serde_json::from_str(&latest.manifest_json).ok()?;
    let review_badge = extract_review_badge(latest, &manifest);

    let version_summaries = if include_details {
        versions
            .iter()
            .map(|v| {
                let min_host_api = serde_json::from_str::<FabushiAppManifestV1>(&v.manifest_json)
                    .map(|m| m.min_host_api)
                    .unwrap_or_else(|_| FABUSHI_HOST_API_VERSION.to_string());
                let dl_url = if v.distribution_kind == AppDistributionKind::HostedUrl {
                    String::new()
                } else {
                    package_download_url(&v.app_id, &v.version)
                };
                AppCatalogVersionSummary {
                    version: v.version.clone(),
                    sha256: v.sha256.clone(),
                    size_bytes: v.size_bytes,
                    download_url: dl_url,
                    published_at: ms_to_rfc3339(v.published_at_ms),
                    min_host_api,
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    let download_url = if latest.distribution_kind == AppDistributionKind::HostedUrl {
        String::new()
    } else {
        package_download_url(&latest.app_id, &latest.version)
    };

    let repository_url = repo_meta
        .and_then(|m| m.repository_url.clone())
        .or_else(|| {
            manifest
                .listing
                .as_ref()
                .and_then(|l| l.repository_url.clone())
        });
    let allow_remix = match repo_meta {
        Some(m) if m.has_repo_row => m.allow_remix,
        _ => manifest.listing.as_ref().is_some_and(|l| l.allow_remix),
    };
    let forked_from = repo_meta
        .and_then(|m| m.forked_from.clone())
        .or_else(|| manifest.listing.as_ref().and_then(|l| l.forked_from.clone()));
    let release_notes = manifest
        .listing
        .as_ref()
        .and_then(|l| l.release_notes.clone());
    let source_policy = manifest.source_policy.clone();
    let monetization = manifest.monetization.clone();
    let has_ui = manifest.has_ui();
    let interactive = manifest.interactive.clone();
    let (publisher_username, publisher_display_name) = publisher_profiles
        .get(&latest.publisher_user_id)
        .cloned()
        .unwrap_or((None, None));

    Some(AppCatalogItemDto {
        id: latest.app_id.clone(),
        slug: latest.slug.clone(),
        name: latest.title.clone(),
        version: latest.version.clone(),
        description: latest.description.clone(),
        category: normalize_catalog_category(&latest.category),
        icon_emoji: manifest.icon_emoji.clone(),
        trust_tier: latest.trust_tier,
        platforms: manifest.platforms.clone(),
        sha256: latest.sha256.clone(),
        download_url,
        install_count: total_installs,
        hosted_web: manifest.hosted_web.clone(),
        listing: manifest.listing.clone(),
        review_badge,
        publisher_user_id: (latest.publisher_user_id > 0).then_some(latest.publisher_user_id),
        publisher_username,
        publisher_display_name,
        domain_verified: latest.domain_verified,
        verified_domain: latest.verified_domain_host.clone(),
        domain_verified_at: latest.domain_verified_at.clone(),
        domain_verification_method: latest.domain_verification_method.clone(),
        reverify_due_at: latest.reverify_due_at.clone(),
        status: latest.status.clone(),
        distribution_kind: latest.distribution_kind,
        manifest: include_details.then_some(manifest),
        versions: version_summaries,
        active_channel: Some(resolved_channel.as_str().to_string()),
        beta_version: active_beta.map(ToOwned::to_owned),
        repository_url,
        allow_remix,
        forked_from,
        release_notes,
        visibility: latest.visibility,
        moderation_status: latest.moderation_status.clone(),
        moderation_summary: latest.moderation_summary.clone(),
        moderation_verdict: None,
        source_policy,
        monetization,
        has_ui,
        interactive,
    })
}

pub(crate) fn map_store_err(err: FappStoreError) -> Response {
    match err {
        FappStoreError::InvalidArgument(msg) => {
            err_resp(StatusCode::BAD_REQUEST, "invalid_argument", &msg)
        }
        FappStoreError::Forbidden(msg) => err_resp(StatusCode::FORBIDDEN, "forbidden", &msg),
        FappStoreError::Conflict(msg) => err_resp(StatusCode::CONFLICT, "conflict", &msg),
        FappStoreError::NotFound(msg) => err_resp(StatusCode::NOT_FOUND, "not_found", &msg),
        FappStoreError::Unprocessable(msg) => {
            err_resp(StatusCode::UNPROCESSABLE_ENTITY, "unprocessable", &msg)
        }
        FappStoreError::QuotaExceeded(msg) => {
            err_resp(StatusCode::PAYLOAD_TOO_LARGE, "quota_exceeded", &msg)
        }
        FappStoreError::Database(msg) => {
            tracing::error!(
                phase = "fapp_store",
                error_code = "database_error",
                error = %fabushi_harness::engine::p0::bounded_diag_snippet(&msg, 300),
                "Fapp SQLite operation failed"
            );
            err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "database_error",
                "Internal app storage error",
            )
        }
    }
}

fn map_package_err(err: PackageError) -> Response {
    let msg = fabushi_harness::engine::p0::bounded_diag_snippet(&err.to_string(), 400);
    match err {
        PackageError::ArchiveTooLarge { .. }
        | PackageError::SingleFileTooLarge { .. }
        | PackageError::TotalUncompressedTooLarge { .. } => {
            err_resp(StatusCode::PAYLOAD_TOO_LARGE, "archive_too_large", &msg)
        }
        PackageError::UntrustedPublisherKey { .. } => {
            err_resp(StatusCode::FORBIDDEN, "untrusted_publisher_key", &msg)
        }
        PackageError::MissingSignature { .. } => {
            err_resp(StatusCode::BAD_REQUEST, "missing_signature", &msg)
        }
        PackageError::InvalidSignature(_) => {
            err_resp(StatusCode::BAD_REQUEST, "invalid_signature", &msg)
        }
        PackageError::IntegrityMismatch { .. } => {
            err_resp(StatusCode::BAD_REQUEST, "integrity_failed", &msg)
        }
        PackageError::SecurityScanBlocked { .. } => {
            err_resp(StatusCode::UNPROCESSABLE_ENTITY, "security_scan_blocked", &msg)
        }
        _ => err_resp(StatusCode::BAD_REQUEST, "invalid_package", &msg),
    }
}

/// Builds the fail-closed publish verification policy.
///
/// - Never permits unsigned `localDev` uploads to the public catalog.
/// - Allows self-signed Ed25519 `community` packages (validating `integrity.sha256` & signature).
/// - Only populates pinned `official`/`verified` publisher keys from `FABUSHI_APP_TRUSTED_KEYS`
///   when the authenticated caller holds server admin privileges (`caller_is_admin`).
fn build_publish_verification_policy(caller_is_admin: bool) -> FappVerificationPolicy {
    let mut policy = FappVerificationPolicy::default()
        .allow_local_dev(false)
        .allow_self_signed_community(true);
    if caller_is_admin {
        if let Ok(raw) = std::env::var("FABUSHI_APP_TRUSTED_KEYS") {
            for pair in raw.split(',') {
                let Some((key_id, pub_hex)) = pair.trim().split_once('=') else {
                    continue;
                };
                let kid = key_id.trim();
                if kid.is_empty() {
                    continue;
                }
                if let Ok(vk) = verifying_key_from_hex(pub_hex) {
                    policy.trusted_public_keys.insert(kid.to_string(), vk);
                }
            }
        }
    }
    policy
}

fn with_etag_and_cache(mut resp: Response, etag: &str, cache_control: &str) -> Response {
    let headers = resp.headers_mut();
    if let Ok(val) = HeaderValue::from_str(etag) {
        headers.insert(header::ETAG, val);
    }
    if let Ok(val) = HeaderValue::from_str(cache_control) {
        headers.insert(header::CACHE_CONTROL, val);
    }
    resp
}

// ---------------------------------------------------------------------------
// 1. GET /api/v1/fabushi/apps/catalog
// ---------------------------------------------------------------------------

pub async fn apps_catalog_list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<AppsCatalogQuery>,
) -> Response {
    let dist_filter = match query
        .distribution_kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => match parse_distribution_kind_filter(raw) {
            Some(k) => Some(k),
            None => {
                let etag = "\"fapp-catalog-empty\"";
                let body = AppCatalogResponse {
                    schema_version: 1,
                    etag: etag.to_string(),
                    items: Vec::new(),
                };
                return with_etag_and_cache(
                    (StatusCode::OK, Json(body)).into_response(),
                    etag,
                    CATALOG_CACHE_CONTROL,
                );
            }
        },
        None => None,
    };
    let platform_filter = match query
        .platform
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => match parse_platform_filter(raw) {
            Some(p) => Some(p),
            None => {
                let etag = "\"fapp-catalog-empty\"";
                let body = AppCatalogResponse {
                    schema_version: 1,
                    etag: etag.to_string(),
                    items: Vec::new(),
                };
                return with_etag_and_cache(
                    (StatusCode::OK, Json(body)).into_response(),
                    etag,
                    CATALOG_CACHE_CONTROL,
                );
            }
        },
        None => None,
    };
    let tier_filter = match query
        .trust_tier
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => match parse_trust_tier_filter(raw) {
            Some(t) => Some(t),
            None => {
                let etag = "\"fapp-catalog-empty\"";
                let body = AppCatalogResponse {
                    schema_version: 1,
                    etag: etag.to_string(),
                    items: Vec::new(),
                };
                return with_etag_and_cache(
                    (StatusCode::OK, Json(body)).into_response(),
                    etag,
                    CATALOG_CACHE_CONTROL,
                );
            }
        },
        None => None,
    };

    let catalog_query_key = format!(
        "q={}|cat={}|plat={}|tier={}|dist={}|ch={}|ui={:?}|swipe={:?}",
        query.q.as_deref().unwrap_or("").trim().to_ascii_lowercase(),
        query
            .category
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase(),
        query
            .platform
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase(),
        query
            .trust_tier
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase(),
        query
            .distribution_kind
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase(),
        query
            .channel
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase(),
        query.has_ui,
        query.swipe_feed,
    );

    let state_bg = Arc::clone(&state);
    let loaded = tokio::task::spawn_blocking(move || {
        if let Err(err) = state_bg.db.seed_flagship_fapp_if_absent() {
            tracing::warn!(
                phase = "fapp_catalog_seed",
                error = %err,
                "Lazy flagship .fapp seed failed"
            );
        }

        let catalog_state_fp = state_bg.db.get_fapp_catalog_state_fingerprint().ok();
        if let Some(ref db_fp) = catalog_state_fp {
            let cache_key: CatalogCacheKey = (db_fp.clone(), catalog_query_key.clone());
            if let Some(cached) = server_catalog_cache().lock().get(&cache_key) {
                return Ok::<(Bytes, String), Response>(cached);
            }
        }

        let rows = state_bg
            .db
            .list_published_fapp_packages_meta(dist_filter)
            .map_err(map_store_err)?;

        let mut grouped: BTreeMap<String, Vec<FappPackageMeta>> = BTreeMap::new();
        for row in rows {
            grouped.entry(row.app_id.clone()).or_default().push(row);
        }

        let q_filter = query
            .q
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let cat_filter = query
            .category
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let requested_channel = parse_catalog_channel(query.channel.as_deref());
        let repo_meta_map = state_bg
            .db
            .get_app_repo_catalog_metadata_map()
            .unwrap_or_default();
        let publisher_ids: Vec<i64> = grouped
            .values()
            .flat_map(|vs| vs.iter().map(|v| v.publisher_user_id))
            .collect();
        let publisher_profiles = state_bg.db.lookup_publisher_profiles(&publisher_ids);

        let mut ranked_items: Vec<(AppCatalogItemDto, i64)> = grouped
            .into_iter()
            .filter_map(|(app_id, versions)| {
                let newest_pub_ms = versions
                    .iter()
                    .map(|v| v.published_at_ms)
                    .max()
                    .unwrap_or(0);
                build_catalog_item(
                    versions,
                    false,
                    repo_meta_map.get(&app_id),
                    requested_channel,
                    &publisher_profiles,
                )
                .map(|item| (item, newest_pub_ms))
            })
            .filter(|(item, _)| {
                if let Some(want_ui) = query.has_ui {
                    if item.has_ui != want_ui {
                        return false;
                    }
                }
                if let Some(want_swipe) = query.swipe_feed {
                    if item.is_swipe_feed_eligible() != want_swipe {
                        return false;
                    }
                }
                if let Some(cat) = cat_filter {
                    if !miniapp_category_matches_filter(&item.category, cat) {
                        return false;
                    }
                }
                if let Some(plat) = platform_filter {
                    if !item.platforms.contains(&plat) {
                        return false;
                    }
                }
                if let Some(tier) = tier_filter {
                    if item.trust_tier != tier {
                        return false;
                    }
                }
                if let Some(ref q) = q_filter {
                    let hosted_extra = item
                        .hosted_web
                        .as_ref()
                        .map(|hw| format!("{} {}", hw.canonical_origin, hw.launch_url))
                        .unwrap_or_default();
                    let listing_extra = item
                        .listing
                        .as_ref()
                        .map(|l| {
                            format!(
                                "{} {}",
                                l.tagline.as_deref().unwrap_or(""),
                                l.tags.join(" ")
                            )
                        })
                        .unwrap_or_default();
                    let haystack = format!(
                        "{} {} {} {} {} {} {}",
                        item.id.to_ascii_lowercase(),
                        item.slug.to_ascii_lowercase(),
                        item.name.to_ascii_lowercase(),
                        item.description.to_ascii_lowercase(),
                        item.category.to_ascii_lowercase(),
                        hosted_extra.to_ascii_lowercase(),
                        listing_extra.to_ascii_lowercase(),
                    );
                    if !haystack.contains(q.as_str()) {
                        return false;
                    }
                }
                true
            })
            .collect();

        ranked_items.sort_by(|(a, a_pub), (b, b_pub)| {
            b.trust_tier
                .trust_rank()
                .cmp(&a.trust_tier.trust_rank())
                .then_with(|| b.install_count.cmp(&a.install_count))
                .then_with(|| b_pub.cmp(a_pub))
                .then_with(|| a.id.cmp(&b.id))
        });
        let items: Vec<AppCatalogItemDto> = ranked_items.into_iter().map(|(item, _)| item).collect();

        let mut fp = String::new();
        for item in &items {
            fp.push_str(&item.id);
            fp.push('@');
            fp.push_str(&item.version);
            fp.push(':');
            fp.push_str(&item.sha256);
            fp.push(':');
            fp.push_str(&item.install_count.to_string());
            fp.push(':');
            fp.push_str(item.distribution_kind.as_str());
            fp.push(':');
            fp.push_str(&item.status);
            fp.push(':');
            fp.push_str(item.active_channel.as_deref().unwrap_or(""));
            fp.push(':');
            fp.push_str(item.beta_version.as_deref().unwrap_or(""));
            fp.push(':');
            fp.push_str(item.repository_url.as_deref().unwrap_or(""));
            fp.push(':');
            fp.push_str(if item.allow_remix { "1" } else { "0" });
            fp.push(':');
            fp.push_str(if item.domain_verified { "1" } else { "0" });
            fp.push(':');
            fp.push_str(item.verified_domain.as_deref().unwrap_or(""));
            fp.push(':');
            fp.push_str(item.publisher_username.as_deref().unwrap_or(""));
            fp.push(':');
            fp.push_str(if item.has_ui { "1" } else { "0" });
            if let Some(ref interactive) = item.interactive {
                fp.push(':');
                fp.push_str(interactive.asset_kind.as_str());
            }
            if let Some(ref badge) = item.review_badge {
                fp.push(':');
                fp.push_str(&badge.overall_score.to_string());
            }
            fp.push('\n');
        }
        let etag = format!("\"fapp-catalog-{}\"", &sha256_hex(fp.as_bytes())[..24]);
        let resp_payload = AppCatalogResponse {
            schema_version: 1,
            etag: etag.clone(),
            items,
        };
        let json_bytes = serde_json::to_vec(&resp_payload)
            .map(Bytes::from)
            .map_err(|err| {
                err_resp(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "catalog_serialize_failed",
                    &format!("Failed serializing catalog response: {err}"),
                )
            })?;
        if let Some(db_fp) = catalog_state_fp {
            let size = json_bytes.len();
            server_catalog_cache().lock().insert(
                (db_fp, catalog_query_key),
                (json_bytes.clone(), etag.clone()),
                size,
            );
        }
        Ok((json_bytes, etag))
    })
    .await;

    let (json_bytes, etag) = match loaded {
        Ok(Ok(pair)) => pair,
        Ok(Err(resp)) => return resp,
        Err(_) => {
            return err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "catalog_load_failed",
                "Catalog query task failed",
            );
        }
    };

    if if_none_match_matches(&headers, &etag) {
        return with_etag_and_cache(
            StatusCode::NOT_MODIFIED.into_response(),
            &etag,
            CATALOG_CACHE_CONTROL,
        );
    }

    let mut resp = (StatusCode::OK, json_bytes).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    with_etag_and_cache(resp, &etag, CATALOG_CACHE_CONTROL)
}

// ---------------------------------------------------------------------------
// 2. GET /api/v1/fabushi/apps/catalog/{app_id}
// ---------------------------------------------------------------------------

pub async fn apps_catalog_get(
    OptionalAuth(auth): OptionalAuth,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Query(query): Query<AppCatalogDetailQuery>,
) -> Response {
    if !is_valid_app_id(&app_id) {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_app_id",
            &format!("Invalid reverse-DNS app_id `{app_id}`"),
        );
    }
    let caller_uid = auth.as_ref().map(|c| c.user_id);
    let requested_channel = parse_catalog_channel(query.channel.as_deref());
    let state_bg = Arc::clone(&state);
    let app_id_bg = app_id.clone();

    let loaded = tokio::task::spawn_blocking(move || {
        if app_id_bg == FLAGSHIP_APP_ID {
            let _ = state_bg.db.seed_flagship_fapp_if_absent();
        }
        let all_versions = state_bg
            .db
            .list_fapp_package_versions_meta(&app_id_bg)
            .map_err(map_store_err)?;
        let owner_uid = all_versions
            .iter()
            .min_by_key(|v| v.published_at_ms)
            .map(|v| v.publisher_user_id)
            .unwrap_or(0);
        let can_view_non_published = caller_uid.is_some_and(|uid| {
            (owner_uid > 0 && uid.0 as i64 == owner_uid) || caller_is_admin(&state_bg, uid)
        });
        let versions: Vec<FappPackageMeta> = if can_view_non_published {
            all_versions
        } else {
            all_versions
                .into_iter()
                .filter(|v| {
                    v.status == APP_STATUS_PUBLISHED
                        && v.visibility != gpui_telegram_proto::ContentVisibility::Private
                        && v.moderation_status.as_deref() != Some("taken_down")
                })
                .collect()
        };

        let repo_meta = state_bg
            .db
            .get_app_repo_catalog_metadata(&app_id_bg)
            .unwrap_or_default();
        let publisher_ids: Vec<i64> = versions.iter().map(|v| v.publisher_user_id).collect();
        let publisher_profiles = state_bg.db.lookup_publisher_profiles(&publisher_ids);
        let Some(item) = build_catalog_item(
            versions,
            true,
            Some(&repo_meta),
            requested_channel,
            &publisher_profiles,
        ) else {
            return Err(err_resp(
                StatusCode::NOT_FOUND,
                "app_not_found",
                &format!("App `{app_id_bg}` was not found in the Fabushi catalog"),
            ));
        };
        Ok::<AppCatalogItemDto, Response>(item)
    })
    .await;

    let item = match loaded {
        Ok(Ok(item)) => item,
        Ok(Err(resp)) => return resp,
        Err(_) => {
            return err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "catalog_detail_failed",
                "Catalog detail task failed",
            );
        }
    };

    let cache_control = if item.status == APP_STATUS_PUBLISHED
        && item.visibility != gpui_telegram_proto::ContentVisibility::Private
    {
        CATALOG_CACHE_CONTROL
    } else {
        PRIVATE_NO_STORE_CACHE_CONTROL
    };

    let mut fp = format!(
        "{}@{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}\n",
        item.id,
        item.version,
        item.sha256,
        item.install_count,
        item.trust_tier.as_str(),
        item.distribution_kind.as_str(),
        item.status,
        item.active_channel.as_deref().unwrap_or(""),
        item.beta_version.as_deref().unwrap_or(""),
        item.repository_url.as_deref().unwrap_or(""),
        if item.allow_remix { "1" } else { "0" },
        if item.domain_verified { "1" } else { "0" },
        item.verified_domain.as_deref().unwrap_or(""),
        item.publisher_username.as_deref().unwrap_or(""),
    );
    for v in &item.versions {
        fp.push_str(&v.version);
        fp.push(':');
        fp.push_str(&v.sha256);
        fp.push(':');
        fp.push_str(&v.size_bytes.to_string());
        fp.push('\n');
    }
    let etag = format!("\"fapp-item-{}\"", &sha256_hex(fp.as_bytes())[..24]);
    if if_none_match_matches(&headers, &etag) {
        return with_etag_and_cache(
            StatusCode::NOT_MODIFIED.into_response(),
            &etag,
            cache_control,
        );
    }
    with_etag_and_cache(
        (StatusCode::OK, Json(item)).into_response(),
        &etag,
        cache_control,
    )
}

// ---------------------------------------------------------------------------
// 2b. GET /api/v1/fabushi/apps/packages/{app_id}/cover
// ---------------------------------------------------------------------------

struct ResolvedCoverTarget {
    version: String,
    sha256: String,
    clean_rel: String,
    cache_control: &'static str,
}

pub async fn apps_packages_cover(
    OptionalAuth(auth): OptionalAuth,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
) -> Response {
    if !is_valid_app_id(&app_id) {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_app_id",
            &format!("Invalid reverse-DNS app_id `{app_id}`"),
        );
    }
    let caller_uid = auth.as_ref().map(|c| c.user_id);
    let state_meta = Arc::clone(&state);
    let app_id_meta = app_id.clone();

    let resolved_res = tokio::task::spawn_blocking(move || {
        if app_id_meta == FLAGSHIP_APP_ID {
            let _ = state_meta.db.seed_flagship_fapp_if_absent();
        }
        let all_versions = state_meta
            .db
            .list_fapp_package_versions_meta(&app_id_meta)
            .map_err(map_store_err)?;
        let owner_uid = all_versions
            .iter()
            .min_by_key(|v| v.published_at_ms)
            .map(|v| v.publisher_user_id)
            .unwrap_or(0);
        let can_view_non_published = caller_uid.is_some_and(|uid| {
            (owner_uid > 0 && uid.0 as i64 == owner_uid) || caller_is_admin(&state_meta, uid)
        });
        let mut versions: Vec<FappPackageMeta> = if can_view_non_published {
            all_versions
        } else {
            all_versions
                .into_iter()
                .filter(|v| {
                    v.status == APP_STATUS_PUBLISHED
                        && v.visibility != gpui_telegram_proto::ContentVisibility::Private
                        && v.moderation_status.as_deref() != Some("taken_down")
                })
                .collect()
        };
        if versions.is_empty() {
            return Err(err_resp(
                StatusCode::NOT_FOUND,
                "app_not_found",
                &format!("App `{app_id_meta}` was not found"),
            ));
        }
        sort_versions_desc(&mut versions);
        let repo_meta = state_meta
            .db
            .get_app_repo_catalog_metadata(&app_id_meta)
            .unwrap_or_default();
        let selected = repo_meta
            .active_stable_version
            .as_deref()
            .and_then(|sv| versions.iter().find(|v| v.version == sv))
            .unwrap_or(&versions[0]);
        if selected.distribution_kind == AppDistributionKind::HostedUrl {
            return Err(err_resp(
                StatusCode::NOT_FOUND,
                "cover_not_found",
                &format!("App `{app_id_meta}` is a hostedUrl app without an embedded cover asset"),
            ));
        }
        if matches!(
            selected.status.as_str(),
            APP_STATUS_QUARANTINED | APP_STATUS_SUSPENDED | APP_STATUS_REVOKED
        ) {
            return Err(err_resp(
                StatusCode::FORBIDDEN,
                "app_unavailable",
                &format!("App `{app_id_meta}` is unavailable"),
            ));
        }

        // Parse manifest & validate cover_asset BEFORE reading multi-MB package BLOB from SQLite.
        let manifest: FabushiAppManifestV1 = serde_json::from_str(&selected.manifest_json)
            .map_err(|_| {
                err_resp(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "invalid_manifest",
                    "Failed to parse package manifest",
                )
            })?;
        let Some(raw_cover_rel) = manifest
            .interactive
            .as_ref()
            .and_then(|i| i.cover_asset.as_deref())
            .or(manifest.icon.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Err(err_resp(
                StatusCode::NOT_FOUND,
                "cover_not_found",
                &format!("App `{app_id_meta}` does not declare a bundled cover asset"),
            ));
        };
        let clean_rel = validate_safe_archive_rel_path(raw_cover_rel).map_err(|_| {
            err_resp(
                StatusCode::NOT_FOUND,
                "cover_not_found",
                "Declared cover asset path is invalid",
            )
        })?;
        let cache_control =
            if selected.status == APP_STATUS_PUBLISHED && !selected.visibility.is_private() {
                COVER_CACHE_CONTROL
            } else {
                PRIVATE_NO_STORE_CACHE_CONTROL
            };
        Ok::<ResolvedCoverTarget, Response>(ResolvedCoverTarget {
            version: selected.version.clone(),
            sha256: selected.sha256.clone(),
            clean_rel,
            cache_control,
        })
    })
    .await;

    let target = match resolved_res {
        Ok(Ok(t)) => t,
        Ok(Err(resp)) => return resp,
        Err(_) => {
            return err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "cover_meta_failed",
                "Cover metadata query task failed",
            );
        }
    };

    let cover_cache_key: CoverCacheKey = (
        app_id.clone(),
        target.version.clone(),
        target.sha256.clone(),
        target.clean_rel.clone(),
    );
    let cached = if let Some(hit) = server_cover_cache().lock().get(&cover_cache_key) {
        hit
    } else {
        let blob_cache_key: BlobCacheKey = (
            app_id.clone(),
            target.version.clone(),
            target.sha256.clone(),
        );
        let cached_pkg_bytes = server_package_blob_cache().lock().get(&blob_cache_key);
        let state_bg = Arc::clone(&state);
        let app_id_bg = app_id.clone();
        let version_bg = target.version.clone();
        let rel_bg = target.clean_rel.clone();
        let load_res = tokio::task::spawn_blocking(move || {
            let max_probe = (MAX_COVER_ASSET_BYTES as usize).saturating_add(1);
            let extracted = if let Some(pkg_bytes) = cached_pkg_bytes {
                extract_single_zip_entry_bounded(&pkg_bytes, &rel_bg, max_probe)
            } else {
                let blob = state_bg
                    .db
                    .get_fapp_package_blob(&app_id_bg, &version_bg)?
                    .ok_or_else(|| {
                        FappStoreError::NotFound(format!(
                            "Package `{app_id_bg}@{version_bg}` not found"
                        ))
                    })?;
                extract_single_zip_entry_bounded(&blob.package_bytes, &rel_bg, max_probe)
            };
            let hashed = extracted.map(|bytes| {
                let etag = format!("\"fapp-cover-{}\"", &sha256_hex(&bytes)[..24]);
                (bytes, etag)
            });
            Ok::<Option<(Vec<u8>, String)>, FappStoreError>(hashed)
        })
        .await;

        let (cover_bytes, etag) = match load_res {
            Ok(Ok(Some(pair))) => pair,
            Ok(Ok(None)) => {
                return err_resp(
                    StatusCode::NOT_FOUND,
                    "cover_not_found",
                    &format!("Cover asset `{}` not found inside package", target.clean_rel),
                );
            }
            Ok(Err(FappStoreError::NotFound(msg))) => {
                return err_resp(StatusCode::NOT_FOUND, "package_not_found", &msg);
            }
            Ok(Err(err)) => return map_store_err(err),
            Err(_) => {
                return err_resp(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "cover_extract_failed",
                    "Cover extraction task failed",
                );
            }
        };
        if (cover_bytes.len() as u64) > MAX_COVER_ASSET_BYTES {
            return err_resp(
                StatusCode::PAYLOAD_TOO_LARGE,
                "cover_too_large",
                "Cover asset exceeds maximum allowed size",
            );
        }
        let mime = infer_mime_type(&target.clean_rel);
        let entry = CachedCoverEntry {
            bytes: Bytes::from(cover_bytes),
            mime,
            etag,
        };
        let sz = entry.bytes.len();
        server_cover_cache()
            .lock()
            .insert(cover_cache_key, entry.clone(), sz);
        entry
    };

    if if_none_match_matches(&headers, &cached.etag) {
        return with_etag_and_cache(
            StatusCode::NOT_MODIFIED.into_response(),
            &cached.etag,
            target.cache_control,
        );
    }

    let mut resp = (StatusCode::OK, cached.bytes).into_response();
    let h = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(cached.mime) {
        h.insert(header::CONTENT_TYPE, v);
    }
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    with_etag_and_cache(resp, &cached.etag, target.cache_control)
}

/// Shared blocking-pool metadata, visibility, and entitlement check for hot package download
/// and asset stream endpoints so concurrent Swipe Feed prefetches never stall Tokio workers.
async fn load_verified_package_meta_offloaded(
    state: Arc<AppState>,
    caller_uid: Option<gpui_telegram_core::types::UserId>,
    app_id: String,
    version: String,
    is_stream: bool,
) -> Result<(FappPackageMeta, Option<FabushiAppManifestV1>, bool), Response> {
    tokio::task::spawn_blocking(move || {
        if app_id == FLAGSHIP_APP_ID {
            let _ = state.db.seed_flagship_fapp_if_absent();
        }
        let meta = match state.db.get_fapp_package_meta(&app_id, &version) {
            Ok(Some(m)) => m,
            Ok(None) => {
                return Err(err_resp(
                    StatusCode::NOT_FOUND,
                    "package_not_found",
                    &format!("Package `{app_id}@{version}` not found"),
                ));
            }
            Err(err) => return Err(map_store_err(err)),
        };

        if meta.distribution_kind == AppDistributionKind::HostedUrl {
            return Err(if is_stream {
                err_resp(
                    StatusCode::NOT_FOUND,
                    "stream_not_available",
                    &format!(
                        "App `{app_id}` is a hostedUrl app without streamable archive assets"
                    ),
                )
            } else {
                err_resp(
                    StatusCode::NOT_FOUND,
                    "hosted_url_no_package",
                    &format!(
                        "App `{app_id}` is a hostedUrl web app without a downloadable `.fapp` archive"
                    ),
                )
            });
        }
        if matches!(
            meta.status.as_str(),
            APP_STATUS_QUARANTINED | APP_STATUS_SUSPENDED | APP_STATUS_REVOKED
        ) {
            let verb = if is_stream { "streaming" } else { "download" };
            return Err(err_resp(
                StatusCode::FORBIDDEN,
                if meta.status == APP_STATUS_REVOKED {
                    "app_revoked"
                } else if meta.status == APP_STATUS_SUSPENDED {
                    "app_suspended"
                } else {
                    "app_quarantined"
                },
                &format!(
                    "Package `{app_id}@{version}` is {} and unavailable for {verb}",
                    meta.status
                ),
            ));
        }
        if meta.status != APP_STATUS_PUBLISHED
            || meta.visibility == gpui_telegram_proto::ContentVisibility::Private
        {
            let allowed = caller_uid.is_some_and(|uid| {
                (meta.publisher_user_id > 0 && uid.0 as i64 == meta.publisher_user_id)
                    || caller_is_admin(&state, uid)
            });
            if !allowed {
                return Err(err_resp(
                    StatusCode::NOT_FOUND,
                    "package_not_found",
                    &format!("Package `{app_id}@{version}` not found"),
                ));
            }
        }

        let parsed_manifest = serde_json::from_str::<FabushiAppManifestV1>(&meta.manifest_json).ok();
        let download_gated = parsed_manifest
            .as_ref()
            .and_then(|m| m.monetization.as_ref())
            .is_some_and(|mon| {
                mon.require_entitlement_for_download
                    || matches!(
                        mon.pricing_model,
                        gpui_telegram_proto::miniapp_package_contracts::AppPricingModel::OneTime
                            | gpui_telegram_proto::miniapp_package_contracts::AppPricingModel::Subscription
                    )
            });
        if download_gated {
            let action = if is_stream { "stream" } else { "download" };
            let Some(uid) = caller_uid else {
                return Err(err_resp(
                    StatusCode::UNAUTHORIZED,
                    "auth_required",
                    &format!("Authentication is required to {action} paid plugin `{app_id}`"),
                ));
            };
            let is_owner_or_admin = (meta.publisher_user_id > 0
                && uid.0 as i64 == meta.publisher_user_id)
                || caller_is_admin(&state, uid);
            if !is_owner_or_admin {
                let now_ms = chrono::Utc::now().timestamp_millis();
                match state.db.miniapp_get_active_entitlement(&app_id, uid, now_ms) {
                    Ok(Some(_)) => {}
                    Ok(None) => {
                        return Err(err_resp(
                            StatusCode::PAYMENT_REQUIRED,
                            "entitlement_required",
                            &format!(
                                "An active purchase or subscription is required to {action} `{app_id}@{version}`"
                            ),
                        ));
                    }
                    Err(err) => {
                        return Err(crate::routes::miniapp_auth::map_miniapp_store_err(err));
                    }
                }
            }
        }

        Ok((meta, parsed_manifest, download_gated))
    })
    .await
    .map_err(|_| {
        err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "package_meta_failed",
            "Package metadata query task failed",
        )
    })?
}

// ---------------------------------------------------------------------------
// 3. GET /api/v1/fabushi/apps/packages/{app_id}/{version_fapp}
// ---------------------------------------------------------------------------

pub async fn apps_packages_download(
    OptionalAuth(auth): OptionalAuth,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((app_id, version_fapp)): Path<(String, String)>,
) -> Response {
    if !is_valid_app_id(&app_id) {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_app_id",
            &format!("Invalid reverse-DNS app_id `{app_id}`"),
        );
    }
    let Some(version) = version_fapp
        .strip_suffix(".zip")
        .or_else(|| version_fapp.strip_suffix(".fapp"))
    else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_package_filename",
            "Package download path must end with `.zip` (or legacy `.fapp`, e.g. `1.4.0.zip`)",
        );
    };
    if SemVer::parse(version).is_none() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_version",
            &format!("Invalid SemVer `{version}`"),
        );
    }

    // Fetch metadata ONLY first off Tokio workers (zero BLOB I/O until auth, entitlement, 304, and RAM cache miss).
    let (meta, _parsed_manifest, download_gated) = match load_verified_package_meta_offloaded(
        Arc::clone(&state),
        auth.as_ref().map(|c| c.user_id),
        app_id.clone(),
        version.to_string(),
        false,
    )
    .await
    {
        Ok(res) => res,
        Err(resp) => return resp,
    };

    let download_cache_control = if !download_gated
        && meta.status == APP_STATUS_PUBLISHED
        && !meta.visibility.is_private()
    {
        IMMUTABLE_CACHE_CONTROL
    } else {
        PRIVATE_NO_STORE_CACHE_CONTROL
    };

    let etag = format!("\"{}\"", meta.sha256);
    if if_none_match_matches(&headers, &etag) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        let h = resp.headers_mut();
        if let Ok(v) = HeaderValue::from_str(&etag) {
            h.insert(header::ETAG, v);
        }
        if let Ok(v) = HeaderValue::from_str(&meta.sha256) {
            h.insert(HeaderName::from_static(HEADER_FABUSHI_PACKAGE_SHA256), v);
        }
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(download_cache_control),
        );
        return resp;
    }

    let blob_cache_key: BlobCacheKey = (app_id.clone(), version.to_string(), meta.sha256.clone());
    let package_bytes = if let Some(hit) = server_package_blob_cache().lock().get(&blob_cache_key) {
        hit
    } else {
        let state_bg = Arc::clone(&state);
        let app_id_bg = app_id.clone();
        let version_bg = version.to_string();
        let expected_sha = meta.sha256.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            let blob = state_bg
                .db
                .get_fapp_package_blob(&app_id_bg, &version_bg)?
                .ok_or_else(|| {
                    FappStoreError::NotFound(format!("Package `{app_id_bg}@{version_bg}` not found"))
                })?;
            let valid = verify_bytes_sha256_ct(&blob.package_bytes, &expected_sha);
            Ok::<(Vec<u8>, bool), FappStoreError>((blob.package_bytes, valid))
        })
        .await;

        match loaded {
            Ok(Ok((raw_bytes, true))) => {
                let bytes = Bytes::from(raw_bytes);
                let sz = bytes.len();
                server_package_blob_cache()
                    .lock()
                    .insert(blob_cache_key, bytes.clone(), sz);
                bytes
            }
            Ok(Ok((_, false))) => {
                tracing::error!(
                    app_id = %app_id,
                    version = %version,
                    phase = "fapp_package_download",
                    error_code = "stored_blob_integrity_mismatch",
                    "Stored .fapp blob failed constant-time SHA-256 verification"
                );
                return err_resp(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "integrity_failed",
                    "Stored package failed integrity verification",
                );
            }
            Ok(Err(FappStoreError::NotFound(msg))) => {
                return err_resp(StatusCode::NOT_FOUND, "package_not_found", &msg);
            }
            Ok(Err(err)) => return map_store_err(err),
            Err(_) => {
                return err_resp(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "download_read_failed",
                    "Package blob read task failed",
                );
            }
        }
    };

    let safe_filename: String = format!("{}-{}.zip", meta.slug, meta.version)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
        .collect();
    let mut resp = (StatusCode::OK, package_bytes).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(FABUSHI_FAPP_MIME_TYPE),
    );
    if let Ok(v) = HeaderValue::from_str(&meta.sha256) {
        h.insert(HeaderName::from_static(HEADER_FABUSHI_PACKAGE_SHA256), v);
    }
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(download_cache_control),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{safe_filename}\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    resp
}

// ---------------------------------------------------------------------------
// 3b. GET /api/v1/fabushi/apps/stream/{app_id}/{version} (+ /{*rel_path})
// ---------------------------------------------------------------------------

pub async fn apps_stream_index(
    OptionalAuth(auth): OptionalAuth,
    State(state): State<Arc<AppState>>,
    Path((app_id, version)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    serve_apps_stream_asset(auth, state, headers, app_id, version, None).await
}

pub async fn apps_stream_asset(
    OptionalAuth(auth): OptionalAuth,
    State(state): State<Arc<AppState>>,
    Path((app_id, version, rel_path)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    serve_apps_stream_asset(auth, state, headers, app_id, version, Some(rel_path)).await
}

async fn serve_apps_stream_asset(
    auth: Option<AuthBearer>,
    state: Arc<AppState>,
    headers: HeaderMap,
    app_id: String,
    version: String,
    requested_rel: Option<String>,
) -> Response {
    let clean_app_id = app_id.trim().to_string();
    let clean_version = version.trim().to_string();
    if !is_valid_app_id(&clean_app_id) {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_app_id",
            &format!("Invalid app_id `{clean_app_id}`"),
        );
    }
    if SemVer::parse(&clean_version).is_none() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_version",
            &format!("Invalid package version `{clean_version}`"),
        );
    }

    let (meta, parsed_manifest, download_gated) = match load_verified_package_meta_offloaded(
        Arc::clone(&state),
        auth.as_ref().map(|c| c.user_id),
        clean_app_id.clone(),
        clean_version.clone(),
        true,
    )
    .await
    {
        Ok(res) => res,
        Err(resp) => return resp,
    };

    let web_index_raw = parsed_manifest
        .as_ref()
        .and_then(|m| m.entry.web_index.as_deref())
        .unwrap_or("ui/web/index.html");
    let web_index = match validate_safe_archive_rel_path(web_index_raw) {
        Ok(p) => p,
        Err(_) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "asset_not_found",
                "Declared web entrypoint path is invalid",
            );
        }
    };

    let mut candidates: Vec<String> = Vec::with_capacity(3);
    match requested_rel
        .as_deref()
        .map(|s| s.trim().trim_start_matches('/'))
        .filter(|s| !s.is_empty())
    {
        None => candidates.push(web_index.clone()),
        Some(raw_rel) => {
            let clean_rel = match validate_safe_archive_rel_path(raw_rel) {
                Ok(p) => p,
                Err(_) => {
                    return err_resp(
                        StatusCode::BAD_REQUEST,
                        "invalid_asset_path",
                        "Invalid asset path",
                    );
                }
            };
            candidates.push(clean_rel.clone());
            if let Some((parent, _)) = web_index.rsplit_once('/')
                && !parent.is_empty()
                && !clean_rel.starts_with(&format!("{parent}/"))
            {
                let cand = format!("{parent}/{clean_rel}");
                if !candidates.contains(&cand) {
                    candidates.push(cand);
                }
            }
            if !clean_rel.starts_with("ui/web/") {
                let cand = format!("ui/web/{clean_rel}");
                if !candidates.contains(&cand) {
                    candidates.push(cand);
                }
            }
        }
    }

    let canonical_rel = candidates[0].clone();
    let stream_cache_control = if !download_gated
        && meta.status == APP_STATUS_PUBLISHED
        && !meta.visibility.is_private()
    {
        IMMUTABLE_CACHE_CONTROL
    } else {
        PRIVATE_NO_STORE_CACHE_CONTROL
    };

    let etag = format!("\"{}:{}\"", meta.sha256, canonical_rel);
    if if_none_match_matches(&headers, &etag) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        let h = resp.headers_mut();
        if let Ok(v) = HeaderValue::from_str(&etag) {
            h.insert(header::ETAG, v);
        }
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(stream_cache_control),
        );
        return resp;
    }

    let cache_key: StreamAssetCacheKey = (
        clean_app_id.clone(),
        clean_version.clone(),
        meta.sha256.clone(),
        canonical_rel.clone(),
    );
    let cached = if let Some(hit) = server_stream_asset_cache().lock().get(&cache_key) {
        hit
    } else {
        let blob_cache_key: BlobCacheKey = (
            clean_app_id.clone(),
            clean_version.clone(),
            meta.sha256.clone(),
        );
        let cached_pkg = server_package_blob_cache().lock().get(&blob_cache_key);
        let state_bg = Arc::clone(&state);
        let aid_bg = clean_app_id.clone();
        let ver_bg = clean_version.clone();
        let expected_sha = meta.sha256.clone();
        let cands_bg = candidates.clone();

        let extracted_res = tokio::task::spawn_blocking(move || {
            let max_probe = MAX_STREAM_ASSET_BYTES.saturating_add(1);
            let (pkg_bytes, newly_loaded) = if let Some(hit) = cached_pkg {
                (hit, false)
            } else {
                let blob = state_bg
                    .db
                    .get_fapp_package_blob(&aid_bg, &ver_bg)?
                    .ok_or_else(|| {
                        FappStoreError::NotFound(format!("Package `{aid_bg}@{ver_bg}` not found"))
                    })?;
                if !verify_bytes_sha256_ct(&blob.package_bytes, &expected_sha) {
                    return Ok::<
                        (Option<(String, Vec<u8>, String)>, Option<Bytes>, bool),
                        FappStoreError,
                    >((None, None, false));
                }
                (Bytes::from(blob.package_bytes), true)
            };
            let mut found: Option<(String, Vec<u8>, String)> = None;
            for cand in &cands_bg {
                if let Some(bytes) = extract_single_zip_entry_bounded(&pkg_bytes, cand, max_probe) {
                    let asset_sha = if bytes.len() <= MAX_STREAM_ASSET_BYTES {
                        sha256_hex(&bytes)
                    } else {
                        String::new()
                    };
                    found = Some((cand.clone(), bytes, asset_sha));
                    break;
                }
            }
            Ok::<(Option<(String, Vec<u8>, String)>, Option<Bytes>, bool), FappStoreError>((
                found,
                newly_loaded.then_some(pkg_bytes),
                true,
            ))
        })
        .await;

        let (found_opt, loaded_pkg_opt) = match extracted_res {
            Ok(Ok((_, _, false))) => {
                return err_resp(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "integrity_failed",
                    "Stored package failed integrity verification",
                );
            }
            Ok(Ok((found, loaded, true))) => (found, loaded),
            Ok(Err(FappStoreError::NotFound(msg))) => {
                return err_resp(StatusCode::NOT_FOUND, "package_not_found", &msg);
            }
            Ok(Err(err)) => return map_store_err(err),
            Err(_) => {
                return err_resp(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "stream_extract_failed",
                    "Stream asset extraction task failed",
                );
            }
        };

        if let Some(pkg_bytes) = loaded_pkg_opt {
            let sz = pkg_bytes.len();
            server_package_blob_cache()
                .lock()
                .insert(blob_cache_key, pkg_bytes, sz);
        }

        let Some((resolved_rel, asset_bytes, asset_sha)) = found_opt else {
            return err_resp(
                StatusCode::NOT_FOUND,
                "asset_not_found",
                &format!("Asset `{canonical_rel}` not found in `{clean_app_id}@{clean_version}`"),
            );
        };
        if asset_bytes.len() > MAX_STREAM_ASSET_BYTES {
            return err_resp(
                StatusCode::PAYLOAD_TOO_LARGE,
                "asset_too_large",
                "Streamed asset exceeds 16 MiB limit",
            );
        }

        let mime = infer_mime_type(&resolved_rel);
        let entry = CachedStreamAssetEntry {
            bytes: Bytes::from(asset_bytes),
            mime,
            sha256: asset_sha,
            etag: etag.clone(),
            rel_path: resolved_rel,
        };
        let sz = entry.bytes.len();
        server_stream_asset_cache()
            .lock()
            .insert(cache_key, entry.clone(), sz);
        entry
    };

    let mut resp = (StatusCode::OK, cached.bytes).into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(cached.mime));
    if let Ok(v) = HeaderValue::from_str(&cached.etag) {
        h.insert(header::ETAG, v);
    }
    if let Ok(v) = HeaderValue::from_str(&cached.sha256) {
        h.insert(HeaderName::from_static(HEADER_FABUSHI_ASSET_SHA256), v);
    }
    if let Ok(v) = HeaderValue::from_str(&cached.rel_path) {
        h.insert(HeaderName::from_static(HEADER_FABUSHI_ASSET_PATH), v);
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(stream_cache_control),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}

// ---------------------------------------------------------------------------
// 4. POST /api/v1/fabushi/apps/packages (AuthBearer)
// ---------------------------------------------------------------------------

pub async fn apps_packages_publish(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if body.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "empty_package",
            "Request body must contain a plugin archive (.zip, .tar.gz, or legacy .fapp)",
        );
    }

    let is_admin = caller_is_admin(&state, auth.user_id);
    let policy = build_publish_verification_policy(is_admin);
    let filename_hint = headers
        .get("x-fabushi-filename")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let ingest_key = generate_ed25519_keypair().ok();
    let ingest_signer = ingest_key
        .as_ref()
        .map(|(sk, _)| (sk, "fabushi-community-ingest-v1"));
    let normalized = match normalize_plugin_archive_for_store_publish(
        &body,
        filename_hint,
        ingest_signer,
        &policy,
    ) {
        Ok(pkg) => pkg,
        Err(err) => return map_package_err(err),
    };
    let verified = normalized.verified;
    let canonical_bytes = normalized.canonical_zip_bytes;

    let trust_tier = parse_trust_tier(verified.manifest.trust_tier.as_str());
    if trust_tier == AppTrustTier::LocalDev {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_trust_tier",
            "localDev packages cannot be published to the server catalog",
        );
    }
    if !is_admin
        && (verified.manifest.id == "com.fabushi"
            || verified.manifest.id.starts_with("com.fabushi."))
    {
        return err_resp(
            StatusCode::FORBIDDEN,
            "reserved_namespace",
            "Only server administrators may publish packages under the reserved `com.fabushi.*` namespace",
        );
    }
    if matches!(trust_tier, AppTrustTier::Official | AppTrustTier::Verified)
        && (!is_admin || verified.verified_key_id.is_none())
    {
        return err_resp(
            StatusCode::FORBIDDEN,
            "untrusted_publisher_key",
            "Only authorized publishers with a pinned trusted key may publish official or verified packages",
        );
    }

    // Close direct-publish bypass: non-admin community uploads MUST pass server-side
    // SAST preflight and official AI moderation before publishing live.
    if !is_admin {
        let analysis = match run_preflight_fapp(&canonical_bytes, &policy) {
            Ok(a) => a,
            Err(err) => return map_preflight_err(err),
        };
        if !analysis.report.passed || !analysis.report.blockers.is_empty() {
            return err_resp(
                StatusCode::UNPROCESSABLE_ENTITY,
                "preflight_blocked",
                &format!(
                    "Server-side preflight rejected plugin archive: {}",
                    format_blocker_summary(&analysis.report.blockers)
                ),
            );
        }
    }

    let mut normalized_manifest = verified.manifest;
    normalized_manifest.category = normalize_catalog_category(&normalized_manifest.category);
    let manifest_json = match serde_json::to_string(&normalized_manifest) {
        Ok(j) => j,
        Err(err) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_manifest",
                &format!("Failed to serialize verified manifest: {err}"),
            );
        }
    };

    let now_ms = Utc::now().timestamp_millis();
    let now_rfc3339 = ms_to_rfc3339(now_ms);
    if !is_admin {
        let domain = if normalized_manifest.category.eq_ignore_ascii_case("game") {
            gpui_telegram_proto::ModerationContentDomain::Game
        } else {
            gpui_telegram_proto::ModerationContentDomain::MiniApp
        };
        let manifest_snippet: String = manifest_json.chars().take(16_000).collect();
        let mut artifacts = vec![fabushi_harness::moderation::ModerationArtifactField {
            name: "manifest.json".to_string(),
            content: manifest_snippet,
        }];
        artifacts.extend(crate::routes::moderation::extract_fapp_archive_code_artifacts(
            &canonical_bytes,
        ));
        let submission = fabushi_harness::moderation::ModerationSubmission {
            domain,
            target_id: normalized_manifest.id.clone(),
            visibility: gpui_telegram_proto::ContentVisibility::Public,
            author_user_id: Some(auth.user_id.0 as i64),
            title: normalized_manifest.name.clone(),
            summary_or_body: normalized_manifest.description.clone(),
            urls: Vec::new(),
            artifacts,
            metadata_json: Some(serde_json::json!({
                "app_id": normalized_manifest.id,
                "version": normalized_manifest.version,
                "category": normalized_manifest.category,
                "distribution_kind": "fappBundle",
                "package_kind": normalized.package_kind.as_str(),
                "source_format": normalized.source_format.as_str(),
            })),
        };
        if let Err(resp) =
            crate::routes::moderation::moderate_public_content(&state, auth.user_id, &submission)
                .await
        {
            return resp;
        }
    }

    let new_pkg = NewFappPackage {
        app_id: &normalized_manifest.id,
        version: &normalized_manifest.version,
        slug: &normalized_manifest.slug,
        title: &normalized_manifest.name,
        description: &normalized_manifest.description,
        category: &normalized_manifest.category,
        trust_tier,
        sha256: &verified.package_sha256,
        manifest_json: &manifest_json,
        package_bytes: &canonical_bytes,
        publisher_user_id: auth.user_id.0 as i64,
        published_at_ms: now_ms,
    };

    if normalized_manifest.id == FLAGSHIP_APP_ID {
        let _ = state.db.seed_flagship_fapp_if_absent();
    }

    // Official AI moderation approved (or administrator upload) -> publish immediately (zero human review queue).
    let initial_status = APP_STATUS_PUBLISHED;
    let meta = match state
        .db
        .insert_fapp_package_with_status(&new_pkg, is_admin, initial_status)
    {
        Ok(m) => m,
        Err(err) => return map_store_err(err),
    };
    bump_fapp_catalog_mutation_epoch();
    let _ = state.db.insert_moderation_audit(&NewModerationAuditEntry {
        app_id: &meta.app_id,
        version: Some(&meta.version),
        normalized_host: None,
        actor_user_id: auth.user_id.0 as i64,
        actor_role: if is_admin { "admin" } else { "publisher" },
        action: if is_admin {
            "admin_package_publish"
        } else {
            "ai_approved_package_publish"
        },
        from_status: None,
        to_status: Some(initial_status),
        reason_codes: &[],
        notes: None,
        details_json: None,
        created_at: &now_rfc3339,
    });
    if let Err(err) = state.db.record_submission_in_repo_and_channel(
        &meta.app_id,
        &meta.version,
        &meta.slug,
        auth.user_id.0 as i64,
        meta.distribution_kind,
        &meta.status,
        MiniAppReleaseChannel::Stable,
        &canonical_bytes,
        None,
    ) {
        tracing::warn!(
            app_id = %meta.app_id,
            version = %meta.version,
            error = %err,
            "Failed auto-syncing published package into miniapp_repos/channel pointer"
        );
    }

    let out = PublishAppPackageResponse {
        download_url: package_download_url(&meta.app_id, &meta.version),
        app_id: meta.app_id,
        version: meta.version,
        sha256: meta.sha256,
        size_bytes: meta.size_bytes,
        trust_tier: meta.trust_tier,
    };
    (StatusCode::CREATED, Json(out)).into_response()
}

// ---------------------------------------------------------------------------
// 5. GET /api/v1/fabushi/apps/installed (AuthBearer)
// ---------------------------------------------------------------------------

pub async fn apps_installed_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
) -> Response {
    match state.db.get_fapp_user_installed(auth.user_id) {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => map_store_err(err),
    }
}

// ---------------------------------------------------------------------------
// 6. PUT /api/v1/fabushi/apps/installed (AuthBearer)
// ---------------------------------------------------------------------------

pub async fn apps_installed_put(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let req: UpsertInstalledAppsRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                &format!("Invalid UpsertInstalledAppsRequest JSON: {err}"),
            );
        }
    };
    match state.db.upsert_fapp_user_installed(auth.user_id, &req) {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => map_store_err(err),
    }
}

// ---------------------------------------------------------------------------
// 7. DELETE /api/v1/fabushi/apps/installed/{app_id} (AuthBearer)
// ---------------------------------------------------------------------------

pub async fn apps_installed_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
) -> Response {
    match state.db.delete_fapp_user_installed(auth.user_id, &app_id) {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => map_store_err(err),
    }
}

// ---------------------------------------------------------------------------
// 8. GET /api/v1/fabushi/apps/{app_id}/sync?sinceRev=<u64> (AuthBearer)
// ---------------------------------------------------------------------------

pub async fn apps_sync_pull(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
    Query(query): Query<AppSyncPullQuery>,
) -> Response {
    match state
        .db
        .pull_fapp_sync_deltas(auth.user_id, &app_id, query.since_rev)
    {
        Ok(batch) => (StatusCode::OK, Json(batch)).into_response(),
        Err(err) => map_store_err(err),
    }
}

// ---------------------------------------------------------------------------
// 9. POST /api/v1/fabushi/apps/{app_id}/sync (AuthBearer)
// ---------------------------------------------------------------------------

pub async fn apps_sync_push(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    body: Bytes,
) -> Response {
    let batch: AppSyncDeltaBatch = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                &format!("Invalid AppSyncDeltaBatch JSON: {err}"),
            );
        }
    };
    let default_device = headers
        .get("x-device-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(auth.session.device_name.as_str());
    match state
        .db
        .push_fapp_sync_deltas(auth.user_id, &app_id, default_device, &batch)
    {
        Ok(merged) => (StatusCode::OK, Json(merged)).into_response(),
        Err(err) => map_store_err(err),
    }
}

// ---------------------------------------------------------------------------
// 10. POST /api/v1/fabushi/apps/submissions (AuthBearer)
// ---------------------------------------------------------------------------

fn ct_eq_hex_str(a: &str, b: &str) -> bool {
    let al = a.trim().to_ascii_lowercase();
    let bl = b.trim().to_ascii_lowercase();
    al.len() == bl.len() && bool::from(al.as_bytes().ct_eq(bl.as_bytes()))
}

fn proto_to_harness_source_track(track: AppSourceTrack) -> HarnessSourceTrack {
    match track {
        AppSourceTrack::ThirdPartyUrl => HarnessSourceTrack::ThirdPartyUrl,
        AppSourceTrack::BotCoCreated => HarnessSourceTrack::BotCoCreated,
        AppSourceTrack::SdkUploaded => HarnessSourceTrack::SdkUploaded,
    }
}

fn map_preflight_err(err: PreflightError) -> Response {
    match err {
        PreflightError::Package(pkg_err) => map_package_err(pkg_err),
        PreflightError::Serde(e) => err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_manifest",
            &format!("Preflight serialization error: {e}"),
        ),
    }
}

fn map_web_inspect_err(err: WebInspectError) -> Response {
    let msg = fabushi_harness::engine::p0::bounded_diag_snippet(&err.to_string(), 400);
    match err {
        WebInspectError::EmptyUrl
        | WebInspectError::ForbiddenCharacters
        | WebInspectError::UnsupportedScheme { .. }
        | WebInspectError::CredentialsForbidden
        | WebInspectError::NotPublicUrl { .. }
        | WebInspectError::InvalidUrl { .. }
        | WebInspectError::DowngradedToNonHttps { .. }
        | WebInspectError::InvalidGeneratedManifest(_) => {
            err_resp(StatusCode::BAD_REQUEST, "invalid_hosted_url", &msg)
        }
        WebInspectError::Http(_) => {
            err_resp(StatusCode::UNPROCESSABLE_ENTITY, "hosted_url_probe_failed", &msg)
        }
    }
}

fn format_blocker_summary(blockers: &[fabushi_harness::apps::PreflightFinding]) -> String {
    blockers
        .iter()
        .take(3)
        .map(|b| format!("[{}] {}", b.code, b.message))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Submits a dual-track MiniApp (`hostedUrl` website or signed `.fapp` bundle) with its
/// Stage-1 preflight report and Ed25519-signed local Official AI Review attestation.
///
/// The server NEVER blindly trusts the client verdict: it independently verifies the Ed25519
/// attestation, official rubric version/prompt SHA, freshness, score thresholds, deterministic
/// Stage-1 SAST/package/SSRF/live-website probe invariants, deduplication, and rate limits,
/// then either auto-publishes (`published`) or routes high-risk community `.fapp` bundles to
/// `pending_admin_review`.
pub async fn apps_submissions_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let mut raw_val: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                &format!("Invalid SubmitStoreAppRequest JSON: {err}"),
            );
        }
    };
    if let Some(obj) = raw_val.as_object_mut() {
        let is_private = obj
            .get("visibility")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("private"));
        let missing_att = obj.get("reviewAttestation").is_none_or(|v| v.is_null());
        if is_private && missing_att {
            obj.insert(
                "reviewAttestation".to_string(),
                serde_json::json!({
                    "rubricVersion": fabushi_harness::apps::OFFICIAL_REVIEW_RUBRIC_VERSION,
                    "rubricPromptSha256": "",
                    "contentSha256": "",
                    "providerName": "private_exempt",
                    "modelId": "private_exempt",
                    "stage1ReportHash": "",
                    "verdict": {
                        "decision": "approve",
                        "rubricVersion": fabushi_harness::apps::OFFICIAL_REVIEW_RUBRIC_VERSION,
                        "contentSha256": "",
                        "dimensions": {
                            "securityMalware": 100,
                            "privacyPermissions": 100,
                            "contentLegalSafety": 100,
                            "functionalityRenderability": 100,
                            "metadataStoreQuality": 100,
                            "urlWebSafety": 100
                        },
                        "overallScore": 100,
                        "blockingIssues": [],
                        "warnings": [],
                        "summary": "Private submission exempt from public AI review",
                        "fixHints": []
                    },
                    "reviewedAt": chrono::Utc::now().to_rfc3339(),
                    "clientVersion": "private",
                    "publisherPublicKeyHex": "",
                    "attestationSignatureHex": ""
                }),
            );
        }
    }
    let req: SubmitStoreAppRequest = match serde_json::from_value(raw_val) {
        Ok(v) => v,
        Err(err) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                &format!("Invalid SubmitStoreAppRequest JSON: {err}"),
            );
        }
    };

    let is_admin = caller_is_admin(&state, auth.user_id);
    match execute_store_submission(Some(&state), &state.db, auth.user_id, is_admin, req).await {
        Ok(resp) => (StatusCode::CREATED, Json(resp)).into_response(),
        Err(resp) => resp,
    }
}

/// Core server-verified dual-track submission executor shared by HTTP `POST /submissions`
/// and in-process [`crate::cloud_miniapp_studio_bridge::CloudMiniAppStudioBridge`].
pub(crate) async fn execute_store_submission(
    state: Option<&Arc<AppState>>,
    db: &crate::db::ServerDatabase,
    actor_user_id: gpui_telegram_core::types::UserId,
    is_admin: bool,
    req: SubmitStoreAppRequest,
) -> Result<SubmitStoreAppResponse, Response> {
    if req.distribution_kind != req.manifest.distribution_kind {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "distribution_kind_mismatch",
            "Request distributionKind must match manifest.distributionKind",
        ));
    }

    let target_channel = match req
        .channel
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => match raw.parse::<MiniAppReleaseChannel>() {
            Ok(ch) => ch,
            Err(_) => {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_channel",
                    &format!("Unsupported release channel `{raw}` (expected `stable` or `beta`)"),
                ));
            }
        },
        None => MiniAppReleaseChannel::Stable,
    };

    // 1. Namespace & trust tier authorization.
    if !is_admin
        && (req.manifest.id == "com.fabushi" || req.manifest.id.starts_with("com.fabushi."))
    {
        return Err(err_resp(
            StatusCode::FORBIDDEN,
            "reserved_namespace",
            "Only server administrators may submit apps under the reserved `com.fabushi.*` namespace",
        ));
    }
    if req.manifest.trust_tier == AppTrustTier::LocalDev {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_trust_tier",
            "localDev apps cannot be submitted to the Fabushi App Store",
        ));
    }
    if !is_admin && matches!(req.manifest.trust_tier, AppTrustTier::Official | AppTrustTier::Verified)
    {
        return Err(err_resp(
            StatusCode::FORBIDDEN,
            "forbidden_trust_tier",
            "Only administrators may submit official or verified apps; community submissions must use trustTier `community`",
        ));
    }
    let effective_trust_tier = if is_admin {
        req.manifest.trust_tier
    } else {
        AppTrustTier::Community
    };

    // 2. Reject client reports that failed preflight before doing expensive work.
    if !req.preflight_report.passed || !req.preflight_report.blockers.is_empty() {
        return Err(err_resp(
            StatusCode::UNPROCESSABLE_ENTITY,
            "preflight_not_passed",
            "Submission preflight report contains unresolved blockers",
        ));
    }

    // 3. 1:1 serde conversion into authoritative Layer-1 fabushi_harness::apps types & manifest validation.
    let harness_manifest: HarnessManifest = match serde_json::to_value(&req.manifest)
        .and_then(serde_json::from_value)
    {
        Ok(m) => m,
        Err(err) => {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_manifest",
                &format!("Failed to decode manifest into harness schema: {err}"),
            ));
        }
    };
    if let Err(err) = validate_manifest(&harness_manifest) {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_manifest",
            &fabushi_harness::engine::p0::bounded_diag_snippet(&err.to_string(), 400),
        ));
    }

    let harness_attestation: LocalAiReviewAttestation = if req.visibility.is_private() {
        serde_json::to_value(&req.review_attestation)
            .and_then(serde_json::from_value)
            .unwrap_or_else(|_| LocalAiReviewAttestation {
                rubric_version: fabushi_harness::apps::OFFICIAL_REVIEW_RUBRIC_VERSION.to_string(),
                rubric_prompt_sha256: String::new(),
                content_sha256: String::new(),
                provider_name: "private_exempt".to_string(),
                model_id: "private_exempt".to_string(),
                token_usage: Default::default(),
                stage1_report_hash: String::new(),
                verdict: fabushi_harness::apps::ReviewVerdict {
                    decision: ReviewDecision::Approve,
                    rubric_version: fabushi_harness::apps::OFFICIAL_REVIEW_RUBRIC_VERSION
                        .to_string(),
                    content_sha256: String::new(),
                    dimensions: fabushi_harness::apps::ReviewDimensionScores {
                        security_malware: 100,
                        privacy_permissions: 100,
                        content_legal_safety: 100,
                        functionality_renderability: 100,
                        metadata_store_quality: 100,
                        url_web_safety: 100,
                    },
                    overall_score: 100,
                    blocking_issues: Vec::new(),
                    warnings: Vec::new(),
                    summary: "Private submission exempt from public AI review".to_string(),
                    fix_hints: Vec::new(),
                },
                reviewed_at: Utc::now().to_rfc3339(),
                client_version: "private".to_string(),
                publisher_public_key_hex: String::new(),
                attestation_signature_hex: String::new(),
            })
    } else {
        let att: LocalAiReviewAttestation =
            match serde_json::to_value(&req.review_attestation).and_then(serde_json::from_value) {
                Ok(a) => a,
                Err(err) => {
                    return Err(err_resp(
                        StatusCode::BAD_REQUEST,
                        "invalid_review_attestation",
                        &format!("Failed to decode reviewAttestation: {err}"),
                    ));
                }
            };
        if att.verdict.decision != ReviewDecision::Approve {
            return Err(err_resp(
                StatusCode::UNPROCESSABLE_ENTITY,
                "review_not_approved",
                &format!(
                    "Submission requires an approved official AI review verdict (got `{}`)",
                    att.verdict.decision.as_str()
                ),
            ));
        }
        if !req.preflight_report.report_hash.trim().is_empty()
            && !ct_eq_hex_str(&req.preflight_report.report_hash, &att.stage1_report_hash)
        {
            return Err(err_resp(
                StatusCode::UNPROCESSABLE_ENTITY,
                "preflight_hash_mismatch",
                "preflightReport.reportHash does not match signed attestation stage1ReportHash",
            ));
        }
        att
    };

    // 4. Daily per-user rate limit (5 new apps/day, 20 updates/day; admins exempt).
    if !is_admin {
        let since_rfc3339 = (Utc::now() - Duration::hours(24)).to_rfc3339();
        let counts = db
            .count_user_submissions_since(actor_user_id.0 as i64, &since_rfc3339)
            .map_err(map_store_err)?;
        let is_existing_app = db
            .fapp_app_exists(&harness_manifest.id)
            .map_err(map_store_err)?;
        if !is_existing_app && counts.new_apps >= MAX_DAILY_NEW_APP_SUBMISSIONS {
            return Err(err_resp(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_exceeded",
                &format!(
                    "Daily limit of {MAX_DAILY_NEW_APP_SUBMISSIONS} new app submissions per 24h reached"
                ),
            ));
        }
        if is_existing_app && counts.updates >= MAX_DAILY_UPDATE_SUBMISSIONS {
            return Err(err_resp(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_exceeded",
                &format!(
                    "Daily limit of {MAX_DAILY_UPDATE_SUBMISSIONS} app version updates per 24h reached"
                ),
            ));
        }
    }

    // 5. Independent track-specific deterministic verification, domain ownership gate & attestation check.
    let gate_now_ms = Utc::now().timestamp_millis();
    let mut canonical_host_opt: Option<String> = None;
    let mut verified_domain_opt: Option<crate::db::fapp_domain_verify_store::VerifiedDomainRow> =
        None;
    let (
        mut stored_manifest,
        package_bytes,
        expected_content_sha256,
        launch_url_opt,
        canonical_origin_opt,
    ) = match req.distribution_kind {
        AppDistributionKind::FappBundle => {
            let Some(b64_raw) = req
                .fapp_package_base64
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "missing_fapp_package",
                    "fappBundle submission requires non-empty `fappPackageBase64`",
                ));
            };
            if b64_raw.len() > MAX_BASE64_FAPP_LEN {
                return Err(err_resp(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "archive_too_large",
                    &format!(
                        "Encoded .fapp submission exceeds limit of {MAX_FAPP_COMPRESSED_BYTES} raw bytes"
                    ),
                ));
            }
            let fapp_bytes = base64::engine::general_purpose::STANDARD
                .decode(b64_raw)
                .map_err(|err| {
                    err_resp(
                        StatusCode::BAD_REQUEST,
                        "invalid_base64",
                        &format!("Invalid base64 in `fappPackageBase64`: {err}"),
                    )
                })?;
            if fapp_bytes.is_empty() {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "empty_package",
                    "Decoded `.fapp` archive cannot be empty",
                ));
            }
            if fapp_bytes.len() > MAX_FAPP_COMPRESSED_BYTES {
                return Err(err_resp(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "archive_too_large",
                    &format!(
                        "Decoded `.fapp` archive ({} bytes) exceeds limit of {MAX_FAPP_COMPRESSED_BYTES} bytes",
                        fapp_bytes.len()
                    ),
                ));
            }

            let expected_sha = sha256_hex(&fapp_bytes);
            if req.visibility.is_public() {
                if let Err(err) = verify_review_attestation(
                    &harness_attestation,
                    &expected_sha,
                    Some(OFFICIAL_REVIEW_MAX_ATTESTATION_AGE_SECS),
                ) {
                    return Err(err_resp(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "invalid_review_attestation",
                        &fabushi_harness::engine::p0::bounded_diag_snippet(&err.to_string(), 400),
                    ));
                }
            }

            let policy = build_publish_verification_policy(is_admin);
            if matches!(
                effective_trust_tier,
                AppTrustTier::Official | AppTrustTier::Verified
            ) {
                let verified =
                    inspect_and_verify_fapp(&fapp_bytes, &policy).map_err(map_package_err)?;
                if !is_admin || verified.verified_key_id.is_none() {
                    return Err(err_resp(
                        StatusCode::FORBIDDEN,
                        "untrusted_publisher_key",
                        "Official and verified packages must be signed by a pinned trusted publisher key",
                    ));
                }
            }

            let analysis =
                run_preflight_fapp(&fapp_bytes, &policy).map_err(map_preflight_err)?;
            if !analysis.report.passed || !analysis.report.blockers.is_empty() {
                return Err(err_resp(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "preflight_blocked",
                    &format!(
                        "Server-side preflight rejected `.fapp` archive: {}",
                        format_blocker_summary(&analysis.report.blockers)
                    ),
                ));
            }

            if analysis.manifest.distribution_kind != HarnessDistributionKind::FappBundle {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "distribution_kind_mismatch",
                    "Verified `.fapp` archive manifest must declare distributionKind `fappBundle`",
                ));
            }
            if analysis.manifest.id != harness_manifest.id
                || analysis.manifest.version != harness_manifest.version
                || analysis.manifest.slug != harness_manifest.slug
                || analysis.manifest.trust_tier != harness_manifest.trust_tier
            {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "manifest_archive_mismatch",
                    "Request manifest (id, slug, version, trustTier) does not match signed `.fapp` archive manifest",
                ));
            }

            let mut canonical_manifest = analysis.manifest;
            if canonical_manifest.listing.is_none() {
                canonical_manifest.listing = harness_manifest.listing.clone();
            }
            (canonical_manifest, fapp_bytes, expected_sha, None, None)
        }
        AppDistributionKind::HostedUrl => {
            if req
                .fapp_package_base64
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "unexpected_fapp_package",
                    "hostedUrl submissions must not include `fappPackageBase64`",
                ));
            }
            let Some(ref hosted_web) = harness_manifest.hosted_web else {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "missing_hosted_web",
                    "hostedUrl submissions require `manifest.hostedWeb`",
                ));
            };
            if hosted_web.ownership_mode == HarnessOwnershipMode::ThirdPartyDirectory
                && (hosted_web.bridge_injection != HarnessBridgeMode::None
                    || !harness_manifest.capabilities.required.is_empty()
                    || !harness_manifest.capabilities.optional.is_empty())
            {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "third_party_policy_violation",
                    "thirdPartyDirectory hostedUrl apps must use bridgeInjection `none` and declare zero capabilities",
                ));
            }
            let normalized =
                normalize_public_https_url(&hosted_web.launch_url).map_err(map_web_inspect_err)?;
            if !normalized
                .canonical_origin
                .eq_ignore_ascii_case(&hosted_web.canonical_origin)
            {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "canonical_origin_mismatch",
                    "manifest.hostedWeb.canonicalOrigin must match normalized launchUrl origin",
                ));
            }
            let canonical_host = canonicalize_verifiable_domain(&hosted_web.launch_url).map_err(
                |err| err_resp(StatusCode::BAD_REQUEST, "invalid_domain", &err.to_string()),
            )?;

            // Enforce cryptographic domain ownership verification & anti-squatting BEFORE
            // issuing any outbound network inspection calls (bypassed for Private self-only submissions).
            let actor_uid = actor_user_id.0 as i64;
            if req.visibility.is_public() {
                if let Some(existing_claim) = db
                    .get_verified_domain_by_host(&canonical_host)
                    .map_err(map_store_err)?
                {
                    if existing_claim.is_active_at(gate_now_ms)
                        && existing_claim.owner_user_id != actor_uid
                        && !is_admin
                    {
                        return Err(err_resp(
                            StatusCode::CONFLICT,
                            "domain_owned_by_another_publisher",
                            &format!(
                                "Domain `{canonical_host}` is already cryptographically verified by another publisher. If you control `{canonical_host}`, complete a fresh domain challenge and submit an ownership dispute."
                            ),
                        ));
                    }
                }
            }
            let user_verified = db
                .get_verified_domain_for_user(actor_uid, &canonical_host)
                .map_err(map_store_err)?;
            let pre_gate = evaluate_submission_gate(&SubmissionGateInput {
                distribution_kind: HarnessDistributionKind::HostedUrl,
                visibility: req.visibility,
                is_admin,
                canonical_host: Some(canonical_host.clone()),
                verified_domain_host: user_verified.as_ref().map(|v| v.normalized_host.clone()),
                domain_verified_at_ms: user_verified.as_ref().and_then(|v| v.verified_at_ms()),
                reverify_due_at_ms: user_verified.as_ref().and_then(|v| v.reverify_due_at_ms()),
                now_ms: gate_now_ms,
                ai_review_passed: true,
                has_high_risk_capabilities: false,
            });
            match pre_gate {
                Ok(_) => {}
                Err(SubmissionGateError::DomainOwnershipUnverified { host }) => {
                    return Err(err_resp(
                        StatusCode::FORBIDDEN,
                        "domain_ownership_unverified",
                        &format!(
                            "Public Fabushi App Store listing requires cryptographic domain ownership verification for `{host}`. Verify ownership via `/.well-known/fabushi-site-verification.txt`, DNS TXT `_fabushi-verify.{host}`, or HTML `<meta>`, or save as Private (Only Me) instead."
                        ),
                    ));
                }
                Err(SubmissionGateError::DomainVerificationExpired { host }) => {
                    return Err(err_resp(
                        StatusCode::FORBIDDEN,
                        "domain_verification_expired",
                        &format!(
                            "Domain ownership verification for `{host}` has expired; please re-verify ownership before submitting."
                        ),
                    ));
                }
                Err(other) => {
                    return Err(err_resp(
                        StatusCode::BAD_REQUEST,
                        "invalid_domain",
                        &other.to_string(),
                    ));
                }
            }

            let expected_sha = compute_hosted_url_content_sha256(&harness_manifest);
            if req.visibility.is_public() {
                if let Err(err) = verify_review_attestation(
                    &harness_attestation,
                    &expected_sha,
                    Some(OFFICIAL_REVIEW_MAX_ATTESTATION_AGE_SECS),
                ) {
                    return Err(err_resp(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "invalid_review_attestation",
                        &fabushi_harness::engine::p0::bounded_diag_snippet(&err.to_string(), 400),
                    ));
                }
            }

            // Pre-check canonical-origin deduplication before issuing an outbound HTTP probe (public only).
            if req.visibility.is_public() {
                let existing_by_origin = db
                    .find_published_hosted_app_by_origin(&hosted_web.canonical_origin)
                    .map_err(map_store_err)?;
                if let Some(existing) = existing_by_origin {
                    if existing.app_id != harness_manifest.id
                        || (existing.publisher_user_id != actor_uid && !is_admin)
                    {
                        return Err(err_resp(
                            StatusCode::CONFLICT,
                            "duplicate_hosted_origin",
                            &format!(
                                "Website origin `{}` is already listed in the Fabushi App Store as `{}`",
                                hosted_web.canonical_origin, existing.app_id
                            ),
                        ));
                    }
                }
            }

            // Independent live server-side HTTPS/SSRF/redirect inspection.
            let live_inspection = probe_hosted_website_live(&hosted_web.launch_url)
                .await
                .map_err(map_web_inspect_err)?;

            let origin_matches = live_inspection
                .final_origin
                .eq_ignore_ascii_case(&hosted_web.canonical_origin)
                || (hosted_web
                    .allowed_nav_origins
                    .iter()
                    .any(|o| o.eq_ignore_ascii_case(&live_inspection.final_origin))
                    && is_apex_www_counterpart(
                        &hosted_web.canonical_origin,
                        &live_inspection.final_origin,
                    ));
            if !origin_matches {
                return Err(err_resp(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "redirect_cloaking_blocked",
                    &format!(
                        "Live inspection resolved to origin `{}` which does not match declared canonicalOrigin `{}`",
                        live_inspection.final_origin, hosted_web.canonical_origin
                    ),
                ));
            }

            // Also verify resolved final_origin does not collide with an existing public listing.
            if req.visibility.is_public()
                && !live_inspection
                    .final_origin
                    .eq_ignore_ascii_case(&hosted_web.canonical_origin)
            {
                let existing_final = db
                    .find_published_hosted_app_by_origin(&live_inspection.final_origin)
                    .map_err(map_store_err)?;
                if let Some(existing) = existing_final {
                    if existing.app_id != harness_manifest.id
                        || (existing.publisher_user_id != actor_uid && !is_admin)
                    {
                        return Err(err_resp(
                            StatusCode::CONFLICT,
                            "duplicate_hosted_origin",
                            &format!(
                                "Resolved website origin `{}` is already listed in the Fabushi App Store as `{}`",
                                live_inspection.final_origin, existing.app_id
                            ),
                        ));
                    }
                }
            }

            let analysis = run_preflight_hosted_url(&harness_manifest, Some(&live_inspection))
                .map_err(map_preflight_err)?;
            if !analysis.report.passed || !analysis.report.blockers.is_empty() {
                return Err(err_resp(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "preflight_blocked",
                    &format!(
                        "Server-side hostedUrl preflight rejected submission: {}",
                        format_blocker_summary(&analysis.report.blockers)
                    ),
                ));
            }

            let launch_url = hosted_web.launch_url.trim().to_string();
            let canonical_origin = hosted_web.canonical_origin.trim().to_ascii_lowercase();
            let mut persisted_manifest = harness_manifest;
            if user_verified
                .as_ref()
                .is_some_and(|v| v.is_active_at(gate_now_ms))
            {
                if let Some(ref mut hw) = persisted_manifest.hosted_web {
                    hw.ownership_mode = HarnessOwnershipMode::VerifiedDomainOwner;
                }
            }
            canonical_host_opt = Some(canonical_host);
            verified_domain_opt = user_verified;
            (
                persisted_manifest,
                Vec::new(),
                expected_sha,
                Some(launch_url),
                Some(canonical_origin),
            )
        }
    };

    // 6. Server-authoritative official AI moderation (zero human review queue):
    // - Private visibility bypasses public AI review with zero quota cost.
    // - Public non-admin submissions MUST pass the server-side specialized MiniApp/Game AI reviewer
    //   billed to the publisher's official subscription/Credits quota, and auto-publish immediately.
    let mut server_ai_passed = is_admin || req.visibility.is_private();
    let mut mod_status_str = if req.visibility.is_private() {
        "private_exempt".to_string()
    } else {
        "approved".to_string()
    };
    let mut mod_summary_opt: Option<String> = req
        .visibility
        .is_private()
        .then(|| "仅自己可见内容免审核，不进入公开商店。".to_string());
    let mut mod_model_opt: Option<String> = None;
    let mut mod_sha_opt: Option<String> = Some(expected_content_sha256.clone());

    if req.visibility.is_public() && !is_admin {
        let domain = if stored_manifest.category.eq_ignore_ascii_case("game") {
            gpui_telegram_proto::ModerationContentDomain::Game
        } else {
            gpui_telegram_proto::ModerationContentDomain::MiniApp
        };
        let manifest_for_review = serde_json::to_string(&stored_manifest).unwrap_or_default();
        let manifest_snippet: String = manifest_for_review.chars().take(16_000).collect();
        let mut artifacts = vec![fabushi_harness::moderation::ModerationArtifactField {
            name: "manifest.json".to_string(),
            content: manifest_snippet,
        }];
        artifacts.extend(crate::routes::moderation::extract_fapp_archive_code_artifacts(
            &package_bytes,
        ));
        let mut urls = Vec::new();
        if let Some(ref lu) = launch_url_opt {
            urls.push(lu.clone());
        }
        if let Some(ref co) = canonical_origin_opt {
            if !urls.contains(co) {
                urls.push(co.clone());
            }
        }
        let submission = fabushi_harness::moderation::ModerationSubmission {
            domain,
            target_id: stored_manifest.id.clone(),
            visibility: gpui_telegram_proto::ContentVisibility::Public,
            author_user_id: Some(actor_user_id.0 as i64),
            title: stored_manifest.name.clone(),
            summary_or_body: stored_manifest.description.clone(),
            urls,
            artifacts,
            metadata_json: Some(serde_json::json!({
                "app_id": stored_manifest.id,
                "version": stored_manifest.version,
                "category": stored_manifest.category,
                "distribution_kind": req.distribution_kind.as_str(),
            })),
        };
        let Some(app_state) = state else {
            return Err(err_resp(
                StatusCode::SERVICE_UNAVAILABLE,
                "moderation_service_unavailable",
                "Server-side official AI moderation service is unavailable; public publishing is fail-closed",
            ));
        };
        let mod_outcome = crate::routes::moderation::moderate_public_content(
            app_state,
            actor_user_id,
            &submission,
        )
        .await?;
        let v = mod_outcome.verdict();
        server_ai_passed = v.outcome.allows_publish();
        mod_status_str = v.outcome.as_str().to_string();
        mod_summary_opt = Some(mod_outcome.summary_text());
        mod_model_opt = Some(v.model_id.clone());
        mod_sha_opt = Some(v.content_sha256.clone());
    }

    let has_high_risk_cap = stored_manifest
        .capabilities
        .required
        .iter()
        .chain(stored_manifest.capabilities.optional.iter())
        .any(|cap| HIGH_RISK_COMMUNITY_CAPABILITIES.contains(&cap.as_str()));
    let harness_dist_kind = match req.distribution_kind {
        AppDistributionKind::FappBundle => HarnessDistributionKind::FappBundle,
        AppDistributionKind::HostedUrl => HarnessDistributionKind::HostedUrl,
    };
    let gate_outcome = evaluate_submission_gate(&SubmissionGateInput {
        distribution_kind: harness_dist_kind,
        visibility: req.visibility,
        is_admin,
        canonical_host: canonical_host_opt.clone(),
        verified_domain_host: verified_domain_opt
            .as_ref()
            .map(|v| v.normalized_host.clone()),
        domain_verified_at_ms: verified_domain_opt
            .as_ref()
            .and_then(|v| v.verified_at_ms()),
        reverify_due_at_ms: verified_domain_opt
            .as_ref()
            .and_then(|v| v.reverify_due_at_ms()),
        now_ms: gate_now_ms,
        ai_review_passed: server_ai_passed,
        has_high_risk_capabilities: has_high_risk_cap,
    })
    .map_err(|err| match err {
        SubmissionGateError::DomainOwnershipUnverified { .. } => err_resp(
            StatusCode::FORBIDDEN,
            "domain_ownership_unverified",
            &err.to_string(),
        ),
        SubmissionGateError::DomainVerificationExpired { .. } => err_resp(
            StatusCode::FORBIDDEN,
            "domain_verification_expired",
            &err.to_string(),
        ),
        SubmissionGateError::AiModerationRequired => err_resp(
            StatusCode::UNPROCESSABLE_ENTITY,
            "moderation_rejected",
            &err.to_string(),
        ),
        other => err_resp(StatusCode::BAD_REQUEST, "invalid_domain", &other.to_string()),
    })?;
    let outcome_status = gate_outcome.status;

    // 7. Normalize canonical category (preserving ADHOC_WEBAPP_CATEGORY sentinel), stamp verified
    // review badge onto listing metadata, and serialize persisted records.
    stored_manifest.category = normalize_catalog_category(&stored_manifest.category);
    let listing = stored_manifest
        .listing
        .get_or_insert_with(HarnessStoreListingSpec::default);
    listing.source_track = proto_to_harness_source_track(req.source_track);
    listing.review_badge = Some(HarnessReviewBadgeSpec {
        rubric_version: harness_attestation.rubric_version.clone(),
        overall_score: harness_attestation.verdict.overall_score,
        reviewed_at: harness_attestation.reviewed_at.clone(),
        reviewer_model: mod_model_opt
            .clone()
            .unwrap_or_else(|| harness_attestation.model_id.clone()),
    });

    let manifest_json = serde_json::to_string(&stored_manifest).map_err(|err| {
        err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "serialization_error",
            &format!("Failed to serialize verified manifest: {err}"),
        )
    })?;
    let attestation_json = serde_json::to_string(&harness_attestation).map_err(|err| {
        err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "serialization_error",
            &format!("Failed to serialize review attestation: {err}"),
        )
    })?;
    let verdict_json = serde_json::to_string(&harness_attestation.verdict).map_err(|err| {
        err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "serialization_error",
            &format!("Failed to serialize review verdict: {err}"),
        )
    })?;

    if stored_manifest.id == FLAGSHIP_APP_ID {
        let _ = db.seed_flagship_fapp_if_absent();
    }

    let now = Utc::now();
    let now_ms = now.timestamp_millis();
    let now_rfc3339 = now.to_rfc3339();

    let verified_domain_host = gate_outcome
        .domain_verified
        .then(|| {
            verified_domain_opt
                .as_ref()
                .map(|v| v.normalized_host.as_str())
        })
        .flatten();
    let domain_verified_at = gate_outcome
        .domain_verified
        .then(|| verified_domain_opt.as_ref().map(|v| v.verified_at.as_str()))
        .flatten();
    let domain_verification_method = gate_outcome
        .domain_verified
        .then(|| verified_domain_opt.as_ref().map(|v| v.method.as_str()))
        .flatten();
    let reverify_due_at = gate_outcome
        .domain_verified
        .then(|| {
            verified_domain_opt
                .as_ref()
                .map(|v| v.reverify_due_at.as_str())
        })
        .flatten();

    let new_sub = NewStoreSubmission {
        app_id: &stored_manifest.id,
        version: &stored_manifest.version,
        slug: &stored_manifest.slug,
        title: &stored_manifest.name,
        description: &stored_manifest.description,
        category: &stored_manifest.category,
        trust_tier: effective_trust_tier,
        sha256: &expected_content_sha256,
        manifest_json: &manifest_json,
        package_bytes: &package_bytes,
        publisher_user_id: actor_user_id.0 as i64,
        published_at_ms: now_ms,
        distribution_kind: req.distribution_kind,
        launch_url: launch_url_opt.as_deref(),
        canonical_origin: canonical_origin_opt.as_deref(),
        status: outcome_status,
        source_track: req.source_track,
        review_attestation_json: &attestation_json,
        review_score: harness_attestation.verdict.overall_score,
        rubric_version: &harness_attestation.rubric_version,
        updated_at: &now_rfc3339,
        domain_verified: gate_outcome.domain_verified,
        verified_domain_host,
        domain_verified_at,
        domain_verification_method,
        reverify_due_at,
        visibility: req.visibility,
        moderation_status: &mod_status_str,
        moderation_summary: mod_summary_opt.as_deref(),
        moderation_model: mod_model_opt.as_deref(),
        moderation_sha256: mod_sha_opt.as_deref(),
    };

    let meta = db
        .upsert_submission_package(&new_sub, is_admin)
        .map_err(map_store_err)?;
    bump_fapp_catalog_mutation_epoch();

    let audit = NewReviewAudit {
        app_id: &meta.app_id,
        version: &meta.version,
        publisher_user_id: actor_user_id.0 as i64,
        distribution_kind: meta.distribution_kind,
        content_sha256: &expected_content_sha256,
        rubric_version: &harness_attestation.rubric_version,
        rubric_prompt_sha256: &harness_attestation.rubric_prompt_sha256,
        provider_name: &harness_attestation.provider_name,
        model_id: mod_model_opt
            .as_deref()
            .unwrap_or(&harness_attestation.model_id),
        overall_score: harness_attestation.verdict.overall_score,
        decision: harness_attestation.verdict.decision.as_str(),
        verdict_json: &verdict_json,
        attestation_json: &attestation_json,
        server_outcome: outcome_status,
        created_at: &now_rfc3339,
    };
    let audit_id = db.insert_review_audit(&audit).map_err(map_store_err)?;

    let mod_details = serde_json::json!({
        "reviewAuditId": audit_id,
        "aiAdvisoryScore": harness_attestation.verdict.overall_score,
        "aiAdvisoryOnly": gate_outcome.ai_advisory_only,
        "domainVerified": gate_outcome.domain_verified,
        "distributionKind": meta.distribution_kind.as_str(),
        "targetChannel": target_channel.as_str(),
        "visibility": req.visibility.as_str(),
    })
    .to_string();
    let _ = db.insert_moderation_audit(&NewModerationAuditEntry {
        app_id: &meta.app_id,
        version: Some(&meta.version),
        normalized_host: verified_domain_host.or(canonical_host_opt.as_deref()),
        actor_user_id: actor_user_id.0 as i64,
        actor_role: if is_admin { "admin" } else { "publisher" },
        action: if req.visibility.is_private() {
            "private_submit_publish"
        } else if is_admin {
            "admin_submit_publish"
        } else {
            "ai_approved_submit_publish"
        },
        from_status: None,
        to_status: Some(outcome_status),
        reason_codes: &[],
        notes: Some(&gate_outcome.reason),
        details_json: Some(&mod_details),
        created_at: &now_rfc3339,
    });

    db.record_submission_in_repo_and_channel(
        &meta.app_id,
        &meta.version,
        &meta.slug,
        actor_user_id.0 as i64,
        meta.distribution_kind,
        &meta.status,
        target_channel,
        &package_bytes,
        req.source_rev_id.as_deref(),
    )
    .map_err(map_store_err)?;

    let message = if req.visibility.is_private() {
        "Private submission saved for owner-only access without public AI moderation".to_string()
    } else if target_channel == MiniAppReleaseChannel::Beta {
        "Official AI moderation approved; published to the Fabushi App Store (beta channel)"
            .to_string()
    } else {
        "Official AI moderation approved; automatically published to the Fabushi App Store"
            .to_string()
    };

    Ok(SubmitStoreAppResponse {
        deep_link: format!("fabushi://apps/{}", meta.slug),
        app_id: meta.app_id,
        slug: meta.slug,
        version: meta.version,
        distribution_kind: meta.distribution_kind,
        status: meta.status,
        trust_tier: meta.trust_tier,
        content_sha256: expected_content_sha256,
        review_score: harness_attestation.verdict.overall_score,
        rubric_version: harness_attestation.rubric_version,
        audit_id,
        published_at: now_rfc3339,
        message,
    })
}

// ---------------------------------------------------------------------------
// 11. GET /api/v1/fabushi/apps/submissions/mine (AuthBearer)
// ---------------------------------------------------------------------------

pub async fn apps_submissions_mine(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
) -> Response {
    match state.db.list_submissions_by_publisher(auth.user_id.0 as i64) {
        Ok(items) => (StatusCode::OK, Json(MyAppSubmissionsResponse { items })).into_response(),
        Err(err) => map_store_err(err),
    }
}

// ---------------------------------------------------------------------------
// 12. POST /api/v1/fabushi/apps/{app_id}/unpublish (AuthBearer)
// ---------------------------------------------------------------------------

pub async fn apps_submission_unpublish(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
    body: Bytes,
) -> Response {
    if !is_valid_app_id(&app_id) {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_app_id",
            &format!("Invalid reverse-DNS app_id `{app_id}`"),
        );
    }
    let req: ManageSubmissionStatusRequest = if body.is_empty() {
        ManageSubmissionStatusRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(err) => {
                return err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_json",
                    &format!("Invalid ManageSubmissionStatusRequest JSON: {err}"),
                );
            }
        }
    };

    let is_admin = caller_is_admin(&state, auth.user_id);
    let updated = match state.db.set_app_status(
        &app_id,
        auth.user_id.0 as i64,
        is_admin,
        APP_STATUS_UNPUBLISHED,
    ) {
        Ok(m) => m,
        Err(err) => return map_store_err(err),
    };
    bump_fapp_catalog_mutation_epoch();

    let message = match req.reason.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(reason) => format!("App `{}` unpublished ({reason})", updated.app_id),
        None => format!("App `{}` unpublished from the Fabushi App Store", updated.app_id),
    };
    let resp = ManageSubmissionStatusResponse {
        app_id: updated.app_id,
        status: updated.status,
        message,
    };
    (StatusCode::OK, Json(resp)).into_response()
}

// ---------------------------------------------------------------------------
// 13. POST /api/v1/fabushi/apps/{app_id}/republish (AuthBearer)
// ---------------------------------------------------------------------------

pub async fn apps_submission_republish(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
    body: Bytes,
) -> Response {
    if !is_valid_app_id(&app_id) {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_app_id",
            &format!("Invalid reverse-DNS app_id `{app_id}`"),
        );
    }
    if !body.is_empty() {
        if let Err(err) = serde_json::from_slice::<ManageSubmissionStatusRequest>(&body) {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                &format!("Invalid ManageSubmissionStatusRequest JSON: {err}"),
            );
        }
    }

    let is_admin = caller_is_admin(&state, auth.user_id);
    if !is_admin {
        let versions = match state.db.list_fapp_package_versions_meta(&app_id) {
            Ok(v) => v,
            Err(err) => return map_store_err(err),
        };
        let Some(latest) = versions.first() else {
            return err_resp(
                StatusCode::NOT_FOUND,
                "not_found",
                &format!("App `{app_id}` not found"),
            );
        };
        if latest.publisher_user_id != auth.user_id.0 as i64 {
            return err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                "Only the app publisher or an administrator may republish this app",
            );
        }
        if matches!(
            latest.status.as_str(),
            APP_STATUS_SUSPENDED | APP_STATUS_REVOKED | APP_STATUS_QUARANTINED
        ) {
            return err_resp(
                StatusCode::FORBIDDEN,
                "forbidden",
                &format!(
                    "App `{app_id}` is `{}` and cannot be republished without addressing the violation",
                    latest.status
                ),
            );
        }
        let target = match state.db.load_domain_moderation_target(
            gpui_telegram_proto::ModerationContentDomain::MiniApp,
            &app_id,
        ) {
            Ok(Some(t)) => t,
            Ok(None) => {
                return err_resp(
                    StatusCode::NOT_FOUND,
                    "not_found",
                    &format!("Moderation target for app `{app_id}` not found"),
                );
            }
            Err(err) => {
                return err_resp(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "database_error",
                    &err.to_string(),
                );
            }
        };
        if target.visibility.is_public() {
            let mut sub = target.submission;
            sub.visibility = gpui_telegram_proto::ContentVisibility::Public;
            if let Err(resp) =
                crate::routes::moderation::moderate_public_content(&state, auth.user_id, &sub)
                    .await
            {
                return resp;
            }
        }
    }
    let updated = match state.db.set_app_status(
        &app_id,
        auth.user_id.0 as i64,
        is_admin,
        APP_STATUS_PUBLISHED,
    ) {
        Ok(m) => m,
        Err(err) => return map_store_err(err),
    };
    bump_fapp_catalog_mutation_epoch();

    let resp = ManageSubmissionStatusResponse {
        message: format!(
            "Official AI moderation approved; app `{}` republished to the Fabushi App Store",
            updated.app_id
        ),
        app_id: updated.app_id,
        status: updated.status,
    };
    (StatusCode::OK, Json(resp)).into_response()
}

// ---------------------------------------------------------------------------
// 14. POST /api/v1/fabushi/apps/{app_id}/report (AuthBearer)
// ---------------------------------------------------------------------------

pub async fn apps_submission_report(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(app_id): Path<String>,
    body: Bytes,
) -> Response {
    if !is_valid_app_id(&app_id) {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_app_id",
            &format!("Invalid reverse-DNS app_id `{app_id}`"),
        );
    }
    let req: ReportAppRequest = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                &format!("Invalid ReportAppRequest JSON: {err}"),
            );
        }
    };

    // Route through unified reporter-quota AI moderation & automatic takedown when live
    // moderation, hosted upstream pool, or test moderation override is active.
    if state.config.enforces_live_moderation()
        || fabushi_subscription::routing::HostedRoutingPool::from_env().is_ready()
        || crate::routes::moderation::has_test_moderation_override()
    {
        let category = gpui_telegram_proto::ReportReasonCategory::parse(&req.reason)
            .unwrap_or(gpui_telegram_proto::ReportReasonCategory::Other);
        let detail = req
            .detail
            .clone()
            .filter(|d| !d.trim().is_empty())
            .unwrap_or_else(|| req.reason.clone());
        let unified_req = gpui_telegram_proto::SubmitContentReportRequest {
            domain: gpui_telegram_proto::ModerationContentDomain::MiniApp,
            target_id: app_id.clone(),
            reason_category: category,
            reason_detail: detail,
            evidence_urls: Vec::new(),
        };
        return match crate::routes::moderation::execute_content_report(
            &state,
            auth.user_id,
            &unified_req,
        )
        .await
        {
            Ok(report_resp) => {
                let resp = ReportAppResponse {
                    app_id,
                    reported: true,
                    quarantined: report_resp.takedown_applied,
                    report_count: 1,
                    message: report_resp.message_zh,
                };
                (StatusCode::OK, Json(resp)).into_response()
            }
            Err(resp) => resp,
        };
    }

    let outcome = match state.db.insert_abuse_report(
        &app_id,
        auth.user_id.0 as i64,
        &req.reason,
        req.detail.as_deref(),
    ) {
        Ok(o) => o,
        Err(err) => return map_store_err(err),
    };
    if outcome.quarantined {
        bump_fapp_catalog_mutation_epoch();
    }

    let message = if outcome.quarantined {
        format!(
            "Abuse report recorded ({} distinct reporters); app `{app_id}` has been automatically quarantined",
            outcome.report_count
        )
    } else if outcome.already_reported {
        format!(
            "Your existing abuse report for `{app_id}` was updated ({} distinct reporters)",
            outcome.report_count
        )
    } else {
        format!(
            "Abuse report recorded for `{app_id}` ({} distinct reporters)",
            outcome.report_count
        )
    };

    let resp = ReportAppResponse {
        app_id,
        reported: true,
        quarantined: outcome.quarantined,
        report_count: outcome.report_count,
        message,
    };
    (StatusCode::OK, Json(resp)).into_response()
}

#[cfg(test)]
#[path = "fapp_apps_submissions_tests.rs"]
mod submissions_tests;

#[cfg(test)]
mod category_tests {
    use super::*;

    #[test]
    fn normalize_catalog_category_unifies_game_aliases_and_preserves_adhoc_sentinel() {
        for raw in ["game", "Games", "GAMING", "arcade", "puzzle", "游戏", "小游戏"] {
            assert_eq!(
                normalize_catalog_category(raw),
                "game",
                "expected `{raw}` to normalize to `game`"
            );
            assert!(miniapp_category_matches_filter(raw, "game"));
            assert!(miniapp_category_matches_filter(raw, "游戏"));
            assert!(miniapp_category_matches_filter("game", raw));
        }
        assert_eq!(
            normalize_catalog_category(ADHOC_WEBAPP_CATEGORY),
            ADHOC_WEBAPP_CATEGORY
        );
        assert!(!miniapp_category_matches_filter("productivity", "game"));
        assert!(miniapp_category_matches_filter("productivity", "all"));
        assert!(miniapp_category_matches_filter("productivity", "全部"));
    }
}
