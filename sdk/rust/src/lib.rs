//! Official Rust Developer SDK for Fabushi Installable Mini-Apps (`.fapp`).
//!
//! Aligns 1:1 with the canonical `fabushi.app/v1` manifest specification,
//! `fabushi.host.v1` JSON-RPC bridge protocol, L1 Declarative UI (`MiniAppUiSchema`),
//! and portable `logic/plugin.wasm` C-ABI boundary.

pub mod bridge;
pub mod manifest;
pub mod ui;
pub mod wasm_abi;

/// Canonical manifest schema identifier.
pub const APP_SCHEMA_V1: &str = "fabushi.app/v1";
/// Canonical host bridge JSON-RPC protocol identifier.
pub const HOST_PROTOCOL_V1: &str = "fabushi.host.v1";
/// Canonical host API SemVer baseline.
pub const HOST_API_V1: &str = "1.0.0";
/// Canonical MIME type for `.fapp` packages.
pub const FAPP_MIME_TYPE: &str = "application/vnd.fabushi.app+zip";

/// Convenience prelude exporting the most commonly used SDK types and builders.
pub mod prelude {
    pub use crate::bridge::{
        HostBridgeError, HostBridgeRequest, HostBridgeResponse, HostCapabilitiesSnapshot,
        HostErrorCode, HostEvent, HostRpcBuilder,
    };
    pub use crate::manifest::{
        AiToolSpec, AppAuthor, AppCapabilities, AppContributions, AppEntry, AppNetworkPolicy,
        CompatConfig, ContextInspectorItem, FabushiAppManifest, FloatingPipConfig, HookRef,
        ManifestBuilder, MessageCardItem, NavRailItem, PermissionDiffReport, Platform, SkillRef,
        SlashCommandItem, TrustTier, TrustTierChange, WorkflowRef, compute_permission_diff,
        validate_manifest,
    };
    pub use crate::ui::{ActionButton, ThemeParams, UiSchema, UiSchemaBuilder, UiWidget, WidgetKind};
    pub use crate::wasm_abi::{
        FabushiWasmApp, WasmAppRouter, WasmSlashCall, WasmToolCall, WasmToolDescriptor,
    };
    pub use crate::{APP_SCHEMA_V1, FAPP_MIME_TYPE, HOST_API_V1, HOST_PROTOCOL_V1};
}
