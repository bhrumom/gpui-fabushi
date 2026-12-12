//! Strict validation, SemVer / Host-API compatibility, capability negotiation,
//! and Permission Diff Gate calculation for [`super::manifest::FabushiAppManifestV1`].

use std::collections::BTreeSet;

use super::manifest::{
    AppDistributionKind, AppPlatform, AppStoreListingSpec, AppTrustTier,
    CANONICAL_APP_CAPABILITIES, FABUSHI_APP_SCHEMA_V1, FabushiAppManifestV1, HostedWebAppSpec,
    HostedWebBridgeMode, HostedWebOwnershipMode, ManifestError, NegotiatedCapabilities,
    PermissionDiffReport, SemVer, TrustTierChange,
};

/// Returns `true` iff `id` matches reverse-DNS `^[a-z][a-z0-9-]*(\.[a-z0-9][a-z0-9-]*)+$` (3..=96 chars).
pub fn is_valid_app_id(id: &str) -> bool {
    if id.len() < 3 || id.len() > 96 || id.contains("..") {
        return false;
    }
    let segments: Vec<&str> = id.split('.').collect();
    if segments.len() < 2 {
        return false;
    }
    for (idx, seg) in segments.iter().enumerate() {
        if seg.is_empty() || seg.starts_with('-') || seg.ends_with('-') {
            return false;
        }
        let first = seg.as_bytes()[0];
        if idx == 0 {
            if !first.is_ascii_lowercase() {
                return false;
            }
        } else if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
            return false;
        }
        if !seg
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return false;
        }
    }
    true
}

/// Returns `true` iff `slug` matches `^[a-z0-9][a-z0-9-]{0,63}$`.
pub fn is_valid_app_slug(slug: &str) -> bool {
    if slug.is_empty() || slug.len() > 64 || slug.ends_with('-') || slug.contains("--") {
        return false;
    }
    let first = slug.as_bytes()[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    slug.bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Validates a safe POSIX relative path inside a `.fapp` archive.
pub fn validate_safe_archive_rel_path(path: &str) -> Result<String, String> {
    if path.is_empty() {
        return Err("path is empty".to_string());
    }
    if path.contains('\0') || path.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return Err("path contains NUL or control character".to_string());
    }
    if path.starts_with('/') || path.contains('\\') {
        return Err("path must be a POSIX relative path without leading `/` or `\\`".to_string());
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err("path must not contain a drive prefix".to_string());
    }
    let mut clean_segments = Vec::new();
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(format!("invalid path segment `{seg}`"));
        }
        if browser_policy::is_windows_device_name(seg.split('.').next().unwrap_or(seg)) {
            return Err(format!("reserved device name `{seg}`"));
        }
        clean_segments.push(seg);
    }
    Ok(clean_segments.join("/"))
}

/// Validates a single network host entry against SSRF, wildcards, schemes, and private IPs.
pub fn validate_network_host(
    raw_host: &str,
    allow_localhost: bool,
    trust_tier: AppTrustTier,
) -> Result<String, ManifestError> {
    let host = raw_host.trim().to_ascii_lowercase();
    if host.is_empty() {
        return Err(ManifestError::InvalidNetworkHost {
            host: raw_host.to_string(),
            reason: "host cannot be empty".to_string(),
        });
    }
    if host.contains('*')
        || host.contains('/')
        || host.contains('@')
        || host.contains("://")
        || host.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(ManifestError::InvalidNetworkHost {
            host: raw_host.to_string(),
            reason: "wildcards, schemes, paths, credentials, and whitespace are forbidden"
                .to_string(),
        });
    }
    if host == "localhost" || host == "127.0.0.1" || host == "[::1]" || host == "::1" {
        if allow_localhost && trust_tier == AppTrustTier::LocalDev {
            return Ok(host);
        }
        return Err(ManifestError::InvalidNetworkHost {
            host: raw_host.to_string(),
            reason: "localhost is only permitted for localDev apps with allowLocalhost=true"
                .to_string(),
        });
    }
    let probe_url = format!("https://{host}/");
    if !browser_policy::is_public_http_url(&probe_url) {
        return Err(ManifestError::InvalidNetworkHost {
            host: raw_host.to_string(),
            reason: "host rejected by browser_policy public network guard (SSRF/private/invalid)"
                .to_string(),
        });
    }
    Ok(host)
}

