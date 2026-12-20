//! Unified Layer-1 Federated Site-as-a-Bot & Open Swipe Ecosystem kernel (`fabushi_harness::federation`).
//!
//! Enables any external website (knowledge bases like `sarvakosa.com`, independent e-commerce
//! stores, H5/3D MiniApps & Games, or RSS/JSON Feed publishers) to onboard via a single URL
//! as a first-class Fabushi Bot with identity, security-scanned Skills, external MiniApp/Game
//! manifests, and decentralized Swipe Feed items.

pub mod discovery;
pub mod parsers;
pub mod parsers_commerce;
pub mod parsers_web;
pub mod store;
pub mod types;

#[cfg(test)]
mod tests;

pub use discovery::{
    build_federation_http_client, discover_site, invoke_readonly_skill_endpoint,
};
pub use parsers::{
    ParsedNativeSiteManifest, app_to_swipe_feed_item, parse_json_feed_v1_1,
    parse_native_site_manifest,
};
pub use parsers_commerce::{
    format_minor_price, infer_zero_code_tier, parse_ai_knowledge_and_openapi,
    parse_decimal_to_cents, parse_geo_search_results, parse_shopify_products_json,
    parse_ucp_profile_json, parse_woocommerce_products_json,
};
pub use parsers_web::{
    HtmlDiscoveryMeta, deterministic_site_bot_id, ensure_same_origin_public_url,
    extract_origin_and_domain, normalize_site_input_url, parse_atom_or_rss_xml,
    parse_html_discovery_meta, sanitize_federated_slug,
};
pub use store::FabushiFederationService;
pub use types::{
    DiscoveredSiteBundle, DiscoveryTier, FABUSHI_SITE_SCHEMA_V1, FederatedActionButton,
    FederatedBotIdentity, FederatedCommerceMeta, FederatedEcosystemApp, FederatedFeedChannel,
    FederatedFeedItem, FederatedFeedQuery, FederatedFetchPolicy, FederatedItemKind,
    FederatedMediaMeta, FederatedSiteRecord, FederatedSkillEndpoint, FederatedSkillSpec,
    FederationError, MAX_APPS_PER_FEDERATED_SITE, MAX_FEDERATION_RESPONSE_BYTES,
    MAX_ITEMS_PER_FEDERATED_SITE, MAX_SKILLS_PER_FEDERATED_SITE, SiteOnboardingReport,
    SkillInvocationResult, parse_interactive_asset_kind,
};
