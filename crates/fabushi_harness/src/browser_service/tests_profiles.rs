//! Comprehensive unit tests for Layer 1 `browser.profiles` RPC, vault redaction,
//! trust-boundary rejection, TaskSpace binding, and BM25 tool catalog discovery.

use std::sync::Arc;

use bot_browser::{CredentialVault, FileMasterKeyStore, FingerprintProfileManager};
use serde_json::json;

use super::*;
use crate::tools::catalog::FabushiToolCatalog;

fn isolated_profile_service(dir: &std::path::Path) -> LiveBrowserRpcService {
    let browser_dir = dir.join("browser_service");
    std::fs::create_dir_all(&browser_dir).expect("mkdir browser_service");
    let key_store = FileMasterKeyStore::new(browser_dir.join("test-vault.key"));
    let vault = Arc::new(
        CredentialVault::open(browser_dir.join("test-vault.db"), &key_store).expect("vault"),
    );
    let mgr = Arc::new(FingerprintProfileManager::open(&browser_dir, vault).expect("mgr"));
    LiveBrowserRpcService::new(
        LiveBrowserRpcConfig::new(&browser_dir).with_default_member_id("user-99"),
    )
    .with_fingerprint_profile_manager(mgr)
}

#[tokio::test]
async fn browser_profiles_full_lifecycle_and_strict_vault_redaction() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let svc = isolated_profile_service(tmp.path());
    let ctx = BrowserRpcContext::new("user-99", "cli");

    // 1. Curated 13 real-device templates
    let tmpl = svc
        .handle_browser_rpc(&ctx, "browser.profiles", json!({ "action": "templates" }))
        .await
        .expect("list templates");
    assert_eq!(tmpl["ok"], true);
    assert_eq!(tmpl["count"], 13);

    let win_tmpl = svc
        .handle_browser_rpc(
            &ctx,
            "browser.profiles",
            json!({ "action": "templates", "os_family": "windows" }),
        )
        .await
        .expect("filter templates");
    assert!(win_tmpl["count"].as_u64().unwrap_or(0) >= 4);

    // 2. Create proxied profile with write-only proxy credentials
    let secret_user = "proxy-alice-secret-user";
    let secret_pass = "s3cr3t-P@ssw0rd-9911!";
    let created = svc
        .handle_browser_rpc(
            &ctx,
            "browser.profiles",
            json!({
                "action": "create",
                "name": "US Storefront A",
                "template_id": "macos_15_m3_pro",
                "proxy": {
                    "protocol": "socks5",
                    "host": "proxy.example.com",
                    "port": 1080,
                    "username": secret_user,
                    "password": secret_pass,
                    "remote_dns": true,
                    "fail_closed": true
                },
                "timezone": "America/New_York",
                "locale": "en-US",
                "webrtc_mode": "disable_non_proxied_udp",
                "notes": "Isolated account A",
                "tags": ["ecommerce", "us"],
                "auto_align_geo": true
            }),
        )
        .await
        .expect("create proxied profile");
    assert_eq!(created["ok"], true);
    let pid = created["profile"]["profile_id"]
        .as_str()
        .expect("profile_id")
        .to_string();
    assert!(pid.starts_with("fp_"));
    assert_eq!(created["profile"]["proxy"]["has_credentials"], true);
    assert_eq!(
        created["profile"]["proxy"]["display_redacted"],
        "socks5://proxy.example.com:1080 auth=vault"
    );
    assert!(created["audit"]["score"].as_u64().unwrap_or(0) >= 90);

    // Plaintext credentials MUST NEVER appear in RPC output
    let created_str = serde_json::to_string(&created).unwrap();
    assert!(!created_str.contains(secret_user));
    assert!(!created_str.contains(secret_pass));

    // Verify credentials really were sealed inside CredentialVault
    let mgr = svc.profiles_runtime().manager().expect("mgr");
    let resolved = mgr
        .resolve_proxy_credentials(&pid)
        .expect("resolve creds")
        .expect("creds present");
    assert_eq!(resolved.username, secret_user);
    assert_eq!(resolved.password, secret_pass);

    // 3. List, get, update, regenerate_seed, clone, audit, e2ee metadata
    let listed = svc
        .handle_browser_rpc(
            &ctx,
            "browser.profiles",
            json!({ "action": "list", "include_templates": true }),
        )
        .await
        .expect("list profiles");
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["templates"].as_array().map(Vec::len), Some(13));
    assert!(!serde_json::to_string(&listed).unwrap().contains(secret_pass));

    let fetched = svc
        .handle_browser_rpc(
            &ctx,
            "browser.profiles",
            json!({ "action": "get", "profile_id": &pid }),
        )
        .await
        .expect("get profile");
    assert_eq!(fetched["profile"]["name"], "US Storefront A");
    assert!(!serde_json::to_string(&fetched).unwrap().contains(secret_pass));

    let seed_before = fetched["profile"]["noise_seed_hex"]
        .as_str()
        .unwrap()
        .to_string();
    let rotated = svc
        .handle_browser_rpc(
            &ctx,
            "browser.profiles",
            json!({ "action": "regenerate_seed", "profile_id": &pid }),
        )
        .await
        .expect("regenerate_seed");
    let seed_after = rotated["profile"]["noise_seed_hex"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(seed_before, seed_after);

    let updated = svc
        .handle_browser_rpc(
            &ctx,
            "browser.profiles",
            json!({
                "action": "update",
                "profile_id": &pid,
                "notes": "Updated notes",
                "webrtc_mode": "disabled"
            }),
        )
        .await
        .expect("update profile");
    assert_eq!(updated["profile"]["notes"], "Updated notes");
    assert_eq!(updated["profile"]["webrtc_mode"], "disabled");

    // 4. Bind to TaskSpace and Bot, check browser.status
    let space = svc
        .handle_browser_rpc(
            &ctx,
            "browser.spaces",
            json!({ "action": "create", "name": "Account A Ops", "profile_id": &pid }),
        )
        .await
        .expect("create bound space");
    assert_eq!(space["space"]["profile_id"], pid);

    let status = svc
        .handle_browser_rpc(&ctx, "browser.status", json!({}))
        .await
        .expect("status");
    assert_eq!(status["version"], "2.60.0");
    assert_eq!(status["active_profile_id"], pid);
    assert_eq!(status["profiles_count"], 1);

    let bound_bot = svc
        .handle_browser_rpc(
            &ctx,
            "browser.profiles",
            json!({ "action": "bind_bot", "profile_id": &pid, "bot_id": "bot_growth_1" }),
        )
        .await
        .expect("bind_bot");
    assert_eq!(bound_bot["profile"]["bound_bot_ids"], json!(["bot_growth_1"]));

    // 5. Clone & Audit & E2EE metadata & Set proxy to Direct
    let cloned = svc
        .handle_browser_rpc(
            &ctx,
            "browser.profiles",
            json!({
                "action": "clone",
                "source_profile_id": &pid,
                "name": "US Storefront B",
                "copy_proxy_credentials": false
            }),
        )
        .await
        .expect("clone profile");
    let cloned_id = cloned["profile"]["profile_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(cloned_id, pid);
    assert_eq!(cloned["profile"]["proxy"]["has_credentials"], false);

    let audit = svc
        .handle_browser_rpc(
            &ctx,
            "browser.profiles",
            json!({ "action": "audit", "profile_id": &pid }),
        )
        .await
        .expect("audit profile");
    assert!(audit["score"].as_u64().unwrap_or(0) >= 85);

    let e2ee = svc
        .handle_browser_rpc(
            &ctx,
            "browser.profiles",
            json!({ "action": "export_e2ee", "profile_id": &pid }),
        )
        .await
        .expect("export_e2ee");
    assert_eq!(e2ee["redacted"], true);
    assert!(!serde_json::to_string(&e2ee).unwrap().contains(secret_pass));

    let direct = svc
        .handle_browser_rpc(
            &ctx,
            "browser.profiles",
            json!({ "action": "set_proxy", "profile_id": &pid, "protocol": "direct" }),
        )
        .await
        .expect("set_proxy direct");
    assert_eq!(direct["profile"]["proxy"]["is_proxied"], false);
    assert_eq!(direct["profile"]["proxy"]["has_credentials"], false);

    // 6. Delete cleans up profile + vault + space binding
    let deleted = svc
        .handle_browser_rpc(
            &ctx,
            "browser.profiles",
            json!({ "action": "delete", "profile_id": &pid, "remove_storage": true }),
        )
        .await
        .expect("delete profile");
    assert_eq!(deleted["deleted"], true);
    assert!(mgr.resolve_proxy_credentials(&pid).unwrap().is_none());
}

#[tokio::test]
async fn rejects_privilege_escalation_private_proxies_and_private_bot_profiles() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let svc = isolated_profile_service(tmp.path());
    let cli_ctx = BrowserRpcContext::new("user-99", "cli");
    let bot_ctx = BrowserRpcContext::new("user-99", "bot");

    // 1. Trust boundary: reject proxy/vault privilege-escalation keys recursively
    for payload in [
        json!({ "action": "list", "bypass_proxy_policy": true }),
        json!({ "action": "create", "name": "x", "proxy": { "protocol": "http", "host": "127.0.0.1", "port": 8080, "allow_private_proxy": true } }),
        json!({ "action": "get", "profile_id": "fp_1", "raw_proxy_password_read": true }),
        json!({ "action": "set_proxy", "profile_id": "fp_1", "disable_fail_closed": true }),
        json!({ "action": "list", "allowedRoots": ["/etc"] }),
    ] {
        let err = svc
            .handle_browser_rpc(&bot_ctx, "browser.profiles", payload)
            .await
            .expect_err("must reject privilege escalation key");
        assert_eq!(err.code(), "permission_denied");
        assert_eq!(err.http_status_code(), 403);
    }

    // 2. SSRF fail-closed: reject private/loopback/IMDS HTTP/SOCKS5 upstream proxies
    for bad_host in ["127.0.0.1", "169.254.169.254", "10.0.0.8", "localhost"] {
        let err = svc
            .handle_browser_rpc(
                &cli_ctx,
                "browser.profiles",
                json!({
                    "action": "create",
                    "name": "Bad Proxy",
                    "proxy": {
                        "protocol": "socks5",
                        "host": bad_host,
                        "port": 1080
                    }
                }),
            )
            .await
            .expect_err("private/IMDS proxy host must fail closed");
        assert_eq!(err.code(), "permission_denied", "host={bad_host}");
    }

    // 3. Private profile (bot_accessible=false) hidden & denied for bots, visible to CLI
    let priv_created = svc
        .handle_browser_rpc(
            &cli_ctx,
            "browser.profiles",
            json!({
                "action": "create",
                "name": "Personal Banking Profile",
                "bot_accessible": false
            }),
        )
        .await
        .expect("create private profile");
    let priv_id = priv_created["profile"]["profile_id"]
        .as_str()
        .unwrap()
        .to_string();

    let bot_list = svc
        .handle_browser_rpc(&bot_ctx, "browser.profiles", json!({ "action": "list" }))
        .await
        .expect("bot list");
    assert_eq!(bot_list["count"], 0);

    // HA-1 regression: bots/subagents passing only_bot_accessible=false or onlyBotAccessible=false
    // MUST STILL never see bot_accessible=false profiles.
    let sub_ctx = BrowserRpcContext::new("user-99", "subagent");
    for (caller_ctx, payload) in [
        (&bot_ctx, json!({ "action": "list", "only_bot_accessible": false })),
        (&bot_ctx, json!({ "action": "list", "onlyBotAccessible": false })),
        (&sub_ctx, json!({ "action": "list", "only_bot_accessible": false })),
        (&sub_ctx, json!({ "action": "list", "onlyBotAccessible": false })),
    ] {
        let res = svc
            .handle_browser_rpc(caller_ctx, "browser.profiles", payload)
            .await
            .expect("list succeeds without private profiles");
        assert_eq!(res["count"], 0, "private profile leaked to bot/subagent");
    }

    // CLI/user caller can still see private profiles
    let cli_list = svc
        .handle_browser_rpc(&cli_ctx, "browser.profiles", json!({ "action": "list" }))
        .await
        .expect("cli list");
    assert_eq!(cli_list["count"], 1);

    let bot_get_err = svc
        .handle_browser_rpc(
            &bot_ctx,
            "browser.profiles",
            json!({ "action": "get", "profile_id": &priv_id }),
        )
        .await
        .expect_err("bot must be denied private profile");
    assert_eq!(bot_get_err.code(), "permission_denied");

    // 4. Reject attempting to open a fingerprint profile on Chrome extension tab
    let pub_created = svc
        .handle_browser_rpc(
            &cli_ctx,
            "browser.profiles",
            json!({ "action": "create", "name": "CEF Only Profile" }),
        )
        .await
        .expect("create public profile");
    let pub_id = pub_created["profile"]["profile_id"]
        .as_str()
        .unwrap()
        .to_string();
    let ext_err = svc
        .handle_browser_rpc(
            &cli_ctx,
            "browser.tabs",
            json!({
                "action": "open",
                "url": "https://example.com",
                "source": "extension",
                "profile_id": &pub_id
            }),
        )
        .await
        .expect_err("fingerprint profile cannot open on Chrome extension tab");
    assert_eq!(ext_err.code(), "invalid_argument");
}

