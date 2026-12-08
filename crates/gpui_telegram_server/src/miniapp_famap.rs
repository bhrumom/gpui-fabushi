//! Server-side Fabushi AI-Native Mini-App Protocol (FAMAP v1) helpers:
//! - Lossless conversions between `gpui_telegram_proto` and `fabushi_harness::miniapp`
//! - Manifest sanitization, capability merging, and `BoundMiniAppContext` assembly
//! - SSRF-checked remote manifest auto-discovery (`/.well-known/fabushi-miniapp.json`)
//! - Proactive capability & per-user live state caching (WS sync + live WebMCP responses)
//! - HMAC-signed, SSRF-checked headless `ServerAction` / `Hybrid` execution

use std::sync::Arc;
use std::time::Duration;

use fabushi_harness::miniapp as hm;
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::miniapp_contracts as proto;
use serde_json::{Value, json};
use tracing::{debug, warn};
use url::Url;

use crate::db::ServerDatabase;
use crate::db::miniapp_store::{BotRegistryRecord, MiniAppRecord, sign_webapp_init_data};
use crate::routes::bots_miniapps::is_external_miniapp_url;
use crate::security::ssrf::{
    build_ssrf_safe_http_client, read_response_bytes_bounded, validate_outbound_url,
};
use crate::server::AppState;

pub const MAX_REMOTE_MANIFEST_BYTES: usize = 256 * 1024;
pub const MAX_SERVER_ACTION_RESPONSE_BYTES: usize = 256 * 1024;
pub const MAX_CACHED_STATE_JSON_BYTES: usize = 64 * 1024;
pub const MANIFEST_FETCH_TIMEOUT: Duration = Duration::from_secs(5);
pub const SERVER_ACTION_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REDIRECT_HOPS: usize = 3;

// ============================================================================
// Proto <-> Harness Conversions
// ============================================================================

pub fn proto_surface_to_harness(s: proto::MiniAppExecutionSurface) -> hm::MiniAppExecutionSurface {
    match s {
        proto::MiniAppExecutionSurface::WebMcp => hm::MiniAppExecutionSurface::WebMcp,
        proto::MiniAppExecutionSurface::ServerAction => hm::MiniAppExecutionSurface::ServerAction,
        proto::MiniAppExecutionSurface::Hybrid => hm::MiniAppExecutionSurface::Hybrid,
        proto::MiniAppExecutionSurface::HeadlessWasm => hm::MiniAppExecutionSurface::HeadlessWasm,
    }
}

pub fn harness_surface_to_proto(s: hm::MiniAppExecutionSurface) -> proto::MiniAppExecutionSurface {
    match s {
        hm::MiniAppExecutionSurface::WebMcp => proto::MiniAppExecutionSurface::WebMcp,
        hm::MiniAppExecutionSurface::ServerAction => proto::MiniAppExecutionSurface::ServerAction,
        hm::MiniAppExecutionSurface::Hybrid => proto::MiniAppExecutionSurface::Hybrid,
        hm::MiniAppExecutionSurface::HeadlessWasm => proto::MiniAppExecutionSurface::HeadlessWasm,
    }
}

pub fn proto_ui_mode_to_harness(m: proto::MiniAppUiMode) -> hm::MiniAppUiMode {
    match m {
        proto::MiniAppUiMode::Silent => hm::MiniAppUiMode::Silent,
        proto::MiniAppUiMode::Pip => hm::MiniAppUiMode::Pip,
        proto::MiniAppUiMode::Expanded => hm::MiniAppUiMode::Expanded,
    }
}

pub fn harness_ui_mode_to_proto(m: hm::MiniAppUiMode) -> proto::MiniAppUiMode {
    match m {
        hm::MiniAppUiMode::Silent => proto::MiniAppUiMode::Silent,
        hm::MiniAppUiMode::Pip => proto::MiniAppUiMode::Pip,
        hm::MiniAppUiMode::Expanded => proto::MiniAppUiMode::Expanded,
    }
}

pub fn proto_approval_to_harness(p: proto::MiniAppApprovalPolicy) -> hm::MiniAppApprovalPolicy {
    match p {
        proto::MiniAppApprovalPolicy::Never => hm::MiniAppApprovalPolicy::Never,
        proto::MiniAppApprovalPolicy::ConfirmOnce => hm::MiniAppApprovalPolicy::ConfirmOnce,
        proto::MiniAppApprovalPolicy::Always => hm::MiniAppApprovalPolicy::Always,
    }
}

pub fn harness_approval_to_proto(p: hm::MiniAppApprovalPolicy) -> proto::MiniAppApprovalPolicy {
    match p {
        hm::MiniAppApprovalPolicy::Never => proto::MiniAppApprovalPolicy::Never,
        hm::MiniAppApprovalPolicy::ConfirmOnce => proto::MiniAppApprovalPolicy::ConfirmOnce,
        hm::MiniAppApprovalPolicy::Always => proto::MiniAppApprovalPolicy::Always,
    }
}

pub fn proto_routing_to_harness(r: proto::MiniAppRoutingPolicy) -> hm::MiniAppRoutingPolicy {
    match r {
        proto::MiniAppRoutingPolicy::ExplicitOnly => hm::MiniAppRoutingPolicy::ExplicitOnly,
        proto::MiniAppRoutingPolicy::DomainAssist => hm::MiniAppRoutingPolicy::DomainAssist,
        proto::MiniAppRoutingPolicy::PrimaryDomainSurface => {
            hm::MiniAppRoutingPolicy::PrimaryDomainSurface
        }
    }
}

pub fn harness_routing_to_proto(r: hm::MiniAppRoutingPolicy) -> proto::MiniAppRoutingPolicy {
    match r {
        hm::MiniAppRoutingPolicy::ExplicitOnly => proto::MiniAppRoutingPolicy::ExplicitOnly,
        hm::MiniAppRoutingPolicy::DomainAssist => proto::MiniAppRoutingPolicy::DomainAssist,
        hm::MiniAppRoutingPolicy::PrimaryDomainSurface => {
            proto::MiniAppRoutingPolicy::PrimaryDomainSurface
        }
    }
}

pub fn proto_tool_to_harness(t: &proto::MiniAppToolSpec) -> hm::MiniAppToolSpec {
    hm::MiniAppToolSpec {
        name: t.name.clone(),
        title: t.title.clone(),
        description: t.description.clone(),
        input_schema: if t.input_schema.is_object() {
            t.input_schema.clone()
        } else {
            json!({ "type": "object", "properties": {} })
        },
        output_schema: t.output_schema.clone(),
        annotations: hm::MiniAppToolAnnotations {
            read_only: t.annotations.read_only,
            destructive: t.annotations.destructive,
            idempotent: t.annotations.idempotent,
            open_world: t.annotations.open_world,
            requires_approval: proto_approval_to_harness(t.annotations.requires_approval),
        },
        execution_surface: proto_surface_to_harness(t.execution_surface),
        ui_mode: proto_ui_mode_to_harness(t.ui_mode),
        intents: t.intents.clone(),
        examples: t.examples.clone(),
        server_action_path: t.server_action_path.clone(),
    }
}

