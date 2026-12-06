//! Canonical HTTP routes for the Fabushi Installable Mini-App (`.fapp`) ecosystem:
//! - `GET  /api/v1/fabushi/apps/catalog`
//! - `GET  /api/v1/fabushi/apps/catalog/{app_id}`
//! - `GET  /api/v1/fabushi/apps/packages/{app_id}/{version_fapp}`
//! - `POST /api/v1/fabushi/apps/packages` (AuthBearer)
//! - `GET  /api/v1/fabushi/apps/installed` (AuthBearer)
//! - `PUT  /api/v1/fabushi/apps/installed` (AuthBearer)
//! - `DELETE /api/v1/fabushi/apps/installed/{app_id}` (AuthBearer)
//! - `GET  /api/v1/fabushi/apps/{app_id}/sync?sinceRev=<u64>` (AuthBearer)
//! - `POST /api/v1/fabushi/apps/{app_id}/sync` (AuthBearer)

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Json, Response},
    routing::{delete, get, post},
};
use chrono::Utc;
use fabushi_harness::apps::{
    FappVerificationPolicy, MAX_FAPP_COMPRESSED_BYTES, PackageError, SemVer,
    inspect_and_verify_fapp, is_valid_app_id, sha256_hex, verify_bytes_sha256_ct,
    verifying_key_from_hex,
};
use fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID;
use gpui_telegram_proto::miniapp_package_contracts::{
    AppCatalogItemDto, AppCatalogResponse, AppCatalogVersionSummary, AppPlatform,
    AppSyncDeltaBatch, AppTrustTier, FABUSHI_FAPP_MIME_TYPE, FABUSHI_HOST_API_VERSION,
    FabushiAppManifestV1, PublishAppPackageResponse, UpsertInstalledAppsRequest,
};
use serde::Deserialize;

use crate::db::fapp_store::{
    FappPackageMeta, FappStoreError, NewFappPackage, ms_to_rfc3339, parse_trust_tier,
};
use crate::routes::err_resp;
use crate::routes::hermes::caller_is_admin;
use crate::server::{AppState, AuthBearer};

/// Response header exposing the lowercase hex SHA-256 digest of a `.fapp` archive.
pub const HEADER_FABUSHI_PACKAGE_SHA256: &str = "x-fabushi-package-sha256";
const MAX_SYNC_BODY_BYTES: usize = 8 * 1024 * 1024;
const IMMUTABLE_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";
const CATALOG_CACHE_CONTROL: &str = "public, max-age=60";

/// Query filters accepted by `GET /api/v1/fabushi/apps/catalog`.
#[derive(Debug, Default, Deserialize)]
pub struct AppsCatalogQuery {
    pub q: Option<String>,
    pub category: Option<String>,
    pub platform: Option<String>,
    #[serde(alias = "trustTier", alias = "trust_tier")]
    pub trust_tier: Option<String>,
}

/// Query parameters accepted by `GET /api/v1/fabushi/apps/{app_id}/sync`.
#[derive(Debug, Default, Deserialize)]
pub struct AppSyncPullQuery {
    #[serde(default, alias = "sinceRev", alias = "since_rev")]
    pub since_rev: u64,
}