/// Strictly validates a [`FabushiAppManifestV1`] before installation or packaging.
pub fn validate_manifest(manifest: &FabushiAppManifestV1) -> Result<(), ManifestError> {
    if manifest.schema != FABUSHI_APP_SCHEMA_V1 {
        return Err(ManifestError::UnsupportedSchema {
            found: manifest.schema.clone(),
            expected: FABUSHI_APP_SCHEMA_V1.to_string(),
        });
    }
    if !is_valid_app_id(&manifest.id) {
        return Err(ManifestError::InvalidAppId {
            id: manifest.id.clone(),
        });
    }
    if !is_valid_app_slug(&manifest.slug) {
        return Err(ManifestError::InvalidSlug {
            slug: manifest.slug.clone(),
        });
    }
    if manifest.name.trim().is_empty() {
        return Err(ManifestError::EmptyField { field: "name" });
    }
    if manifest.author.name.trim().is_empty() {
        return Err(ManifestError::EmptyField {
            field: "author.name",
        });
    }
    SemVer::parse(&manifest.version).ok_or_else(|| ManifestError::InvalidSemVer {
        field: "version",
        value: manifest.version.clone(),
    })?;
    let min_api = SemVer::parse(&manifest.min_host_api).ok_or_else(|| {
        ManifestError::InvalidSemVer {
            field: "minHostApi",
            value: manifest.min_host_api.clone(),
        }
    })?;
    let target_api = SemVer::parse(&manifest.target_host_api).ok_or_else(|| {
        ManifestError::InvalidSemVer {
            field: "targetHostApi",
            value: manifest.target_host_api.clone(),
        }
    })?;
    if min_api > target_api {
        return Err(ManifestError::HostApiRangeInvalid {
            min: manifest.min_host_api.clone(),
            target: manifest.target_host_api.clone(),
        });
    }
    if manifest.platforms.is_empty() {
        return Err(ManifestError::EmptyPlatforms);
    }

    let mut seen_caps = BTreeSet::new();
    for cap in manifest
        .capabilities
        .required
        .iter()
        .chain(manifest.capabilities.optional.iter())
    {
        if !CANONICAL_APP_CAPABILITIES.contains(&cap.as_str()) {
            return Err(ManifestError::UnknownCapability {
                capability: cap.clone(),
            });
        }
        if !seen_caps.insert(cap.as_str()) {
            return Err(ManifestError::DuplicateCapability {
                capability: cap.clone(),
            });
        }
    }

    if manifest.network.allow_localhost && manifest.trust_tier != AppTrustTier::LocalDev {
        return Err(ManifestError::InvalidNetworkHost {
            host: "localhost".to_string(),
            reason: "allowLocalhost is strictly restricted to localDev packages".to_string(),
        });
    }
    for host in &manifest.network.allow_hosts {
        validate_network_host(host, manifest.network.allow_localhost, manifest.trust_tier)?;
    }

    for (field, opt_path) in [
        ("entry.logicWasm", &manifest.entry.logic_wasm),
        ("entry.uiSchema", &manifest.entry.ui_schema),
        ("entry.webDir", &manifest.entry.web_dir),
        ("entry.webIndex", &manifest.entry.web_index),
        ("icon", &manifest.icon),
    ] {
        if let Some(p) = opt_path {
            validate_safe_archive_rel_path(p).map_err(|reason| {
                ManifestError::UnsafeRelativePath {
                    field: field.to_string(),
                    path: p.clone(),
                    reason,
                }
            })?;
        }
    }
    if let Some(url) = &manifest.entry.fallback_web_url {
        let trimmed = url.trim();
        let https_ok = trimmed.starts_with("https://")
            || (manifest.trust_tier == AppTrustTier::LocalDev && trimmed.starts_with("http://"));
        if !https_ok || !browser_policy::is_public_http_url(trimmed) {
            return Err(ManifestError::InvalidFallbackUrl {
                url: url.clone(),
                reason: "must be a public HTTPS URL without embedded credentials".to_string(),
            });
        }
    }

    for cmd in &manifest.contributions.slash_commands {
        let c = cmd.command.trim();
        let body = c.strip_prefix('/').unwrap_or(c);
        if body.is_empty()
            || body.len() > 32
            || !body.as_bytes()[0].is_ascii_alphanumeric()
            || !body
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        {
            return Err(ManifestError::InvalidContribution {
                field: "contributions.slashCommands".to_string(),
                reason: format!("invalid slash command `{}`", cmd.command),
            });
        }
        if cmd.handler.trim().is_empty() {
            return Err(ManifestError::InvalidContribution {
                field: "contributions.slashCommands".to_string(),
                reason: format!("command `{}` missing handler", cmd.command),
            });
        }
    }
    for tool in &manifest.contributions.ai_tools {
        let valid_name = !tool.name.trim().is_empty()
            && tool.name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
        if !valid_name {
            return Err(ManifestError::InvalidContribution {
                field: "contributions.aiTools".to_string(),
                reason: format!("invalid AI tool name `{}`", tool.name),
            });
        }
        if !tool.input_schema.is_null() && !tool.input_schema.is_object() {
            return Err(ManifestError::InvalidContribution {
                field: "contributions.aiTools".to_string(),
                reason: format!("AI tool `{}` inputSchema must be a JSON object", tool.name),
            });
        }
        if tool.requires_ui == Some(true)
            && tool.execution_mode == Some(super::manifest::AiToolExecutionMode::WasmOnly)
        {
            return Err(ManifestError::InvalidContribution {
                field: "contributions.aiTools".to_string(),
                reason: format!("AI tool `{}` cannot combine requiresUi=true with executionMode=wasm_only", tool.name),
            });
        }
    }
    for skill in &manifest.contributions.skills {
        validate_safe_archive_rel_path(&skill.path).map_err(|reason| {
            ManifestError::UnsafeRelativePath {
                field: format!("contributions.skills[{}].path", skill.slug),
                path: skill.path.clone(),
                reason,
            }
        })?;
    }
    for wf in &manifest.contributions.workflows {
        if wf.id.trim().is_empty() {
            return Err(ManifestError::InvalidContribution {
                field: "contributions.workflows".to_string(),
                reason: "workflow id cannot be empty".to_string(),
            });
        }
        validate_safe_archive_rel_path(&wf.path).map_err(|reason| {
            ManifestError::UnsafeRelativePath {
                field: format!("contributions.workflows[{}].path", wf.id),
                path: wf.path.clone(),
                reason,
            }
        })?;
    }

    match manifest.distribution_kind {
        AppDistributionKind::FappBundle => {
            if manifest.hosted_web.is_some() {
                return Err(ManifestError::UnexpectedHostedWebSpec);
            }
        }
        AppDistributionKind::HostedUrl => {
            let spec = manifest
                .hosted_web
                .as_ref()
                .ok_or(ManifestError::MissingHostedWebSpec)?;
            validate_hosted_web_spec(manifest, spec)?;
        }
    }

    if let Some(listing) = &manifest.listing {
        validate_store_listing(manifest.distribution_kind, listing)?;
    }
    if let Some(interactive) = &manifest.interactive {
        super::interactive_spec::validate_interactive_spec(interactive)?;
    }
    super::source_policy::validate_source_policy_and_monetization(manifest)?;
    Ok(())
}

