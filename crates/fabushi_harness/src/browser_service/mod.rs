//! Layer 1 Unified Fabushi Browser RPC Service (`fabushi_harness::browser_service`).
//!
//! Single authoritative handler for all 7 `browser.*` RPC methods shared across:
//! - HTTP `POST /api/v1/fabushi/rpc` (`FabushiServerOps::dispatch_rpc`)
//! - Official MCP `/mcp` (`fabushi_browser_*` tools)
//! - Local Fabushi Desktop & Daemon IPC hosts

pub mod live;
mod live_actions;
pub mod profile_tools;
pub mod profiles;
mod profiles_ops;
pub mod rpc;
pub mod spaces;
pub mod types;

#[cfg(test)]
mod tests_profiles;

pub use live::LiveBrowserRpcService;
pub use profile_tools::{
    BROWSER_PROFILE_BM25_TAGS, BROWSER_PROFILE_MUTATING_TOOLS, BROWSER_PROFILE_READONLY_TOOLS,
    BROWSER_PROFILE_TOOL_NAMES, BrowserProfileToolSpec, browser_profile_tool_specs,
    is_browser_profile_tool, register_browser_profile_tools_into_catalog,
};
pub use profiles::{BrowserProfilesRuntime, audit_report_json, redacted_profile_json};
pub use rpc::{
    FabushiBrowserRpcHandler, parse_chrome_tab_selector, parse_emergency_stop_params,
    parse_js_params, parse_run_params, parse_snapshot_params, parse_space_id_str,
    parse_spaces_params, parse_tabs_params, sanitize_browser_rpc_params,
};
pub use spaces::SpaceRegistry;
pub use types::{
    BROWSER_RPC_METHODS, BROWSER_RPC_VERSION, BrowserRpcContext, BrowserRpcError,
    BrowserSpaceAction, BrowserTabsAction, DEFAULT_BROWSER_RPC_TIMEOUT_MS, LiveBrowserRpcConfig,
    MAX_BROWSER_CODE_BYTES, MAX_BROWSER_RPC_TIMEOUT_MS, ParsedEmergencyStopParams, ParsedJsParams,
    ParsedRunParams, ParsedSnapshotParams, ParsedSpacesParams, ParsedTabsParams, SpaceTabSummary,
    TaskSpaceRecord, TaskSpaceStatus, TaskSpaceSummary, UNTRUSTED_BROWSER_RPC_FIELDS,
    is_browser_rpc_method,
};

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bot_browser::{
        ExtResultFacts, ExtTabInfo, ExtWireFrame, ExtensionHub, ExtensionSessionRegistration,
        page_ledger::PageOrigin,
    };
    use serde_json::json;

    use super::*;

    fn test_service(dir: &std::path::Path) -> LiveBrowserRpcService {
        LiveBrowserRpcService::new(
            LiveBrowserRpcConfig::new(dir.join("browser_service"))
                .with_default_member_id("user-42"),
        )
    }

    #[tokio::test]
    async fn rejects_untrusted_privilege_and_ownership_fields_recursively() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let svc = test_service(tmp.path());
        let ctx = BrowserRpcContext::new("user-42", "test");

        for bad_payload in [
            json!({ "action": "list", "allowedRoots": ["/"] }),
            json!({ "action": "create", "approveNode": true }),
            json!({ "action": "list", "nested": { "userControlled": false } }),
            json!({ "steps": [{ "action": "snapshot", "bypassPolicy": true }] }),
            json!({ "code": "console.log(1)", "activeTurnOwner": "admin" }),
            json!({ "reason": "stop", "permissions": ["all"] }),
        ] {
            let err = svc
                .handle_browser_rpc(&ctx, "browser.spaces", bad_payload)
                .await
                .expect_err("untrusted trust field must be rejected");
            assert_eq!(err.code(), "permission_denied");
            assert_eq!(err.http_status_code(), 403);
        }
    }

    #[tokio::test]
    async fn full_spaces_lifecycle_persists_through_page_ledger_store() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let svc = test_service(tmp.path());
        let ctx = BrowserRpcContext::new("user-42", "cli");

        let created = svc
            .handle_browser_rpc(
                &ctx,
                "browser.spaces",
                json!({ "action": "create", "name": "Checkout Audit" }),
            )
            .await
            .expect("create space");
        assert_eq!(created["ok"], true);
        assert_eq!(created["space"]["space_id"], "sp_1");
        assert_eq!(created["space"]["name"], "Checkout Audit");
        assert!(created["round_status_line"].as_str().is_some());

        let handed = svc
            .handle_browser_rpc(
                &ctx,
                "browser.spaces",
                json!({ "action": "hand_off", "space_id": "sp_1" }),
            )
            .await
            .expect("hand_off");
        assert_eq!(handed["space"]["status"], "user_control");
        assert_eq!(handed["space"]["user_control_pending"], true);

        let claimed = svc
            .handle_browser_rpc(
                &ctx,
                "browser.spaces",
                json!({ "action": "claim", "space_id": "1" }),
            )
            .await
            .expect("claim");
        assert_eq!(claimed["space"]["status"], "ready");
        assert_eq!(claimed["space"]["user_control_pending"], false);

        let taken = svc
            .handle_browser_rpc(
                &ctx,
                "browser.spaces",
                json!({ "action": "take_over", "space_id": "sp_1" }),
            )
            .await
            .expect("take_over");
        assert_eq!(taken["space"]["status"], "user_control");

        let finished = svc
            .handle_browser_rpc(
                &ctx,
                "browser.spaces",
                json!({ "action": "finish", "space_id": "sp_1", "keep": true }),
            )
            .await
            .expect("finish keep");
        assert_eq!(finished["space"]["status"], "finished");
        assert_eq!(finished["keep"], true);
        assert_eq!(finished["finish_plan"]["close_targets"].as_array().map(Vec::len), Some(0));
        assert_eq!(finished["finish_plan"]["retain_targets"].as_array().map(Vec::len), Some(1));
    }

    #[test]
    fn resolve_orchestrator_session_id_tracks_active_tab_and_target_ids() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let reg = SpaceRegistry::open(tmp.path().join("browser_service"), None);

        assert_eq!(
            reg.resolve_orchestrator_session_id(None, None),
            "fabushi-browser-default"
        );

        let created = reg
            .create_space_with_profile(None, Some("space-tab-init"), None)
            .expect("create space with initial target");
        assert_eq!(created.numeric_id, 1);
        assert_eq!(
            reg.resolve_orchestrator_session_id(None, None),
            "space-tab-init"
        );

        let second = reg
            .add_tab(1, "space-1-tab-second", PageOrigin::Agent)
            .expect("add second tab");
        assert_eq!(second.label, "p2");

        // Omitting space_id and tab_id must follow active_tab_label (p2), never a ghost p1.
        assert_eq!(
            reg.resolve_orchestrator_session_id(None, None),
            "space-1-tab-second"
        );
        // Passing a tab label without space_id must resolve against the active space's ledger.
        assert_eq!(
            reg.resolve_orchestrator_session_id(None, Some("p1")),
            "space-tab-init"
        );
        assert_eq!(
            reg.resolve_orchestrator_session_id(None, Some("p2")),
            "space-1-tab-second"
        );
        // Passing a raw target_id with or without space_id must not double-prefix it.
        assert_eq!(
            reg.resolve_orchestrator_session_id(Some(1), Some("space-1-tab-second")),
            "space-1-tab-second"
        );
        assert_eq!(
            reg.resolve_orchestrator_session_id(None, Some("space-1-tab-second")),
            "space-1-tab-second"
        );
    }

    #[tokio::test]
    async fn unavailable_without_cef_or_extension_never_returns_404_or_fake_success() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let svc = test_service(tmp.path());
        let ctx = BrowserRpcContext::new("user-42", "http_rpc");

        let status = svc
            .handle_browser_rpc(&ctx, "browser.status", json!({}))
            .await
            .expect("status succeeds honestly");
        assert_eq!(status["ok"], true);
        assert_eq!(status["cef_available"], false);
        assert_eq!(status["connected"], false);
        assert_eq!(status["backend"], "unavailable");

        for (method, payload) in [
            ("browser.snapshot", json!({ "scope": "viewport" })),
            (
                "browser.run",
                json!({ "steps": [{ "action": "snapshot" }] }),
            ),
            ("browser.js", json!({ "code": "console.log('hi')" })),
            ("browser.code", json!({ "script": "console.log('hi')" })),
        ] {
            let err = svc
                .handle_browser_rpc(&ctx, method, payload)
                .await
                .expect_err("must fail closed with unavailable");
            assert_eq!(err.code(), "browser_unavailable", "method={method}");
            assert_eq!(err.http_status_code(), 503, "method={method}");
            assert!(err.remediation().is_some(), "method={method}");
        }

        let stop = svc
            .handle_browser_rpc(
                &ctx,
                "browser.emergency_stop",
                json!({ "reason": "operator halt" }),
            )
            .await
            .expect("emergency_stop succeeds");
        assert_eq!(stop["ok"], true);
        assert_eq!(stop["reason"], "operator halt");
    }

    #[tokio::test]
    async fn routes_extension_snapshot_when_chrome_extension_is_connected() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let hub = Arc::new(ExtensionHub::new());
        let (sid, mut outbound_rx) = hub.register_session(ExtensionSessionRegistration {
            member_id: "user-42".to_string(),
            device_id: "dev-mac".to_string(),
            extension_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            extension_version: "2.41.0".to_string(),
            capabilities: vec!["atomic_commands_v1_1".to_string()],
        });
        hub.handle_incoming_frame(
            &sid,
            ExtWireFrame::Presence {
                share_enabled: true,
                tabs: vec![ExtTabInfo {
                    tab_id: 77,
                    window_id: Some(1),
                    url: "https://example.com/docs".to_string(),
                    title: "Docs".to_string(),
                    active: true,
                    pinned: false,
                    incognito: false,
                    group_id: None,
                }],
                active_tab_id: Some(77),
                timestamp_ms: 1_700_000_000_000,
            },
        )
        .expect("presence");

        let hub_responder = Arc::clone(&hub);
        let sid_responder = sid.clone();
        let responder = tokio::spawn(async move {
            if let Some(ExtWireFrame::Command { request_id, .. }) = outbound_rx.recv().await {
                let _ = hub_responder.handle_incoming_frame(
                    &sid_responder,
                    ExtWireFrame::Result {
                        request_id,
                        ok: true,
                        data: Some(json!({ "title": "Docs", "url": "https://example.com/docs" })),
                        error_code: None,
                        error_message: None,
                        facts: ExtResultFacts {
                            true_origin: Some("https://example.com".to_string()),
                            sanitized_url: "https://example.com/docs".to_string(),
                            title: "Docs".to_string(),
                            ..Default::default()
                        },
                    },
                );
            }
        });

        let svc = test_service(tmp.path()).with_extension_hub(Arc::clone(&hub));
        let ctx = BrowserRpcContext::new("user-42", "http_rpc");
        let snap = svc
            .handle_browser_rpc(&ctx, "browser.snapshot", json!({ "scope": "viewport" }))
            .await
            .expect("extension snapshot succeeds");
        assert_eq!(snap["ok"], true);
        assert_eq!(snap["source"], "extension");
        assert_eq!(snap["snapshot"]["title"], "Docs");
        let _ = responder.await;
    }
}
