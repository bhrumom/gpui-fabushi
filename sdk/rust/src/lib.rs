//! Official Rust Developer SDK for Fabushi Installable Mini-Apps (`.fapp`).
//!
//! Aligns 1:1 with the canonical `fabushi.app/v1` manifest specification,
//! `fabushi.host.v1` JSON-RPC bridge protocol, L1 Declarative UI (`MiniAppUiSchema`),
//! and portable `logic/plugin.wasm` C-ABI boundary.

pub mod bridge;
mod host_ffi;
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
        AuthInitDataResult, AuthLoginParams, AuthLoginResult, AuthRequestScopeParams,
        AuthScopeChangedEventPayload, AuthScopesResult, EVENT_HOST_AUTH_SCOPE_CHANGED,
        EVENT_HOST_INVOICE_CLOSED, HOST_EVENT_STATE_INVALIDATED, HostBridgeError,
        HostBridgeRequest, HostBridgeResponse, HostCapabilitiesSnapshot, HostErrorCode, HostEvent,
        HostRpcBuilder, InvoiceClosedEventPayload, MiniAppAuthScope, MiniAppGoodsType,
        MiniAppOrderStatus, MiniAppPaymentRail, PaymentOrderResult, PaymentOrderStatusResult,
        RequestPaymentParams, StateInvalidatedPayload,
    };
    pub use crate::manifest::{
        AiToolExecutionMode, AiToolSpec, AppAuthor, AppCapabilities, AppContributions, AppEntry,
        AppNetworkPolicy, CANONICAL_APP_CAPABILITIES, CANONICAL_CAPABILITIES, CompatConfig,
        ContextInspectorItem, FabushiAppManifest, FloatingPipConfig, HIGH_RISK_CAPABILITIES,
        HookRef, ManifestBuilder, MessageCardItem, NavRailItem, PermissionDiffReport, Platform,
        SkillRef, SlashCommandItem, TrustTier, TrustTierChange, WorkflowRef,
        compute_permission_diff, is_canonical_capability, is_high_risk_capability,
        validate_manifest,
    };
    pub use crate::ui::{ActionButton, ThemeParams, UiSchema, UiSchemaBuilder, UiWidget, WidgetKind};
    #[cfg(not(target_arch = "wasm32"))]
    pub use crate::wasm_abi::{MockHostContext, MockHostFile};
    pub use crate::wasm_abi::{
        FabushiWasmApp, HostFileMeta, HostImportError, HostStorageNamespace, REQUIRES_UI_CODE,
        REQUIRES_UI_ERR_PREFIX, WasmAppRouter, WasmSlashCall, WasmToolCall, WasmToolDescriptor,
        host_emit_event, host_file_meta, host_file_read, host_storage_delete, host_storage_get,
        host_storage_set, requires_ui_envelope, requires_ui_error,
    };
    pub use crate::{APP_SCHEMA_V1, FAPP_MIME_TYPE, HOST_API_V1, HOST_PROTOCOL_V1};
}