fn contains_forbidden_invisible_or_control(input: &str) -> bool {
    input.chars().any(|c| {
        browser_policy::is_bidi_control(c)
            || (c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
            || matches!(c, '\u{200B}'..='\u{200F}' | '\u{FEFF}')
    })
}

fn validate_strict_public_https_url(field: &'static str, raw: &str) -> Result<String, ManifestError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ManifestError::InvalidHostedUrl {
            field,
            url: raw.to_string(),
            reason: "URL cannot be empty".to_string(),
        });
    }
    if contains_forbidden_invisible_or_control(trimmed) {
        return Err(ManifestError::InvalidHostedUrl {
            field,
            url: raw.to_string(),
            reason: "URL contains BiDi or control characters".to_string(),
        });
    }
    if !trimmed.starts_with("https://") {
        return Err(ManifestError::InvalidHostedUrl {
            field,
            url: raw.to_string(),
            reason: "URL must use the `https://` scheme".to_string(),
        });
    }
    if browser_policy::is_http_with_credentials(trimmed) {
        return Err(ManifestError::InvalidHostedUrl {
            field,
            url: raw.to_string(),
            reason: "embedded credentials in URL are forbidden".to_string(),
        });
    }
    if !browser_policy::is_public_http_url(trimmed) {
        return Err(ManifestError::InvalidHostedUrl {
            field,
            url: raw.to_string(),
            reason: "URL rejected by browser_policy public network guard (SSRF/private/invalid)"
                .to_string(),
        });
    }
    url::Url::parse(trimmed).map_err(|e| ManifestError::InvalidHostedUrl {
        field,
        url: raw.to_string(),
        reason: format!("invalid URL syntax: {e}"),
    })?;
    Ok(trimmed.to_string())
}