pub fn harness_tool_to_proto(t: &hm::MiniAppToolSpec) -> proto::MiniAppToolSpec {
    proto::MiniAppToolSpec {
        name: t.name.clone(),
        title: t.title.clone(),
        description: t.description.clone(),
        input_schema: t.input_schema.clone(),
        output_schema: t.output_schema.clone(),
        annotations: proto::MiniAppToolAnnotations {
            read_only: t.annotations.read_only,
            destructive: t.annotations.destructive,
            idempotent: t.annotations.idempotent,
            open_world: t.annotations.open_world,
            requires_approval: harness_approval_to_proto(t.annotations.requires_approval),
        },
        execution_surface: harness_surface_to_proto(t.execution_surface),
        ui_mode: harness_ui_mode_to_proto(t.ui_mode),
        intents: t.intents.clone(),
        examples: t.examples.clone(),
        server_action_path: t.server_action_path.clone(),
    }
}

pub fn proto_resource_to_harness(r: &proto::MiniAppResourceSpec) -> hm::MiniAppResourceSpec {
    hm::MiniAppResourceSpec {
        uri: r.uri.clone(),
        name: r.name.clone(),
        description: r.description.clone(),
        mime_type: if r.mime_type.trim().is_empty() {
            "application/json".to_string()
        } else {
            r.mime_type.clone()
        },
        read_only: r.read_only,
        inline_preview: r.inline_preview.clone(),
    }
}

pub fn harness_resource_to_proto(r: &hm::MiniAppResourceSpec) -> proto::MiniAppResourceSpec {
    proto::MiniAppResourceSpec {
        uri: r.uri.clone(),
        name: r.name.clone(),
        description: r.description.clone(),
        mime_type: r.mime_type.clone(),
        read_only: r.read_only,
        inline_preview: r.inline_preview.clone(),
    }
}

pub fn proto_manifest_to_harness(
    m: &proto::MiniAppCapabilityManifest,
) -> hm::MiniAppCapabilityManifest {
    hm::MiniAppCapabilityManifest {
        schema_version: m.schema_version,
        app_id: m.app_id.clone(),
        short_name: m.short_name.clone(),
        title: m.title.clone(),
        description: m.description.clone(),
        routing_policy: proto_routing_to_harness(m.routing_policy),
        server_action_url: m.server_action_url.clone(),
        state_schema: m.state_schema.clone(),
        tools: m.tools.iter().map(proto_tool_to_harness).collect(),
        resources: m.resources.iter().map(proto_resource_to_harness).collect(),
        domain_keywords: m.domain_keywords.clone(),
        prompt_guidance: m.prompt_guidance.clone(),
    }
}

pub fn harness_manifest_to_proto(
    m: &hm::MiniAppCapabilityManifest,
) -> proto::MiniAppCapabilityManifest {
    proto::MiniAppCapabilityManifest {
        schema_version: m.schema_version,
        app_id: m.app_id.clone(),
        short_name: m.short_name.clone(),
        title: m.title.clone(),
        description: m.description.clone(),
        routing_policy: harness_routing_to_proto(m.routing_policy),
        server_action_url: m.server_action_url.clone(),
        state_schema: m.state_schema.clone(),
        tools: m.tools.iter().map(harness_tool_to_proto).collect(),
        resources: m.resources.iter().map(harness_resource_to_proto).collect(),
        domain_keywords: m.domain_keywords.clone(),
        prompt_guidance: m.prompt_guidance.clone(),
    }
}

/// Sanitizes a proto manifest through Layer-1 `fabushi_harness::miniapp::sanitize_manifest`.
pub fn sanitize_proto_manifest(
    raw: &proto::MiniAppCapabilityManifest,
) -> proto::MiniAppCapabilityManifest {
    let mut hm_manifest = proto_manifest_to_harness(raw);
    hm::sanitize_manifest(&mut hm_manifest);
    harness_manifest_to_proto(&hm_manifest)
}

/// Sanitizes runtime WebMCP tool descriptors using Layer-1 bounds and injection hygiene.
pub fn sanitize_webmcp_descriptors(
    tools: &[proto::WebMcpToolDescriptor],
) -> Vec<proto::WebMcpToolDescriptor> {
    let mut dummy = hm::MiniAppCapabilityManifest {
        tools: tools
            .iter()
            .map(|t| proto_tool_to_harness(&t.to_tool_spec()))
            .collect(),
        ..Default::default()
    };
    hm::sanitize_manifest(&mut dummy);
    dummy
        .tools
        .iter()
        .map(|spec| harness_tool_to_proto(spec).to_webmcp_descriptor())
        .collect()
}

/// Sanitizes runtime Mini-App resource descriptors using Layer-1 URI & text hygiene.
pub fn sanitize_proto_resources(
    resources: &[proto::MiniAppResourceSpec],
) -> Vec<proto::MiniAppResourceSpec> {
    let mut dummy = hm::MiniAppCapabilityManifest {
        resources: resources.iter().map(proto_resource_to_harness).collect(),
        ..Default::default()
    };
    hm::sanitize_manifest(&mut dummy);
    dummy
        .resources
        .iter()
        .map(harness_resource_to_proto)
        .collect()
}

// ============================================================================
// DB Record Parsers, Merged Capability Views & Bound Context Builder
// ============================================================================

/// Returns `true` when `app` identifies the official first-party 全球法布施 (`@fabushi_bot/fabushi`)
/// Mini App record.
pub fn is_first_party_fabushi_miniapp(app: &MiniAppRecord) -> bool {
    let clean_bot = app.bot_username.trim().trim_start_matches('@');
    let clean_short = app.short_name.trim();
    app.app_id == fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID
        || (clean_bot.eq_ignore_ascii_case("fabushi_bot")
            && (clean_short
                .eq_ignore_ascii_case(fabushi_miniapp::manifest::FABUSHI_MINIAPP_SHORT_NAME)
                || clean_short
                    .eq_ignore_ascii_case(fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_SLUG)))
}

