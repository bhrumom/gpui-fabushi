pub mod backend;
pub mod cdp;
pub mod design_mode;
pub mod e2ee_sync;
pub mod engine;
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
    BrowserControlWaiterGuard, CredentialVaultSecretResolver, DeterministicScriptRunner,
    InMemoryVaultSecretResolver, RecordedActionKind, RecordedBrowserAction,
    SCRIPT_APP_SCHEMA_VERSION, ScriptAppMetadata, ScriptCompiler, ScriptParameter,
    ScriptReplayReport, ScriptStep, TraceParameterBinding, VaultSecretResolver,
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
pub use types::*;
pub use vault::{
    CredentialVault, FileMasterKeyStore, MasterKeyStore, MemoryMasterKeyStore,
    SystemKeyringMasterKeyStore, VaultSyncCredentialPayload, mask_account_hint,
};
