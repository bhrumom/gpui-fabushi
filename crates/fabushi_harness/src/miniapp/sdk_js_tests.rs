use super::*;

#[test]
fn bridge_js_v3_contains_file_helpers_upload_builtin_fapp_origin_and_legacy_fallback() {
    assert_eq!(FABUSHI_WEBMCP_BRIDGE_VERSION, 3);
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("__FABUSHI_WEBMCP_BRIDGE_V__ >= 3"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("window.FabushiMiniApp"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("navigator.modelContext"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("registerResource"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("read_resource"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("notifyReady"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("waitForDiscoveryReady(1200)"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("observed_origin"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("'fabushi-app:'"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("page_upload_file"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("toFile: toFile"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("toBytes: toBytes"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("getFiles: getFiles"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("attachFilesToInput: attachFilesToInput"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("new DataTransfer()"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("host.aiToolInvoke"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("new Uint8Array(0)"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("native_chooser_armed"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("host_payload_ref"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("host_staged_available"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("attachFilesViaNativeChooser"));
    assert!(!FABUSHI_WEBMCP_BRIDGE_JS.contains("Math.min(budget, 150)"));
    let avail_idx = FABUSHI_WEBMCP_BRIDGE_JS
        .find("att.inline_content_available === false")
        .expect("inline_content_available guard present");
    let b64_idx = FABUSHI_WEBMCP_BRIDGE_JS
        .find("if (att.content_base64 != null)")
        .expect("content_base64 decode branch present");
    assert!(
        avail_idx < b64_idx,
        "inline_content_available === false must be checked before content_base64"
    );
    assert!(render_iframe_host_relay_js("https://example.com").contains("EXPECTED_ORIGIN"));
}

#[test]
fn bridge_js_v3_normalizes_enums_and_exposes_resilient_host_observer() {
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("function normalizeApprovalPolicy(raw)"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("function normalizeExecutionSurface(raw)"));
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("function normalizeUiMode(raw)"));
    assert!(
        FABUSHI_WEBMCP_BRIDGE_JS.contains("requires_approval: normalizeApprovalPolicy(rawApproval)")
    );
    assert!(
        FABUSHI_WEBMCP_BRIDGE_JS
            .contains("window.__FABUSHI_WEBMCP_OBSERVE_HOST_RPC__ = observeHostEmitState;")
    );
    assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("Object.defineProperty(target, 'postMessage'"));
}
