pub mod backend;
pub mod cdp;
pub mod design_mode;
pub mod e2ee_sync;
pub mod engine;
pub mod extension_backend;
pub mod extension_hub;
pub mod extension_loopback;
pub mod extension_protocol;
pub mod host_facts;
pub mod observer;
pub mod orchestrator;
pub mod sandbox;
pub mod script_app;
pub mod session_import;
pub mod sidecar;
pub mod totp;
pub mod types;
pub mod vault;

pub use backend::{
    ActionOutcome, BrowserHealthReport, BrowserHealthState, BrowserPerformanceMetrics,
    BrowserSessionBackend, CdpBrowserBackend, ChromeLaunchConfig, KeyEventKind, KeyInputEvent,
    NavigationResult, OffscreenFrameBuffer, PointerButton, PointerEventKind, PointerInputEvent,
    canonicalize_navigation_url, discover_chrome_binary, evaluate_navigation_url_policy,
    origin_deny_code_str, validate_and_canonicalize_navigation_url, validate_navigation_dns_ips,
    validate_navigation_url, validate_navigation_url_with_policy, validate_resolved_ips,
};
pub use cdp::validate_cdp_command;
pub use engine::*;
pub use host_facts::{
    BlockedOriginEvent, BrowserHostFacts, HostFactsCollector, OriginObservation,
    UserDeniedOriginEvent, generate_untrusted_fence_nonce, redact_sensitive_url,
    wrap_untrusted_browser_payload, wrap_untrusted_browser_payload_with_nonce,
};
pub use sandbox::{SandboxCleanupReport, SandboxDownloadRecord, SessionSandbox, sha256_prefix};
pub use observer::{
    FABUSHI_OBSERVER_BOOT_JS, FABUSHI_OBSERVER_ISOLATED_WORLD_NAME, PostActionProbe,
    PreActionBaseline, adaptive_post_action_probe, build_click_overlay_option_js,
    build_ensure_observer_baseline_js, build_native_select_or_inspect_js,
    build_probe_post_action_js, build_read_observer_snapshot_js, capture_pre_action_baseline,
};
pub use design_mode::{
    DesignBoxEdges, DesignBoxModel, DesignCaptureContract, DesignDiffMode, DesignDomPayload,
    DesignHoverTarget, DesignModeCapture, DesignModeCaptureOptions, DesignModeChatHandoff,
    DesignModeError, DesignModeSpec, DesignOverlaySpec, DesignPin, DesignSourceMapRef,
    DesignViewport, DomAncestorNode, RawSourceMapProbe, SourceMapFramework, SourceMapResolution,
    SourceMapV3,
};
pub use e2ee_sync::*;
pub use script_app::{
    AutomationScriptApp, BrowserActionTrace, BrowserControlGate, BrowserControlMode,
    BrowserControlWaiterGuard, CredentialVaultSecretResolver, DEFAULT_WAIT_FOR_URL_TIMEOUT_MS,
    DeterministicScriptRunner, InMemoryVaultSecretResolver, MAX_SCRIPT_WAIT_MS,
    RecordedActionKind, RecordedBrowserAction, SCRIPT_APP_SCHEMA_VERSION, ScriptAppMetadata,
    ScriptCheckpointPause, ScriptCompiler, ScriptParameter, ScriptReplayReport, ScriptRunOptions,
    ScriptRunReport, ScriptStep, ScriptStepStatus, ScriptStepTrace, TraceParameterBinding,
    VaultSecretResolver, WorkflowBrowserScriptOutcome, WorkflowBrowserScriptStatus,
    scan_json_value_for_secret_leaks, scan_text_for_secret_leaks,
    validate_script_app_safe_for_publish,
};
pub use session_import::{
    BrowserProfileData, BrowserProfileStore, ChromeImportOptions, ChromeImportProbe,
    ChromeImportReport, ChromeKeyProvider, LocalStorageMap, NoopChromeKeyProvider,
    StaticChromeKeyProvider, SystemChromeKeyProvider, classify_probe_io_error,
    default_chrome_cookie_candidates, import_cookies_from_chrome_sqlite, import_cookies_from_json,
    import_cookies_from_netscape, import_cookies_from_text, probe_chrome_cookies_at,
    probe_local_chrome_cookies,
};
pub use sidecar::ProfileNamespace;
pub use totp::{generate_totp_at, generate_totp_now, generate_totp_with_defaults_at};
pub use extension_backend::ExtensionBridgeBackend;
pub use extension_hub::{
    ExtCommandOutcome, ExtPolicyState, ExtensionHub, ExtensionHubConfig, ExtensionHubEvent,
    ExtensionMemberStatus, ExtensionSessionRegistration, ExtensionSessionSummary, NamespacedExtTab,
    PendingExtApproval, only_requester,
};
pub use extension_loopback::{
    ExtensionBridgeDiscovery, ExtensionLoopbackConfig, ExtensionLoopbackServer,
    NativeMessagingManifest, build_native_messaging_manifest,
    default_extension_bridge_discovery_path, handle_native_messaging_request,
    read_extension_bridge_discovery, remove_extension_bridge_discovery,
    write_extension_bridge_discovery,
};
pub use extension_protocol::{
    EXTENSION_CLIENT_KIND, EXTENSION_DEFAULT_COMMAND_TIMEOUT_MS, EXTENSION_DEFAULT_HEARTBEAT_MS,
    EXTENSION_DEFAULT_POLICY, EXTENSION_DEFAULT_PRESENCE_TTL_MS, EXTENSION_HOST_CAPABILITIES,
    EXTENSION_LOOPBACK_WS_PATH, EXTENSION_MAX_PRESENCE_TABS, EXTENSION_MAX_PRESENCE_URL_BYTES,
    EXTENSION_MAX_WIRE_FRAME_BYTES, EXTENSION_NATIVE_HOST_NAME, EXTENSION_PROTOCOL_NAME,
    EXTENSION_PROTOCOL_VERSION, EXTENSION_SERVER_WS_PATH, ExtApprovalDecision, ExtApprovalKind,
    ExtAuthProof, ExtBrowserCommand, ExtDialogBlocked, ExtDownloadFact, ExtInjectionFact,
    ExtResultFacts, ExtTabInfo, ExtTarget, ExtUserDenied, ExtWireFrame, NavDirection,
    NamespacedTabId, OriginValidationPolicy, ValidatedWsOrigin, compute_approval_args_hash,
    compute_extension_hmac_hex, device_hash6, generate_random_hex_bytes, is_chrome_tab_id,
    is_valid_extension_id, member_hash8, sanitize_presence_url, validate_extension_ws_origin,
    validate_ws_request_no_query_tokens, verify_extension_hmac_hex,
};
pub use types::*;
pub use vault::{
    CredentialVault, FileMasterKeyStore, MasterKeyStore, MemoryMasterKeyStore,
    SystemKeyringMasterKeyStore, VaultSyncCredentialPayload, mask_account_hint,
};
