use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use browser_policy::{
    ALLOWED_CDP_METHODS, MAX_BROWSER_DISK_UPLOAD_FILE_BYTES, MAX_BROWSER_DISK_UPLOAD_TOTAL_BYTES,
    MAX_DOWNLOAD_NAME_CHARS, MAX_UPLOAD_FILE_BYTES, MAX_UPLOAD_FILES_PER_CALL,
    MAX_UPLOAD_TOTAL_BYTES, OriginDecision, OriginDenyCode, OriginPolicyConfig, PageSignalInput,
    ProtectedPageKind, ProtectedPageMatch, Refusal, SandboxPathError, SandboxRole,
    allowed_destination, canonical_allow_site_rule_for, check_cdp, check_typed_cdp,
    classify_protected_page, destination_origin, download_url_allowed,
    evaluate_download_origin_policy, evaluate_origin_policy, extension_origin,
    extension_page_refusal, format_osc8_target, frame_guard, is_bidi_control,
    is_companion_download_host_for_origin, is_dangerous_download, is_dangerous_download_extension,
    is_dangerous_download_mime, is_http_with_credentials, is_local_or_loopback_host,
    is_public_http_url, is_public_ip, is_public_ipv4, is_public_ipv6, is_strict_loopback_ip,
    is_valid_origin_rule, is_windows_device_name, loopback_host, matches_url,
    normalize_origin_rule, normalize_url, osc8_needs_confirm, refusal, registrable_site,
    resolve_address, resolve_sandbox_file, sanitize_download_mime, sanitize_download_name,
    searches, subresource_allowed, validate_browser_disk_upload_file_size,
    validate_browser_disk_upload_total_size, validate_proxy_endpoint,
    validate_single_segment_filename, validate_upload_batch_count, validate_upload_file_size,
    validate_upload_total_size, with_scheme,
};
use serde_json::json;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempSandboxDir {
    root: PathBuf,
}

impl TempSandboxDir {
    fn new(label: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("browser_policy_test_{label}_{pid}_{seq}"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("uploads")).expect("create uploads dir");
        fs::create_dir_all(root.join("references")).expect("create references dir");
        fs::create_dir_all(root.join("downloads")).expect("create downloads dir");
        Self { root }
    }

    fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for TempSandboxDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

// =============================================================================
// 1. lib.rs: URL origin, refusal, frame_guard, subresource, address resolution
// =============================================================================

#[test]
fn lib_destination_origin_accepts_clean_http_and_https() {
    assert_eq!(
        destination_origin("HTTPS://Docs.RS/serde/latest"),
        Some("https://docs.rs".to_owned())
    );
    assert_eq!(
        destination_origin("http://127.0.0.1:8080/api?x=1#top"),
        Some("http://127.0.0.1:8080".to_owned())
    );
    assert_eq!(
        destination_origin("http://[::1]:3000/"),
        Some("http://[::1]:3000".to_owned())
    );
}

#[test]
fn lib_destination_origin_rejects_credentials_backslash_and_non_http() {
    assert_eq!(destination_origin("https://user:pass@example.com/"), None);
    assert_eq!(destination_origin("https://evil.com\\@good.com/"), None);
    assert_eq!(destination_origin("file:///etc/passwd"), None);
    assert_eq!(destination_origin("oc-preview://session/index.html"), None);
    assert_eq!(destination_origin("javascript:alert(1)"), None);
    assert_eq!(destination_origin("https://example.com\n/foo"), None);
}

#[test]
fn lib_is_http_with_credentials_detects_userinfo() {
    assert!(is_http_with_credentials("https://alice:secret@example.com/"));
    assert!(is_http_with_credentials("http://token@localhost:3000/"));
    assert!(!is_http_with_credentials("https://example.com/@username"));
    assert!(!is_http_with_credentials("ftp://user:pass@example.com/"));
}

#[test]
fn lib_allowed_destination_blocks_file_and_preview_even_with_roots() {
    let roots = vec!["/tmp/workspace".to_owned()];
    assert!(allowed_destination("https://example.com/page", &roots));
    assert!(!allowed_destination("file:///tmp/workspace/index.html", &roots));
    assert!(!allowed_destination("oc-preview://abc/index.html", &roots));
    assert!(!allowed_destination("about:blank", &roots));
}

#[test]
fn lib_with_scheme_and_normalize_url_handle_shorthand_and_refusals() {
    assert_eq!(with_scheme(""), "about:blank");
    assert_eq!(with_scheme("about:blank"), "about:blank");
    assert_eq!(with_scheme(":3000/app"), "http://localhost:3000/app");
    assert_eq!(with_scheme("localhost:8080"), "http://localhost:8080");
    assert_eq!(with_scheme("docs.rs/tokio"), "https://docs.rs/tokio");

    assert_eq!(
        normalize_url("docs.rs", &[]).unwrap(),
        "https://docs.rs"
    );
    assert_eq!(
        refusal("https://user:pass@docs.rs", &[]),
        Some(Refusal::Credentials)
    );
    assert_eq!(
        refusal("file:///etc/passwd", &[]),
        Some(Refusal::Workspace)
    );
    assert!(normalize_url("https://user:pass@docs.rs", &[]).is_err());
}

#[test]
fn lib_frame_guard_blocks_banned_and_nested_schemes() {
    assert_eq!(frame_guard("about:blank", true, &[]), None);
    assert_eq!(frame_guard("https://example.com", true, &[]), None);
    assert!(frame_guard("file:///etc/passwd", true, &[]).is_some());
    assert!(frame_guard("oc-preview://s1/a.html", true, &[]).is_some());
    assert!(frame_guard("view-source:file:///etc/passwd", true, &[]).is_some());
    assert!(frame_guard("blob:file:///etc/passwd", false, &[]).is_some());
    assert!(frame_guard("blob:oc-preview://s1/a.html", false, &[]).is_some());
    assert!(frame_guard("filesystem:file:///etc/passwd", false, &[]).is_some());
}

#[test]
fn lib_frame_guard_subframe_rules_keep_data_and_block_internal_schemes() {
    assert_eq!(frame_guard("data:text/html,hi", false, &[]), None);
    assert_eq!(frame_guard("blob:https://example.com/uuid", false, &[]), None);
    assert_eq!(
        frame_guard("https://user:pass@example.com/frame", false, &[]),
        Some(Refusal::Credentials)
    );
    assert_eq!(frame_guard("chrome://settings", false, &[]), Some(Refusal::Web));
    assert_eq!(frame_guard("devtools://devtools/bundled/inspector.html", false, &[]), Some(Refusal::Web));
    assert_eq!(frame_guard("view-source:https://example.com", false, &[]), Some(Refusal::Web));
}

#[test]
fn lib_subresource_allowed_blocks_file_and_preview_wrappers() {
    assert!(subresource_allowed("https://cdn.example.com/app.js", &[]));
    assert!(subresource_allowed("data:image/png;base64,AA==", &[]));
    assert!(!subresource_allowed("file:///etc/passwd", &[]));
    assert!(!subresource_allowed("oc-preview://s1/secret.txt", &[]));
    assert!(!subresource_allowed("blob:oc-preview://s1/secret.txt", &[]));
    assert!(!subresource_allowed("view-source:file:///etc/passwd", &[]));
}

#[test]
fn lib_is_windows_device_name_covers_dos_and_superscript_ports() {
    for reserved in [
        "CON", "con", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM0", "COM1", "COM9",
        "COM\u{00B9}", "COM\u{00B2}", "COM\u{00B3}", "LPT1", "LPT\u{00B3}", "NUL   ",
    ] {
        assert!(is_windows_device_name(reserved), "expected reserved: {reserved}");
    }
    for safe in ["console", "auxiliary", "com10", "report", "invoice"] {
        assert!(!is_windows_device_name(safe), "expected safe: {safe}");
    }
}

#[test]
fn lib_searches_and_resolve_address_distinguish_queries_and_urls() {
    assert!(searches("rust async book"));
    assert!(searches("notahost"));
    assert!(!searches("docs.rs/serde"));
    assert!(!searches(":5173"));
    assert_eq!(resolve_address(""), "about:blank");
    assert_eq!(resolve_address("docs.rs"), "https://docs.rs");
    assert!(resolve_address("rust trait objects").starts_with("https://www.google.com/search?q="));
}

// =============================================================================
// 2. network.rs: SSRF, RFC1918, CGNAT, IMDS, obfuscated IPs, loopback, proxy
// =============================================================================

#[test]
fn network_is_public_http_url_accepts_global_domains_and_public_ips() {
    assert!(is_public_http_url("https://docs.rs/tokio"));
    assert!(is_public_http_url("http://93.184.216.34:8080/index.html"));
    assert!(is_public_http_url("https://[2606:2800:220:1:248:1893:25c8:1946]/"));
}

#[test]
fn network_is_public_http_url_blocks_rfc1918_and_cgnat() {
    for url in [
        "http://10.0.0.1/",
        "http://10.255.255.254/",
        "http://172.16.0.1/",
        "http://172.31.255.254/",
        "http://192.168.0.1/",
        "http://192.168.1.100:8080/",
        "http://100.64.0.1/",
        "http://100.127.255.254/",
    ] {
        assert!(!is_public_http_url(url), "expected private block: {url}");
    }
}

#[test]
fn network_is_public_http_url_blocks_cloud_imds_and_metadata_hosts() {
    for url in [
        "http://169.254.169.254/latest/meta-data/",
        "http://[fd00:ec2::254]/latest/meta-data/",
        "http://metadata.google.internal/computeMetadata/v1/",
        "http://metadata.goog/computeMetadata/v1/",
        "http://sub.metadata.goog/",
        "http://[fe80::1]/",
    ] {
        assert!(!is_public_http_url(url), "expected IMDS block: {url}");
    }
}

#[test]
fn network_is_public_http_url_blocks_obfuscated_octal_hex_int_and_mapped_ips() {
    for url in [
        "http://0177.0.0.1/",
        "http://0x7f000001/",
        "http://2130706433/",
        "http://127.1/",
        "http://0.0.0.0/",
        "http://0/",
        "http://0x7f.0.0.1/",
        "http://127.0x/",
        "http://[::ffff:127.0.0.1]/",
        "http://[::ffff:169.254.169.254]/",
        "http://[::1]/",
        "http://[::]/",
    ] {
        assert!(!is_public_http_url(url), "expected obfuscated IP block: {url}");
    }
}

#[test]
fn network_is_public_http_url_blocks_reserved_tlds_and_invalid_forms() {
    for url in [
        "http://localhost/",
        "http://dev.localhost/",
        "http://printer.local/",
        "http://service.internal/",
        "http://router.lan/",
        "http://intranet.corp/",
        "http://1.0.0.127.in-addr.arpa/",
        "http://singlelabel/",
        "https://example.com:0/",
        "https://user:pass@example.com/",
        "https://example..com/",
    ] {
        assert!(!is_public_http_url(url), "expected non-public block: {url}");
    }
}

#[test]
fn network_loopback_and_local_host_helpers() {
    for h in [
        "localhost",
        "LOCALHOST.",
        "api.localhost",
        "127.0.0.1",
        "127.1",
        "0177.0.0.1",
        "0x7f000001",
        "2130706433",
        "::1",
        "[::1]",
        "[::ffff:127.0.0.1]",
    ] {
        assert!(loopback_host(h), "expected loopback_host=true: {h}");
        assert!(is_local_or_loopback_host(h));
    }
    assert!(!loopback_host("0.0.0.0"));
    assert!(is_local_or_loopback_host("0.0.0.0"));
    assert!(is_local_or_loopback_host("[::]"));
    assert!(!is_local_or_loopback_host("example.com"));
}

#[test]
fn network_strict_loopback_ip_and_proxy_endpoint_validation() {
    assert!(is_strict_loopback_ip("127.0.0.1"));
    assert!(is_strict_loopback_ip("127.255.0.1"));
    assert!(is_strict_loopback_ip("::1"));
    assert!(is_strict_loopback_ip("[::1]"));
    assert!(!is_strict_loopback_ip("localhost"));
    assert!(!is_strict_loopback_ip("0177.0.0.1"));
    assert!(!is_strict_loopback_ip("[::1%lo0]"));

    assert!(validate_proxy_endpoint("127.0.0.1", 8888, Some("u"), Some("p")).is_ok());
    assert!(validate_proxy_endpoint("::1", 8888, Some("u"), Some("p")).is_ok());
    assert!(validate_proxy_endpoint("localhost", 8888, Some("u"), Some("p")).is_err());
    assert!(validate_proxy_endpoint("127.0.0.1", 0, Some("u"), Some("p")).is_err());
    assert!(validate_proxy_endpoint("127.0.0.1", 8888, Some(""), Some("p")).is_err());
    assert!(validate_proxy_endpoint("127.0.0.1", 8888, Some("a:b"), Some("p")).is_err());
}

#[test]
fn network_is_public_ip_v4_and_v6_ranges() {
    assert!(is_public_ipv4(Ipv4Addr::new(1, 1, 1, 1)));
    assert!(!is_public_ipv4(Ipv4Addr::new(192, 0, 2, 1))); // TEST-NET-1
    assert!(!is_public_ipv4(Ipv4Addr::new(224, 0, 0, 1))); // multicast

    assert!(is_public_ipv6("2606:4700:4700::1111".parse::<Ipv6Addr>().unwrap()));
    assert!(!is_public_ipv6("fd00:ec2::254".parse::<Ipv6Addr>().unwrap()));
    assert!(!is_public_ipv6("2001:db8::1".parse::<Ipv6Addr>().unwrap())); // doc
    assert!(!is_public_ipv6("64:ff9b::10.0.0.1".parse::<Ipv6Addr>().unwrap())); // NAT64 private
    assert!(!is_public_ipv6("2002:0a00:0001::1".parse::<Ipv6Addr>().unwrap())); // 6to4 10.0.0.1
    assert!(is_public_ip(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
}

// =============================================================================
// 3. cdp.rs & agent.rs: 22-method allow-list, parameter guards, extension origin
// =============================================================================

#[test]
fn cdp_check_allows_all_22_permitted_methods_with_clean_params() {
    let methods = [
        "Accessibility.getFullAXTree",
        "DOM.enable",
        "DOM.getDocument",
        "DOM.describeNode",
        "DOM.getBoxModel",
        "DOM.getContentQuads",
        "DOM.scrollIntoViewIfNeeded",
        "DOM.focus",
        "DOM.getFrameOwner",
        "DOM.querySelector",
        "DOM.querySelectorAll",
        "DOM.resolveNode",
        "Input.insertText",
        "Input.dispatchMouseEvent",
        "Input.dispatchKeyEvent",
        "Page.getFrameTree",
        "Page.getLayoutMetrics",
        "Page.captureScreenshot",
        "Page.handleJavaScriptDialog",
        "Runtime.evaluate",
        "Runtime.callFunctionOn",
        "Runtime.releaseObject",
    ];
    assert_eq!(methods.len(), 22);
    for method in methods {
        assert!(
            check_cdp(method, &json!({}), true).is_ok(),
            "expected allowed CDP method: {method}"
        );
    }
}

#[test]
fn cdp_check_legacy_engine_without_policy_restricts_surface() {
    assert!(check_cdp("Accessibility.getFullAXTree", &json!({}), false).is_ok());
    assert!(check_cdp("Page.captureScreenshot", &json!({}), false).is_ok());
    assert!(check_cdp("Runtime.evaluate", &json!({"expression": "1+1"}), false).is_ok());
    assert!(check_cdp("DOM.getDocument", &json!({}), false).is_err());
    assert!(check_cdp("Input.dispatchKeyEvent", &json!({}), false).is_err());
}

#[test]
fn cdp_check_blocks_pierce_on_dom_inspection() {
    assert!(check_cdp("DOM.getDocument", &json!({"pierce": false}), true).is_ok());
    assert!(check_cdp("DOM.getDocument", &json!({"pierce": true}), true).is_err());
    assert!(check_cdp("DOM.describeNode", &json!({"pierce": true}), true).is_err());
    assert!(check_cdp("DOM.describeNode", &json!({"pierce": 1}), true).is_err());
}

#[test]
fn cdp_check_blocks_runtime_privileged_flags_and_explicit_context_ids() {
    for params in [
        json!({"userGesture": true}),
        json!({"includeCommandLineAPI": true}),
        json!({"allowUnsafeEvalBlockedByCSP": true}),
        json!({"contextId": 1}),
        json!({"executionContextId": 2}),
        json!({"uniqueContextId": "ctx-1"}),
    ] {
        assert!(
            check_cdp("Runtime.evaluate", &params, true).is_err(),
            "expected Runtime.evaluate rejection: {params}"
        );
        assert!(
            check_cdp("Runtime.callFunctionOn", &params, true).is_err(),
            "expected Runtime.callFunctionOn rejection: {params}"
        );
    }
    assert!(check_cdp("DOM.resolveNode", &json!({"executionContextId": 3}), true).is_err());
}

#[test]
fn cdp_check_blocks_middle_click_paste_and_clipboard_key_shortcuts() {
    assert!(check_cdp("Input.dispatchMouseEvent", &json!({"button": "left", "buttons": 1}), true).is_ok());
    assert!(check_cdp("Input.dispatchMouseEvent", &json!({"button": "middle"}), true).is_err());
    assert!(check_cdp("Input.dispatchMouseEvent", &json!({"buttons": 4}), true).is_err());

    for blocked in [
        json!({"modifiers": 2, "key": "v"}),                   // Ctrl+V
        json!({"modifiers": 4, "code": "KeyC"}),               // Meta+C
        json!({"modifiers": 2, "windowsVirtualKeyCode": 88}),  // Ctrl+X
        json!({"modifiers": 8, "key": "Insert"}),              // Shift+Insert
        json!({"modifiers": 2, "key": "Insert"}),              // Ctrl+Insert
        json!({"modifiers": 8, "key": "Delete"}),              // Shift+Delete
        json!({"key": "ContextMenu"}),                         // ContextMenu
        json!({"commands": ["paste"]}),                        // Editing commands
        json!({"modifiers": 99}),                              // Out of range
    ] {
        assert!(
            check_cdp("Input.dispatchKeyEvent", &blocked, true).is_err(),
            "expected key event rejection: {blocked}"
        );
    }
    assert!(check_cdp("Input.dispatchKeyEvent", &json!({"key": "Enter", "modifiers": 0}), true).is_ok());
}

#[test]
fn cdp_check_blocks_dangerous_disallowed_methods() {
    for method in [
        "DOM.setFileInputFiles",
        "Network.setCookie",
        "Network.getAllCookies",
        "Browser.close",
        "Browser.setDownloadBehavior",
        "Page.navigate",
        "Extensions.loadUnpacked",
    ] {
        assert!(
            check_cdp(method, &json!({}), true).is_err(),
            "expected disallowed CDP method: {method}"
        );
    }
}

#[test]
fn agent_check_typed_cdp_enforces_extra_guards_and_forbids_arbitrary_files() {
    assert!(check_typed_cdp("Runtime.evaluate", &json!({"contextId": 5}), true).is_ok());
    assert!(check_typed_cdp("Runtime.evaluate", &json!({"contextId": 0}), true).is_err());
    assert!(check_typed_cdp("Runtime.evaluate", &json!({"contextId": 5}), false).is_err());
    assert!(check_typed_cdp("Runtime.evaluate", &json!({"userGesture": true}), true).is_err());
    assert!(check_typed_cdp("DOM.setFileInputFiles", &json!({"files": ["/etc/passwd"]}), true).is_err());
    assert!(check_typed_cdp("Tracing.start", &json!({"transferMode": "ReportEvents"}), true).is_ok());
    assert!(check_typed_cdp("Tracing.start", &json!({"transferMode": "ReturnAsStream"}), true).is_err());
    assert!(check_typed_cdp("Input.dispatchDragEvent", &json!({"data": {"files": ["/etc/passwd"]}}), true).is_err());
    assert!(check_typed_cdp("Input.dispatchDragEvent", &json!({"data": {"items": []}}), true).is_ok());
}

#[test]
fn cdp_unified_allowlist_and_new_automation_methods_enforce_strict_bounds() {
    assert_eq!(ALLOWED_CDP_METHODS.len(), 28);
    // Verify canonical allowlist is strictly sorted and duplicate-free.
    for pair in ALLOWED_CDP_METHODS.windows(2) {
        assert!(pair[0] < pair[1], "ALLOWED_CDP_METHODS not sorted/unique: {pair:?}");
    }

    for method in ALLOWED_CDP_METHODS {
        let params = if *method == "Page.setInterceptFileChooserDialog" {
            json!({ "enabled": true })
        } else {
            json!({})
        };
        assert!(
            check_cdp(method, &params, true).is_ok(),
            "check_cdp must allow canonical method {method}"
        );
        assert!(
            check_typed_cdp(method, &params, true).is_ok(),
            "check_typed_cdp must allow canonical method {method}"
        );
    }

    // Explicitly verify the 6 newly unified automation methods.
    for (method, params) in [
        ("Accessibility.getPartialAXTree", json!({ "backendNodeId": 7 })),
        ("Page.setInterceptFileChooserDialog", json!({ "enabled": true })),
        ("Page.setInterceptFileChooserDialog", json!({ "enabled": false })),
        ("Page.stopLoading", json!({})),
        ("Network.enable", json!({})),
        ("Network.disable", json!({})),
        ("Network.getResponseBody", json!({ "requestId": "req-1" })),
    ] {
        assert!(check_cdp(method, &params, true).is_ok(), "check_cdp failed for {method}");
        assert!(check_typed_cdp(method, &params, true).is_ok(), "check_typed_cdp failed for {method}");
        // Legacy engines without URL policy enforcement must still reject these.
        assert!(check_cdp(method, &params, false).is_err(), "legacy check_cdp must block {method}");
    }

    // Page.setInterceptFileChooserDialog strictly accepts ONLY `{ enabled: bool }`.
    for bad in [
        json!({}),
        json!(null),
        json!(true),
        json!({ "enabled": "true" }),
        json!({ "enabled": 1 }),
        json!({ "enabled": null }),
        json!({ "enabled": true, "cancel": true }),
        json!({ "enabled": false, "extra": "nope" }),
        json!({ "cancel": true }),
    ] {
        assert!(
            check_cdp("Page.setInterceptFileChooserDialog", &bad, true).is_err(),
            "check_cdp must reject Page.setInterceptFileChooserDialog params {bad}"
        );
        let typed_err = check_typed_cdp("Page.setInterceptFileChooserDialog", &bad, true)
            .expect_err("check_typed_cdp must reject bad Page.setInterceptFileChooserDialog params");
        assert!(
            typed_err.contains("Page.setInterceptFileChooserDialog"),
            "unexpected error: {typed_err}"
        );
    }

    // Sensitive Network / Storage / Browser / Extensions / File methods remain strictly blocked.
    for blocked in [
        "Network.getCookies",
        "Network.getAllCookies",
        "Network.setCookie",
        "Network.setCookies",
        "Network.deleteCookies",
        "Network.clearBrowserCookies",
        "Network.setExtraHTTPHeaders",
        "Storage.getCookies",
        "Storage.setCookies",
        "DOM.setFileInputFiles",
        "Browser.close",
        "Browser.getVersion",
        "Extensions.loadUnpacked",
    ] {
        assert!(!ALLOWED_CDP_METHODS.contains(&blocked));
        assert!(check_cdp(blocked, &json!({}), true).is_err(), "check_cdp must block {blocked}");
        assert!(check_typed_cdp(blocked, &json!({}), true).is_err(), "check_typed_cdp must block {blocked}");
    }

    // Parameter-level attacks remain rejected across both check_cdp and check_typed_cdp.
    assert!(check_typed_cdp("DOM.getDocument", &json!({ "pierce": true }), true).is_err());
    assert!(check_typed_cdp("DOM.describeNode", &json!({ "pierce": true }), true).is_err());
    assert!(check_typed_cdp("Input.dispatchMouseEvent", &json!({ "button": "middle" }), true).is_err());
    assert!(check_typed_cdp("Input.dispatchKeyEvent", &json!({ "modifiers": 2, "key": "v" }), true).is_err());
}

#[test]
fn agent_extension_origin_and_matches_url_behave_accurately() {
    assert!(extension_origin("chrome-extension://abcdefghijklmnop/popup.html"));
    assert!(extension_origin("moz-extension://uuid/page.html"));
    assert!(extension_origin("blob:chrome-extension://abcdefghijklmnop/123"));
    assert!(extension_origin("blob:blob:safari-web-extension://id/1"));
    assert!(!extension_origin("https://example.com/chrome-extension"));
    assert!(extension_page_refusal("chrome-extension://abc").contains("extension"));

    assert!(matches_url("https://docs.rs/serde/latest", "serde"));
    assert!(matches_url("https://docs.rs/serde/latest", "https://docs.rs/*/latest"));
    assert!(!matches_url("https://docs.rs/serde/old", "https://docs.rs/*/latest"));
}

// =============================================================================
// 4. download.rs & osc8_display.rs
// =============================================================================

#[test]
fn download_dangerous_extension_and_mime_detection() {
    for bad in [
        "setup.exe",
        "installer.DMG",
        "Payload.app",
        "run.sh",
        "script.ps1",
        "shortcut.lnk",
        "archive.jar",
        "launch.desktop",
        "invoice_\u{202E}fdp.exe",
    ] {
        assert!(is_dangerous_download_extension(bad), "expected dangerous ext: {bad}");
    }
    for safe in ["report.pdf", "photo.png", "data.csv", "notes.txt", "README"] {
        assert!(!is_dangerous_download_extension(safe), "expected safe ext: {safe}");
    }

    assert!(is_dangerous_download_mime("application/x-msdownload; charset=binary"));
    assert!(is_dangerous_download_mime("application/x-apple-diskimage"));
    assert!(!is_dangerous_download_mime("application/pdf"));
    assert!(is_dangerous_download("safe.txt", "application/x-sh"));
    assert!(!is_dangerous_download("safe.pdf", "application/pdf"));
}

#[test]
fn download_sanitize_name_and_mime_strip_bidi_controls_and_windows_devices() {
    assert!(is_bidi_control('\u{202E}'));
    assert!(!is_bidi_control('a'));

    let spoofed = sanitize_download_name("invoice_\u{202E}fdp.exe");
    assert!(!spoofed.contains('\u{202E}'));
    assert_eq!(spoofed, "invoice_fdp.exe");

    assert_eq!(sanitize_download_name(".."), "file");
    assert_eq!(sanitize_download_name("   "), "file");
    assert_eq!(sanitize_download_name("CON.txt"), "_CON.txt");
    assert_eq!(sanitize_download_name("a/b\\c:d*?.pdf"), "a_b_c_d__.pdf");

    let huge = format!("{}.pdf", "a".repeat(300));
    let capped = sanitize_download_name(&huge);
    assert_eq!(capped.chars().count(), MAX_DOWNLOAD_NAME_CHARS);
    assert!(capped.ends_with(".pdf"));

    assert_eq!(sanitize_download_mime("  text/plain\r\n\u{202E} "), "text/plain");
    assert_eq!(sanitize_download_mime("   "), "application/octet-stream");
}

#[test]
fn download_url_allowed_enforces_strict_scheme_allowlist() {
    assert!(download_url_allowed("https://example.com/file.pdf"));
    assert!(download_url_allowed("data:text/plain,hello"));
    assert!(download_url_allowed("blob:https://example.com/uuid"));
    assert!(download_url_allowed("blob:null/uuid"));

    assert!(!download_url_allowed(""));
    assert!(!download_url_allowed("file:///etc/passwd"));
    assert!(!download_url_allowed("oc-preview://s1/a.txt"));
    assert!(!download_url_allowed("chrome-extension://abc/x.js"));
    assert!(!download_url_allowed("blob:file:///etc/passwd"));
    assert!(!download_url_allowed("blob:chrome-extension://abc/1"));
    assert!(!download_url_allowed("https://user:pass@example.com/a.pdf"));
}

#[test]
fn osc8_format_target_detects_idn_homoglyph_userinfo_bidi_and_registrable() {
    let clean = format_osc8_target("https://api.service.example.co.uk:8443/v1");
    assert_eq!(clean.host_prefix, "api.service.");
    assert_eq!(clean.registrable, "example.co.uk");
    assert_eq!(clean.host_suffix, ":8443");
    assert!(!clean.has_idn);
    assert!(!clean.has_userinfo);
    assert!(!clean.had_unsafe_chars);

    let idn = format_osc8_target("https://\u{0440}\u{0430}ypal.com/login"); // Cyrillic р + а
    assert!(idn.has_idn);
    assert!(idn.registrable.starts_with("xn--"));

    let puny = format_osc8_target("https://xn--80ak6aa92e.com/");
    assert!(puny.has_idn);

    let spoof = format_osc8_target("https://bank.com@evil.com/\u{202E}safe");
    assert!(spoof.has_userinfo);
    assert!(spoof.had_unsafe_chars);
    assert_eq!(spoof.registrable, "evil.com");
    assert!(!spoof.url_display.contains("bank.com@"));
}

#[test]
fn osc8_needs_confirm_gates_mismatched_idn_bidi_and_non_web() {
    assert!(!osc8_needs_confirm("https://docs.rs/serde", "https://docs.rs/serde"));
    assert!(osc8_needs_confirm("https://paypal.com", "https://evil.com"));
    assert!(osc8_needs_confirm("https://xn--80ak6aa92e.com", "https://xn--80ak6aa92e.com"));
    assert!(osc8_needs_confirm("https://docs.rs\u{202E}", "https://docs.rs"));
    assert!(osc8_needs_confirm("file:///etc/passwd", "file:///etc/passwd"));
}

// =============================================================================
// 5. origin_policy.rs: domain access policy, normalization, protected pages
// =============================================================================

#[test]
fn origin_policy_allows_about_blank_unconditionally() {
    let cfg = OriginPolicyConfig::default();
    assert_eq!(
        evaluate_origin_policy("about:blank", &cfg, &[]),
        OriginDecision::Allow {
            matched_rule: "about:blank".to_owned()
        }
    );
    assert_eq!(
        evaluate_origin_policy("  ABOUT:BLANK ", &cfg, &[]),
        OriginDecision::Allow {
            matched_rule: "about:blank".to_owned()
        }
    );
}

#[test]
fn origin_policy_blocks_extension_origins() {
    let cfg = OriginPolicyConfig::default();
    for url in [
        "chrome-extension://abcdefghijklmnop/popup.html",
        "moz-extension://1234/index.html",
        "blob:chrome-extension://abcdefghijklmnop/uuid",
    ] {
        match evaluate_origin_policy(url, &cfg, &[]) {
            OriginDecision::Deny { code, .. } => assert_eq!(code, OriginDenyCode::ExtensionOrigin),
            other => panic!("expected ExtensionOrigin deny for {url}, got {other:?}"),
        }
    }
}

#[test]
fn origin_policy_blocks_invalid_schemes_credentials_zero_port_and_bidi_host() {
    let cfg = OriginPolicyConfig::default();
    for url in [
        "",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:text/html,<h1>x</h1>",
        "ftp://example.com/file",
        "https://user:pass@example.com/",
        "http://example.com:0/path",
        "https://bank\u{202E}.com/",
    ] {
        match evaluate_origin_policy(url, &cfg, &[]) {
            OriginDecision::Deny { code, .. } => {
                assert_eq!(code, OriginDenyCode::InvalidSchemeOrCredentials, "url: {url}");
            }
            other => panic!("expected InvalidSchemeOrCredentials for {url}, got {other:?}"),
        }
    }
}

#[test]
fn origin_policy_ssrf_cannot_be_overridden_by_allowlist_or_loopback_dev() {
    let cfg = OriginPolicyConfig {
        allowlist: vec![
            "169.254.169.254".to_owned(),
            "10.0.0.1".to_owned(),
            "192.168.1.1".to_owned(),
            "100.64.0.1".to_owned(),
            "[fd00:ec2::254]".to_owned(),
            "metadata.google.internal".to_owned(),
            "metadata.goog".to_owned(),
            "printer.local".to_owned(),
            "*.internal".to_owned(),
            "0.0.0.0".to_owned(),
        ],
        blocklist: vec![],
        allow_loopback_dev: true,
        loopback_allowed_ports: vec![80, 443, 8080],
    };

    for url in [
        "http://169.254.169.254/latest/meta-data/",
        "http://10.0.0.1/admin",
        "http://192.168.1.1/",
        "http://172.16.0.5/",
        "http://100.64.0.1/",
        "http://[fd00:ec2::254]/",
        "http://metadata.google.internal/",
        "http://metadata.goog/",
        "http://printer.local/",
        "http://api.service.internal/",
        "http://0.0.0.0:8080/",
    ] {
        match evaluate_origin_policy(url, &cfg, &[url.to_owned()]) {
            OriginDecision::Deny { code, .. } => {
                assert_eq!(code, OriginDenyCode::PrivateOrMetadataNetwork, "url: {url}");
            }
            other => panic!("expected PrivateOrMetadataNetwork for {url}, got {other:?}"),
        }
    }
}

#[test]
fn origin_policy_blocks_obfuscated_loopback_ips_even_with_loopback_dev_enabled() {
    let cfg = OriginPolicyConfig {
        allowlist: vec![
            "0177.0.0.1".to_owned(),
            "0x7f000001".to_owned(),
            "2130706433".to_owned(),
            "127.0.0.1".to_owned(),
            "localhost".to_owned(),
        ],
        blocklist: vec![],
        allow_loopback_dev: true,
        loopback_allowed_ports: vec![80, 3000, 8080],
    };

    for url in [
        "http://0177.0.0.1:3000/",
        "http://0x7f000001:3000/",
        "http://2130706433:3000/",
        "http://127.1:3000/",
        "http://[::ffff:127.0.0.1]:3000/",
        "http://127\u{3002}0\u{3002}0\u{3002}1:3000/",
    ] {
        match evaluate_origin_policy(url, &cfg, &[]) {
            OriginDecision::Deny { code, .. } => {
                assert_eq!(code, OriginDenyCode::PrivateOrMetadataNetwork, "url: {url}");
            }
            other => panic!("expected PrivateOrMetadataNetwork for obfuscated loopback {url}, got {other:?}"),
        }
    }
}

#[test]
fn origin_policy_loopback_disabled_blocks_even_if_in_allowlist() {
    let cfg = OriginPolicyConfig {
        allowlist: vec![
            "localhost".to_owned(),
            "http://127.0.0.1:3000".to_owned(),
            "[::1]".to_owned(),
        ],
        blocklist: vec![],
        allow_loopback_dev: false,
        loopback_allowed_ports: vec![3000],
    };

    for url in [
        "http://localhost:3000/",
        "http://127.0.0.1:3000/",
        "http://[::1]:3000/",
        "http://app.localhost:3000/",
    ] {
        match evaluate_origin_policy(url, &cfg, &[]) {
            OriginDecision::Deny { code, .. } => {
                assert_eq!(code, OriginDenyCode::LoopbackDisabled, "url: {url}");
            }
            other => panic!("expected LoopbackDisabled for {url}, got {other:?}"),
        }
    }
}

#[test]
fn origin_policy_loopback_dev_mode_respects_ports_allowlist_session_and_blocklist() {
    let cfg = OriginPolicyConfig {
        allowlist: vec!["http://127.0.0.1:4000".to_owned()],
        blocklist: vec!["http://127.0.0.1:9999".to_owned()],
        allow_loopback_dev: true,
        loopback_allowed_ports: vec![3000, 9999],
    };

    // Allowed via loopback_allowed_ports
    assert_eq!(
        evaluate_origin_policy("http://localhost:3000/dev", &cfg, &[]),
        OriginDecision::Allow {
            matched_rule: "loopback_port:3000".to_owned()
        }
    );
    // Allowed via explicit allowlist origin
    assert_eq!(
        evaluate_origin_policy("http://127.0.0.1:4000/api", &cfg, &[]),
        OriginDecision::Allow {
            matched_rule: "http://127.0.0.1:4000".to_owned()
        }
    );
    // Blocklist overrides loopback_allowed_ports
    match evaluate_origin_policy("http://127.0.0.1:9999/secret", &cfg, &[]) {
        OriginDecision::Deny { code, .. } => assert_eq!(code, OriginDenyCode::ExplicitBlocklist),
        other => panic!("expected ExplicitBlocklist, got {other:?}"),
    }
    // Unlisted loopback port requires approval with is_loopback=true
    assert_eq!(
        evaluate_origin_policy("http://[::1]:5173/", &cfg, &[]),
        OriginDecision::NeedsApproval {
            origin: "http://[::1]:5173".to_owned(),
            host: "[::1]".to_owned(),
            is_loopback: true,
            display_warning: None,
        }
    );
    // Session approval allows that loopback origin
    assert_eq!(
        evaluate_origin_policy(
            "http://[::1]:5173/app",
            &cfg,
            &["http://[::1]:5173".to_owned()]
        ),
        OriginDecision::Allow {
            matched_rule: "session:http://[::1]:5173".to_owned()
        }
    );
}

#[test]
fn origin_policy_blocklist_always_overrides_allowlist_and_session() {
    let cfg = OriginPolicyConfig {
        allowlist: vec!["*.example.com".to_owned(), "evil.example.com".to_owned()],
        blocklist: vec!["evil.example.com".to_owned()],
        allow_loopback_dev: false,
        loopback_allowed_ports: vec![],
    };

    for url in [
        "https://evil.example.com/",
        "https://EVIL.EXAMPLE.COM.:443/path",
        "http://evil.example.com:80/path",
    ] {
        match evaluate_origin_policy(url, &cfg, &["https://evil.example.com".to_owned()]) {
            OriginDecision::Deny { code, .. } => {
                assert_eq!(code, OriginDenyCode::ExplicitBlocklist, "url: {url}");
            }
            other => panic!("expected ExplicitBlocklist for {url}, got {other:?}"),
        }
    }
}

#[test]
fn origin_policy_wildcard_subdomain_prevents_suffix_spoofing() {
    let cfg = OriginPolicyConfig {
        allowlist: vec!["*.github.com".to_owned()],
        blocklist: vec![],
        allow_loopback_dev: false,
        loopback_allowed_ports: vec![],
    };

    assert_eq!(
        evaluate_origin_policy("https://api.github.com/repos", &cfg, &[]),
        OriginDecision::Allow {
            matched_rule: "*.github.com".to_owned()
        }
    );
    assert_eq!(
        evaluate_origin_policy("https://a.b.github.com/", &cfg, &[]),
        OriginDecision::Allow {
            matched_rule: "*.github.com".to_owned()
        }
    );

    // Must NOT match suffix-spoofed domains or bare apex domain
    for non_match in [
        "https://evilgithub.com/",
        "https://evil-github.com/",
        "https://github.com.evil.com/",
        "https://github.com/",
    ] {
        assert!(
            matches!(
                evaluate_origin_policy(non_match, &cfg, &[]),
                OriginDecision::NeedsApproval { .. }
            ),
            "expected NeedsApproval (no wildcard match) for {non_match}"
        );
    }
}

#[test]
fn origin_policy_exact_origin_rule_enforces_scheme_and_port() {
    let cfg = OriginPolicyConfig {
        allowlist: vec!["https://pay.example.com:8443".to_owned()],
        blocklist: vec![],
        allow_loopback_dev: false,
        loopback_allowed_ports: vec![],
    };

    assert_eq!(
        evaluate_origin_policy("https://pay.example.com:8443/v1", &cfg, &[]),
        OriginDecision::Allow {
            matched_rule: "https://pay.example.com:8443".to_owned()
        }
    );
    assert!(matches!(
        evaluate_origin_policy("http://pay.example.com:8443/v1", &cfg, &[]),
        OriginDecision::NeedsApproval { .. }
    ));
    assert!(matches!(
        evaluate_origin_policy("https://pay.example.com/v1", &cfg, &[]),
        OriginDecision::NeedsApproval { .. }
    ));
}

#[test]
fn origin_policy_session_allows_exact_origin_and_ignores_wildcards() {
    let cfg = OriginPolicyConfig::default();
    let session = vec!["https://docs.rs:443".to_owned(), "*.crates.io".to_owned()];

    assert_eq!(
        evaluate_origin_policy("https://docs.rs/serde", &cfg, &session),
        OriginDecision::Allow {
            matched_rule: "session:https://docs.rs".to_owned()
        }
    );
    // Session list must never honor wildcards
    assert!(matches!(
        evaluate_origin_policy("https://static.crates.io/a", &cfg, &session),
        OriginDecision::NeedsApproval { .. }
    ));
}

#[test]
fn origin_policy_needs_approval_includes_idn_and_bidi_warnings() {
    let cfg = OriginPolicyConfig::default();

    // Clean public domain -> no warning
    assert_eq!(
        evaluate_origin_policy("https://docs.rs/tokio", &cfg, &[]),
        OriginDecision::NeedsApproval {
            origin: "https://docs.rs".to_owned(),
            host: "docs.rs".to_owned(),
            is_loopback: false,
            display_warning: None,
        }
    );

    // Punycode IDN domain -> warning present
    match evaluate_origin_policy("https://xn--80ak6aa92e.com/", &cfg, &[]) {
        OriginDecision::NeedsApproval {
            origin,
            host,
            is_loopback,
            display_warning,
        } => {
            assert_eq!(origin, "https://xn--80ak6aa92e.com");
            assert_eq!(host, "xn--80ak6aa92e.com");
            assert!(!is_loopback);
            assert!(display_warning.as_deref().is_some_and(|w| w.contains("IDN/Punycode")));
        }
        other => panic!("expected NeedsApproval with IDN warning, got {other:?}"),
    }

    // Raw Unicode homoglyph domain -> normalized to punycode with IDN warning
    match evaluate_origin_policy("https://\u{0440}\u{0430}ypal.com/", &cfg, &[]) {
        OriginDecision::NeedsApproval {
            host,
            display_warning,
            ..
        } => {
            assert!(host.starts_with("xn--"));
            assert!(display_warning.as_deref().is_some_and(|w| w.contains("IDN/Punycode")));
        }
        other => panic!("expected NeedsApproval for Unicode IDN, got {other:?}"),
    }

    // Path containing bidi override -> warning present
    match evaluate_origin_policy("https://example.com/\u{202E}invoice.pdf", &cfg, &[]) {
        OriginDecision::NeedsApproval {
            display_warning, ..
        } => {
            assert!(display_warning.as_deref().is_some_and(|w| w.contains("bidi")));
        }
        other => panic!("expected NeedsApproval with bidi warning, got {other:?}"),
    }
}

#[test]
fn origin_policy_rule_normalization_and_validation() {
    assert_eq!(normalize_origin_rule("  Docs.RS. "), Ok("docs.rs".to_owned()));
    assert_eq!(normalize_origin_rule("*.GitHub.COM."), Ok("*.github.com".to_owned()));
    assert_eq!(
        normalize_origin_rule("HTTPS://Pay.Example.com:443/"),
        Ok("https://pay.example.com".to_owned())
    );
    assert_eq!(
        normalize_origin_rule("http://127.0.0.1:3000/"),
        Ok("http://127.0.0.1:3000".to_owned())
    );
    assert_eq!(normalize_origin_rule("localhost"), Ok("localhost".to_owned()));
    assert_eq!(normalize_origin_rule("[::1]"), Ok("[::1]".to_owned()));
    assert!(is_valid_origin_rule("*.example.com"));

    for invalid in [
        "",
        "   ",
        "*",
        "*.com",
        "*github.com",
        "a.*.github.com",
        "*.127.0.0.1",
        "https://docs.rs/path",
        "https://user:pass@docs.rs",
        "ftp://docs.rs",
        "docs.rs:443",
        "docs.rs/foo",
        "bad host.com",
        "docs.rs\u{202E}",
        "http://docs.rs:0",
    ] {
        assert!(!is_valid_origin_rule(invalid), "expected invalid rule: {invalid}");
        assert!(normalize_origin_rule(invalid).is_err());
    }
}

#[test]
fn protected_page_detects_payment_by_dom_host_iframe_and_path() {
    // DOM card input
    let dom_card = classify_protected_page(&PageSignalInput {
        url: "https://shop.example.com/step2",
        title: "Order",
        visible_text_excerpt: "Confirm order",
        has_password_input: false,
        has_otp_input: false,
        has_card_input: true,
        iframe_origins: &[],
    })
    .expect("card input must match");
    assert_eq!(dom_card.kind, ProtectedPageKind::PaymentRequired);
    assert_eq!(dom_card.code, "PAYMENT_REQUIRED");

    // Known payment hosts
    for url in [
        "https://checkout.stripe.com/c/pay/cs_test",
        "https://buy.stripe.com/abc",
        "https://stripe.com/pay/session",
        "https://www.paypal.com/checkoutnow",
        "https://cashier.alipay.com/standard",
        "https://pay.weixin.qq.com/index.php",
        "https://pay.google.com/gp/w/u/0/home",
        "https://checkout.shopify.com/12345",
    ] {
        let m = classify_protected_page(&PageSignalInput {
            url,
            title: "",
            visible_text_excerpt: "",
            has_password_input: false,
            has_otp_input: false,
            has_card_input: false,
            iframe_origins: &[],
        })
        .unwrap_or_else(|| panic!("expected payment match for {url}"));
        assert_eq!(m.kind, ProtectedPageKind::PaymentRequired);
        assert_eq!(m.code, "PAYMENT_REQUIRED");
    }

    // Payment iframe
    let iframes = vec!["https://js.stripe.com/v3/elements-inner-card.html".to_owned()];
    let iframe_match = classify_protected_page(&PageSignalInput {
        url: "https://shop.example.com/cart",
        title: "Cart",
        visible_text_excerpt: "",
        has_password_input: false,
        has_otp_input: false,
        has_card_input: false,
        iframe_origins: &iframes,
    })
    .expect("stripe iframe must match");
    assert_eq!(iframe_match.kind, ProtectedPageKind::PaymentRequired);

    // Payment paths
    for url in [
        "https://shop.example.com/checkout",
        "https://shop.example.com/en/payment/confirm",
        "https://shop.example.com/billing/pay",
        "https://shop.example.com/order/pay",
        "https://shop.example.com/cashier/123",
        "https://shop.example.com/pay/999",
    ] {
        let m = classify_protected_page(&PageSignalInput {
            url,
            title: "",
            visible_text_excerpt: "",
            has_password_input: false,
            has_otp_input: false,
            has_card_input: false,
            iframe_origins: &[],
        })
        .unwrap_or_else(|| panic!("expected payment path match for {url}"));
        assert_eq!(m.kind, ProtectedPageKind::PaymentRequired);
    }
}

#[test]
fn protected_page_detects_captcha_by_iframe_and_interstitial_text() {
    for iframe in [
        "https://challenges.cloudflare.com/cdn-cgi/challenge-platform",
        "https://www.google.com/recaptcha/api2/anchor",
        "https://www.recaptcha.net/recaptcha/api2/anchor",
        "https://js.hcaptcha.com/1/api.js",
        "https://client-api.arkoselabs.com/fc/gc/",
        "https://captcha.perimeterx.net/px.js",
        "https://geo.captcha-delivery.com/captcha/",
        "https://static.geetest.com/v4/",
        "https://turing.captcha.qcloud.com/cap",
    ] {
        let iframes = vec![iframe.to_owned()];
        let m = classify_protected_page(&PageSignalInput {
            url: "https://example.com/form",
            title: "Form",
            visible_text_excerpt: "",
            has_password_input: false,
            has_otp_input: false,
            has_card_input: false,
            iframe_origins: &iframes,
        })
        .unwrap_or_else(|| panic!("expected captcha iframe match for {iframe}"));
        assert_eq!(m.kind, ProtectedPageKind::CaptchaChallenge);
        assert_eq!(m.code, "CAPTCHA_CHALLENGE");
    }

    // Cloudflare interstitial
    let cf = classify_protected_page(&PageSignalInput {
        url: "https://example.com/",
        title: "Just a moment...",
        visible_text_excerpt: "Checking if the site connection is secure. Ray ID: 8a1b2c3d Cloudflare",
        has_password_input: false,
        has_otp_input: false,
        has_card_input: false,
        iframe_origins: &[],
    })
    .expect("Cloudflare interstitial must match");
    assert_eq!(cf.kind, ProtectedPageKind::CaptchaChallenge);

    // English & Chinese CAPTCHA text
    for excerpt in [
        "Verify you are human before continuing",
        "请完成安全验证以继续访问",
        "拖动滑块完成拼图",
        "请完成人机验证",
    ] {
        let m = classify_protected_page(&PageSignalInput {
            url: "https://example.com/check",
            title: "",
            visible_text_excerpt: excerpt,
            has_password_input: false,
            has_otp_input: false,
            has_card_input: false,
            iframe_origins: &[],
        })
        .unwrap_or_else(|| panic!("expected captcha text match for {excerpt}"));
        assert_eq!(m.kind, ProtectedPageKind::CaptchaChallenge);
    }
}

#[test]
fn protected_page_detects_auth_by_dom_host_and_path() {
    let pw = classify_protected_page(&PageSignalInput {
        url: "https://example.com/portal",
        title: "Portal",
        visible_text_excerpt: "",
        has_password_input: true,
        has_otp_input: false,
        has_card_input: false,
        iframe_origins: &[],
    })
    .expect("password input must match");
    assert_eq!(pw.kind, ProtectedPageKind::AuthRequired);
    assert_eq!(pw.code, "AUTH_REQUIRED");

    let otp = classify_protected_page(&PageSignalInput {
        url: "https://example.com/verify",
        title: "Verify",
        visible_text_excerpt: "",
        has_password_input: false,
        has_otp_input: true,
        has_card_input: false,
        iframe_origins: &[],
    })
    .expect("otp input must match");
    assert_eq!(otp.kind, ProtectedPageKind::AuthRequired);

    for url in [
        "https://accounts.google.com/o/oauth2/v2/auth",
        "https://login.microsoftonline.com/common/oauth2/authorize",
        "https://appleid.apple.com/auth/authorize",
        "https://auth.openai.com/authorize",
        "https://github.com/login",
        "https://example.com/sign-in",
        "https://example.com/oauth/authorize?client_id=1",
        "https://example.com/sso/saml",
        "https://example.com/2fa",
    ] {
        let m = classify_protected_page(&PageSignalInput {
            url,
            title: "",
            visible_text_excerpt: "",
            has_password_input: false,
            has_otp_input: false,
            has_card_input: false,
            iframe_origins: &[],
        })
        .unwrap_or_else(|| panic!("expected auth match for {url}"));
        assert_eq!(m.kind, ProtectedPageKind::AuthRequired);
    }
}

#[test]
fn protected_page_enforces_priority_payment_over_captcha_over_auth() {
    let turnstile = vec!["https://challenges.cloudflare.com".to_owned()];

    // All three present -> PaymentRequired wins
    let all_three = classify_protected_page(&PageSignalInput {
        url: "https://shop.example.com/checkout",
        title: "Checkout",
        visible_text_excerpt: "Verify you are human",
        has_password_input: true,
        has_otp_input: true,
        has_card_input: true,
        iframe_origins: &turnstile,
    })
    .expect("must classify");
    assert_eq!(all_three.kind, ProtectedPageKind::PaymentRequired);

    // Captcha + Auth present -> CaptchaChallenge wins
    let captcha_and_auth = classify_protected_page(&PageSignalInput {
        url: "https://example.com/login",
        title: "Sign in",
        visible_text_excerpt: "Verify you are human",
        has_password_input: true,
        has_otp_input: false,
        has_card_input: false,
        iframe_origins: &turnstile,
    })
    .expect("must classify");
    assert_eq!(captcha_and_auth.kind, ProtectedPageKind::CaptchaChallenge);
}

#[test]
fn protected_page_does_not_false_positive_on_normal_docs_or_articles() {
    for url in [
        "https://docs.rs/serde/latest/serde/",
        "https://stripe.com/docs/api",
        "https://example.com/blog/repay-and-paycheck-guide",
        "https://example.com/docs/mycheckout-overview",
        "https://github.com/rust-lang/rust",
    ] {
        let m = classify_protected_page(&PageSignalInput {
            url,
            title: "Documentation",
            visible_text_excerpt: "Read the API reference for integration details.",
            has_password_input: false,
            has_otp_input: false,
            has_card_input: false,
            iframe_origins: &[],
        });
        assert!(m.is_none(), "unexpected protected match on {url}: {m:?}");
    }
}

#[test]
fn origin_policy_types_serde_roundtrip_and_code_validation() {
    let cfg = OriginPolicyConfig {
        allowlist: vec!["docs.rs".to_owned(), "*.github.com".to_owned()],
        blocklist: vec!["evil.example.com".to_owned()],
        allow_loopback_dev: true,
        loopback_allowed_ports: vec![3000, 8080],
    };
    let encoded = serde_json::to_string(&cfg).expect("serialize config");
    let decoded: OriginPolicyConfig = serde_json::from_str(&encoded).expect("deserialize config");
    assert_eq!(decoded, cfg);

    let decision = OriginDecision::NeedsApproval {
        origin: "https://example.com".to_owned(),
        host: "example.com".to_owned(),
        is_loopback: false,
        display_warning: Some("IDN warning".to_owned()),
    };
    let dec_json = serde_json::to_string(&decision).expect("serialize decision");
    assert!(dec_json.contains("\"decision\":\"needs_approval\""));
    let dec_back: OriginDecision = serde_json::from_str(&dec_json).expect("deserialize decision");
    assert_eq!(dec_back, decision);

    let pm = ProtectedPageMatch {
        kind: ProtectedPageKind::PaymentRequired,
        code: "PAYMENT_REQUIRED",
        signal: "dom:card_input".to_owned(),
    };
    let pm_json = serde_json::to_string(&pm).expect("serialize match");
    let pm_back: ProtectedPageMatch = serde_json::from_str(&pm_json).expect("deserialize match");
    assert_eq!(pm_back, pm);

    // Invalid code rejected during deserialization
    let bad_json = r#"{"kind":"payment_required","code":"UNKNOWN_CODE","signal":"x"}"#;
    assert!(serde_json::from_str::<ProtectedPageMatch>(bad_json).is_err());
}

// =============================================================================
// 6. sandbox.rs: filename validation, upload limits, physical symlink confinement
// =============================================================================

#[test]
fn sandbox_validate_single_segment_filename_accepts_valid_names() {
    for ok in [
        "report.pdf",
        "resume-2026_v1.docx",
        "发票 2026.pdf",
        "README",
        "archive.tar.gz",
    ] {
        assert_eq!(
            validate_single_segment_filename(ok),
            Ok(ok.to_owned()),
            "expected valid filename: {ok}"
        );
    }
}

#[test]
fn sandbox_validate_single_segment_filename_rejects_traversal_hidden_bidi_and_devices() {
    let long_name = format!("{}.txt", "x".repeat(260));
    for bad in [
        "",
        ".",
        "..",
        ".env",
        ".hidden",
        "../secret.txt",
        "sub/file.txt",
        "sub\\file.txt",
        "foo..bar.txt",
        "file.txt.",
        " leading.txt",
        "trailing.txt ",
        "nul\0byte.txt",
        "line\nbreak.txt",
        "tab\tname.txt",
        "bidi_\u{202E}fdp.exe",
        "zwsp\u{200B}.txt",
        "C:drive.txt",
        "ads.txt:stream",
        "wild*card.txt",
        "CON",
        "con.txt",
        "NUL.pdf",
        "AUX",
        "PRN.doc",
        "COM1",
        "COM\u{00B9}.txt",
        "LPT\u{00B3}",
        "Folder.{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
        long_name.as_str(),
    ] {
        assert_eq!(
            validate_single_segment_filename(bad),
            Err(SandboxPathError::InvalidFileName),
            "expected InvalidFileName for: {bad:?}"
        );
    }
}

#[test]
fn sandbox_upload_limits_and_role_dir_names() {
    assert_eq!(SandboxRole::Uploads.dir_name(), "uploads");
    assert_eq!(SandboxRole::References.dir_name(), "references");
    assert_eq!(SandboxRole::Downloads.dir_name(), "downloads");

    assert_eq!(MAX_UPLOAD_FILES_PER_CALL, 8);
    assert_eq!(MAX_UPLOAD_FILE_BYTES, 25 * 1024 * 1024);
    assert_eq!(MAX_UPLOAD_TOTAL_BYTES, 25 * 1024 * 1024);

    assert!(validate_upload_batch_count(0).is_ok());
    assert!(validate_upload_batch_count(MAX_UPLOAD_FILES_PER_CALL).is_ok());
    assert_eq!(
        validate_upload_batch_count(MAX_UPLOAD_FILES_PER_CALL + 1),
        Err(SandboxPathError::TooManyFiles {
            max: MAX_UPLOAD_FILES_PER_CALL
        })
    );

    assert!(validate_upload_file_size(MAX_UPLOAD_FILE_BYTES).is_ok());
    assert_eq!(
        validate_upload_file_size(MAX_UPLOAD_FILE_BYTES + 1),
        Err(SandboxPathError::FileTooLarge {
            max_bytes: MAX_UPLOAD_FILE_BYTES
        })
    );

    assert!(validate_upload_total_size(MAX_UPLOAD_TOTAL_BYTES).is_ok());
    assert_eq!(
        validate_upload_total_size(MAX_UPLOAD_TOTAL_BYTES + 1),
        Err(SandboxPathError::FileTooLarge {
            max_bytes: MAX_UPLOAD_TOTAL_BYTES
        })
    );

    assert_eq!(MAX_BROWSER_DISK_UPLOAD_FILE_BYTES, 2 * 1024 * 1024 * 1024);
    assert_eq!(MAX_BROWSER_DISK_UPLOAD_TOTAL_BYTES, 4 * 1024 * 1024 * 1024);
    assert!(validate_browser_disk_upload_file_size(200 * 1024 * 1024).is_ok());
    assert!(validate_browser_disk_upload_file_size(MAX_BROWSER_DISK_UPLOAD_FILE_BYTES).is_ok());
    assert_eq!(
        validate_browser_disk_upload_file_size(MAX_BROWSER_DISK_UPLOAD_FILE_BYTES + 1),
        Err(SandboxPathError::FileTooLarge {
            max_bytes: MAX_BROWSER_DISK_UPLOAD_FILE_BYTES
        })
    );
    assert!(validate_browser_disk_upload_total_size(MAX_BROWSER_DISK_UPLOAD_TOTAL_BYTES).is_ok());
    assert_eq!(
        validate_browser_disk_upload_total_size(MAX_BROWSER_DISK_UPLOAD_TOTAL_BYTES + 1),
        Err(SandboxPathError::FileTooLarge {
            max_bytes: MAX_BROWSER_DISK_UPLOAD_TOTAL_BYTES
        })
    );
}

#[test]
fn sandbox_resolve_uploads_and_references_regular_files_succeeds() {
    let dir = TempSandboxDir::new("regular");
    fs::write(dir.path().join("uploads").join("contract.pdf"), b"pdf-bytes").unwrap();
    fs::write(dir.path().join("references").join("spec.md"), b"# Spec").unwrap();

    let up = resolve_sandbox_file(dir.path(), SandboxRole::Uploads, "contract.pdf")
        .expect("upload file must resolve");
    assert!(up.is_file);
    assert!(!up.is_dir);
    assert!(up.path.ends_with("/uploads/contract.pdf") || up.path.ends_with("\\uploads\\contract.pdf"));

    let rf = resolve_sandbox_file(dir.path(), SandboxRole::References, "spec.md")
        .expect("reference file must resolve");
    assert!(rf.is_file);
    assert!(!rf.is_dir);
}

#[test]
fn sandbox_resolve_uploads_rejects_missing_file_traversal_and_directory() {
    let dir = TempSandboxDir::new("missing_and_dir");
    fs::create_dir(dir.path().join("uploads").join("subdir")).unwrap();

    assert!(matches!(
        resolve_sandbox_file(dir.path(), SandboxRole::Uploads, "missing.pdf"),
        Err(SandboxPathError::Io(_))
    ));
    assert_eq!(
        resolve_sandbox_file(dir.path(), SandboxRole::Uploads, "../references/spec.md"),
        Err(SandboxPathError::InvalidFileName)
    );
    assert_eq!(
        resolve_sandbox_file(dir.path(), SandboxRole::Uploads, "subdir"),
        Err(SandboxPathError::OutsideSandboxRoot)
    );
}

#[test]
fn sandbox_resolve_downloads_allows_new_safe_file_and_blocks_dangerous_extensions() {
    let dir = TempSandboxDir::new("downloads");

    // Non-existent safe target path is permitted for pending download
    let pending = resolve_sandbox_file(dir.path(), SandboxRole::Downloads, "statement.pdf")
        .expect("safe pending download must resolve");
    assert!(!pending.is_dir);
    assert!(!pending.is_file);

    // Existing safe downloaded file resolves with is_file=true
    fs::write(dir.path().join("downloads").join("statement.pdf"), b"ok").unwrap();
    let existing = resolve_sandbox_file(dir.path(), SandboxRole::Downloads, "statement.pdf")
        .expect("existing download must resolve");
    assert!(existing.is_file);

    // Dangerous executables blocked before touching disk
    for bad in ["dropper.exe", "installer.dmg", "payload.sh", "bundle.app"] {
        assert_eq!(
            resolve_sandbox_file(dir.path(), SandboxRole::Downloads, bad),
            Err(SandboxPathError::DangerousDownloadBlocked),
            "expected DangerousDownloadBlocked for {bad}"
        );
    }
}

#[cfg(unix)]
#[test]
fn sandbox_resolve_blocks_unix_symlink_escape_from_uploads_and_downloads() {
    use std::os::unix::fs::symlink;

    let dir = TempSandboxDir::new("symlink_escape");
    let outside = std::env::temp_dir().join(format!(
        "browser_policy_outside_secret_{}.txt",
        std::process::id()
    ));
    fs::write(&outside, b"TOP_SECRET").unwrap();

    // 1. Symlink inside uploads/ pointing outside sandbox
    symlink(&outside, dir.path().join("uploads").join("escape.txt")).unwrap();
    assert_eq!(
        resolve_sandbox_file(dir.path(), SandboxRole::Uploads, "escape.txt"),
        Err(SandboxPathError::OutsideSandboxRoot)
    );

    // 2. Symlink inside uploads/ pointing to another file inside sandbox (still forbidden)
    let legit = dir.path().join("uploads").join("real.txt");
    fs::write(&legit, b"legit").unwrap();
    symlink(&legit, dir.path().join("uploads").join("alias.txt")).unwrap();
    assert_eq!(
        resolve_sandbox_file(dir.path(), SandboxRole::Uploads, "alias.txt"),
        Err(SandboxPathError::OutsideSandboxRoot)
    );

    // 3. Pre-planted symlink inside downloads/ pointing outside sandbox
    symlink(&outside, dir.path().join("downloads").join("report.pdf")).unwrap();
    assert_eq!(
        resolve_sandbox_file(dir.path(), SandboxRole::Downloads, "report.pdf"),
        Err(SandboxPathError::OutsideSandboxRoot)
    );

    let _ = fs::remove_file(&outside);
}

#[cfg(unix)]
#[test]
fn sandbox_resolve_blocks_symlinked_role_directory() {
    use std::os::unix::fs::symlink;

    let dir = TempSandboxDir::new("symlink_role_dir");
    let outside_dir = std::env::temp_dir().join(format!(
        "browser_policy_outside_dir_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&outside_dir);
    fs::create_dir_all(&outside_dir).unwrap();
    fs::write(outside_dir.join("target.txt"), b"outside").unwrap();

    fs::remove_dir_all(dir.path().join("references")).unwrap();
    symlink(&outside_dir, dir.path().join("references")).unwrap();

    assert_eq!(
        resolve_sandbox_file(dir.path(), SandboxRole::References, "target.txt"),
        Err(SandboxPathError::OutsideSandboxRoot)
    );

    let _ = fs::remove_dir_all(&outside_dir);
}

// =============================================================================
// 7. Additional granular edge-case tests to ensure deep policy coverage
// =============================================================================

#[test]
fn lib_local_file_path_rejects_encoded_separators_and_remote_hosts() {
    assert!(browser_policy::local_file_path("file://evil-server/share/a.txt").is_none());
    assert!(browser_policy::local_file_path("file:////unc/share/a.txt").is_none());
    assert!(browser_policy::local_file_path("file:///tmp/a%2Fb.txt").is_none());
    assert!(browser_policy::local_file_path("file:///tmp/a%5Cb.txt").is_none());
    assert!(browser_policy::local_file_path("file:///tmp/a%00b.txt").is_none());
}

#[test]
fn lib_local_file_path_normalizes_dot_segments_on_unix() {
    #[cfg(unix)]
    {
        assert_eq!(
            browser_policy::local_file_path("file:///tmp/a/../b/./c.txt"),
            Some("/tmp/b/c.txt".to_owned())
        );
        assert_eq!(browser_policy::local_file_path("file:///../etc/passwd"), None);
    }
}

#[test]
fn local_path_rejects_unc_autofs_and_clsid_names() {
    assert!(browser_policy::is_unc_or_device_path_for(r"\\server\share\a.txt", true));
    assert!(browser_policy::is_unc_or_device_path_for(r"\\?\C:\Windows", true));
    assert!(browser_policy::is_unc_or_device_path_for("/net/server/share", false));
    assert!(browser_policy::is_unix_autofs_path("/run/user/1000/gvfs/smb-share"));
    assert!(browser_policy::is_raw_unc_href("file://server/share/doc.pdf"));
    assert!(browser_policy::is_clsid_folder_name(
        "Fake.{20D04FE0-3AEA-1069-A2D8-08002B30309D}"
    ));
}

#[test]
fn origin_policy_ignores_malformed_entries_in_allowlist_fail_closed() {
    let cfg = OriginPolicyConfig {
        allowlist: vec![
            "".to_owned(),
            "*".to_owned(),
            "*.com".to_owned(),
            "*example.com".to_owned(),
            "https://example.com/with/path".to_owned(),
        ],
        blocklist: vec![],
        allow_loopback_dev: false,
        loopback_allowed_ports: vec![],
    };
    assert!(matches!(
        evaluate_origin_policy("https://example.com/", &cfg, &[]),
        OriginDecision::NeedsApproval { .. }
    ));
}

#[test]
fn origin_policy_handles_trailing_dot_fqdn_in_url_and_rules() {
    let cfg = OriginPolicyConfig {
        allowlist: vec!["docs.rs.".to_owned()],
        blocklist: vec!["blocked.example.com.".to_owned()],
        allow_loopback_dev: false,
        loopback_allowed_ports: vec![],
    };
    assert_eq!(
        evaluate_origin_policy("https://docs.rs./tokio", &cfg, &[]),
        OriginDecision::Allow {
            matched_rule: "docs.rs".to_owned()
        }
    );
    match evaluate_origin_policy("https://blocked.example.com./", &cfg, &[]) {
        OriginDecision::Deny { code, .. } => assert_eq!(code, OriginDenyCode::ExplicitBlocklist),
        other => panic!("expected ExplicitBlocklist for trailing dot FQDN, got {other:?}"),
    }
}

#[test]
fn origin_policy_matches_uppercase_and_explicit_default_port_on_allowlist() {
    let cfg = OriginPolicyConfig {
        allowlist: vec!["https://docs.rs".to_owned()],
        blocklist: vec![],
        allow_loopback_dev: false,
        loopback_allowed_ports: vec![],
    };
    assert_eq!(
        evaluate_origin_policy("HTTPS://DOCS.RS:443/serde", &cfg, &[]),
        OriginDecision::Allow {
            matched_rule: "https://docs.rs".to_owned()
        }
    );
    // Different scheme must not match explicit https:// origin rule
    assert!(matches!(
        evaluate_origin_policy("http://docs.rs:80/serde", &cfg, &[]),
        OriginDecision::NeedsApproval { .. }
    ));
}

#[test]
fn origin_policy_public_ipv4_and_ipv6_exact_allowlist() {
    let cfg = OriginPolicyConfig {
        allowlist: vec![
            "93.184.216.34".to_owned(),
            "[2606:2800:220:1:248:1893:25c8:1946]".to_owned(),
        ],
        blocklist: vec![],
        allow_loopback_dev: false,
        loopback_allowed_ports: vec![],
    };
    assert_eq!(
        evaluate_origin_policy("https://93.184.216.34/", &cfg, &[]),
        OriginDecision::Allow {
            matched_rule: "93.184.216.34".to_owned()
        }
    );
    assert_eq!(
        evaluate_origin_policy("https://[2606:2800:220:1:248:1893:25c8:1946]/", &cfg, &[]),
        OriginDecision::Allow {
            matched_rule: "[2606:2800:220:1:248:1893:25c8:1946]".to_owned()
        }
    );
}

#[test]
fn protected_page_payment_subdomain_and_spoof_resistance() {
    // True subdomain of paypal.com matches
    let sub = classify_protected_page(&PageSignalInput {
        url: "https://sandbox.paypal.com/webapps",
        title: "",
        visible_text_excerpt: "",
        has_password_input: false,
        has_otp_input: false,
        has_card_input: false,
        iframe_origins: &[],
    });
    assert_eq!(sub.map(|m| m.kind), Some(ProtectedPageKind::PaymentRequired));

    // Suffix spoof notpaypal.com with normal path should not trigger host rule
    let spoof = classify_protected_page(&PageSignalInput {
        url: "https://notpaypal.com/about",
        title: "About",
        visible_text_excerpt: "Company info",
        has_password_input: false,
        has_otp_input: false,
        has_card_input: false,
        iframe_origins: &[],
    });
    assert!(spoof.is_none());
}

#[test]
fn protected_page_captcha_url_platform_path() {
    let m = classify_protected_page(&PageSignalInput {
        url: "https://example.com/cdn-cgi/challenge-platform/h/b",
        title: "",
        visible_text_excerpt: "",
        has_password_input: false,
        has_otp_input: false,
        has_card_input: false,
        iframe_origins: &[],
    })
    .expect("cdn-cgi challenge path must match");
    assert_eq!(m.kind, ProtectedPageKind::CaptchaChallenge);
    assert_eq!(m.code, "CAPTCHA_CHALLENGE");
}

#[test]
fn protected_page_auth_subdomain_and_oauth2_paths() {
    for url in [
        "https://tenant.accounts.google.com/v3/signin",
        "https://app.example.com/oauth2/auth?response_type=code",
        "https://app.example.com/oauth2/authorize?client_id=abc",
        "https://app.example.com/passkey/assert",
        "https://github.com/sessions/two-factor/app",
    ] {
        let m = classify_protected_page(&PageSignalInput {
            url,
            title: "",
            visible_text_excerpt: "",
            has_password_input: false,
            has_otp_input: false,
            has_card_input: false,
            iframe_origins: &[],
        })
        .unwrap_or_else(|| panic!("expected auth match for {url}"));
        assert_eq!(m.kind, ProtectedPageKind::AuthRequired);
        assert_eq!(m.code, "AUTH_REQUIRED");
    }
}

#[test]
fn sandbox_error_display_messages_are_descriptive() {
    assert!(SandboxPathError::InvalidFileName.to_string().contains("filename"));
    assert!(SandboxPathError::OutsideSandboxRoot.to_string().contains("sandbox"));
    assert!(SandboxPathError::TooManyFiles { max: 8 }.to_string().contains("8"));
    assert!(SandboxPathError::FileTooLarge { max_bytes: 1024 }.to_string().contains("1024"));
    assert!(SandboxPathError::DangerousDownloadBlocked.to_string().contains("dangerous"));
    assert!(SandboxPathError::Io("disk".to_owned()).to_string().contains("disk"));
}

#[test]
fn sandbox_resolve_fails_when_sandbox_root_missing() {
    let missing = std::env::temp_dir().join(format!(
        "browser_policy_nonexistent_root_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&missing);
    assert!(matches!(
        resolve_sandbox_file(&missing, SandboxRole::Uploads, "a.txt"),
        Err(SandboxPathError::Io(_))
    ));
}

// =============================================================================
// 8. Red-team regression tests for [H1] fullwidth/compat host SSRF & blocklist
//    bypass and [M1] non-canonical IPv6 / obfuscated public IPv4 normalization
// =============================================================================

#[test]
fn h1_fullwidth_ssrf_and_metadata_hosts_are_hard_denied() {
    let default_cfg = OriginPolicyConfig::default();
    let permissive_cfg = OriginPolicyConfig {
        allowlist: vec![
            "169.254.169.254".to_owned(),
            "127.0.0.1".to_owned(),
            "http://127.0.0.1:8080".to_owned(),
            "10.0.0.1".to_owned(),
            "localhost".to_owned(),
            "metadata.google.internal".to_owned(),
            "metadata.goog".to_owned(),
        ],
        blocklist: vec![],
        allow_loopback_dev: true,
        loopback_allowed_ports: vec![80, 443, 3000, 8080],
    };

    let fullwidth_ssrf_urls = [
        "http://１６９.２５４.１６９.２５４/latest/meta-data/",
        "http://１６９．２５４．１６９．２５４/latest/meta-data/",
        "http://１６９。２５４。１６９。２５４/latest/meta-data/",
        "http://169｡254｡169｡254/latest/meta-data/",
        "http://169.254.169.２５４/latest/meta-data/",
        "http://１２７.０.０.１:8080/",
        "http://１２７。０。０。１:8080/",
        "http://１０.０.０.１/",
        "http://１７２.１６.０.１/",
        "http://１９２.１６８.１.１/",
        "http://１００.６４.０.１/",
        "http://０.０.０.０/",
        "http://ｍｅｔａｄａｔａ.ｇｏｏｇｌｅ.ｉｎｔｅｒｎａｌ/",
        "http://ＭＥＴＡＤＡＴＡ．ＧＯＯＧＬＥ．ＩＮＴＥＲＮＡＬ/",
        "http://ｍｅｔａｄａｔａ.ｇｏｏｇ/",
        "http://ｌｏｃａｌｈｏｓｔ:8080/",
        "http://０ｘ７ｆ０００００１/",
        "http://０ｘａ９ｆｅａ９ｆｅ/latest/meta-data/",
        "http://０１７７.０.０.１:8080/",
        "http://２１３０７０６４３３/",
        "http://１２７.１:8080/",
    ];

    for url in fullwidth_ssrf_urls {
        for cfg in [&default_cfg, &permissive_cfg] {
            match evaluate_origin_policy(url, cfg, &[url.to_owned()]) {
                OriginDecision::Deny { code, .. } => {
                    assert_eq!(
                        code,
                        OriginDenyCode::PrivateOrMetadataNetwork,
                        "expected PrivateOrMetadataNetwork for fullwidth SSRF {url}"
                    );
                }
                other => {
                    panic!("fullwidth SSRF {url} must never allow or NeedsApproval, got {other:?}")
                }
            }
        }
        assert!(
            !is_public_http_url(url),
            "is_public_http_url must reject fullwidth SSRF {url}"
        );
    }
}

#[test]
fn h1_unicode_compatibility_and_confusable_hosts_are_rejected() {
    let cfg = OriginPolicyConfig {
        allowlist: vec!["example.com".to_owned(), "127.0.0.1".to_owned()],
        blocklist: vec!["example.com".to_owned()],
        allow_loopback_dev: true,
        loopback_allowed_ports: vec![80, 443, 8080],
    };

    for url in [
        // Fullwidth punctuation / delimiter confusion
        "http://127.0.0.1：8080/",
        "http://１２７.０.０.１：8080/",
        "http://［::1］/",
        "http://169.254.169.254／latest/meta-data/",
        "http://169.254.169.254＼latest/meta-data/",
        "http://example.com＠169.254.169.254/",
        "http://169.254.169.254？x=1",
        "http://169.254.169.254＃frag",
        // Mathematical alphanumerics, enclosed/superscript digits, small dots, ignored chars, ligatures
        "http://\u{1D7CF}\u{1D7D4}\u{1D7D7}.\u{1D7D0}\u{1D7D3}\u{1D7D2}.\u{1D7CF}\u{1D7D4}\u{1D7D7}.\u{1D7D0}\u{1D7D3}\u{1D7D2}/",
        "https://\u{1D41E}\u{1D431}\u{1D41A}\u{1D426}\u{1D429}\u{1D425}\u{1D41E}.com/",
        "http://127.0.0.\u{2460}/",
        "http://\u{2488}\u{2489}\u{248E}0.0.1/",
        "http://127.0.0.\u{00B9}/",
        "http://169\u{FE52}254\u{FE52}169\u{FE52}254/",
        "http://169\u{2024}254\u{2024}169\u{2024}254/",
        "http://127\u{00AD}.0.0.1/",
        "https://ex\u{00AD}ample.com/",
        "http://localho\u{017F}t:8080/",
        "https://\u{FB01}nance.example.com/",
        // Percent-encoded hostnames
        "http://127%2e0%2e0%2e1/",
        "https://exa%6dple.com/",
    ] {
        match evaluate_origin_policy(url, &cfg, &[]) {
            OriginDecision::Deny { code, .. } => {
                assert_eq!(
                    code,
                    OriginDenyCode::InvalidSchemeOrCredentials,
                    "expected InvalidSchemeOrCredentials for compat/confusable host {url}"
                );
            }
            other => {
                panic!("compat/confusable host {url} must be denied, got {other:?}")
            }
        }
    }
}

#[test]
fn h1_fullwidth_domain_cannot_bypass_blocklist_and_normalizes_rules() {
    let cfg = OriginPolicyConfig {
        allowlist: vec!["example.com".to_owned()],
        blocklist: vec!["example.com".to_owned(), "*.blocked.org".to_owned()],
        allow_loopback_dev: false,
        loopback_allowed_ports: vec![],
    };

    for url in [
        "https://ｅｘａｍｐｌｅ.ｃｏｍ/",
        "https://ＥＸＡＭＰＬＥ．ＣＯＭ/",
        "https://example。com/",
        "https://exａmple.com/",
        "https://ｓｕｂ.ｂｌｏｃｋｅｄ.ｏｒｇ/",
    ] {
        match evaluate_origin_policy(url, &cfg, &["https://example.com".to_owned()]) {
            OriginDecision::Deny { code, .. } => {
                assert_eq!(
                    code,
                    OriginDenyCode::ExplicitBlocklist,
                    "fullwidth host {url} must hit blocklist"
                );
            }
            other => panic!("expected ExplicitBlocklist for {url}, got {other:?}"),
        }
    }

    // Reverse direction: fullwidth entry in blocklist also blocks ASCII target
    let fw_rule_cfg = OriginPolicyConfig {
        blocklist: vec!["ｅｘａｍｐｌｅ.ｃｏｍ".to_owned()],
        ..Default::default()
    };
    match evaluate_origin_policy("https://example.com/", &fw_rule_cfg, &[]) {
        OriginDecision::Deny { code, .. } => assert_eq!(code, OriginDenyCode::ExplicitBlocklist),
        other => panic!("expected ExplicitBlocklist for fullwidth blocklist rule, got {other:?}"),
    }

    // normalize_origin_rule consistency for fullwidth hosts
    assert_eq!(
        normalize_origin_rule("ｅｘａｍｐｌｅ.ｃｏｍ"),
        Ok("example.com".to_owned())
    );
    assert_eq!(
        normalize_origin_rule("ＥＸＡＭＰＬＥ．ＣＯＭ．"),
        Ok("example.com".to_owned())
    );
    assert_eq!(
        normalize_origin_rule("https://ｅｘａｍｐｌｅ.ｃｏｍ:443/"),
        Ok("https://example.com".to_owned())
    );
    assert_eq!(
        normalize_origin_rule("*.ｅｘａｍｐｌｅ.ｃｏｍ"),
        Ok("*.example.com".to_owned())
    );
    assert_eq!(
        normalize_origin_rule("１.１.１.１"),
        Ok("1.1.1.1".to_owned())
    );
    for invalid_compat_rule in [
        "127.0.0.1：8080",
        "ex\u{00AD}ample.com",
        "\u{1D41E}\u{1D431}\u{1D41A}\u{1D426}\u{1D429}\u{1D425}\u{1D41E}.com",
        "example.com..",
        "*.example.com..",
    ] {
        assert!(
            normalize_origin_rule(invalid_compat_rule).is_err(),
            "expected invalid compat rule: {invalid_compat_rule}"
        );
        assert!(!is_valid_origin_rule(invalid_compat_rule));
    }

    // OSC8 display folds fullwidth ASCII cleanly while still requiring IDN confirmation
    let display = format_osc8_target("https://ｅｘａｍｐｌｅ.ｃｏｍ/path");
    assert_eq!(display.registrable, "example.com");
    assert!(display.has_idn);
    assert!(osc8_needs_confirm(
        "https://ｅｘａｍｐｌｅ.ｃｏｍ/path",
        "https://ｅｘａｍｐｌｅ.ｃｏｍ/path"
    ));

    // Legitimate non-compat IDN (e.g. CJK) continues to reach NeedsApproval with IDN warning
    match evaluate_origin_policy("https://中文.测试/", &OriginPolicyConfig::default(), &[]) {
        OriginDecision::NeedsApproval {
            host,
            display_warning,
            ..
        } => {
            assert!(host.starts_with("xn--"));
            assert!(display_warning.as_deref().is_some_and(|w| w.contains("IDN/Punycode")));
        }
        other => panic!("expected NeedsApproval for legitimate CJK IDN, got {other:?}"),
    }
}

#[test]
fn m1_non_canonical_ipv6_normalizes_to_rfc5952_and_hits_blocklist() {
    // 1. Loopback expanded IPv6 with loopback_dev disabled -> LoopbackDisabled
    let disabled_cfg = OriginPolicyConfig::default();
    match evaluate_origin_policy("http://[0:0:0:0:0:0:0:1]:3000/", &disabled_cfg, &[]) {
        OriginDecision::Deny { code, .. } => assert_eq!(code, OriginDenyCode::LoopbackDisabled),
        other => panic!("expected LoopbackDisabled, got {other:?}"),
    }

    // 2. Loopback expanded IPv6 with loopback_dev enabled & [::1] in blocklist -> ExplicitBlocklist
    let lb_block_cfg = OriginPolicyConfig {
        allowlist: vec!["[::1]".to_owned(), "http://[::1]:3000".to_owned()],
        blocklist: vec!["[::1]".to_owned()],
        allow_loopback_dev: true,
        loopback_allowed_ports: vec![3000],
    };
    for url in [
        "http://[0:0:0:0:0:0:0:1]:3000/",
        "http://[0000:0000:0000:0000:0000:0000:0000:0001]:3000/",
        "http://[0::1]:3000/",
    ] {
        match evaluate_origin_policy(url, &lb_block_cfg, &["http://[::1]:3000".to_owned()]) {
            OriginDecision::Deny { code, .. } => {
                assert_eq!(
                    code,
                    OriginDenyCode::ExplicitBlocklist,
                    "expanded loopback IPv6 {url} must hit [::1] blocklist"
                );
            }
            other => panic!("expected ExplicitBlocklist for {url}, got {other:?}"),
        }
    }

    // 3. Public expanded IPv6 hits compressed IPv6 blocklist (and vice versa)
    let pub_v6_block_cfg = OriginPolicyConfig {
        allowlist: vec!["[2606:4700:4700::1111]".to_owned()],
        blocklist: vec!["[2606:4700:4700::1111]".to_owned()],
        allow_loopback_dev: false,
        loopback_allowed_ports: vec![],
    };
    for url in [
        "https://[2606:4700:4700:0:0:0:0:1111]/",
        "https://[2606:4700:4700:0000:0000:0000:0000:1111]:443/",
        "https://[2606:4700:4700:0::1111]/dns-query",
    ] {
        match evaluate_origin_policy(url, &pub_v6_block_cfg, &[]) {
            OriginDecision::Deny { code, .. } => {
                assert_eq!(
                    code,
                    OriginDenyCode::ExplicitBlocklist,
                    "expanded public IPv6 {url} must hit compressed blocklist"
                );
            }
            other => panic!("expected ExplicitBlocklist for {url}, got {other:?}"),
        }
    }

    let expanded_rule_cfg = OriginPolicyConfig {
        blocklist: vec!["[2606:4700:4700:0:0:0:0:1111]".to_owned()],
        ..Default::default()
    };
    match evaluate_origin_policy("https://[2606:4700:4700::1111]/", &expanded_rule_cfg, &[]) {
        OriginDecision::Deny { code, .. } => assert_eq!(code, OriginDenyCode::ExplicitBlocklist),
        other => panic!("expected ExplicitBlocklist from expanded rule, got {other:?}"),
    }

    // 4. normalize_origin_rule RFC 5952 compression
    assert_eq!(normalize_origin_rule("[0:0:0:0:0:0:0:1]"), Ok("[::1]".to_owned()));
    assert_eq!(
        normalize_origin_rule("http://[0:0:0:0:0:0:0:1]:3000/"),
        Ok("http://[::1]:3000".to_owned())
    );
    assert_eq!(
        normalize_origin_rule("[2606:4700:4700:0:0:0:0:1111]"),
        Ok("[2606:4700:4700::1111]".to_owned())
    );
    assert_eq!(
        normalize_origin_rule("https://[2606:4700:4700:0:0:0:0:1111]:443/"),
        Ok("https://[2606:4700:4700::1111]".to_owned())
    );
    assert_eq!(
        normalize_origin_rule("[::FFFF:0101:0101]"),
        Ok("[::ffff:1.1.1.1]".to_owned())
    );
    assert_eq!(
        normalize_origin_rule("http://[0:0:0:0:0:ffff:0101:0101]/"),
        Ok("http://[::ffff:1.1.1.1]".to_owned())
    );
}

#[test]
fn m1_obfuscated_public_ipv4_and_ipv4_mapped_ipv6_cannot_bypass_blocklist_or_policy() {
    let block_cfg = OriginPolicyConfig {
        allowlist: vec!["1.1.1.1".to_owned(), "1.0.0.1".to_owned()],
        blocklist: vec!["1.1.1.1".to_owned(), "1.0.0.1".to_owned()],
        allow_loopback_dev: false,
        loopback_allowed_ports: vec![],
    };

    for url in [
        "http://0x01010101/",
        "http://16843009/",
        "http://01.01.01.01/",
        "http://0x01.0x01.0x01.0x01/",
        "http://1.1/",
        "http://[::ffff:1.1.1.1]/",
        "http://[::ffff:0101:0101]/",
        "http://[0:0:0:0:0:ffff:1.1.1.1]/",
        "http://[::1.1.1.1]/",
        "http://１.１.１.１/",
        "http://０ｘ０１０１０１０１/",
        "http://０１.０１.０１.０１/",
        "http://１６８４３００９/",
        "http://１.１/",
    ] {
        match evaluate_origin_policy(url, &block_cfg, &["http://1.1.1.1".to_owned()]) {
            OriginDecision::Deny { code, .. } => {
                assert_eq!(
                    code,
                    OriginDenyCode::ExplicitBlocklist,
                    "obfuscated public IP {url} must hit blocklist"
                );
            }
            other => panic!("expected ExplicitBlocklist for {url}, got {other:?}"),
        }
    }

    // Explicit origin blocklist with port also catches obfuscated & IPv4-mapped forms
    let origin_block_cfg = OriginPolicyConfig {
        blocklist: vec!["http://1.1.1.1:8080".to_owned()],
        ..Default::default()
    };
    for url in ["http://0x01010101:8080/", "http://[::ffff:1.1.1.1]:8080/"] {
        match evaluate_origin_policy(url, &origin_block_cfg, &[]) {
            OriginDecision::Deny { code, .. } => assert_eq!(code, OriginDenyCode::ExplicitBlocklist),
            other => panic!("expected ExplicitBlocklist for {url}, got {other:?}"),
        }
    }

    // Without blocklist (even with allowlist), obfuscated IPv4 / IPv4-mapped IPv6 are still denied
    let allow_cfg = OriginPolicyConfig {
        allowlist: vec![
            "1.1.1.1".to_owned(),
            "1.0.0.1".to_owned(),
            "[::ffff:1.1.1.1]".to_owned(),
        ],
        blocklist: vec![],
        allow_loopback_dev: false,
        loopback_allowed_ports: vec![],
    };
    for url in [
        "http://0x01010101/",
        "http://16843009/",
        "http://01.01.01.01/",
        "http://1.1/",
        "http://[::ffff:1.1.1.1]/",
        "http://[::ffff:0101:0101]/",
        "http://[::1.1.1.1]/",
    ] {
        match evaluate_origin_policy(url, &allow_cfg, &[]) {
            OriginDecision::Deny { code, .. } => {
                assert_eq!(
                    code,
                    OriginDenyCode::InvalidSchemeOrCredentials,
                    "obfuscated IP {url} must be rejected when not blocklisted"
                );
            }
            other => panic!("expected InvalidSchemeOrCredentials for {url}, got {other:?}"),
        }
        assert!(
            !is_public_http_url(url),
            "is_public_http_url must reject obfuscated IP {url}"
        );
    }

    // Canonical public IPv4 & IPv6 continue to pass is_public_http_url
    assert!(is_public_http_url("http://1.1.1.1/"));
    assert!(is_public_http_url("https://[2606:4700:4700::1111]/"));

    // normalize_origin_rule rejects obfuscated IPv4 rule entries
    for bad_rule in [
        "0x01010101",
        "16843009",
        "01.01.01.01",
        "1.1",
        "http://0x01010101",
        "http://16843009",
        "http://01.01.01.01",
        "http://1.1",
        "*.01.01.01.01",
        "*.1.1",
    ] {
        assert!(
            normalize_origin_rule(bad_rule).is_err(),
            "expected obfuscated IPv4 rule to be rejected: {bad_rule}"
        );
        assert!(!is_valid_origin_rule(bad_rule));
    }
}

// =============================================================================
// 9. BrowserPermissionPromptReason (18 canonical reasons)
// =============================================================================

#[test]
fn permission_prompt_reason_covers_all_18_canonical_keys_roundtrip_and_guidance() {
    use browser_policy::BrowserPermissionPromptReason;
    use std::collections::HashSet;

    let expected_keys = [
        "notifications",
        "location",
        "camera",
        "microphone",
        "pan_tilt_zoom_microphone",
        "midi",
        "bluetooth",
        "usb",
        "serial",
        "hid",
        "protocol_handler",
        "clipboard",
        "local_network_access",
        "storage_access",
        "window_management",
        "local_fonts",
        "permission_prompt",
        "manual_takeover",
    ];
    assert_eq!(BrowserPermissionPromptReason::ALL.len(), 18);
    assert_eq!(expected_keys.len(), 18);

    let mut seen = HashSet::new();
    for (reason, expected_key) in BrowserPermissionPromptReason::ALL
        .iter()
        .copied()
        .zip(expected_keys.iter().copied())
    {
        assert_eq!(reason.as_key(), expected_key);
        assert!(seen.insert(reason.as_key()));
        assert_eq!(BrowserPermissionPromptReason::from_key(expected_key), Some(reason));
        assert_eq!(
            BrowserPermissionPromptReason::from_key(&format!("  {}  ", expected_key.to_ascii_uppercase())),
            Some(reason)
        );
        assert_eq!(reason.to_string(), expected_key);
        assert_eq!(
            expected_key.parse::<BrowserPermissionPromptReason>(),
            Ok(reason)
        );
        assert!(reason.requires_user_control());
        let guidance = reason.agent_guidance();
        assert!(!guidance.is_empty(), "guidance empty for {expected_key}");
        assert!(guidance.contains("Fabushi"), "guidance must use Fabushi branding for {expected_key}");
        assert!(!reason.display_label(false).is_empty());
        assert!(!reason.display_label(true).is_empty());

        let encoded = serde_json::to_string(&reason).expect("serialize reason");
        assert_eq!(encoded, format!("\"{expected_key}\""));
        let decoded: BrowserPermissionPromptReason =
            serde_json::from_str(&encoded).expect("deserialize reason");
        assert_eq!(decoded, reason);
    }

    assert_eq!(BrowserPermissionPromptReason::from_key("unknown_reason"), None);
    assert!(BrowserPermissionPromptReason::Bluetooth.is_device_chooser());
    assert!(BrowserPermissionPromptReason::Usb.is_device_chooser());
    assert!(BrowserPermissionPromptReason::Serial.is_device_chooser());
    assert!(BrowserPermissionPromptReason::Hid.is_device_chooser());
    assert!(!BrowserPermissionPromptReason::Notifications.is_device_chooser());
    assert!(!BrowserPermissionPromptReason::ManualTakeover.is_device_chooser());

    // Common W3C / Chromium aliases normalize cleanly via from_alias
    assert_eq!(
        BrowserPermissionPromptReason::from_alias("geolocation"),
        Some(BrowserPermissionPromptReason::Location)
    );
    assert_eq!(
        BrowserPermissionPromptReason::from_alias("clipboard-read"),
        Some(BrowserPermissionPromptReason::Clipboard)
    );
    assert_eq!(
        BrowserPermissionPromptReason::from_alias("camera-pan-tilt-zoom"),
        Some(BrowserPermissionPromptReason::PanTiltZoomMicrophone)
    );
    assert_eq!(
        BrowserPermissionPromptReason::from_alias("midi-sysex"),
        Some(BrowserPermissionPromptReason::Midi)
    );
    assert_eq!(
        BrowserPermissionPromptReason::from_alias("local-network"),
        Some(BrowserPermissionPromptReason::LocalNetworkAccess)
    );
    assert_eq!(
        BrowserPermissionPromptReason::from_alias("webusb"),
        Some(BrowserPermissionPromptReason::Usb)
    );
}

// =============================================================================
// 10. Isolated World CDP policy guards (`Page.createIsolatedWorld` + `Runtime.evaluate`)
// =============================================================================

#[test]
fn isolated_world_allowed_only_on_typed_host_path_with_strict_validation() {
    use browser_policy::{check_create_isolated_world_params, check_host_create_isolated_world};

    let clean = json!({
        "frameId": "FRAME-123",
        "worldName": "fabushi_observer",
        "grantUniveralAccess": false
    });
    // Raw check_cdp MUST continue rejecting Page.createIsolatedWorld.
    assert!(check_cdp("Page.createIsolatedWorld", &clean, true).is_err());
    // Typed/host-internal path admits clean params when engine enforces policy.
    assert!(check_typed_cdp("Page.createIsolatedWorld", &clean, true).is_ok());
    assert!(check_typed_cdp("Page.createIsolatedWorld", &clean, false).is_err());
    assert!(check_create_isolated_world_params(&clean).is_ok());
    assert!(check_host_create_isolated_world(&clean, Some("https://example.com/app")).is_ok());

    // Omitting grantUniveralAccess or passing null is also valid.
    assert!(
        check_typed_cdp(
            "Page.createIsolatedWorld",
            &json!({ "frameId": "F1", "worldName": "fabushi_readonly" }),
            true
        )
        .is_ok()
    );
    assert!(
        check_typed_cdp(
            "Page.createIsolatedWorld",
            &json!({ "frameId": "F1", "worldName": "fabushi_readonly", "grantUniveralAccess": null }),
            true
        )
        .is_ok()
    );

    // Reject grantUniveralAccess: true, grantUniversalAccess: true, empty worldName/frameId,
    // extension frames, unknown keys, and non-object params.
    for bad in [
        json!({ "frameId": "F1", "worldName": "w", "grantUniveralAccess": true }),
        json!({ "frameId": "F1", "worldName": "w", "grantUniversalAccess": true }),
        json!({ "frameId": "F1", "worldName": "w", "grantUniveralAccess": 1 }),
        json!({ "frameId": "F1", "worldName": "" }),
        json!({ "frameId": "F1", "worldName": "   " }),
        json!({ "frameId": "F1", "worldName": "line\nbreak" }),
        json!({ "frameId": "F1" }),
        json!({ "worldName": "fabushi" }),
        json!({ "frameId": "", "worldName": "fabushi" }),
        json!({ "frameId": "chrome-extension://abcdefghijklmnop/page.html", "worldName": "fabushi" }),
        json!({ "frameId": "F1", "worldName": "fabushi", "extra": true }),
        json!(null),
    ] {
        assert!(
            check_typed_cdp("Page.createIsolatedWorld", &bad, true).is_err(),
            "expected Page.createIsolatedWorld rejection for {bad}"
        );
    }

    // Reject extension and file:// frame URLs in host-internal check.
    assert!(
        check_host_create_isolated_world(
            &clean,
            Some("chrome-extension://abcdefghijklmnop/popup.html")
        )
        .is_err()
    );
    assert!(
        check_host_create_isolated_world(
            &clean,
            Some("blob:chrome-extension://abcdefghijklmnop/123")
        )
        .is_err()
    );
    assert!(check_host_create_isolated_world(&clean, Some("file:///etc/passwd")).is_err());

    // Runtime.evaluate with positive integer contextId remains admitted on check_typed_cdp and
    // blocked on raw check_cdp, while userGesture / cookies / pierce / clipboard remain strict.
    assert!(
        check_typed_cdp(
            "Runtime.evaluate",
            &json!({ "expression": "1+1", "contextId": 42, "returnByValue": true }),
            true
        )
        .is_ok()
    );
    assert!(
        check_cdp(
            "Runtime.evaluate",
            &json!({ "expression": "1+1", "contextId": 42 }),
            true
        )
        .is_err()
    );
    assert!(
        check_typed_cdp(
            "Runtime.evaluate",
            &json!({ "expression": "1+1", "contextId": 42, "userGesture": true }),
            true
        )
        .is_err()
    );
}

// =============================================================================
// 11. Protected-page classifier: new WAF/CAPTCHA hosts & docs/blog FP reduction
// =============================================================================

#[test]
fn protected_page_detects_all_added_waf_and_captcha_challenge_hosts() {
    let hosts = [
        "https://js.datadome.co/tags.js",
        "https://geo.captcha-delivery.com/captcha/",
        "https://challenge.awswaf.com/challenge.js",
        "https://edge.sdk.awswaf.com/challenge/v1",
        "https://cf.aliyun.com/nocaptcha/initialize.jsonp",
        "https://g.alicdn.com/AWSC/AWSC/awsc.js",
        "https://aeis.alicdn.com/AWSC/uab/114.js",
        "https://sec-cdn.static.xiaomi.net/captcha/v2",
        "https://bnc.akamaihd.net/challenge/bot",
    ];

    for origin in hosts {
        let iframes = vec![origin.to_owned()];
        let via_iframe = classify_protected_page(&PageSignalInput {
            url: "https://shop.example.com/items",
            title: "Shop",
            visible_text_excerpt: "",
            has_password_input: false,
            has_otp_input: false,
            has_card_input: false,
            iframe_origins: &iframes,
        })
        .unwrap_or_else(|| panic!("expected WAF/CAPTCHA iframe match for {origin}"));
        assert_eq!(via_iframe.kind, ProtectedPageKind::CaptchaChallenge);
        assert_eq!(via_iframe.code, "CAPTCHA_CHALLENGE");

        let via_host = classify_protected_page(&PageSignalInput {
            url: origin,
            title: "",
            visible_text_excerpt: "",
            has_password_input: false,
            has_otp_input: false,
            has_card_input: false,
            iframe_origins: &[],
        })
        .unwrap_or_else(|| panic!("expected WAF/CAPTCHA top-level host match for {origin}"));
        assert_eq!(via_host.kind, ProtectedPageKind::CaptchaChallenge);
    }
}

#[test]
fn protected_page_avoids_false_positives_on_docs_and_blogs_without_weakening_real_gates() {
    // 1. Passive documentation/blog pages with payment/login/CAPTCHA URL keywords or quoted prose
    //    MUST NOT trigger false-positive mandatory takeover.
    let passive_cases = [
        (
            "https://example.com/docs/checkout",
            "Checkout API Reference",
            "Learn how to create a checkout session with webhooks.",
        ),
        (
            "https://docs.stripe.com/payments/checkout",
            "Stripe Checkout Quickstart",
            "Accept online payments with prebuilt checkout.",
        ),
        (
            "https://example.com/blog/login",
            "Designing Modern Login Flows",
            "In this blog post we cover /login, /oauth/authorize, and /2fa UX.",
        ),
        (
            "https://example.com/docs/security/captcha",
            "Handling CAPTCHA in Automation",
            "When a site displays 'Verify you are human', 'I am not a robot', or '人机验证', pause and hand off.",
        ),
        (
            "https://blog.example.com/2026/anti-bot-guide",
            "Anti-Bot Systems Explained",
            "Pages often show 请完成安全验证 or 拖动滑块完成拼图 during bot checks.",
        ),
        (
            "https://en.wikipedia.org/wiki/CAPTCHA",
            "CAPTCHA - Wikipedia",
            "A common prompt asks users to check 'I'm not a robot' or complete a puzzle.",
        ),
        (
            "https://example.com/security-overview",
            "Security Architecture Overview",
            "Our WAF displays 'Verify you are human' only when anomalous traffic exceeds thresholds.",
        ),
    ];
    for (url, title, excerpt) in passive_cases {
        let m = classify_protected_page(&PageSignalInput {
            url,
            title,
            visible_text_excerpt: excerpt,
            has_password_input: false,
            has_otp_input: false,
            has_card_input: false,
            iframe_origins: &[],
        });
        assert!(
            m.is_none(),
            "expected NO false positive on passive docs/blog page {url}, got {m:?}"
        );
    }

    // 2. Real interactive inputs or challenge iframes/interstitials on /docs/ or /blog/ URLs
    //    MUST STILL trigger mandatory takeover!
    assert_eq!(
        classify_protected_page(&PageSignalInput {
            url: "https://example.com/docs/checkout",
            title: "Subscribe",
            visible_text_excerpt: "",
            has_password_input: false,
            has_otp_input: false,
            has_card_input: true,
            iframe_origins: &[],
        })
        .map(|m| m.kind),
        Some(ProtectedPageKind::PaymentRequired)
    );
    assert_eq!(
        classify_protected_page(&PageSignalInput {
            url: "https://example.com/docs/private",
            title: "Sign in",
            visible_text_excerpt: "",
            has_password_input: true,
            has_otp_input: false,
            has_card_input: false,
            iframe_origins: &[],
        })
        .map(|m| m.kind),
        Some(ProtectedPageKind::AuthRequired)
    );
    let dd = vec!["https://geo.captcha-delivery.com/captcha/".to_owned()];
    assert_eq!(
        classify_protected_page(&PageSignalInput {
            url: "https://example.com/docs/api",
            title: "API Docs",
            visible_text_excerpt: "",
            has_password_input: false,
            has_otp_input: false,
            has_card_input: false,
            iframe_origins: &dd,
        })
        .map(|m| m.kind),
        Some(ProtectedPageKind::CaptchaChallenge)
    );
    assert_eq!(
        classify_protected_page(&PageSignalInput {
            url: "https://example.com/docs/api",
            title: "Just a moment...",
            visible_text_excerpt: "Verify you are human. Ray ID: 12345 Cloudflare",
            has_password_input: false,
            has_otp_input: false,
            has_card_input: false,
            iframe_origins: &[],
        })
        .map(|m| m.kind),
        Some(ProtectedPageKind::CaptchaChallenge)
    );
    assert_eq!(
        classify_protected_page(&PageSignalInput {
            url: "https://example.com/docs/api",
            title: "安全验证",
            visible_text_excerpt: "请完成安全验证以继续访问",
            has_password_input: false,
            has_otp_input: false,
            has_card_input: false,
            iframe_origins: &[],
        })
        .map(|m| m.kind),
        Some(ProtectedPageKind::CaptchaChallenge)
    );
}

// =============================================================================
// Registrable Site, Companion Download Origin Policy & Download URL Hardening
// =============================================================================

#[test]
fn registrable_site_resolves_multi_label_hosts_and_rejects_ips_and_shared_suffixes() {
    assert_eq!(registrable_site("gemini.google.com").as_deref(), Some("google.com"));
    assert_eq!(registrable_site("GEMINI.GOOGLE.COM.").as_deref(), Some("google.com"));
    assert_eq!(
        registrable_site("contribution.usercontent.google.com").as_deref(),
        Some("google.com")
    );
    assert_eq!(registrable_site("mp.weixin.qq.com").as_deref(), Some("qq.com"));
    assert_eq!(registrable_site("www.bbc.co.uk").as_deref(), Some("bbc.co.uk"));
    assert_eq!(registrable_site("bbc.co.uk").as_deref(), Some("bbc.co.uk"));
    assert_eq!(registrable_site("portal.tsinghua.edu.cn").as_deref(), Some("tsinghua.edu.cn"));
    assert_eq!(registrable_site("detail.1688.com").as_deref(), Some("1688.com"));

    // Reject IPs, localhost, internal TLDs, single-label hosts, malformed hosts.
    for rejected in [
        "",
        "localhost",
        "dev.localhost",
        "intranet",
        "127.0.0.1",
        "8.8.8.8",
        "127.1",
        "0x7f000001",
        "[::1]",
        "::1",
        "printer.local",
        "metadata.google.internal",
        "metadata.goog",
        "example..com",
        ".example.com",
        "example.com..",
        "*.google.com",
        "https://gemini.google.com",
    ] {
        assert_eq!(
            registrable_site(rejected),
            None,
            "expected registrable_site({rejected:?}) == None"
        );
    }

    // Reject bare public suffixes and shared multi-tenant hosting suffixes.
    for suffix in [
        "co.uk",
        "com.cn",
        "org.cn",
        "net.cn",
        "gov.cn",
        "edu.cn",
        "co.jp",
        "ne.jp",
        "or.jp",
        "com.au",
        "com.br",
        "com.hk",
        "com.tw",
        "com.sg",
        "co.kr",
        "co.in",
        "github.io",
        "alice.github.io",
        "githubusercontent.com",
        "raw.githubusercontent.com",
        "googleusercontent.com",
        "lh3.googleusercontent.com",
        "usercontent.google.com",
        "googleapis.com",
        "storage.googleapis.com",
        "appspot.com",
        "my-app.appspot.com",
        "web.app",
        "demo.web.app",
        "firebaseapp.com",
        "pages.dev",
        "workers.dev",
        "vercel.app",
        "bar.vercel.app",
        "netlify.app",
        "cloudfront.net",
        "amazonaws.com",
        "s3.us-west-2.amazonaws.com",
        "azurewebsites.net",
        "herokuapp.com",
        "blogspot.com",
        "wordpress.com",
        "tumblr.com",
        "fly.dev",
        "render.com",
        "railway.app",
    ] {
        assert_eq!(
            registrable_site(suffix),
            None,
            "expected shared/public suffix {suffix:?} to return None"
        );
    }
}

#[test]
fn canonical_allow_site_rule_for_only_wildcards_safe_subdomains() {
    assert_eq!(
        canonical_allow_site_rule_for("https://gemini.google.com/app").as_deref(),
        Some("*.google.com")
    );
    assert_eq!(
        canonical_allow_site_rule_for("https://mp.weixin.qq.com/cgi-bin/home").as_deref(),
        Some("*.qq.com")
    );
    assert_eq!(
        canonical_allow_site_rule_for("https://www.bbc.co.uk/news").as_deref(),
        Some("*.bbc.co.uk")
    );

    for none_case in [
        "https://google.com/",
        "https://bbc.co.uk/",
        "https://foo.github.io/docs",
        "https://a.b.github.io/",
        "https://bar.vercel.app/",
        "https://raw.githubusercontent.com/org/repo/main/README.md",
        "https://lh3.googleusercontent.com/image",
        "https://contribution.usercontent.google.com/download?c=1",
        "https://storage.googleapis.com/bucket/file.zip",
        "http://localhost:3000/",
        "http://127.0.0.1:8080/",
        "http://169.254.169.254/latest/meta-data/",
        "https://1.1.1.1/dns-query",
        "https://user:pass@gemini.google.com/",
        "https://sub.xn--80ak6aa92e.com/",
        "https://\u{FF47}\u{FF45}\u{FF4D}\u{FF49}\u{FF4E}\u{FF49}.google.com/",
        "https://gemini.google.com/\u{202E}invoice.pdf",
        "about:blank",
        "file:///etc/passwd",
        "chrome-extension://abcdef/popup.html",
    ] {
        assert_eq!(
            canonical_allow_site_rule_for(none_case),
            None,
            "expected canonical_allow_site_rule_for({none_case:?}) == None"
        );
    }
}

#[test]
fn companion_download_host_allows_curated_and_same_site_while_enforcing_security_boundaries() {
    // Same-site & curated companion pairs that MUST succeed.
    for (src, dst) in [
        (
            "https://gemini.google.com/app",
            "https://contribution.usercontent.google.com/download?c=Cg123&filename=proj.zip",
        ),
        ("https://gemini.google.com/app", "https://drive.google.com/uc?id=123"),
        ("https://gemini.google.com/app", "https://lh3.googleusercontent.com/video.mp4"),
        ("https://gemini.google.com/app", "https://rr1---sn.googlevideo.com/videoplayback"),
        ("https://gemini.google.com/app", "https://storage.googleapis.com/bucket/out.mp4"),
        ("https://gemini.google.com/app", "https://bucket.storage.googleapis.com/out.zip"),
        ("https://gemini.google.com/app", "https://storage.cloud.google.com/bucket/out.zip"),
        ("https://gemini.google.com/app", "https://edgedl.me.gvt1.com/pkg.zip"),
        ("https://github.com/org/repo", "https://objects.githubusercontent.com/file.zip"),
        ("https://github.com/org/repo", "https://release-assets.githubusercontent.com/a.tar.gz"),
        ("https://github.com/org/repo", "https://codeload.github.com/org/repo/zip/main"),
        ("https://mp.weixin.qq.com/s/abc", "https://mmbiz.qpic.cn/mmbiz_png/123"),
        ("https://mp.weixin.qq.com/s/abc", "https://cos.ap-guangzhou.myqcloud.com/a.mp4"),
        ("https://x.com/user/status/1", "https://video.twimg.com/ext_tw_video/1/vid.mp4"),
        ("https://twitter.com/user/status/1", "https://pbs.twimg.com/media/abc.jpg"),
        ("https://www.bilibili.com/video/BV1", "https://upos-sz.bilivideo.com/upgcxcode/a.mp4"),
        ("https://www.bilibili.com/video/BV1", "https://i0.hdslb.com/bfs/archive/a.jpg"),
        ("https://chatgpt.com/c/1", "https://files.oaiusercontent.com/file-abc.zip"),
        ("https://claude.ai/chat/1", "https://cdn.claudeusercontent.com/artifact.zip"),
        ("https://www.figma.com/file/1", "https://s3-alpha.figma.com/img/abc.png"),
        (
            "https://www.notion.so/page",
            "https://prod-files-secure.s3.us-west-2.amazonaws.com/export.zip",
        ),
        ("https://team.notion.site/doc", "https://img.notion-static.com/a.png"),
        ("https://item.taobao.com/item.htm", "https://img.alicdn.com/imgextra/a.jpg"),
        ("https://docs.feishu.cn/docx/1", "https://internal-api-drive-stream.feishucdn.com/a.zip"),
        ("https://docs.larksuite.com/docx/1", "https://sf16.byteimg.com/a.png"),
    ] {
        assert!(
            is_companion_download_host_for_origin(src, dst),
            "expected companion download host allowed: {src} -> {dst}"
        );
    }

    // Security rejections: multi-tenant isolation, unrelated domains, downgrade, SSRF, creds, spoofing.
    for (src, dst) in [
        ("https://a.github.io/site", "https://b.github.io/file.zip"),
        ("https://a.vercel.app/site", "https://b.vercel.app/file.zip"),
        ("https://a.github.io/site", "https://objects.githubusercontent.com/file.zip"),
        ("https://contribution.usercontent.google.com/a", "https://mail.google.com/inbox"),
        (
            "https://contribution.usercontent.google.com/a",
            "https://other.usercontent.google.com/b",
        ),
        ("https://gemini.google.com/app", "https://evil-google.com/file.zip"),
        ("https://gemini.google.com/app", "https://evilusercontent.google.com.attacker.com/a.zip"),
        ("https://www.bilibili.com/video/BV1", "https://evil.akamaized.net/a.mp4"),
        ("https://gemini.google.com/app", "http://contribution.usercontent.google.com/downgrade.zip"),
        ("https://gemini.google.com/app", "http://169.254.169.254/latest/meta-data/"),
        ("https://gemini.google.com/app", "http://127.0.0.1:8080/secret.zip"),
        ("https://gemini.google.com/app", "http://10.0.0.1/internal.zip"),
        ("https://gemini.google.com/app", "http://0x7f000001/secret.zip"),
        ("https://gemini.google.com/app", "https://user:pass@contribution.usercontent.google.com/a.zip"),
        ("https://gemini.google.com/app", "file:///etc/passwd"),
        ("https://gemini.google.com/app", "chrome-extension://abcdef/x.js"),
        ("about:blank", "https://contribution.usercontent.google.com/a.zip"),
        ("https://gemini.google.com/app", "https://contribution.usercontent.google.com/\u{202E}a.zip"),
        ("https://\u{FF47}\u{FF45}\u{FF4D}\u{FF49}\u{FF4E}\u{FF49}.google.com/", "https://drive.google.com/a.zip"),
    ] {
        assert!(
            !is_companion_download_host_for_origin(src, dst),
            "expected companion download host REJECTED: {src} -> {dst}"
        );
    }
}

#[test]
fn evaluate_download_origin_policy_respects_allowlist_session_blocklist_and_ssrf() {
    let target = "https://contribution.usercontent.google.com/download?c=Cg123&filename=proj.zip";
    let source = "https://gemini.google.com/app";

    // 1. Source approved in permanent allowlist -> companion target allowed.
    let allow_cfg = OriginPolicyConfig {
        allowlist: vec!["gemini.google.com".to_owned()],
        ..Default::default()
    };
    assert!(matches!(
        evaluate_download_origin_policy(target, Some(source), &allow_cfg, &[]),
        OriginDecision::Allow { ref matched_rule } if matched_rule.starts_with("companion:")
    ));

    // 2. Source approved in session (AllowOnce / tab-seeded) -> companion target allowed.
    let empty_cfg = OriginPolicyConfig::default();
    let session = vec!["https://gemini.google.com".to_owned()];
    assert!(matches!(
        evaluate_download_origin_policy(target, Some(source), &empty_cfg, &session),
        OriginDecision::Allow { ref matched_rule } if matched_rule.starts_with("companion:")
    ));

    // 3. Source NOT approved -> target still requires approval.
    assert!(matches!(
        evaluate_download_origin_policy(target, Some(source), &empty_cfg, &[]),
        OriginDecision::NeedsApproval { ref host, .. } if host == "contribution.usercontent.google.com"
    ));

    // 4. Blocklist ALWAYS takes precedence even when source is permanently approved!
    let blocked_cfg = OriginPolicyConfig {
        allowlist: vec!["gemini.google.com".to_owned()],
        blocklist: vec!["contribution.usercontent.google.com".to_owned()],
        ..Default::default()
    };
    assert!(matches!(
        evaluate_download_origin_policy(target, Some(source), &blocked_cfg, &session),
        OriginDecision::Deny {
            code: OriginDenyCode::ExplicitBlocklist,
            ..
        }
    ));

    // 5. Wildcard blocklist on usercontent.google.com also overrides companion allowance.
    let wildcard_blocked_cfg = OriginPolicyConfig {
        allowlist: vec!["gemini.google.com".to_owned()],
        blocklist: vec!["*.usercontent.google.com".to_owned()],
        ..Default::default()
    };
    assert!(matches!(
        evaluate_download_origin_policy(target, Some(source), &wildcard_blocked_cfg, &session),
        OriginDecision::Deny {
            code: OriginDenyCode::ExplicitBlocklist,
            ..
        }
    ));

    // 6. SSRF / IMDS / loopback / credentials NEVER bypassed even with approved source.
    for denied in [
        "http://169.254.169.254/latest/meta-data/",
        "http://10.0.0.5/internal.zip",
        "http://127.0.0.1:8080/local.zip",
        "http://0x7f000001/local.zip",
        "https://user:pass@contribution.usercontent.google.com/a.zip",
        "chrome-extension://abcdef/x.js",
    ] {
        assert!(
            matches!(
                evaluate_download_origin_policy(denied, Some(source), &allow_cfg, &session),
                OriginDecision::Deny { .. }
            ),
            "expected Deny for {denied}"
        );
    }

    // 7. Multi-tenant isolation: approving a.github.io MUST NOT allow downloads from b.github.io.
    let mt_cfg = OriginPolicyConfig {
        allowlist: vec!["a.github.io".to_owned()],
        ..Default::default()
    };
    assert!(matches!(
        evaluate_download_origin_policy(
            "https://b.github.io/payload.zip",
            Some("https://a.github.io/"),
            &mt_cfg,
            &[],
        ),
        OriginDecision::NeedsApproval { ref host, .. } if host == "b.github.io"
    ));

    // 8. Unrelated third-party target still requires approval.
    assert!(matches!(
        evaluate_download_origin_policy(
            "https://untrusted.example.org/file.zip",
            Some(source),
            &allow_cfg,
            &[],
        ),
        OriginDecision::NeedsApproval { ref host, .. } if host == "untrusted.example.org"
    ));
}

#[test]
fn download_policy_allows_media_archives_and_safe_data_urls_while_blocking_active_payloads() {
    for (name, mime) in [
        ("video.mp4", "video/mp4"),
        ("clip.mov", "video/quicktime"),
        ("stream.webm", "video/webm"),
        ("movie.mkv", "video/x-matroska"),
        ("project.zip", "application/zip"),
        ("archive.tar.gz", "application/gzip"),
        ("config.json", "application/json"),
        ("doc.pdf", "application/pdf"),
        ("shot.png", "image/png"),
        ("photo.jpg", "image/jpeg"),
    ] {
        assert!(
            !is_dangerous_download(name, mime),
            "expected safe download ({name}, {mime}) to be allowed"
        );
    }

    for (name, mime) in [
        ("setup.exe", "application/octet-stream"),
        ("pkg.dmg", "application/x-apple-diskimage"),
        ("install.pkg", "application/octet-stream"),
        ("run.sh", "text/plain"),
        ("safe.zip", "application/x-msdownload"),
        ("safe.mp4", "application/x-sh"),
    ] {
        assert!(
            is_dangerous_download(name, mime),
            "expected dangerous download ({name}, {mime}) to be blocked"
        );
    }

    // Safe download URLs (http, https, blob:http(s), safe data:).
    for ok_url in [
        "http://example.com/archive.zip",
        "https://contribution.usercontent.google.com/download?c=123",
        "blob:https://gemini.google.com/550e8400-e29b-41d4-a716-446655440000",
        "blob:http://example.com/550e8400-e29b-41d4-a716-446655440000",
        "data:,hello",
        "data:text/plain;charset=utf-8,hello",
        "data:application/zip;base64,UEsDBAoAAAAA",
        "data:video/mp4;base64,AAAAIGZ0eXBpc29t",
        "data:application/json,%7B%22ok%22%3Atrue%7D",
        "data:image/png;base64,iVBORw0KGgo=",
        "data:image/svg+xml,<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"10\" height=\"10\"/></svg>",
    ] {
        assert!(
            download_url_allowed(ok_url),
            "expected download_url_allowed({ok_url:?}) == true"
        );
    }

    // Unsafe data: URLs (HTML, XHTML, scripts, SVG scripts, base64 SVG, dangerous MIMEs, malformed).
    for bad_url in [
        "data:text/plain",
        "data:text/html,<script>alert(1)</script>",
        "data:text/html;base64,PGh0bWw+PC9odG1sPg==",
        "data:application/xhtml+xml,<html/>",
        "data:text/javascript,alert(1)",
        "data:application/javascript,alert(1)",
        "data:image/svg+xml,<svg onload=alert(1)></svg>",
        "data:image/svg+xml,<svg><script>alert(1)</script></svg>",
        "data:image/svg+xml;charset=utf-8,%3Csvg%20onload%3Dalert(1)%3E",
        "data:image/svg+xml,<svg><a href=\"javascript:alert(1)\">x</a></svg>",
        "data:image/svg+xml;base64,PHN2ZyBvbmxvYWQ9YWxlcnQoMSk+PC9zdmc+",
        "data:application/x-msdownload;base64,TVqQ",
        "data:application/x-sh,rm%20-rf%20/",
    ] {
        assert!(
            !download_url_allowed(bad_url),
            "expected download_url_allowed({bad_url:?}) == false"
        );
    }
}