#[test]
fn bm25_catalog_discovers_browser_profile_tools_in_en_and_zh() {
    let mut catalog = FabushiToolCatalog::new();
    let added = register_browser_profile_tools_into_catalog(&mut catalog).expect("register tools");
    assert_eq!(added, 4);
    // Idempotent second call adds 0
    assert_eq!(
        register_browser_profile_tools_into_catalog(&mut catalog).expect("idempotent"),
        0
    );

    let en_hits = catalog.search("antidetect fingerprint browser socks5 proxy profile", 5);
    assert!(
        en_hits
            .iter()
            .any(|h| h.name == "browser_profile_create" || h.name == "browser_profile_list"),
        "expected EN BM25 hit, got: {en_hits:?}"
    );

    let zh_hits = catalog.search("指纹浏览器 代理 多账号 防关联", 5);
    assert!(
        zh_hits
            .iter()
            .any(|h| BROWSER_PROFILE_TOOL_NAMES.contains(&h.name.as_str())),
        "expected ZH BM25 hit, got: {zh_hits:?}"
    );

    let payload = catalog.build_prompt_payload(&["browser"], &std::collections::HashSet::new());
    let injected_names: Vec<&str> = payload
        .direct_schemas
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    for expected in BROWSER_PROFILE_TOOL_NAMES {
        assert!(
            injected_names.contains(expected),
            "browser scene must inject {expected}, got: {injected_names:?}"
        );
    }
}