/// Returns `true` when `raw_url` points to the legacy cleartext HTTP flagship Mini App host
/// (`http://34.46.77.133...` or local `fabushi_miniapp_server` on `:18090`).
pub fn is_legacy_flagship_http_url(raw_url: &str) -> bool {
    let trimmed = raw_url.trim();
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    if !parsed.scheme().eq_ignore_ascii_case("http") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    host == "34.46.77.133"
        || ((host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost"))
            && parsed.port() == Some(18090))
}

/// Upgrades a flagship `@fabushi_bot/fabushi` URL stored as cleartext IP/loopback, dead
/// placeholder (`dharma.fabushi.app`), wrapper path, or empty string into the server's
/// canonical same-origin HTTPS entry URL (`{public_base}/miniapps/{bot}/{short}`) while
/// preserving any original query string.
pub fn canonical_flagship_public_web_url(
    app: &MiniAppRecord,
    public_base_url: &str,
) -> Option<String> {
    if !is_first_party_fabushi_miniapp(app) {
        return None;
    }
    let base = public_base_url.trim().trim_end_matches('/');
    if !base.to_ascii_lowercase().starts_with("https://") {
        return None;
    }
    let raw = app.web_url.trim();
    let should_upgrade = raw.is_empty()
        || is_legacy_flagship_http_url(raw)
        || proto::is_dead_placeholder_miniapp_url(raw)
        || proto::is_canonical_miniapp_wrapper_url(raw, &app.bot_username, &app.short_name);
    if !should_upgrade {
        return None;
    }
    let preserved_query = url::Url::parse(raw)
        .ok()
        .and_then(|u| u.query().filter(|q| !q.is_empty()).map(str::to_string))
        .or_else(|| {
            raw.split('#')
                .next()
                .and_then(|before_hash| before_hash.split_once('?').map(|(_, q)| q))
                .filter(|q| !q.is_empty())
                .map(str::to_string)
        });
    let clean_bot = app.bot_username.trim().trim_start_matches('@');
    let clean_short = app.short_name.trim();
    let mut upgraded = format!("{base}/miniapps/{clean_bot}/{clean_short}");
    if let Some(q) = preserved_query {
        upgraded.push('?');
        upgraded.push_str(&q);
    }
    Some(upgraded)
}

/// Auto-hydrates the canonical FAMAP v1 manifest for legacy (pre-v2.8.0) first-party
/// `@fabushi_bot/fabushi` DB rows whose `capability_manifest_json` column is still empty,
/// inferring `server_action_url` from an external `app.web_url` origin when present.
pub fn hydrate_first_party_fabushi_manifest(
    app: &MiniAppRecord,
) -> Option<proto::MiniAppCapabilityManifest> {
    if !is_first_party_fabushi_miniapp(app) {
        return None;
    }
    let inferred_base =
        if is_external_miniapp_url(&app.web_url, &app.bot_username, &app.short_name) {
            hm::extract_canonical_origin(&app.web_url).ok()
        } else {
            None
        };
    let raw_val = fabushi_miniapp::fabushi_miniapp_capability_manifest(inferred_base.as_deref());
    let parsed = serde_json::from_value::<proto::MiniAppCapabilityManifest>(raw_val).ok()?;
    Some(sanitize_proto_manifest(&parsed))
}

pub fn parse_record_manifest(app: &MiniAppRecord) -> Option<proto::MiniAppCapabilityManifest> {
    let trimmed = app.capability_manifest_json.trim();
    if trimmed.is_empty() {
        return hydrate_first_party_fabushi_manifest(app);
    }
    let parsed = serde_json::from_str::<proto::MiniAppCapabilityManifest>(trimmed).ok()?;
    Some(sanitize_proto_manifest(&parsed))
}

pub fn parse_record_discovered_tools(app: &MiniAppRecord) -> Vec<proto::WebMcpToolDescriptor> {
    let trimmed = app.discovered_tools_json.trim();
    if trimmed.is_empty() || trimmed == "[]" {
        return Vec::new();
    }
    serde_json::from_str::<Vec<proto::WebMcpToolDescriptor>>(trimmed).unwrap_or_default()
}

pub fn parse_record_discovered_resources(app: &MiniAppRecord) -> Vec<proto::MiniAppResourceSpec> {
    let trimmed = app.discovered_resources_json.trim();
    if trimmed.is_empty() || trimmed == "[]" {
        return Vec::new();
    }
    serde_json::from_str::<Vec<proto::MiniAppResourceSpec>>(trimmed).unwrap_or_default()
}

pub fn record_manifest_url(app: &MiniAppRecord) -> Option<String> {
    let trimmed = app.manifest_url.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Builds the canonical response JSON for `GET /api/v1/fabushi/miniapps/{bot}/{short}/manifest`
/// (and `PUT`), forming a flat superset of merged `MiniAppCapabilityManifest` plus provenance.
pub fn build_merged_manifest_response(app: &MiniAppRecord) -> Value {
    let declared_proto = parse_record_manifest(app);
    let declared_hm = declared_proto.as_ref().map(proto_manifest_to_harness);
    let discovered_tools = parse_record_discovered_tools(app);
    let discovered_resources = parse_record_discovered_resources(app);

    let rt_tools_hm: Vec<hm::MiniAppToolSpec> = discovered_tools
        .iter()
        .map(|t| proto_tool_to_harness(&t.to_tool_spec()))
        .collect();
    let rt_res_hm: Vec<hm::MiniAppResourceSpec> = discovered_resources
        .iter()
        .map(proto_resource_to_harness)
        .collect();

    let merged = hm::merge_capabilities(declared_hm.as_ref(), &rt_tools_hm, &rt_res_hm);
    let merged_tools_proto: Vec<proto::MiniAppToolSpec> = merged
        .tools
        .iter()
        .map(|t| harness_tool_to_proto(&t.spec))
        .collect();
    let merged_resources_proto: Vec<proto::MiniAppResourceSpec> = merged
        .resources
        .iter()
        .map(|r| harness_resource_to_proto(&r.spec))
        .collect();

    let schema_version = declared_proto
        .as_ref()
        .map(|m| m.schema_version)
        .unwrap_or(proto::FAMAP_MANIFEST_SCHEMA_VERSION);
    let state_schema = declared_proto.as_ref().and_then(|m| m.state_schema.clone());
    let title = declared_proto
        .as_ref()
        .and_then(|m| m.title.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| app.title.clone());
    let description = declared_proto
        .as_ref()
        .and_then(|m| m.description.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| app.description.clone());

    json!({
        "schema_version": schema_version,
        "app_id": app.app_id,
        "bot_username": app.bot_username,
        "short_name": app.short_name,
        "title": title,
        "description": description,
        "web_url": app.web_url,
        "routing_policy": harness_routing_to_proto(merged.routing_policy),
        "server_action_url": merged.server_action_url,
        "state_schema": state_schema,
        "tools": merged_tools_proto,
        "resources": merged_resources_proto,
        "domain_keywords": merged.domain_keywords,
        "prompt_guidance": merged.prompt_guidance,
        "manifest_url": record_manifest_url(app),
        "capability_manifest": declared_proto,
        "discovered_tools": discovered_tools,
        "discovered_resources": discovered_resources,
        "capabilities_updated_at": app.capabilities_updated_at,
        "merged": merged,
    })
}

/// Determines whether a bot/Mini-App pair is a verified first-party Fabushi companion app.
pub fn is_verified_first_party_bot(state: &AppState, bot: Option<&BotRegistryRecord>) -> bool {
    let Some(b) = bot else {
        return false;
    };
    if b.is_official || (777_000..778_000).contains(&b.bot_user_id) {
        return true;
    }
    if b.username.eq_ignore_ascii_case("fabushi_bot") {
        return b.owner_user_id <= 0
            || crate::routes::hermes::caller_is_admin(state, UserId(b.owner_user_id as u64));
    }
    false
}

fn is_reserved_first_party_bot_record(
    app: &MiniAppRecord,
    owning_bot: Option<&BotRegistryRecord>,
) -> bool {
    let clean_bot = app.bot_username.trim().trim_start_matches('@');
    is_first_party_fabushi_miniapp(app)
        || clean_bot.eq_ignore_ascii_case("fabushi_bot")
        || clean_bot.eq_ignore_ascii_case("fabushi_official_bot")
        || (777_000..778_000).contains(&app.bot_user_id)
        || owning_bot.is_some_and(|b| {
            let b_un = b.username.trim().trim_start_matches('@');
            b.is_official
                || (777_000..778_000).contains(&b.bot_user_id)
                || b_un.eq_ignore_ascii_case("fabushi_bot")
                || b_un.eq_ignore_ascii_case("fabushi_official_bot")
        })
}

fn is_authorized_fapp_compat_pairing(
    db: &ServerDatabase,
    pkg: &crate::db::fapp_store::FappPackageMeta,
    app: &MiniAppRecord,
) -> bool {
    use gpui_telegram_proto::miniapp_package_contracts::AppTrustTier;

    let owning_bot = db.get_bot_by_user_id(app.bot_user_id).ok().flatten();
    if is_reserved_first_party_bot_record(app, owning_bot.as_ref()) {
        return pkg.trust_tier == AppTrustTier::Official;
    }
    if matches!(
        pkg.trust_tier,
        AppTrustTier::Official | AppTrustTier::Verified
    ) {
        return true;
    }
    owning_bot.is_some_and(|b| b.owner_user_id > 0 && pkg.publisher_user_id == b.owner_user_id)
}

fn match_fapp_meta_for_miniapp(
    db: &ServerDatabase,
    packages: &[crate::db::fapp_store::FappPackageMeta],
    app: &MiniAppRecord,
) -> Option<String> {
    if is_first_party_fabushi_miniapp(app) {
        return Some(fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID.to_string());
    }
    if let Some(orig) = hm::extract_canonical_fapp_origin(&app.web_url) {
        if let Some(id) = orig.strip_prefix("fabushi-app://") {
            return Some(id.to_string());
        }
    }
    let clean_app_id = app.app_id.trim();
    if fabushi_harness::apps::is_valid_app_id(clean_app_id) {
        return Some(clean_app_id.to_string());
    }
    let want_bot = app.bot_username.trim().trim_start_matches('@');
    let want_short = app.short_name.trim();
    for pkg in packages {
        if !fabushi_harness::apps::is_valid_app_id(&pkg.app_id) {
            continue;
        }
        if !is_authorized_fapp_compat_pairing(db, pkg, app) {
            continue;
        }
        if pkg.app_id.eq_ignore_ascii_case(clean_app_id)
            || (!want_short.is_empty() && pkg.app_id.eq_ignore_ascii_case(want_short))
        {
            return Some(pkg.app_id.clone());
        }
        if let Ok(manifest) = serde_json::from_str::<
            gpui_telegram_proto::miniapp_package_contracts::FabushiAppManifestV1,
        >(&pkg.manifest_json)
        {
            if let Some(compat) = manifest.compat.as_ref() {
                if let Some(cb) = compat
                    .bot_username
                    .as_deref()
                    .map(|s| s.trim().trim_start_matches('@'))
                    .filter(|s| !s.is_empty())
                {
                    if !want_bot.is_empty() && cb.eq_ignore_ascii_case(want_bot) {
                        let short_matches = compat
                            .short_name
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .is_none_or(|cs| {
                                want_short.is_empty()
                                    || cs.eq_ignore_ascii_case(want_short)
                                    || want_short.eq_ignore_ascii_case("app")
                            });
                        if short_matches {
                            return Some(pkg.app_id.clone());
                        }
                    }
                }
            }
        }
    }
    None
}

/// Resolves the paired/first-party `.fapp` reverse-DNS `app_id` for a `MiniAppRecord`
/// from first-party flagship metadata, `fabushi-app://` `web_url`, or authorized `.fapp` store rows.
pub fn resolve_paired_fapp_app_id(db: &ServerDatabase, app: &MiniAppRecord) -> Option<String> {
    if is_first_party_fabushi_miniapp(app) {
        return Some(fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID.to_string());
    }
    if let Some(orig) = hm::extract_canonical_fapp_origin(&app.web_url) {
        if let Some(id) = orig.strip_prefix("fabushi-app://") {
            return Some(id.to_string());
        }
    }
    let clean_app_id = app.app_id.trim();
    if fabushi_harness::apps::is_valid_app_id(clean_app_id) {
        return Some(clean_app_id.to_string());
    }
    let packages = db.list_fapp_packages_meta().unwrap_or_default();
    match_fapp_meta_for_miniapp(db, &packages, app)
}

/// Looks up a registered `MiniAppRecord` legitimately paired with a `.fapp` reverse-DNS `app_id`
/// (or a canonical `fabushi-app://<app_id>` URI).
pub fn find_miniapp_by_fapp_app_id(db: &ServerDatabase, fapp_app_id: &str) -> Option<MiniAppRecord> {
    let raw = fapp_app_id.trim();
    if raw.is_empty() {
        return None;
    }
    let normalized_uri_id = hm::extract_canonical_fapp_origin(raw)
        .and_then(|origin| origin.strip_prefix("fabushi-app://").map(str::to_string));
    let want = normalized_uri_id.as_deref().unwrap_or(raw);
    if want.eq_ignore_ascii_case(fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID) {
        if let Ok(Some(rec)) = db.get_mini_app("fabushi_bot", "fabushi") {
            return Some(rec);
        }
    }
    let packages = db.list_fapp_packages_meta().ok()?;
    for pkg in packages {
        if !pkg.app_id.eq_ignore_ascii_case(want) {
            continue;
        }
        if let Ok(manifest) = serde_json::from_str::<
            gpui_telegram_proto::miniapp_package_contracts::FabushiAppManifestV1,
        >(&pkg.manifest_json)
        {
            if let Some(compat) = manifest.compat.as_ref() {
                if let Some(cb) = compat
                    .bot_username
                    .as_deref()
                    .map(|s| s.trim().trim_start_matches('@'))
                    .filter(|s| !s.is_empty())
                {
                    if let Some(cs) = compat
                        .short_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if let Ok(Some(rec)) = db.get_mini_app(cb, cs) {
                            if is_authorized_fapp_compat_pairing(db, &pkg, &rec) {
                                return Some(rec);
                            }
                            continue;
                        }
                    }
                    if let Ok(Some(bot)) = db.get_bot_by_username(cb) {
                        if let Ok(apps) = db.list_mini_apps_for_bot(bot.bot_user_id) {
                            if let Some(first) = apps
                                .into_iter()
                                .find(|rec| is_authorized_fapp_compat_pairing(db, &pkg, rec))
                            {
                                return Some(first);
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

/// Builds Layer-1 `BoundMiniAppContext` entries for all Mini Apps bound to a bot, including
/// declared manifests, cached discovered tools/resources, paired `.fapp` IDs, and per-user live
/// state for ALL apps (including external/WASM Mini Apps).
pub fn build_bound_miniapp_contexts(
    state: &AppState,
    user_id: i64,
    bot: Option<&BotRegistryRecord>,
    apps: &[MiniAppRecord],
) -> Vec<hm::BoundMiniAppContext> {
    let is_first_party = is_verified_first_party_bot(state, bot);
    let fapp_packages = state.db.list_fapp_packages_meta().unwrap_or_default();
    let mut out = Vec::with_capacity(apps.len());
    for app in apps {
        let manifest = parse_record_manifest(app).map(|m| proto_manifest_to_harness(&m));
        let runtime_tools: Vec<hm::MiniAppToolSpec> = parse_record_discovered_tools(app)
            .iter()
            .map(|t| proto_tool_to_harness(&t.to_tool_spec()))
            .collect();
        let runtime_resources: Vec<hm::MiniAppResourceSpec> =
            parse_record_discovered_resources(app)
                .iter()
                .map(proto_resource_to_harness)
                .collect();
        let live_state_summary = state
            .db
            .get_latest_mini_app_live_state(user_id, &app.app_id)
            .ok()
            .flatten()
            .filter(|v| !v.is_null() && v.as_object().is_none_or(|m| !m.is_empty()));
        let is_open = state
            .webmcp_broker
            .current_mode(user_id, &app.bot_username, &app.short_name)
            != proto::MiniAppControlMode::Idle;
        let fapp_app_id = match_fapp_meta_for_miniapp(&state.db, &fapp_packages, app);

        out.push(hm::BoundMiniAppContext {
            bot_username: app.bot_username.clone(),
            short_name: app.short_name.clone(),
            title: app.title.clone(),
            description: app.description.clone(),
            web_url: app.web_url.clone(),
            is_verified_first_party: is_first_party,
            manifest,
            runtime_tools,
            runtime_resources,
            live_state_summary,
            is_open,
            fapp_app_id,
        });
    }
    out
}

// ============================================================================
// Proactive Capability & Live State Persistence
// ============================================================================

/// Validates a capability sync / live WebMCP response origin against the Mini App's
/// registered `web_url` and (when known) its paired/first-party `.fapp` `app_id`.
///
/// Permits verified `fabushi-app://<app_id>` origins for paired/first-party `.fapp` apps
/// (including dual-mode apps with an HTTPS `web_url`), while rejecting mismatched `.fapp`
/// origins, spoofed HTTP(S) origins, and opaque `"null"`/`"*"` origins.
pub fn verify_sync_origin_with_fapp(
    app: &MiniAppRecord,
    paired_fapp_app_id: Option<&str>,
    observed_origin: Option<&str>,
    iframe_origin: Option<&str>,
) -> Result<(), String> {
    let clean_iframe = iframe_origin.map(str::trim).filter(|s| !s.is_empty());
    let clean_observed = observed_origin.map(str::trim).filter(|s| !s.is_empty());
    let explicit_empty = clean_iframe.is_none()
        && clean_observed.is_none()
        && (iframe_origin.is_some() || observed_origin.is_some());

    let is_external = is_external_miniapp_url(&app.web_url, &app.bot_username, &app.short_name);
    let web_fapp_origin = hm::extract_canonical_fapp_origin(&app.web_url);
    let is_fapp_url = web_fapp_origin.is_some();

    let effective_fapp_id: Option<String> = paired_fapp_app_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            web_fapp_origin
                .as_deref()
                .and_then(|o| o.strip_prefix("fabushi-app://").map(ToString::to_string))
        })
        .or_else(|| {
            is_first_party_fabushi_miniapp(app)
                .then(|| fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID.to_string())
        });

    let Some(obs) = clean_iframe.or(clean_observed) else {
        if explicit_empty && (is_external || is_fapp_url) {
            return Err(
                hm::MiniAppUrlPolicyError::MissingOrigin { raw: String::new() }.to_string(),
            );
        }
        return Ok(());
    };

    if obs.eq_ignore_ascii_case("null") || obs == "*" {
        return Err(hm::MiniAppUrlPolicyError::MissingOrigin {
            raw: obs.to_string(),
        }
        .to_string());
    }

    if obs.to_ascii_lowercase().starts_with("fabushi-app:") {
        let canonical_obs = hm::extract_canonical_fapp_origin(obs).ok_or_else(|| {
            hm::MiniAppUrlPolicyError::InvalidUrl {
                url: obs.to_string(),
                reason: "expected canonical fabushi-app://<app_id> origin".to_string(),
            }
            .to_string()
        })?;
        let reg_opt = (!app.web_url.trim().is_empty()).then_some(app.web_url.as_str());
        hm::validate_miniapp_origin_with_fapp(
            reg_opt,
            effective_fapp_id.as_deref(),
            Some(&canonical_obs),
        )
        .map_err(|e| e.to_string())?;
        return Ok(());
    }

    if !is_external && !is_fapp_url {
        return Ok(());
    }

    let reg_opt = (!app.web_url.trim().is_empty()).then_some(app.web_url.as_str());
    match hm::validate_miniapp_origin_with_fapp(reg_opt, effective_fapp_id.as_deref(), Some(obs)) {
        Ok(_) => Ok(()),
        Err(orig_err) => {
            if is_first_party_fabushi_miniapp(app)
                && (is_legacy_flagship_http_url(&app.web_url)
                    || proto::is_dead_placeholder_miniapp_url(&app.web_url))
            {
                let public_base = std::env::var("PUBLIC_BASE_URL")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| crate::config::DEFAULT_PUBLIC_BASE_URL.to_string());
                if hm::validate_miniapp_origin_with_fapp(
                    Some(&public_base),
                    effective_fapp_id.as_deref(),
                    Some(obs),
                )
                .is_ok()
                {
                    return Ok(());
                }
            }
            Err(orig_err.to_string())
        }
    }
}

/// Validates sync origin using both the `MiniAppRecord` and paired `.fapp` store lookup.
pub fn verify_sync_origin(
    db: &ServerDatabase,
    app: &MiniAppRecord,
    observed_origin: Option<&str>,
    iframe_origin: Option<&str>,
) -> Result<(), String> {
    let paired_fapp_id = resolve_paired_fapp_app_id(db, app);
    verify_sync_origin_with_fapp(app, paired_fapp_id.as_deref(), observed_origin, iframe_origin)
}

/// Validates origin, sanitizes tools/resources/state, and persists a `MiniAppCapabilitiesSyncPayload`.
/// Returns `Ok(true)` if the target Mini App existed and was updated, `Ok(false)` if not found.
pub fn apply_capabilities_sync(
    db: &ServerDatabase,
    user_id: i64,
    payload: &proto::MiniAppCapabilitiesSyncPayload,
) -> Result<bool, String> {
    let Some(app) = db
        .get_mini_app(&payload.bot_username, &payload.short_name)
        .map_err(|e| e.to_string())?
    else {
        debug!(
            bot = %payload.bot_username,
            short = %payload.short_name,
            "Ignoring MiniAppCapabilitiesSync for unknown Mini App"
        );
        return Ok(false);
    };

    verify_sync_origin(
        db,
        &app,
        payload.observed_origin.as_deref(),
        payload.iframe_origin.as_deref(),
    )?;

    persist_runtime_capabilities_and_state(
        db,
        user_id,
        &app,
        &payload.tools,
        &payload.resources,
        payload.state_summary.as_ref(),
    )?;
    Ok(true)
}

/// Automatically caches discovered tools, resources, and per-user live state returned by any
/// live WebMCP RPC (`discover`, `get_state`, `call_tool`, `read_resource`).
pub fn cache_live_webmcp_response(
    db: &ServerDatabase,
    user_id: i64,
    app: &MiniAppRecord,
    resp: &proto::MiniAppWebMcpResponse,
) {
    if let Err(err) = verify_sync_origin(
        db,
        app,
        resp.observed_origin.as_deref(),
        resp.iframe_origin.as_deref(),
    ) {
        warn!(
            app_id = %app.app_id,
            error = %err,
            "Skipping WebMCP capability cache update due to origin mismatch"
        );
        return;
    }
    let resources_slice: &[proto::MiniAppResourceSpec] =
        resp.resources.as_deref().unwrap_or(&[]);
    if let Err(err) = persist_runtime_capabilities_and_state(
        db,
        user_id,
        app,
        &resp.tools,
        resources_slice,
        resp.state_summary.as_ref(),
    ) {
        debug!(app_id = %app.app_id, error = %err, "Failed caching live WebMCP response");
    }
}

fn persist_runtime_capabilities_and_state(
    db: &ServerDatabase,
    user_id: i64,
    app: &MiniAppRecord,
    incoming_tools: &[proto::WebMcpToolDescriptor],
    incoming_resources: &[proto::MiniAppResourceSpec],
    state_summary: Option<&Value>,
) -> Result<(), String> {
    let clean_tools = sanitize_webmcp_descriptors(incoming_tools);
    let clean_resources = sanitize_proto_resources(incoming_resources);

    if !clean_tools.is_empty() || !clean_resources.is_empty() {
        let next_tools_json = if clean_tools.is_empty() {
            app.discovered_tools_json.clone()
        } else {
            serde_json::to_string(&clean_tools).unwrap_or_else(|_| "[]".to_string())
        };
        let next_resources_json = if clean_resources.is_empty() {
            app.discovered_resources_json.clone()
        } else {
            serde_json::to_string(&clean_resources).unwrap_or_else(|_| "[]".to_string())
        };
        let now_ms = chrono::Utc::now().timestamp_millis();
        db.update_mini_app_discovered_capabilities(
            &app.app_id,
            &next_tools_json,
            &next_resources_json,
            now_ms,
        )
        .map_err(|e| e.to_string())?;
    }

    if let Some(st) = state_summary.filter(|v| !v.is_null()) {
        if let Ok(serialized) = serde_json::to_string(st) {
            if serialized.len() <= MAX_CACHED_STATE_JSON_BYTES {
                db.upsert_mini_app_live_state(user_id, &app.app_id, &serialized)
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

// ============================================================================
// SSRF-Safe Manifest Auto-Discovery Fetcher
// ============================================================================

/// Derives `<origin>/.well-known/fabushi-miniapp.json` from a public HTTP(S) `web_url`.
pub fn derive_well_known_manifest_url(web_url: &str) -> Option<String> {
    let origin = hm::extract_canonical_origin(web_url).ok()?;
    Some(format!("{origin}/.well-known/fabushi-miniapp.json"))
}

/// Fetches a remote FAMAP v1 manifest with strict SSRF checks (`validate_manifest_fetch_url` +
/// DNS-pinned `security::ssrf::validate_outbound_url`), per-hop redirect re-validation,
/// 5s timeout, and a hard 256 KiB streaming body cap.
pub async fn fetch_remote_manifest_ssrf_safe(
    raw_url: &str,
) -> Result<(proto::MiniAppCapabilityManifest, String), String> {
    let mut current_url = raw_url.trim().to_string();
    for hop in 0..=MAX_REDIRECT_HOPS {
        hm::validate_manifest_fetch_url(&current_url).map_err(|e| e.to_string())?;
        let validated = validate_outbound_url(&current_url, false).await?;
        let client = build_ssrf_safe_http_client(
            &validated,
            Duration::from_secs(3),
            MANIFEST_FETCH_TIMEOUT,
        )
        .map_err(|e| format!("Failed building SSRF-safe HTTP client: {e}"))?;

        let resp = client
            .get(validated.url.clone())
            .header(reqwest::header::ACCEPT, "application/json")
            .header(reqwest::header::USER_AGENT, "Fabushi-FAMAP/1.0")
            .send()
            .await
            .map_err(|e| format!("Failed fetching Mini-App manifest from {current_url}: {e}"))?;

        let status = resp.status();
        if status.is_redirection() {
            if hop >= MAX_REDIRECT_HOPS {
                return Err("Too many redirects while fetching Mini-App manifest".to_string());
            }
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Manifest redirect missing Location header".to_string())?;
            let next = validated
                .url
                .join(location)
                .map_err(|e| format!("Invalid redirect URL '{location}': {e}"))?;
            current_url = next.to_string();
            continue;
        }

        if !status.is_success() {
            return Err(format!(
                "Remote manifest endpoint {current_url} returned HTTP {}",
                status.as_u16()
            ));
        }

        let body_bytes = read_response_bytes_bounded(resp, MAX_REMOTE_MANIFEST_BYTES).await?;
        let raw_manifest: proto::MiniAppCapabilityManifest =
            serde_json::from_slice(&body_bytes)
                .map_err(|e| format!("Invalid FAMAP manifest JSON at {current_url}: {e}"))?;
        let clean = sanitize_proto_manifest(&raw_manifest);
        return Ok((clean, current_url));
    }
    Err("Manifest fetch exceeded maximum redirects".to_string())
}

/// Applies inline manifest (if provided) or triggers bounded SSRF-safe auto-discovery for a
/// published Mini App, returning the refreshed `MiniAppRecord`.
pub async fn apply_publish_manifest_and_autodiscover(
    state: &Arc<AppState>,
    app: MiniAppRecord,
    inline_manifest: Option<proto::MiniAppCapabilityManifest>,
    explicit_manifest_url: Option<&str>,
) -> Result<MiniAppRecord, String> {
    let clean_url_opt = explicit_manifest_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    if let Some(raw_manifest) = inline_manifest {
        let sanitized = sanitize_proto_manifest(&raw_manifest);
        let manifest_json = serde_json::to_string(&sanitized)
            .map_err(|e| format!("Failed serializing capability manifest: {e}"))?;
        let stored_url = clean_url_opt
            .as_deref()
            .filter(|u| Url::parse(u).is_ok_and(|p| matches!(p.scheme(), "http" | "https")))
            .unwrap_or("");
        let now_ms = chrono::Utc::now().timestamp_millis();
        return state
            .db
            .update_mini_app_manifest(&app.app_id, &manifest_json, stored_url, now_ms)
            .map_err(|e| e.to_string());
    }

    if let Some(explicit_url) = clean_url_opt {
        hm::validate_manifest_fetch_url(&explicit_url).map_err(|e| e.to_string())?;
        let now_ms = chrono::Utc::now().timestamp_millis();
        let updated = state
            .db
            .update_mini_app_manifest(
                &app.app_id,
                &app.capability_manifest_json,
                &explicit_url,
                now_ms,
            )
            .map_err(|e| e.to_string())?;
        let db = Arc::clone(&state.db);
        let app_id = updated.app_id.clone();
        tokio::spawn(async move {
            match fetch_remote_manifest_ssrf_safe(&explicit_url).await {
                Ok((manifest, resolved_url)) => {
                    if let Ok(json_str) = serde_json::to_string(&manifest) {
                        let ts = chrono::Utc::now().timestamp_millis();
                        let _ = db.update_mini_app_manifest(&app_id, &json_str, &resolved_url, ts);
                    }
                }
                Err(err) => {
                    debug!(app_id = %app_id, url = %explicit_url, error = %err, "Background manifest_url fetch failed");
                }
            }
        });
        return Ok(updated);
    }

    if is_external_miniapp_url(&app.web_url, &app.bot_username, &app.short_name) {
        if let Some(well_known) = derive_well_known_manifest_url(&app.web_url) {
            if hm::validate_manifest_fetch_url(&well_known).is_ok() {
                let db = Arc::clone(&state.db);
                let app_id = app.app_id.clone();
                tokio::spawn(async move {
                    match fetch_remote_manifest_ssrf_safe(&well_known).await {
                        Ok((manifest, resolved_url)) => {
                            if let Ok(json_str) = serde_json::to_string(&manifest) {
                                let ts = chrono::Utc::now().timestamp_millis();
                                let _ = db.update_mini_app_manifest(
                                    &app_id,
                                    &json_str,
                                    &resolved_url,
                                    ts,
                                );
                            }
                        }
                        Err(err) => {
                            debug!(app_id = %app_id, url = %well_known, error = %err, "Opportunistic well-known manifest discovery skipped/failed");
                        }
                    }
                });
            }
        }
    }

    Ok(app)
}

// ============================================================================
// Headless ServerAction / Hybrid Execution
// ============================================================================

/// Resolves the target `ServerAction` HTTP endpoint for a tool call or resource read, if the
/// Mini App's declared capability manifest allows headless `ServerAction` / `Hybrid` execution.
pub fn resolve_server_action_endpoint(
    app: &MiniAppRecord,
    operation: &str,
    tool_name: Option<&str>,
) -> Option<(String, Option<proto::MiniAppToolSpec>)> {
    let manifest = parse_record_manifest(app)?;
    let base_action_url = manifest
        .server_action_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if operation == "read_resource" {
        return base_action_url.map(|u| (u.to_string(), None));
    }

    let tname = tool_name?.trim();
    let spec = manifest
        .tools
        .iter()
        .find(|t| t.name.eq_ignore_ascii_case(tname))?;

    if !matches!(
        spec.execution_surface,
        proto::MiniAppExecutionSurface::ServerAction | proto::MiniAppExecutionSurface::Hybrid
    ) {
        return None;
    }

    let endpoint = if let Some(path_or_url) = spec
        .server_action_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if path_or_url.starts_with("http://") || path_or_url.starts_with("https://") {
            path_or_url.to_string()
        } else if let Some(base) = base_action_url.and_then(|u| Url::parse(u).ok()) {
            base.join(path_or_url).ok()?.to_string()
        } else if let Ok(base) = Url::parse(&app.web_url) {
            base.join(path_or_url).ok()?.to_string()
        } else {
            return None;
        }
    } else {
        base_action_url?.to_string()
    };

    Some((endpoint, Some(spec.clone())))
}

/// Checks if a declared manifest tool is exclusively `ServerAction` (should skip desktop WebMCP).
pub fn is_server_action_only_tool(app: &MiniAppRecord, tool_name: &str) -> bool {
    parse_record_manifest(app).is_some_and(|m| {
        m.tools.iter().any(|t| {
            t.name.eq_ignore_ascii_case(tool_name.trim())
                && t.execution_surface == proto::MiniAppExecutionSurface::ServerAction
        })
    })
}

/// Signs fresh Telegram `WebAppData` HMAC `initData` for `(caller_uid, bot.bot_token)`.
pub fn sign_server_action_init_data(
    db: &ServerDatabase,
    caller_uid: UserId,
    bot: &BotRegistryRecord,
    chat_id: i64,
) -> String {
    let user_rec = db.get_user(caller_uid).ok().flatten();
    let user_obj = json!({
        "id": caller_uid.0,
        "first_name": user_rec.as_ref().map(|u| u.first_name.as_str()).unwrap_or("User"),
        "last_name": user_rec.as_ref().and_then(|u| u.last_name.as_deref()),
        "username": user_rec.as_ref().and_then(|u| u.username.as_deref()),
        "language_code": "zh-hans",
        "allows_write_to_pm": true,
    });
    let user_json = serde_json::to_string(&user_obj).unwrap_or_else(|_| "{}".into());
    let query_id = format!("AAFA{}", &uuid::Uuid::new_v4().simple().to_string()[..14]);
    let auth_date = chrono::Utc::now().timestamp();
    let chat_instance = if chat_id > 0 {
        chat_id.to_string()
    } else {
        format!("app_{}", bot.bot_user_id)
    };
    let params = vec![
        ("auth_date".to_string(), auth_date.to_string()),
        ("chat_instance".to_string(), chat_instance),
        ("chat_type".to_string(), "sender".to_string()),
        ("query_id".to_string(), query_id),
        ("user".to_string(), user_json),
    ];
    let (raw_init_data, _, _) = sign_webapp_init_data(&bot.bot_token, &params);
    raw_init_data
}

/// Defensively strips and revokes any process-local `_fabushi_host_file_leases` recursively so
/// host file descriptors can never leave this process over remote WebSocket or HTTP `ServerAction`.
pub(crate) fn strip_and_revoke_host_file_leases(value: &mut Value) {
    let mut lease_ids = hm::HostFileLeaseRegistry::extract_and_strip_lease_ids(value);
    collect_and_strip_nested_host_file_leases(value, &mut lease_ids);
    if !lease_ids.is_empty() {
        hm::global_host_file_lease_registry().revoke_leases(&lease_ids);
    }
}

fn collect_and_strip_nested_host_file_leases(value: &mut Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            if let Some(removed) = map.remove(hm::WEBMCP_HOST_FILE_LEASES_ARG_KEY) {
                if let Some(arr) = removed.as_array() {
                    for item in arr {
                        if let Some(id) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                            out.push(id.to_string());
                        }
                    }
                } else if let Some(id) = removed.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    out.push(id.to_string());
                }
            }
            for v in map.values_mut() {
                collect_and_strip_nested_host_file_leases(v, out);
            }
        }
        Value::Array(arr) => {
            for item in arr.iter_mut() {
                collect_and_strip_nested_host_file_leases(item, out);
            }
        }
        _ => {}
    }
}

/// Builds the bounded JSON body sent to a headless Mini-App `ServerAction` HTTP endpoint.
///
/// Enforces `DEFAULT_REMOTE_MAX_INLINE_FILE_BYTES` (1 MiB) on `_fabushi_files` entries and strips
/// any process-local `_fabushi_host_file_leases` so remote ServerAction calls never leak local
/// handles or blow Axum/proxy body limits while preserving verified `file_name`, `mime_type`,
/// `size_bytes`, `sha256`, and bounded `text_preview`.
pub fn build_server_action_request_body(
    tool_name: &str,
    arguments: &Value,
    resource_uri: Option<&str>,
    caller_uid: UserId,
    chat_id: i64,
) -> Value {
    let mut bounded_arguments =
        hm::strip_oversized_inline_content(arguments, hm::DEFAULT_REMOTE_MAX_INLINE_FILE_BYTES);
    strip_and_revoke_host_file_leases(&mut bounded_arguments);
    json!({
        "tool_name": tool_name,
        "arguments": bounded_arguments,
        "resource_uri": resource_uri,
        "user_id": caller_uid.0,
        "chat_id": chat_id,
    })
}

/// Executes a headless `ServerAction` / `Hybrid` Mini-App tool call or resource read over HTTP
/// with strict SSRF validation, fresh `WebAppData` HMAC `X-Telegram-Init-Data`, 10s timeout,
/// and 256 KiB bounded body reading.
#[allow(clippy::too_many_arguments)]
pub async fn invoke_miniapp_server_action(
    db: &ServerDatabase,
    app: &MiniAppRecord,
    bot: &BotRegistryRecord,
    caller_uid: UserId,
    chat_id: i64,
    endpoint_url: &str,
    tool_name: &str,
    arguments: &Value,
    resource_uri: Option<&str>,
) -> Result<Value, String> {
    hm::validate_manifest_fetch_url(endpoint_url).map_err(|e| e.to_string())?;
    let validated = validate_outbound_url(endpoint_url, false).await?;
    let client =
        build_ssrf_safe_http_client(&validated, Duration::from_secs(3), SERVER_ACTION_TIMEOUT)
            .map_err(|e| format!("Failed building SSRF-safe ServerAction client: {e}"))?;

    let init_data = sign_server_action_init_data(db, caller_uid, bot, chat_id);
    let body_payload =
        build_server_action_request_body(tool_name, arguments, resource_uri, caller_uid, chat_id);

    let resp = client
        .post(validated.url.clone())
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::ACCEPT, "application/json")
        .header("X-Telegram-Init-Data", &init_data)
        .header(reqwest::header::USER_AGENT, "Fabushi-FAMAP/1.0")
        .json(&body_payload)
        .send()
        .await
        .map_err(|e| format!("Mini-App ServerAction request to {endpoint_url} failed: {e}"))?;

    let status = resp.status();
    let bytes = read_response_bytes_bounded(resp, MAX_SERVER_ACTION_RESPONSE_BYTES).await?;
    let observed_origin = hm::extract_canonical_origin(endpoint_url).ok();

    let parsed_val: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        let text = String::from_utf8_lossy(&bytes);
        json!({
            "ok": status.is_success(),
            "summary": hm::sanitize_untrusted_text(&text, 400),
            "data": {},
        })
    });

    if !status.is_success() {
        let err_summary = parsed_val
            .get("summary")
            .or_else(|| parsed_val.get("error"))
            .and_then(Value::as_str)
            .unwrap_or("Mini-App ServerAction returned an error");
        return Err(format!(
            "Mini-App ServerAction HTTP {}: {}",
            status.as_u16(),
            err_summary
        ));
    }

    let rich: proto::MiniAppRichToolResult = serde_json::from_value(parsed_val.clone())
        .unwrap_or_else(|_| proto::MiniAppRichToolResult {
            ok: parsed_val
                .get("ok")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            summary: parsed_val
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            data: parsed_val.clone(),
            state_summary: parsed_val.get("state_summary").cloned(),
            buttons: Vec::new(),
            media_urls: Vec::new(),
        });

    if !rich.ok {
        let err_detail = if !rich.summary.trim().is_empty() {
            rich.summary.clone()
        } else {
            parsed_val
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Mini-App ServerAction reported failure")
                .to_string()
        };
        return Err(err_detail);
    }

    if let Some(ref st) = rich.state_summary {
        if !st.is_null() {
            if let Ok(st_str) = serde_json::to_string(st) {
                if st_str.len() <= MAX_CACHED_STATE_JSON_BYTES {
                    let _ = db.upsert_mini_app_live_state(caller_uid.0 as i64, &app.app_id, &st_str);
                }
            }
        }
    }

    let mut payload = json!({
        "success": true,
        "mode": "server_action",
        "execution_surface": "server_action",
        "observed_origin": observed_origin,
        "iframe_origin": Value::Null,
        "registered_web_url": app.web_url,
        "takeover_triggered": false,
        "bot_username": app.bot_username,
        "short_name": app.short_name,
        "app_title": app.title,
        "tool_name": tool_name,
        "resource_uri": resource_uri,
        "summary": rich.summary,
        "result": rich,
        "state_summary": rich.state_summary,
    });
    if let Some(fapp_id) = resolve_paired_fapp_app_id(db, app) {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("fapp_app_id".to_string(), json!(fapp_id));
        }
    }
    Ok(payload)
}

/// Finds an inline resource preview from a Mini App's declared manifest or cached discovered
/// resources for offline `webmcp_read_resource` fallback.
pub fn lookup_cached_resource_spec(
    app: &MiniAppRecord,
    resource_uri: &str,
) -> Option<proto::MiniAppResourceSpec> {
    let needle = resource_uri.trim();
    if let Some(manifest) = parse_record_manifest(app) {
        if let Some(res) = manifest.resources.into_iter().find(|r| r.uri == needle) {
            return Some(res);
        }
    }
    parse_record_discovered_resources(app)
        .into_iter()
        .find(|r| r.uri == needle)
}

/// Returns true if a tool name/error looks like a non-macOS desktop client lacking embedded WebView.
pub fn is_desktop_webview_unavailable_error(err: Option<&str>) -> bool {
    let Some(msg) = err else {
        return false;
    };
    let lower = msg.to_ascii_lowercase();
    lower.contains("desktop_webview_unavailable")
        || lower.contains("embedded webview is not available")
        || lower.contains("webview_unavailable")
}

/// Returns true when a desktop WebMCP RPC error indicates the desktop window/bridge failed to
/// respond, timed out, or was not ready/closed (rather than a Mini-App domain/validation error),
/// making a Hybrid `ServerAction` fallback safe and appropriate.
pub fn is_desktop_webmcp_fallbackable_error(err: Option<&str>) -> bool {
    if is_desktop_webview_unavailable_error(err) {
        return true;
    }
    let Some(msg) = err else {
        return false;
    };
    let lower = msg.to_ascii_lowercase();
    lower.contains("timed out after")
        || lower.contains("waiting for client webmcp response")
        || lower.contains("webmcp client rpc channel dropped")
        || lower.contains("桌面窗口未在超时时间内响应")
        || lower.contains("小程序内部工具调用超时")
        || lower.contains("小程序内嵌页面尚未就绪")
        || lower.contains("桌面窗口已关闭")
        || lower.contains("webview closed")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_miniapp_record(bot_username: &str, short_name: &str, web_url: &str) -> MiniAppRecord {
        MiniAppRecord {
            app_id: format!("app_{bot_username}_{short_name}"),
            bot_user_id: 600_001,
            bot_username: bot_username.to_string(),
            short_name: short_name.to_string(),
            title: "Test MiniApp".to_string(),
            description: "Desc".to_string(),
            category: "tools".to_string(),
            icon_emoji: "🪷".to_string(),
            web_url: web_url.to_string(),
            ui_schema_json: "{}".to_string(),
            peer_types_json: "[]".to_string(),
            is_published: true,
            is_attach_enabled: true,
            install_count: 0,
            created_by_nl: false,
            created_at: 0,
            updated_at: 0,
            header_color: String::new(),
            background_color: String::new(),
            capability_manifest_json: String::new(),
            manifest_url: String::new(),
            discovered_tools_json: "[]".to_string(),
            discovered_resources_json: "[]".to_string(),
            capabilities_updated_at: 0,
        }
    }

    #[test]
    fn verify_sync_origin_allows_public_origin_for_first_party_dead_placeholder_and_legacy_http() {
        let public_base = std::env::var("PUBLIC_BASE_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| crate::config::DEFAULT_PUBLIC_BASE_URL.to_string());
        let expected_public_origin =
            hm::extract_canonical_origin(&public_base).expect("valid public base origin");

        for legacy_url in [
            "https://dharma.fabushi.app",
            "http://dharma.fabushi.app/app",
            "http://34.46.77.133/",
        ] {
            let flagship = test_miniapp_record("fabushi_bot", "fabushi", legacy_url);
            assert!(
                verify_sync_origin_with_fapp(
                    &flagship,
                    Some("com.fabushi.global-dharma"),
                    Some(&expected_public_origin),
                    None,
                )
                .is_ok(),
                "first-party flagship with legacy/dead URL {legacy_url} should accept canonical public origin {expected_public_origin}"
            );
            assert!(
                verify_sync_origin_with_fapp(
                    &flagship,
                    Some("com.fabushi.global-dharma"),
                    Some("fabushi-app://com.fabushi.global-dharma"),
                    None,
                )
                .is_ok(),
                "first-party flagship with legacy/dead URL {legacy_url} should accept fabushi-app:// origin"
            );
            assert!(
                verify_sync_origin_with_fapp(
                    &flagship,
                    Some("com.fabushi.global-dharma"),
                    Some("https://evil.example"),
                    None,
                )
                .is_err(),
                "spoofed origin must still be rejected for {legacy_url}"
            );
        }

        let third_party =
            test_miniapp_record("partner_bot", "notes", "https://dharma.fabushi.app/app");
        assert!(
            verify_sync_origin_with_fapp(
                &third_party,
                None,
                Some(&expected_public_origin),
                None,
            )
            .is_err(),
            "non-first-party miniapp with dead placeholder URL must NOT inherit canonical public origin"
        );
    }
}
