//! Fabushi AI-Native Mini-App Protocol (FAMAP v1) Layer-1 kernel.
//!
//! Unifies declarative & runtime capability manifests, general-purpose intent matching
//! (including JSON Schema `enum` matching with zero hardcoded domain strings), first-class
//! tool projection (`miniapp__<short>__<tool>`), injection-safe prompt rendering, value-bound
//! approval & SSRF/origin security policy, Channel-B `[BROWSER_HOST_FACTS]` formatting,
//! random-nonce output fencing, and the idempotent v2 WebMCP JS bridge + origin-locked iframe relay.

pub mod file_attachment;
mod file_attachment_policy;
#[cfg(test)]
mod file_attachment_tests;
pub mod file_lease;
mod intent;
pub mod manifest;
pub mod origin;
pub mod policy;
pub mod projection;
pub mod sdk_js;
mod sdk_relay_js;

pub use file_attachment::{
    DEFAULT_LOCAL_MAX_INLINE_FILE_BYTES, DEFAULT_REMOTE_MAX_INLINE_FILE_BYTES,
    MAX_TEXT_PREVIEW_BYTES, ResolvedWebMcpFileArgs, WEBMCP_FILES_ARG_KEY, WebMcpFileAttachment,
    WebMcpFileResolutionPolicy, has_resolved_webmcp_files, resolve_webmcp_file_arguments,
    resolve_webmcp_file_arguments_staged, strip_oversized_inline_content,
};
pub use file_lease::{
    DEFAULT_HEADLESS_MAX_FILE_BYTES, HOST_FILE_LEASE_TTL_SECS, HostFileLeaseRegistry,
    MAX_ACTIVE_HOST_FILE_LEASES, StagedHostFile, StagedWebMcpFileArgs,
    UNLIMITED_WEBMCP_FILE_BYTES, WEBMCP_HOST_FILE_LEASES_ARG_KEY,
    global_host_file_lease_registry,
};
pub use intent::{
    MatchedMiniApp, MatchedMiniAppTool, MiniAppIntentMatch, match_bound_miniapps_for_turn,
};
pub use manifest::{
    BUILTIN_DOM_FALLBACK_TOOLS, BoundMiniAppContext, FAMAP_SCHEMA_VERSION,
    MAX_MANIFEST_KEYWORDS, MAX_MANIFEST_RESOURCES, MAX_MANIFEST_TOOLS, MAX_TOOL_EXAMPLES,
    MAX_TOOL_INTENTS, MergedMiniAppCapabilities, MergedMiniAppResource, MergedMiniAppTool,
    MiniAppApprovalPolicy, MiniAppCapabilityManifest, MiniAppExecutionSurface,
    MiniAppResourceSpec, MiniAppRoutingPolicy, MiniAppToolAnnotations, MiniAppToolSpec,
    MiniAppUiMode, is_dom_fallback_tool, is_valid_resource_uri, is_valid_tool_name,
    merge_capabilities, sanitize_manifest, sanitize_untrusted_text,
};
pub use origin::{
    MiniAppOriginVerdict, MiniAppUrlPolicyError, extract_canonical_fapp_origin,
    extract_canonical_miniapp_origin, extract_canonical_origin, validate_manifest_fetch_url,
    validate_miniapp_origin, validate_miniapp_origin_with_fapp,
};
pub use policy::{
    MiniAppApprovalMode, MiniAppHostFactsInput, MiniAppToolPolicyDecision,
    MiniAppToolPolicyRequest, MiniAppToolRiskLevel, classify_miniapp_tool_risk,
    evaluate_miniapp_tool_call, evaluate_miniapp_tool_call_with_ledger, fence_miniapp_output,
    format_miniapp_host_facts, miniapp_approval_ledger_key,
};
pub use projection::{
    MAX_PROJECTED_TOOL_NAME_LEN, PROJECTED_TOOL_PREFIX, ProjectedMiniAppTool,
    format_projected_tool_name, project_bound_miniapp_tools, render_bound_miniapps_prompt,
    resolve_projected_tool,
};
pub use sdk_js::{
    FABUSHI_WEBMCP_BRIDGE_JS, FABUSHI_WEBMCP_BRIDGE_VERSION, render_iframe_host_relay_js,
};