fn validate_strict_https_origin(field: &'static str, raw: &str) -> Result<String, ManifestError> {
    let trimmed = raw.trim();
    if trimmed.contains('*') {
        return Err(ManifestError::InvalidHostedUrl {
            field,
            url: raw.to_string(),
            reason: "wildcards are forbidden in origin allowlists".to_string(),
        });
    }
    let validated = validate_strict_public_https_url(field, trimmed)?;
    let origin = browser_policy::destination_origin(&validated).ok_or_else(|| {
        ManifestError::InvalidHostedUrl {
            field,
            url: raw.to_string(),
            reason: "could not derive canonical origin".to_string(),
        }
    })?;
    if !validated.eq_ignore_ascii_case(&origin) {
        return Err(ManifestError::InvalidHostedUrl {
            field,
            url: raw.to_string(),
            reason: format!("must be an exact origin (`{origin}`) without path, query, or fragment"),
        });
    }
    Ok(origin)
}

fn validate_hosted_web_spec(
    manifest: &FabushiAppManifestV1,
    spec: &HostedWebAppSpec,
) -> Result<(), ManifestError> {
    let launch_url = validate_strict_public_https_url("hostedWeb.launchUrl", &spec.launch_url)?;
    let launch_origin = browser_policy::destination_origin(&launch_url).ok_or_else(|| {
        ManifestError::InvalidHostedUrl {
            field: "hostedWeb.launchUrl",
            url: spec.launch_url.clone(),
            reason: "could not derive origin from launchUrl".to_string(),
        }
    })?;
    let canonical_origin =
        validate_strict_https_origin("hostedWeb.canonicalOrigin", &spec.canonical_origin)?;
    if !canonical_origin.eq_ignore_ascii_case(&launch_origin) {
        return Err(ManifestError::InvalidHostedWebPolicy {
            reason: format!(
                "hostedWeb.canonicalOrigin `{canonical_origin}` must match launchUrl origin `{launch_origin}`"
            ),
        });
    }

    if spec.allowed_nav_origins.is_empty() {
        return Err(ManifestError::InvalidHostedWebPolicy {
            reason: "hostedWeb.allowedNavOrigins must include at least canonicalOrigin".to_string(),
        });
    }
    let mut normalized_allowed = BTreeSet::new();
    for raw_origin in &spec.allowed_nav_origins {
        let origin = validate_strict_https_origin("hostedWeb.allowedNavOrigins", raw_origin)?;
        normalized_allowed.insert(origin.to_ascii_lowercase());
    }
    if !normalized_allowed.contains(&canonical_origin.to_ascii_lowercase()) {
        return Err(ManifestError::InvalidHostedWebPolicy {
            reason: format!(
                "hostedWeb.allowedNavOrigins must contain canonicalOrigin `{canonical_origin}`"
            ),
        });
    }

    for (field, opt_url) in [
        ("hostedWeb.iconUrl", &spec.icon_url),
        ("hostedWeb.coverImageUrl", &spec.cover_image_url),
        ("hostedWeb.pwaManifestUrl", &spec.pwa_manifest_url),
    ] {
        if let Some(u) = opt_url {
            if !u.trim().is_empty() {
                validate_strict_public_https_url(field, u)?;
            }
        }
    }

    if contains_forbidden_invisible_or_control(&spec.attribution_text) {
        return Err(ManifestError::InvalidHostedWebPolicy {
            reason: "hostedWeb.attributionText contains BiDi or control characters".to_string(),
        });
    }

    if spec.ownership_mode == HostedWebOwnershipMode::ThirdPartyDirectory {
        if spec.attribution_text.trim().is_empty() {
            return Err(ManifestError::InvalidHostedWebPolicy {
                reason: "thirdPartyDirectory hosted apps require non-empty attributionText"
                    .to_string(),
            });
        }
        if spec.bridge_injection != HostedWebBridgeMode::None {
            return Err(ManifestError::InvalidHostedWebPolicy {
                reason: "thirdPartyDirectory hosted apps must set bridgeInjection to `none`"
                    .to_string(),
            });
        }
        if !manifest.capabilities.required.is_empty() || !manifest.capabilities.optional.is_empty() {
            return Err(ManifestError::InvalidHostedWebPolicy {
                reason: "thirdPartyDirectory hosted apps must declare zero privileged capabilities"
                    .to_string(),
            });
        }
    }
    Ok(())
}