/// Builds the Axum router mounting all 9 canonical `/api/v1/fabushi/apps/*` routes.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/fabushi/apps/catalog", get(apps_catalog_list))
        .route(
            "/api/v1/fabushi/apps/catalog/{app_id}",
            get(apps_catalog_get),
        )
        .route(
            "/api/v1/fabushi/apps/packages",
            post(apps_packages_publish).layer(DefaultBodyLimit::max(MAX_FAPP_COMPRESSED_BYTES)),
        )
        .route(
            "/api/v1/fabushi/apps/packages/{app_id}/{version_fapp}",
            get(apps_packages_download),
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

fn package_download_url(app_id: &str, version: &str) -> String {
    format!("/api/v1/fabushi/apps/packages/{app_id}/{version}.fapp")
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

fn sort_versions_desc(versions: &mut [FappPackageMeta]) {
    versions.sort_by(|a, b| {
        let va = SemVer::parse(&a.version);
        let vb = SemVer::parse(&b.version);
        vb.cmp(&va)
            .then_with(|| b.published_at_ms.cmp(&a.published_at_ms))
            .then_with(|| b.version.cmp(&a.version))
    });
}

fn build_catalog_item(
    mut versions: Vec<FappPackageMeta>,
    include_details: bool,
) -> Option<AppCatalogItemDto> {
    if versions.is_empty() {
        return None;
    }
    sort_versions_desc(&mut versions);
    let total_installs: u64 = versions
        .iter()
        .fold(0u64, |acc, v| acc.saturating_add(v.install_count));
    let latest = &versions[0];
    let manifest: FabushiAppManifestV1 = serde_json::from_str(&latest.manifest_json).ok()?;

    let version_summaries = if include_details {
        versions
            .iter()
            .map(|v| {
                let min_host_api = serde_json::from_str::<FabushiAppManifestV1>(&v.manifest_json)
                    .map(|m| m.min_host_api)
                    .unwrap_or_else(|_| FABUSHI_HOST_API_VERSION.to_string());
                AppCatalogVersionSummary {
                    version: v.version.clone(),
                    sha256: v.sha256.clone(),
                    size_bytes: v.size_bytes,
                    download_url: package_download_url(&v.app_id, &v.version),
                    published_at: ms_to_rfc3339(v.published_at_ms),
                    min_host_api,
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    Some(AppCatalogItemDto {
        id: latest.app_id.clone(),
        slug: latest.slug.clone(),
        name: latest.title.clone(),
        version: latest.version.clone(),
        description: latest.description.clone(),
        category: latest.category.clone(),
        icon_emoji: manifest.icon_emoji.clone(),
        trust_tier: latest.trust_tier,
        platforms: manifest.platforms.clone(),
        sha256: latest.sha256.clone(),
        download_url: package_download_url(&latest.app_id, &latest.version),
        install_count: total_installs,
        manifest: include_details.then_some(manifest),
        versions: version_summaries,
    })
}

fn map_store_err(err: FappStoreError) -> Response {
    match err {
        FappStoreError::InvalidArgument(msg) => err_resp(StatusCode::BAD_REQUEST, "invalid_argument", &msg),
        FappStoreError::Forbidden(msg) => err_resp(StatusCode::FORBIDDEN, "forbidden", &msg),
        FappStoreError::Conflict(msg) => err_resp(StatusCode::CONFLICT, "conflict", &msg),
        FappStoreError::NotFound(msg) => err_resp(StatusCode::NOT_FOUND, "not_found", &msg),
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
    if let Err(err) = state.db.seed_flagship_fapp_if_absent() {
        tracing::warn!(
            phase = "fapp_catalog_seed",
            error = %err,
            "Lazy flagship .fapp seed failed"
        );
    }
    let rows = match state.db.list_fapp_packages_meta() {
        Ok(r) => r,
        Err(err) => return map_store_err(err),
    };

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
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let platform_filter = match query.platform.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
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

    let mut items: Vec<AppCatalogItemDto> = grouped
        .into_values()
        .filter_map(|versions| build_catalog_item(versions, false))
        .filter(|item| {
            if let Some(ref cat) = cat_filter {
                if item.category.to_ascii_lowercase() != *cat {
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
                let haystack = format!(
                    "{} {} {} {} {}",
                    item.id.to_ascii_lowercase(),
                    item.slug.to_ascii_lowercase(),
                    item.name.to_ascii_lowercase(),
                    item.description.to_ascii_lowercase(),
                    item.category.to_ascii_lowercase()
                );
                if !haystack.contains(q.as_str()) {
                    return false;
                }
            }
            true
        })
        .collect();

    items.sort_by(|a, b| {
        b.trust_tier
            .trust_rank()
            .cmp(&a.trust_tier.trust_rank())
            .then_with(|| b.install_count.cmp(&a.install_count))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut fp = String::new();
    for item in &items {
        fp.push_str(&item.id);
        fp.push('@');
        fp.push_str(&item.version);
        fp.push(':');
        fp.push_str(&item.sha256);
        fp.push(':');
        fp.push_str(&item.install_count.to_string());
        fp.push('\n');
    }
    let etag = format!("\"fapp-catalog-{}\"", &sha256_hex(fp.as_bytes())[..24]);
    if if_none_match_matches(&headers, &etag) {
        return with_etag_and_cache(
            StatusCode::NOT_MODIFIED.into_response(),
            &etag,
            CATALOG_CACHE_CONTROL,
        );
    }

    let resp = AppCatalogResponse {
        schema_version: 1,
        etag: etag.clone(),
        items,
    };
    with_etag_and_cache(
        (StatusCode::OK, Json(resp)).into_response(),
        &etag,
        CATALOG_CACHE_CONTROL,
    )
}

// ---------------------------------------------------------------------------
// 2. GET /api/v1/fabushi/apps/catalog/{app_id}
// ---------------------------------------------------------------------------

pub async fn apps_catalog_get(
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
    if app_id == FLAGSHIP_APP_ID {
        let _ = state.db.seed_flagship_fapp_if_absent();
    }
    let versions = match state.db.list_fapp_package_versions_meta(&app_id) {
        Ok(v) => v,
        Err(err) => return map_store_err(err),
    };
    let Some(item) = build_catalog_item(versions, true) else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "app_not_found",
            &format!("App `{app_id}` was not found in the Fabushi catalog"),
        );
    };

    let mut fp = format!(
        "{}@{}:{}:{}:{}\n",
        item.id,
        item.version,
        item.sha256,
        item.install_count,
        item.trust_tier.as_str()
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
            CATALOG_CACHE_CONTROL,
        );
    }
    with_etag_and_cache(
        (StatusCode::OK, Json(item)).into_response(),
        &etag,
        CATALOG_CACHE_CONTROL,
    )
}

// ---------------------------------------------------------------------------
// 3. GET /api/v1/fabushi/apps/packages/{app_id}/{version_fapp}
// ---------------------------------------------------------------------------

pub async fn apps_packages_download(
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
    let Some(version) = version_fapp.strip_suffix(".fapp") else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_package_filename",
            "Package download path must end with `.fapp` (e.g. `1.4.0.fapp`)",
        );
    };
    if SemVer::parse(version).is_none() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_version",
            &format!("Invalid SemVer `{version}`"),
        );
    }
    if app_id == FLAGSHIP_APP_ID {
        let _ = state.db.seed_flagship_fapp_if_absent();
    }

    let blob = match state.db.get_fapp_package_blob(&app_id, version) {
        Ok(Some(b)) => b,
        Ok(None) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "package_not_found",
                &format!("Package `{app_id}@{version}` not found"),
            );
        }
        Err(err) => return map_store_err(err),
    };

    if !verify_bytes_sha256_ct(&blob.package_bytes, &blob.meta.sha256) {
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

    let etag = format!("\"{}\"", blob.meta.sha256);
    if if_none_match_matches(&headers, &etag) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        let h = resp.headers_mut();
        if let Ok(v) = HeaderValue::from_str(&etag) {
            h.insert(header::ETAG, v);
        }
        if let Ok(v) = HeaderValue::from_str(&blob.meta.sha256) {
            h.insert(HeaderName::from_static(HEADER_FABUSHI_PACKAGE_SHA256), v);
        }
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(IMMUTABLE_CACHE_CONTROL),
        );
        return resp;
    }

    let safe_filename: String = format!("{}-{}.fapp", blob.meta.slug, blob.meta.version)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
        .collect();
    let mut resp = (StatusCode::OK, blob.package_bytes).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(FABUSHI_FAPP_MIME_TYPE),
    );
    if let Ok(v) = HeaderValue::from_str(&blob.meta.sha256) {
        h.insert(HeaderName::from_static(HEADER_FABUSHI_PACKAGE_SHA256), v);
    }
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(IMMUTABLE_CACHE_CONTROL),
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
// 4. POST /api/v1/fabushi/apps/packages (AuthBearer)
// ---------------------------------------------------------------------------

