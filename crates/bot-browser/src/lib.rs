pub mod backend;
pub mod browser_run;
pub mod browser_sync;
pub mod cdp;
pub mod code_runner;
pub mod design_mode;
pub mod e2ee_sync;
pub mod engine;
pub mod extension_backend;
pub mod extension_hub;
pub mod extension_loopback;
pub mod extension_protocol;
pub mod fingerprint_profiles;
pub mod host_facts;
pub mod observer;
pub mod orchestrator;
pub mod page_ledger;
pub mod proxy_bridge;
pub mod proxy_resolve;
pub mod readonly_eval;
pub mod ref_registry;
pub mod round_status;
pub mod sandbox;
pub mod script_app;
pub mod session_import;
pub mod session_keepalive;
pub mod sidecar;
pub mod snapshot_v2;
pub mod totp;
pub mod types;
pub mod vault;
pub mod vault_security;
pub mod vault_security_custody;

pub use browser_policy::BrowserPermissionPromptReason;
pub use backend::{
    ActionOutcome, BrowserHealthReport, BrowserHealthState, BrowserPerformanceMetrics,
    BrowserSessionBackend, CdpBrowserBackend, ChromeLaunchConfig, KeyEventKind, KeyInputEvent,
    NavigationResult, OffscreenFrameBuffer, PointerEventKind, PointerInputEvent, ResolvedKeySpec,
    build_in_page_fetch_js, build_install_trusted_click_probe_js,
    build_read_trusted_click_probe_js, build_scrollable_ancestor_request_js,
    build_synthetic_paste_rich_text_js, canonicalize_navigation_url, discover_chrome_binary,
    evaluate_navigation_url_policy, format_key_chord_with_modifiers,
    is_allow_offline_dns_resolution, is_desktop_tun_fake_ip_allowed, is_safe_resolved_ip_for_host,
    is_tun_fake_ip_v4, origin_deny_code_str, parse_modifier_names, plan_eased_wheel_steps,
    resolve_key_chord, set_allow_offline_dns_resolution, set_desktop_tun_fake_ip_allowed,
    url_matches_pattern, validate_and_canonicalize_navigation_url, validate_navigation_dns_ips,
    validate_navigation_dns_ips_with_offline_opt_in, validate_navigation_url,
    validate_navigation_url_with_policy, validate_resolved_ips,
};
pub use browser_run::{
    ActionReceipt, BrowserRunEngine, BrowserRunGuard, BrowserRunRequest, BrowserRunResult,
    BrowserRunStep, BrowserRunStepAction, BrowserRunStepErrorPolicy, BrowserRunTabHost,
    BrowserRunTabInfo, BrowserRunTabQuery, GuardDecision, HardStopKind, HardStopQuarantine,
    HardStopReceipt, MAX_BROWSER_RUN_STEPS, MAX_CONTROL_FLOW_DEPTH, MAX_FOR_EACH_ITERATIONS,
    NoopBrowserRunGuard, QuarantineOutput, ResolvedRunTab,
};
pub use cdp::{
    NetworkInflightTracker, ScreenshotViewportMetrics, build_capture_snapshot_js_with_options,
    build_cdp_fingerprint_bundle, compute_css_pixel_screenshot_clip,
    is_excluded_inflight_resource_type, validate_cdp_command,
};
pub use code_runner::{
    BrowserCodeHost, BrowserCodeRequest, BrowserCodeResult, BrowserCodeRunner,
    CodeRunnerProcessTracker, CodeRunnerTabSummary, CodeRunnerTaskSpaceInfo,
    DEFAULT_CODE_RUNNER_TIMEOUT_MS, MAX_CODE_RUNNER_OUTPUT_BYTES, MAX_CODE_RUNNER_RPC_CALLS,
    MAX_CODE_RUNNER_SCRIPT_BYTES, MAX_CODE_RUNNER_TIMEOUT_MS, SingleBackendCodeHost,
};
pub use engine::*;
pub use fingerprint_profiles::{
    CreateFingerprintProfileInput, DEFAULT_CHROMIUM_MAJOR,
    FINGERPRINT_PROFILE_E2EE_SCHEMA_VERSION, FINGERPRINT_PROFILES_DB_FILENAME,
    FINGERPRINT_PROFILES_DIR_NAME, FingerprintProfileE2eePayload, FingerprintProfileManager,
    FingerprintProfileRecord, PROXY_CREDENTIAL_REF_PREFIX, ProxyCredentials,
    UpdateFingerprintProfilePatch, generate_noise_seed_hex, proxy_credential_ref_for_profile,
    sanitize_profile_slug,
};
pub use proxy_bridge::{
    ExitGeoProbeResult, LocalProxyBridge, PROXY_BRIDGE_REALM, ProxyBridgeManager,
    http_proxy_connect_handshake, parse_exit_geo_json, probe_exit_geo, socks5_handshake_connect,
    validate_resolved_proxy_addrs,
};
pub use proxy_resolve::{
    AccountProxyOverride, LoopbackProxyAllowRule, LoopbackSelfProxyAllowlist,
    ProxyResolutionSource, ProxyResolveOptions, ResolvedProxyDecision, resolve_proxy,
    resolve_proxy_with_options,
};
pub use host_facts::{
    BlockedOriginEvent, BrowserHostFacts, HostFactsCollector, OriginObservation,
    UserDeniedOriginEvent, generate_untrusted_fence_nonce, redact_sensitive_url,
    wrap_untrusted_browser_payload, wrap_untrusted_browser_payload_with_nonce,
};
pub use page_ledger::{
    FinishPlan, ManagedPage, PageLedger, PageLedgerEntry, PageLedgerStore, PageOrigin,
    ReconcileOptions,
};
pub use readonly_eval::{
    FABUSHI_READONLY_EVAL_ISOLATED_WORLD_NAME, MAX_READONLY_EVAL_EXPRESSION_BYTES,
    MAX_READONLY_EVAL_OUTPUT_BYTES, ReadOnlyEvalResult, build_readonly_proxy_eval_js,
    evaluate_readonly_isolated_on_backend, parse_and_sanitize_readonly_eval,
    sanitize_readonly_eval_value, validate_readonly_eval_expression,
};
pub use ref_registry::{
    FrameProvenance, PageRefRegistry, PageRefState, SnapshotRefInput, StoredPageRef,
    normalize_public_ref_id, page_ref_document_id, parse_ref_id_and_rev, validate_page_ref_state,
};
pub use round_status::{
    FormattedRoundStatus, REUSE_HINT_PAGE_COUNT, RoundSpaceState, RoundSpaceStatus,
    RoundStatusPage, RoundStatusTracker, UnhandledPageNotice, format_round_status,
    format_unhandled_page_notices, sort_round_status_pages,
};
pub use sandbox::{SandboxCleanupReport, SandboxDownloadRecord, SessionSandbox, sha256_prefix};
pub use snapshot_v2::{
    AxNodeSummary, SnapshotCaptureOptions, ViewportScrollMetrics, compact_snapshot_tree,
    css_escape_identifier, format_viewport_overflow_hint, fuse_ax_tree_with_snapshot,
    omit_invalid_snapshot_locators, parse_cdp_ax_tree, parse_cdp_ax_tree_for_session,
    rewrite_snapshot_ref_ids, validate_candidate_stable_locators,
};
pub use observer::{
    FABUSHI_OBSERVER_BOOT_JS, FABUSHI_OBSERVER_ISOLATED_WORLD_NAME, PostActionProbe,
    PreActionBaseline, adaptive_post_action_probe, adaptive_post_action_probe_with_baseline,
    build_click_overlay_option_js, build_ensure_observer_baseline_js,
    build_find_overlay_option_js, build_native_select_or_inspect_js, build_probe_post_action_js,
    build_read_observer_snapshot_js, capture_pre_action_baseline, is_page_idle_without_target,
};
pub use design_mode::{
    DesignBoxEdges, DesignBoxModel, DesignCaptureContract, DesignDiffMode, DesignDomPayload,
    DesignHoverTarget, DesignModeCapture, DesignModeCaptureOptions, DesignModeChatHandoff,
    DesignModeError, DesignModeSpec, DesignOverlaySpec, DesignPin, DesignSourceMapRef,
    DesignViewport, DomAncestorNode, RawSourceMapProbe, SourceMapFramework, SourceMapResolution,
    SourceMapV3,
};
pub use browser_sync::*;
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
    BrowserProfileData, BrowserProfileStore, BrowserSystemKeyProvider, ChromeImportOptions,
    ChromeImportProbe, ChromeImportReport, ChromeKeyProvider, FullBrowserImportReport,
    LocalStorageMap, NoopChromeKeyProvider, StaticChromeKeyProvider, StaticWindowsKeyProvider,
    SystemChromeKeyProvider, classify_probe_io_error, default_chrome_cookie_candidates,
    extract_windows_os_crypt_key_from_local_state_with, import_browser_profile_full,
    import_cookies_from_chrome_sqlite, import_cookies_from_chromium_profile,
    import_cookies_from_firefox_sqlite, import_cookies_from_json, import_cookies_from_netscape,
    import_cookies_from_text, import_local_storage_from_chromium_profile,
    infer_browser_id_from_cookie_path, macos_safe_storage_candidates_for_browser,
    probe_chrome_cookies_at, probe_local_chrome_cookies,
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
    CredentialVault, DEFAULT_KEYRING_SERVICE, DEFAULT_KEYRING_USER, FileMasterKeyStore,
    LEGACY_KEYRING_SERVICE, MasterKeyStore, MemoryMasterKeyStore, SystemKeyringMasterKeyStore,
    VaultSyncCredentialPayload, mask_account_hint,
};

pub use vault_security::*;