fn validate_store_listing(
    distribution_kind: AppDistributionKind,
    listing: &AppStoreListingSpec,
) -> Result<(), ManifestError> {
    if let Some(tagline) = &listing.tagline {
        if contains_forbidden_invisible_or_control(tagline) {
            return Err(ManifestError::InvalidListing {
                field: "listing.tagline",
                reason: "contains BiDi or control characters".to_string(),
            });
        }
        if tagline.chars().count() > 120 {
            return Err(ManifestError::InvalidListing {
                field: "listing.tagline",
                reason: "must be at most 120 characters".to_string(),
            });
        }
    }
    if listing.tags.len() > 12 {
        return Err(ManifestError::InvalidListing {
            field: "listing.tags",
            reason: "must contain at most 12 tags".to_string(),
        });
    }
    for tag in &listing.tags {
        let t = tag.trim();
        if t.is_empty() || t.chars().count() > 32 || contains_forbidden_invisible_or_control(t) {
            return Err(ManifestError::InvalidListing {
                field: "listing.tags",
                reason: format!("invalid tag `{tag}`"),
            });
        }
    }
    if listing.screenshots.len() > 8 {
        return Err(ManifestError::InvalidListing {
            field: "listing.screenshots",
            reason: "must contain at most 8 screenshots".to_string(),
        });
    }
    for shot in &listing.screenshots {
        let trimmed = shot.trim();
        if trimmed.starts_with("https://") {
            validate_strict_public_https_url("listing.screenshots", trimmed)?;
        } else if distribution_kind == AppDistributionKind::FappBundle {
            validate_safe_archive_rel_path(trimmed).map_err(|reason| {
                ManifestError::InvalidListing {
                    field: "listing.screenshots",
                    reason,
                }
            })?;
        } else {
            return Err(ManifestError::InvalidListing {
                field: "listing.screenshots",
                reason: "hostedUrl screenshots must be public HTTPS URLs".to_string(),
            });
        }
    }
    if let Some(badge) = &listing.review_badge {
        if badge.overall_score > 100 || badge.rubric_version.trim().is_empty() {
            return Err(ManifestError::InvalidListing {
                field: "listing.reviewBadge",
                reason: "invalid review badge score or rubricVersion".to_string(),
            });
        }
    }
    if let Some(repo_url) = &listing.repository_url {
        let trimmed = repo_url.trim();
        if trimmed.len() > 2048 || trimmed.chars().any(char::is_whitespace) {
            return Err(ManifestError::InvalidListing {
                field: "listing.repositoryUrl",
                reason: "repositoryUrl must be a compact URL without whitespace (<= 2048 chars)"
                    .to_string(),
            });
        }
        validate_strict_public_https_url("listing.repositoryUrl", trimmed).map_err(|err| {
            ManifestError::InvalidListing {
                field: "listing.repositoryUrl",
                reason: err.to_string(),
            }
        })?;
    }
    if let Some(forked) = &listing.forked_from {
        if !is_valid_app_id(&forked.app_id) {
            return Err(ManifestError::InvalidListing {
                field: "listing.forkedFrom.appId",
                reason: format!("invalid upstream app id `{}`", forked.app_id),
            });
        }
        if SemVer::parse(&forked.version).is_none() {
            return Err(ManifestError::InvalidListing {
                field: "listing.forkedFrom.version",
                reason: format!("invalid upstream SemVer `{}`", forked.version),
            });
        }
        if let Some(author) = &forked.author_name {
            if author.chars().count() > 128 || contains_forbidden_invisible_or_control(author) {
                return Err(ManifestError::InvalidListing {
                    field: "listing.forkedFrom.authorName",
                    reason: "invalid upstream authorName".to_string(),
                });
            }
        }
    }
    Ok(())
}