pub async fn apps_packages_publish(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    if body.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "empty_package",
            "Request body must contain a signed `.fapp` archive",
        );
    }

    let is_admin = caller_is_admin(&state, auth.user_id);
    let policy = build_publish_verification_policy(is_admin);
    let verified = match inspect_and_verify_fapp(&body, &policy) {
        Ok(pkg) => pkg,
        Err(err) => return map_package_err(err),
    };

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

    let manifest_json = match serde_json::to_string(&verified.manifest) {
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
    let new_pkg = NewFappPackage {
        app_id: &verified.manifest.id,
        version: &verified.manifest.version,
        slug: &verified.manifest.slug,
        title: &verified.manifest.name,
        description: &verified.manifest.description,
        category: &verified.manifest.category,
        trust_tier,
        sha256: &verified.package_sha256,
        manifest_json: &manifest_json,
        package_bytes: &body,
        publisher_user_id: auth.user_id.0 as i64,
        published_at_ms: now_ms,
    };

    if verified.manifest.id == FLAGSHIP_APP_ID {
        let _ = state.db.seed_flagship_fapp_if_absent();
    }

    let meta = match state.db.insert_fapp_package(&new_pkg, is_admin) {
        Ok(m) => m,
        Err(err) => return map_store_err(err),
    };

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