/// Verifies that `host_api_version` satisfies `manifest.min_host_api` (same major version and `host >= min`).
pub fn check_host_api_compatibility(
    manifest: &FabushiAppManifestV1,
    host_api_version: &str,
) -> Result<(), ManifestError> {
    let required = SemVer::parse(&manifest.min_host_api).ok_or_else(|| {
        ManifestError::InvalidSemVer {
            field: "minHostApi",
            value: manifest.min_host_api.clone(),
        }
    })?;
    let host = SemVer::parse(host_api_version).ok_or_else(|| ManifestError::InvalidSemVer {
        field: "hostApi",
        value: host_api_version.to_string(),
    })?;
    if host.major != required.major || host < required {
        return Err(ManifestError::IncompatibleHostApi {
            required: manifest.min_host_api.clone(),
            host: host_api_version.to_string(),
        });
    }
    Ok(())
}

/// Negotiates runtime capabilities given host support and user grants (fail-closed on missing required).
pub fn negotiate_capabilities(
    manifest: &FabushiAppManifestV1,
    platform: AppPlatform,
    host_api_version: &str,
    host_supported: &BTreeSet<String>,
    user_granted: &BTreeSet<String>,
) -> Result<NegotiatedCapabilities, ManifestError> {
    validate_manifest(manifest)?;
    check_host_api_compatibility(manifest, host_api_version)?;
    if !manifest.platforms.contains(&platform) {
        return Err(ManifestError::UnsupportedPlatform {
            platform: platform.as_str().to_string(),
        });
    }

    let mut granted = BTreeSet::new();
    let mut degraded_optional = BTreeSet::new();
    let mut unsupported_by_host = BTreeSet::new();

    for cap in &manifest.capabilities.required {
        let supported = host_supported.contains(cap);
        let allowed = user_granted.contains(cap);
        if !supported || !allowed {
            return Err(ManifestError::MissingRequiredCapability {
                capability: cap.clone(),
                host_supported: supported,
                user_granted: allowed,
            });
        }
        granted.insert(cap.clone());
    }

    for cap in &manifest.capabilities.optional {
        let supported = host_supported.contains(cap);
        let allowed = user_granted.contains(cap);
        if supported && allowed {
            granted.insert(cap.clone());
        } else {
            degraded_optional.insert(cap.clone());
            if !supported {
                unsupported_by_host.insert(cap.clone());
            }
        }
    }

    Ok(NegotiatedCapabilities {
        app_id: manifest.id.clone(),
        platform,
        host_api_version: host_api_version.to_string(),
        granted,
        degraded_optional,
        unsupported_by_host,
    })
}

/// Computes the Permission Diff Gate report between `previous` and `next` manifest versions.
pub fn compute_permission_diff(
    previous: &FabushiAppManifestV1,
    next: &FabushiAppManifestV1,
) -> PermissionDiffReport {
    let old_req: BTreeSet<&str> = previous.capabilities.required.iter().map(String::as_str).collect();
    let old_opt: BTreeSet<&str> = previous.capabilities.optional.iter().map(String::as_str).collect();
    let old_all: BTreeSet<&str> = old_req.union(&old_opt).copied().collect();

    let new_req: BTreeSet<&str> = next.capabilities.required.iter().map(String::as_str).collect();
    let new_opt: BTreeSet<&str> = next.capabilities.optional.iter().map(String::as_str).collect();
    let new_all: BTreeSet<&str> = new_req.union(&new_opt).copied().collect();

    let added_required: Vec<String> = new_req.difference(&old_req).map(|s| (*s).to_string()).collect();
    let added_optional: Vec<String> = new_opt.difference(&old_all).map(|s| (*s).to_string()).collect();
    let removed_capabilities: Vec<String> = old_all.difference(&new_all).map(|s| (*s).to_string()).collect();

    let old_hosts: BTreeSet<String> = previous
        .network
        .allow_hosts
        .iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty())
        .collect();
    let new_hosts: BTreeSet<String> = next
        .network
        .allow_hosts
        .iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty())
        .collect();

    let mut added_hosts_set: BTreeSet<String> = new_hosts.difference(&old_hosts).cloned().collect();
    let removed_hosts: Vec<String> = old_hosts.difference(&new_hosts).cloned().collect();

    let trust_tier_changed = if previous.trust_tier != next.trust_tier {
        Some(TrustTierChange {
            from: previous.trust_tier,
            to: next.trust_tier,
            downgraded: next.trust_tier.trust_rank() < previous.trust_tier.trust_rank(),
        })
    } else {
        None
    };

    let subdomain_widened = next.network.allow_subdomains && !previous.network.allow_subdomains;
    let localhost_widened = next.network.allow_localhost && !previous.network.allow_localhost;
    if subdomain_widened {
        for host in &new_hosts {
            added_hosts_set.insert(format!("*.{host}"));
        }
    }
    if localhost_widened {
        added_hosts_set.insert("localhost".to_string());
    }
    let old_nav: BTreeSet<String> = previous
        .hosted_web
        .as_ref()
        .map(|h| h.allowed_nav_origins.iter().map(|s| s.trim().to_ascii_lowercase()).collect())
        .unwrap_or_default();
    if let Some(next_hw) = &next.hosted_web {
        for origin in &next_hw.allowed_nav_origins {
            let norm = origin.trim().to_ascii_lowercase();
            if !norm.is_empty() && !old_nav.contains(&norm) {
                added_hosts_set.insert(norm);
            }
        }
    }
    let bridge_widened = matches!(
        (
            previous.hosted_web.as_ref().map(|h| h.bridge_injection),
            next.hosted_web.as_ref().map(|h| h.bridge_injection),
        ),
        (Some(HostedWebBridgeMode::None) | None, Some(HostedWebBridgeMode::CompatReadOnly))
    );
    let added_hosts: Vec<String> = added_hosts_set.into_iter().collect();
    let trust_downgraded = trust_tier_changed.as_ref().is_some_and(|c| c.downgraded);

    let requires_user_approval = !added_required.is_empty()
        || !added_optional.is_empty()
        || !added_hosts.is_empty()
        || subdomain_widened
        || localhost_widened
        || bridge_widened
        || trust_downgraded;

    PermissionDiffReport {
        app_id: next.id.clone(),
        from_version: previous.version.clone(),
        to_version: next.version.clone(),
        added_required,
        added_optional,
        removed_capabilities,
        added_hosts,
        removed_hosts,
        trust_tier_changed,
        requires_user_approval,
    }
}

/// Returns the default full set of host capabilities supported by the desktop/mobile harness.
pub fn default_host_capabilities(platform: AppPlatform) -> BTreeSet<String> {
    let mut caps: BTreeSet<String> = CANONICAL_APP_CAPABILITIES
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    if matches!(platform, AppPlatform::Web | AppPlatform::Extension) {
        caps.remove("ui.haptics");
        caps.remove("vault.secrets");
        caps.remove("net.udp");
    }
    caps
}
