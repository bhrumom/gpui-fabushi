//! Native Bot/AI Fingerprint Browser Profile tools (`browser_profile_list`,
//! `browser_profile_create`, `browser_profile_manage`, `browser_profile_audit`).
//!
//! Security & architecture invariants:
//! - Parameter schemas inherit directly from [`fabushi_harness::browser_profile_tool_specs`].
//! - All invocations run [`fabushi_harness::browser_service::sanitize_browser_rpc_params`]
//!   before dispatch so privilege-escalation keys (`bypass_proxy_policy`, `allow_private_proxy`,
//!   `raw_proxy_password_read`, `allowedRoots`, etc.) are rejected fail-closed.
//! - Mutating tools (`browser_profile_create`, `browser_profile_manage`) are blocked inside
//!   sandboxed `browser_subagent` sessions (defense-in-depth alongside `BROWSER_SUBAGENT_ALLOWED_TOOLS`).
//! - Write-only proxy credentials are sealed immediately inside `CredentialVault` and NEVER
//!   echoed in tool output or structured metadata.

use std::path::PathBuf;
use std::sync::Arc;

use bot_browser::engine::engine_root_dir;
use bot_browser::{CefEngineHostPool, FingerprintProfileManager, ProxyBridgeManager};
use fabushi_harness::browser_service::{
    BROWSER_PROFILE_MUTATING_TOOLS, BrowserProfilesRuntime, BrowserRpcContext, SpaceRegistry,
    browser_profile_tool_specs, is_browser_profile_tool as harness_is_browser_profile_tool,
    sanitize_browser_rpc_params,
};
use serde_json::{Map, Value, json};

use crate::ToolRiskLevel;
use super::toolsets::{HermesToolContext, HermesToolResult, HermesToolSpec, ToolsetId};

/// Returns `true` when `name` is one of the 4 canonical Bot/AI fingerprint profile tools.
pub fn is_browser_profile_tool(name: &str) -> bool {
    harness_is_browser_profile_tool(name)
}

/// Builds the 4 canonical `HermesToolSpec` entries for `ToolsetId::Browser`.
pub fn browser_profile_hermes_tool_specs() -> Vec<HermesToolSpec> {
    browser_profile_tool_specs()
        .into_iter()
        .map(|spec| {
            let risk = if spec.read_only {
                ToolRiskLevel::ReadOnly
            } else {
                ToolRiskLevel::Medium
            };
            HermesToolSpec::new(
                spec.name,
                ToolsetId::Browser,
                spec.description,
                spec.parameters_schema,
                risk,
                spec.read_only,
            )
            .with_parallel_safe(spec.concurrency_safe)
        })
        .collect()
}

pub(crate) fn default_fingerprint_profiles_root() -> PathBuf {
    if let Some(home) = std::env::var_os("FABUSHI_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        return home.join("browser_profiles");
    }
    if let Some(home) = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        return home.join(".fabushi").join("browser_profiles");
    }
    std::env::temp_dir().join("fabushi_browser_profiles")
}

/// Resolves the shared `BrowserProfilesRuntime` backing both `browser_profile_*` tools and
/// `browser_tabs` / `browser_subagent` profile bindings.
pub(crate) fn resolve_profiles_runtime(
    ctx: &HermesToolContext,
) -> Result<(BrowserProfilesRuntime, PathBuf), String> {
    let orch_opt = ctx
        .bot_browser
        .clone()
        .or_else(|| ctx.browser_sessions.as_ref().and_then(|reg| reg.orchestrator()));

    if let Some(ref orch) = orch_opt {
        if let Some(mgr) = orch.fingerprint_profile_manager() {
            if let Some(ref reg) = ctx.browser_sessions {
                reg.set_fingerprint_profile_manager(Arc::clone(&mgr));
            }
            let data_dir = mgr.data_dir().to_path_buf();
            let runtime = BrowserProfilesRuntime::new(data_dir.clone());
            runtime.set_manager(mgr);
            if let Some(bridges) = orch.proxy_bridge_manager() {
                runtime.set_proxy_bridges(bridges);
            }
            if let Some(pool) = orch.cef_host_pool() {
                runtime.set_host_pool(pool);
            }
            return Ok((runtime, data_dir));
        }

        // Orchestrator is attached without fingerprint runtime yet: open the profile store in
        // the orchestrator's canonical `data_dir` and share the attached CEF host's `engine_root`
        // (never falling back to an unrelated `~/.fabushi/browser_profiles/browser-engine` root!).
        let data_dir = orch.config().data_dir.clone();
        let mgr = if let Some(existing) = ctx
            .browser_sessions
            .as_ref()
            .and_then(|reg| reg.fingerprint_profile_manager())
            .filter(|m| m.data_dir() == data_dir.as_path())
        {
            existing
        } else {
            let opened = Arc::new(
                FingerprintProfileManager::open_default(&data_dir)
                    .map_err(|e| format!("Failed opening FingerprintProfileManager: {e}"))?,
            );
            if let Some(ref reg) = ctx.browser_sessions {
                reg.set_fingerprint_profile_manager(Arc::clone(&opened));
            }
            opened
        };
        let bridges = ctx
            .browser_sessions
            .as_ref()
            .map(|reg| reg.proxy_bridge_manager())
            .unwrap_or_else(|| Arc::new(ProxyBridgeManager::new()));
        let engine_root = orch
            .shared_cef_host()
            .map(|h| h.engine_root().to_path_buf())
            .unwrap_or_else(|| engine_root_dir(&data_dir));
        let pool = Arc::new(CefEngineHostPool::new(&data_dir, &engine_root));
        orch.attach_fingerprint_runtime(Arc::clone(&mgr), Arc::clone(&bridges), Arc::clone(&pool));
        let runtime = BrowserProfilesRuntime::new(data_dir.clone());
        runtime.set_manager(mgr);
        runtime.set_proxy_bridges(bridges);
        runtime.set_host_pool(pool);
        return Ok((runtime, data_dir));
    }

    if let Some(ref reg) = ctx.browser_sessions {
        let mgr = reg
            .ensure_fingerprint_profile_manager()
            .map_err(|e| format!("Failed opening FingerprintProfileManager: {e}"))?;
        let data_dir = mgr.data_dir().to_path_buf();
        let bridges = reg.proxy_bridge_manager();
        let runtime = BrowserProfilesRuntime::new(data_dir.clone());
        runtime.set_manager(Arc::clone(&mgr));
        runtime.set_proxy_bridges(Arc::clone(&bridges));
        return Ok((runtime, data_dir));
    }

    let data_dir = default_fingerprint_profiles_root();
    let mgr = Arc::new(
        FingerprintProfileManager::open_default(&data_dir)
            .map_err(|e| format!("Failed opening FingerprintProfileManager: {e}"))?,
    );
    let bridges = Arc::new(ProxyBridgeManager::new());
    let runtime = BrowserProfilesRuntime::new(data_dir.clone());
    runtime.set_manager(Arc::clone(&mgr));
    runtime.set_proxy_bridges(Arc::clone(&bridges));
    Ok((runtime, data_dir))
}

/// Validates and binds `profile_id` for a Bot/Agent tab or subagent session before navigation.
pub(crate) fn bind_bot_session_profile(
    ctx: &HermesToolContext,
    session_id: &str,
    profile_id: &str,
) -> Result<String, String> {
    let pid = profile_id.trim();
    if pid.is_empty() {
        return Err("profile_id cannot be empty".to_string());
    }
    let (runtime, _) = resolve_profiles_runtime(ctx)?;
    let mgr = runtime.manager().map_err(|e| e.to_string())?;
    let rec = mgr
        .get_profile(pid)
        .map_err(|e| format!("Fingerprint profile '{pid}' not found: {e}"))?;
    if !rec.spec.bot_accessible {
        return Err(format!(
            "Fingerprint profile '{pid}' has bot_accessible=false and cannot be used by bots"
        ));
    }
    if let Some(ref reg) = ctx.browser_sessions {
        if let Some(existing) = reg.get_session(session_id) {
            if existing.backend().backend_kind() == bot_browser::BrowserBackendKind::WkWebView {
                return Err(format!(
                    "Tab '{session_id}' is running on WKWebView and cannot be bound to isolated fingerprint profile '{pid}'. Open a new fingerprint tab instead."
                ));
            }
            if let Some(existing_pid) = reg.effective_tab_profile_id(session_id, ctx.bot_browser.as_ref()) {
                if existing_pid != rec.spec.profile_id {
                    return Err(format!(
                        "Tab '{session_id}' is already bound to fingerprint profile '{existing_pid}' and cannot be rebound to '{pid}'."
                    ));
                }
            }
        }
        reg.set_tab_profile(session_id, &rec.spec.profile_id);
    }
    let orch_opt = ctx
        .bot_browser
        .clone()
        .or_else(|| ctx.browser_sessions.as_ref().and_then(|reg| reg.orchestrator()));
    if let Some(ref orch) = orch_opt {
        orch.bind_session_profile(session_id, &rec.spec.profile_id)
            .map_err(|e| format!("Failed binding session '{session_id}' to profile '{pid}': {e}"))?;
    } else if ctx
        .browser_sessions
        .as_ref()
        .is_some_and(|reg| reg.has_native_backend_factory())
    {
        return Err(format!(
            "Fingerprint profile '{pid}' requires an attached BotBrowserOrchestrator (CEF 156 or isolated Chromium CDP); refusing fail-open fallback to macOS WKWebView."
        ));
    }
    let _ = mgr.touch_profile_used(&rec.spec.profile_id);
    Ok(rec.spec.profile_id)
}

/// Executes one of the 4 canonical `browser_profile_*` tools cleanly through Layer 1.
pub async fn execute_browser_profile_tool(
    name: &str,
    args: Value,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    // Defense-in-depth: block mutating profile/proxy calls inside sandboxed browser subagents.
    if ctx.browser_subagent_session_id.is_some()
        && BROWSER_PROFILE_MUTATING_TOOLS.contains(&name)
    {
        return HermesToolResult::err(
            name,
            format!(
                "Security boundary: '{name}' is prohibited inside browser subagents to prevent prompt-injected pages from reconfiguring proxies or exfiltrating traffic."
            ),
        );
    }

    let mut rpc_map = match args {
        Value::Object(map) => map,
        Value::Null => Map::new(),
        _ => {
            return HermesToolResult::err(name, "Tool arguments must be a JSON object");
        }
    };

    match name {
        "browser_profile_list" => {
            rpc_map.insert("action".to_string(), json!("list"));
            rpc_map.remove("onlyBotAccessible");
            rpc_map.insert("only_bot_accessible".to_string(), json!(true));
        }
        "browser_profile_create" => {
            rpc_map.insert("action".to_string(), json!("create"));
        }
        "browser_profile_manage" => {
            let action = rpc_map
                .get("action")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase().replace('-', "_"))
                .unwrap_or_default();
            if action.is_empty() {
                return HermesToolResult::err(
                    name,
                    "Missing required 'action' (get|update|delete|clone|regenerate_seed|set_proxy|test_proxy|bind_space|unbind_space|bind_bot|unbind_bot)",
                );
            }
            if !matches!(
                action.as_str(),
                "get"
                    | "update"
                    | "delete"
                    | "clone"
                    | "regenerate_seed"
                    | "set_proxy"
                    | "test_proxy"
                    | "bind_space"
                    | "unbind_space"
                    | "bind_bot"
                    | "unbind_bot"
            ) {
                return HermesToolResult::err(
                    name,
                    format!("Unsupported browser_profile_manage action '{action}'"),
                );
            }
            rpc_map.insert("action".to_string(), json!(action));
        }
        "browser_profile_audit" => {
            rpc_map.insert("action".to_string(), json!("audit"));
        }
        _ => {
            return HermesToolResult::err(name, format!("Unknown browser profile tool '{name}'"));
        }
    }

    let rpc_params = Value::Object(rpc_map);
    let safe_params = match sanitize_browser_rpc_params("browser.profiles", &rpc_params) {
        Ok(v) => v,
        Err(err) => return HermesToolResult::err(name, err.to_string()),
    };

    let (runtime, data_dir) = match resolve_profiles_runtime(ctx) {
        Ok(pair) => pair,
        Err(err) => return HermesToolResult::err(name, err),
    };
    let spaces = SpaceRegistry::open(data_dir, None);
    let member_id = ctx
        .user_id
        .map(|u| u.to_string())
        .unwrap_or_else(|| "local".to_string());
    let caller_scope = if ctx.browser_subagent_session_id.is_some() {
        "subagent"
    } else {
        "bot"
    };
    let rpc_ctx = BrowserRpcContext::new(member_id, caller_scope);

    let result = match runtime.handle_rpc(&rpc_ctx, &safe_params, &spaces).await {
        Ok(val) => val,
        Err(err) => return HermesToolResult::err(name, err.to_string()),
    };

    // Keep BrowserSessionRegistry TaskSpace profile binding in sync on bind_space / unbind_space.
    if name == "browser_profile_manage" {
        let act = safe_params
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("");
        if let Some(ref reg) = ctx.browser_sessions {
            if let (Some(sid), Some(pid)) = (
                safe_params.get("space_id").and_then(Value::as_str),
                safe_params.get("profile_id").and_then(Value::as_str),
            ) {
                if act == "bind_space" {
                    let _ = reg.set_task_space_profile(sid, Some(pid));
                } else if act == "unbind_space" {
                    let _ = reg.set_task_space_profile(sid, None);
                }
            }
        }
    }

    let summary = format_profile_tool_summary(name, &result);
    HermesToolResult::ok(name, summary, Some(result))
}

fn format_profile_tool_summary(tool_name: &str, data: &Value) -> String {
    match tool_name {
        "browser_profile_list" => {
            let count = data["count"].as_u64().unwrap_or(0);
            let mut lines = vec![format!("Fingerprint profiles ({count}):")];
            if let Some(arr) = data["profiles"].as_array() {
                for p in arr {
                    let pid = p["profile_id"].as_str().unwrap_or("-");
                    let name = p["name"].as_str().unwrap_or("-");
                    let os = p["os_family"].as_str().unwrap_or("-");
                    let proxy = p["proxy"]["display_redacted"]
                        .as_str()
                        .unwrap_or("direct");
                    let score = p["last_audit_score"]
                        .as_u64()
                        .map(|s| format!("{s}/100"))
                        .unwrap_or_else(|| "n/a".to_string());
                    lines.push(format!("- {pid} | {name} | {os} | proxy={proxy} | audit={score}"));
                }
            }
            if let Some(tmpls) = data["templates"].as_array() {
                lines.push(format!("Curated real-device templates ({}):", tmpls.len()));
                for t in tmpls {
                    let tid = t["id"].as_str().unwrap_or("-");
                    let label = t["label"].as_str().unwrap_or("-");
                    let os = t["os_family"].as_str().unwrap_or("-");
                    lines.push(format!("  * {tid} ({os}) — {label}"));
                }
            }
            lines.join("\n")
        }
        "browser_profile_create" => {
            let p = &data["profile"];
            let pid = p["profile_id"].as_str().unwrap_or("-");
            let name = p["name"].as_str().unwrap_or("-");
            let proxy = p["proxy"]["display_redacted"]
                .as_str()
                .unwrap_or("direct");
            let score = data["audit"]["score"].as_u64().unwrap_or(0);
            let grade = data["audit"]["grade"].as_str().unwrap_or("-");
            format!(
                "Created fingerprint profile '{name}' (profile_id={pid}, proxy={proxy}, audit={score}/100 [{grade}]). Pass profile_id='{pid}' to browser_tabs or browser_subagent for strict session isolation."
            )
        }
        "browser_profile_audit" => {
            let pid = data["profile_id"].as_str().unwrap_or("-");
            let score = data["score"].as_u64().unwrap_or(0);
            let grade = data["grade"].as_str().unwrap_or("-");
            let findings_n = data["findings"].as_array().map(Vec::len).unwrap_or(0);
            format!(
                "Audit for profile '{pid}': score={score}/100 (grade={grade}, findings={findings_n})."
            )
        }
        _ => {
            let action = data["action"].as_str().unwrap_or("manage");
            let pid = data["profile"]["profile_id"]
                .as_str()
                .or_else(|| data["profile_id"].as_str())
                .unwrap_or("-");
            let proxy = data["profile"]["proxy"]["display_redacted"]
                .as_str()
                .unwrap_or("-");
            format!("Completed browser_profile_manage(action='{action}', profile_id='{pid}', proxy={proxy}).")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hermes::browser_session::BrowserSessionRegistry;
    use crate::hermes::browser_subagent::{BrowserSubagentManager, BrowserSubagentRequest};
    use crate::hermes::context::{PromptBuildInput, PromptBuilder};
    use crate::hermes::toolsets::{
        BROWSER_SUBAGENT_ALLOWED_TOOLS, PROGRESSIVE_BROWSER_SCENE_TOOLS,
        active_progressive_scenes, all_builtin_tool_specs, build_progressive_tool_catalog,
    };
    use bot_browser::{CredentialVault, FileMasterKeyStore, FingerprintProfileManager};

    fn test_ctx_with_profiles(dir: &std::path::Path) -> HermesToolContext {
        let profile_dir = dir.join("profiles");
        std::fs::create_dir_all(&profile_dir).expect("mkdir profiles");
        let key_store = FileMasterKeyStore::new(profile_dir.join("test-vault.key"));
        let vault = Arc::new(
            CredentialVault::open(profile_dir.join("test-vault.db"), &key_store).expect("vault"),
        );
        let mgr = Arc::new(FingerprintProfileManager::open(&profile_dir, vault).expect("mgr"));
        let reg = Arc::new(BrowserSessionRegistry::new());
        reg.set_fingerprint_profile_manager(mgr);
        let mut ctx = HermesToolContext::new(dir);
        ctx.browser_sessions = Some(reg);
        ctx
    }

    #[test]
    fn schemas_scene_activation_bm25_and_subagent_boundaries_are_enforced() {
        let specs = all_builtin_tool_specs();
        for tool_name in [
            "browser_profile_list",
            "browser_profile_create",
            "browser_profile_manage",
            "browser_profile_audit",
        ] {
            assert!(
                specs.iter().any(|s| s.name == tool_name),
                "missing {tool_name} in all_builtin_tool_specs()"
            );
            assert!(
                PROGRESSIVE_BROWSER_SCENE_TOOLS.contains(&tool_name),
                "missing {tool_name} in PROGRESSIVE_BROWSER_SCENE_TOOLS"
            );
        }

        // Verify profile_id exists in browser_tabs and browser_subagent schemas
        let tabs_spec = specs.iter().find(|s| s.name == "browser_tabs").expect("browser_tabs");
        assert!(tabs_spec.parameters_schema["properties"]["profile_id"].is_object());
        let sub_spec = specs
            .iter()
            .find(|s| s.name == "browser_subagent")
            .expect("browser_subagent");
        assert!(sub_spec.parameters_schema["properties"]["profile_id"].is_object());

        // Subagent trust boundary: mutating profile/proxy admin tools MUST NOT be in BROWSER_SUBAGENT_ALLOWED_TOOLS
        assert!(!BROWSER_SUBAGENT_ALLOWED_TOOLS.contains(&"browser_profile_create"));
        assert!(!BROWSER_SUBAGENT_ALLOWED_TOOLS.contains(&"browser_profile_manage"));
        assert!(BROWSER_SUBAGENT_ALLOWED_TOOLS.contains(&"browser_profile_list"));
        assert!(BROWSER_SUBAGENT_ALLOWED_TOOLS.contains(&"browser_profile_audit"));

        // Turn-1 browser scene activation on EN and ZH fingerprint/proxy/multi-account prompts
        let tmp = tempfile::tempdir().expect("tempdir");
        let ctx = HermesToolContext::new(tmp.path());
        for prompt in [
            "帮我创建一个防关联指纹浏览器环境并配置代理",
            "我想多账号隔离管理两个独立环境",
            "Create an antidetect fingerprint browser profile with a socks5 proxy",
            "Run a WebRTC stealth audit for my multi-account setup",
        ] {
            let scenes = active_progressive_scenes(prompt, &ctx);
            assert!(
                scenes.contains(&"browser"),
                "prompt '{prompt}' must activate 'browser' scene on Turn 1, got {scenes:?}"
            );
        }

        // BM25 discovery in progressive catalog for EN and ZH queries
        let catalog = build_progressive_tool_catalog(&specs, &ctx);
        let zh_hits = catalog.search("指纹浏览器 代理 多账号 防关联", 10);
        assert!(
            zh_hits.iter().any(|h| is_browser_profile_tool(&h.name)),
            "expected ZH BM25 hit for browser_profile_*, got {zh_hits:?}"
        );
        let en_hits = catalog.search("antidetect fingerprint socks5 proxy audit", 10);
        assert!(
            en_hits.iter().any(|h| is_browser_profile_tool(&h.name)),
            "expected EN BM25 hit for browser_profile_*, got {en_hits:?}"
        );

        // System prompt includes Fingerprint Profiles & Multi-Account Isolation guidance
        let assembled = PromptBuilder::new().build(PromptBuildInput::default());
        assert!(assembled.tier1_stable.content.contains("browser_profile_create"));
        assert!(assembled.tier1_stable.content.contains("browser_profile_audit"));
        assert!(assembled.tier1_stable.content.contains("Fingerprint Profiles"));
    }

    #[tokio::test]
    async fn agent_tools_create_list_manage_audit_with_strict_redaction_and_subagent_blocks() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ctx = test_ctx_with_profiles(tmp.path());

        let secret_pw = "BotSuperSecretProxyPass!777";
        let created = execute_browser_profile_tool(
            "browser_profile_create",
            json!({
                "name": "EU Account 1",
                "template_id": "win11_desktop_rtx4060",
                "proxy": {
                    "protocol": "socks5",
                    "host": "eu-proxy.example.com",
                    "port": 1080,
                    "username": "eu_user",
                    "password": secret_pw
                },
                "timezone": "Europe/Berlin",
                "locale": "de-DE"
            }),
            &ctx,
        )
        .await;
        assert!(created.success, "create failed: {}", created.output);
        assert!(!created.output.contains(secret_pw));
        let structured = created.structured.expect("structured");
        assert!(!serde_json::to_string(&structured).unwrap().contains(secret_pw));
        let pid = structured["profile"]["profile_id"]
            .as_str()
            .expect("profile_id")
            .to_string();

        // List & Audit
        let listed = execute_browser_profile_tool(
            "browser_profile_list",
            json!({ "include_templates": true }),
            &ctx,
        )
        .await;
        assert!(listed.success);
        assert_eq!(listed.structured.as_ref().unwrap()["count"], 1);
        assert!(!listed.output.contains(secret_pw));

        let audited = execute_browser_profile_tool(
            "browser_profile_audit",
            json!({ "profile_id": &pid }),
            &ctx,
        )
        .await;
        assert!(audited.success);
        assert!(
            audited.structured.as_ref().unwrap()["score"]
                .as_u64()
                .unwrap_or(0)
                >= 85
        );

        // Privilege escalation key rejected fail-closed
        let bad = execute_browser_profile_tool(
            "browser_profile_manage",
            json!({
                "action": "get",
                "profile_id": &pid,
                "bypass_proxy_policy": true
            }),
            &ctx,
        )
        .await;
        assert!(!bad.success);

        // Defense-in-depth: subagent context blocks mutating tools, allows read-only list/audit
        let mut sub_ctx = ctx.clone();
        sub_ctx.browser_subagent_session_id = Some("bsub_test123".to_string());
        let sub_create = execute_browser_profile_tool(
            "browser_profile_create",
            json!({ "name": "Injected" }),
            &sub_ctx,
        )
        .await;
        assert!(!sub_create.success);
        assert!(sub_create.output.contains("prohibited inside browser subagents"));

        let sub_manage = execute_browser_profile_tool(
            "browser_profile_manage",
            json!({ "action": "set_proxy", "profile_id": &pid, "protocol": "direct" }),
            &sub_ctx,
        )
        .await;
        assert!(!sub_manage.success);

        let sub_audit = execute_browser_profile_tool(
            "browser_profile_audit",
            json!({ "profile_id": &pid }),
            &sub_ctx,
        )
        .await;
        assert!(sub_audit.success);

        // browser_subagent refuses combining profile_id with personal Chrome extension tab
        let reg = ctx.browser_sessions.as_ref().unwrap();
        let bsub_mgr = BrowserSubagentManager::new(tmp.path().join("bsub"), None, 8);
        let chrome_conflict = BrowserSubagentRequest {
            task: "Check page".to_string(),
            subagent_session_id: None,
            start_url: None,
            target_tab_id: Some("chrome:a1b2c3d4:e5f607:99".to_string()),
            profile_id: Some(pid.clone()),
            requesters: vec!["alice".to_string()],
            staged_uploads: Vec::new(),
            reference_files: Vec::new(),
            max_iterations: None,
            close_after_turn: false,
        };
        let err = bsub_mgr
            .get_or_create_session_for_request_with_chat(
                &chrome_conflict,
                &["alice".to_string()],
                None,
                Some(reg),
            )
            .err()
            .expect("profile_id + chrome: tab must fail closed");
        assert!(err.contains("CEF"));
    }

    #[tokio::test]
    async fn ha1_and_ha2_private_profile_list_and_create_space_fail_closed() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ctx = test_ctx_with_profiles(tmp.path());
        let reg = ctx.browser_sessions.as_ref().unwrap();
        reg.set_page_ledger_dir(tmp.path().join("ledger"));

        let mgr = reg.fingerprint_profile_manager().expect("mgr");
        let private_rec = mgr
            .create_profile(bot_browser::CreateFingerprintProfileInput {
                name: Some("Private Banking".to_string()),
                bot_accessible: Some(false),
                ..Default::default()
            })
            .expect("create private profile");
        let public_rec = mgr
            .create_profile(bot_browser::CreateFingerprintProfileInput {
                name: Some("Bot Shared Store".to_string()),
                bot_accessible: Some(true),
                ..Default::default()
            })
            .expect("create public profile");

        // HA-1: Neither main bot nor subagent can bypass bot_accessible=false via only_bot_accessible/onlyBotAccessible=false
        let mut sub_ctx = ctx.clone();
        sub_ctx.browser_subagent_session_id = Some("bsub_ha1".to_string());
        for (caller, payload) in [
            (&ctx, json!({ "only_bot_accessible": false })),
            (&ctx, json!({ "onlyBotAccessible": false })),
            (&sub_ctx, json!({ "only_bot_accessible": false })),
            (&sub_ctx, json!({ "onlyBotAccessible": false })),
        ] {
            let listed = execute_browser_profile_tool("browser_profile_list", payload, caller).await;
            assert!(listed.success);
            let st = listed.structured.expect("structured");
            assert_eq!(st["count"], 1);
            let names: Vec<&str> = st["profiles"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|p| p["name"].as_str())
                .collect();
            assert_eq!(names, vec!["Bot Shared Store"]);
            assert!(!listed.output.contains("Private Banking"));
        }

        // HA-2: browser_tabs(create_space) fails closed BEFORE creating any TaskSpace on missing or private profile
        let missing = crate::hermes::tools_web_media::execute_web_media_tool(
            "browser_tabs",
            json!({
                "action": "create_space",
                "space_name": "Should Not Exist",
                "profile_id": "fp_nonexistent_999"
            }),
            &ctx,
        )
        .await;
        assert!(!missing.success, "missing profile_id must fail closed");
        assert!(
            reg.list_task_spaces(None).is_empty(),
            "failed create_space must NOT leave an orphan TaskSpace"
        );

        let private_bind = crate::hermes::tools_web_media::execute_web_media_tool(
            "browser_tabs",
            json!({
                "action": "create_space",
                "space_name": "Should Not Bind Private",
                "profile_id": &private_rec.spec.profile_id
            }),
            &ctx,
        )
        .await;
        assert!(!private_bind.success, "private profile_id must fail closed");
        assert!(
            reg.list_task_spaces(None).is_empty(),
            "rejected private profile create_space must NOT leave an orphan TaskSpace"
        );

        // Valid bot_accessible=true profile creates TaskSpace and binds cleanly
        let ok_space = crate::hermes::tools_web_media::execute_web_media_tool(
            "browser_tabs",
            json!({
                "action": "create_space",
                "space_name": "Bot Store Space",
                "profile_id": &public_rec.spec.profile_id
            }),
            &ctx,
        )
        .await;
        assert!(ok_space.success, "valid profile create_space failed: {}", ok_space.output);
        let spaces = reg.list_task_spaces(None);
        assert_eq!(spaces.len(), 1);
        assert_eq!(
            spaces[0].profile_id.as_deref(),
            Some(public_rec.spec.profile_id.as_str())
        );
    }

    #[tokio::test]
    async fn fingerprint_tabs_bypass_wkwebview_factory_fail_closed_and_report_isolation() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use async_trait::async_trait;
        use bot_browser::cdp::CdpTransport;
        use bot_browser::orchestrator::{
            BotBrowserOrchestrator, OrchestratorConfig, SessionTransportFactory,
        };
        use bot_browser::{
            ActionOutcome, BotBrowserError, BotBrowserEvent, BrowserBackendKind, BrowserCookie,
            BrowserSessionBackend, BrowserSnapshot, KeyInputEvent, NavigationResult,
            NormalizedOrigin, PointerInputEvent, SemanticLocator,
        };
        use crate::hermes::browser_session::NativeBrowserBackendFactory;

        struct FakeWkBackend;
        #[async_trait]
        impl BrowserSessionBackend for FakeWkBackend {
            fn backend_kind(&self) -> BrowserBackendKind {
                BrowserBackendKind::WkWebView
            }
            async fn navigate(&self, url: &str) -> Result<NavigationResult, BotBrowserError> {
                Ok(NavigationResult {
                    url: url.to_string(),
                    origin: url.to_string(),
                    title: "Shared WKWebView".to_string(),
                    duration_ms: 1,
                    backend: BrowserBackendKind::WkWebView,
                })
            }
            async fn go_back(&self) -> Result<(), BotBrowserError> { Ok(()) }
            async fn go_forward(&self) -> Result<(), BotBrowserError> { Ok(()) }
            async fn reload(&self) -> Result<(), BotBrowserError> { Ok(()) }
            async fn current_url(&self) -> Result<String, BotBrowserError> {
                Ok("https://chatgpt.com".to_string())
            }
            async fn page_title(&self) -> Result<String, BotBrowserError> {
                Ok("ChatGPT".to_string())
            }
            async fn snapshot_dom(&self) -> Result<BrowserSnapshot, BotBrowserError> {
                Ok(BrowserSnapshot::default())
            }
            async fn eval_js(&self, _script: &str) -> Result<serde_json::Value, BotBrowserError> {
                Ok(serde_json::Value::Null)
            }
            async fn click_locator(&self, _l: &SemanticLocator) -> Result<ActionOutcome, BotBrowserError> {
                unreachable!()
            }
            async fn fill_locator(&self, _l: &SemanticLocator, _v: &str, _s: bool) -> Result<ActionOutcome, BotBrowserError> {
                unreachable!()
            }
            async fn press_key(&self, _k: &str) -> Result<ActionOutcome, BotBrowserError> {
                unreachable!()
            }
            async fn scroll(&self, _dx: f64, _dy: f64) -> Result<ActionOutcome, BotBrowserError> {
                unreachable!()
            }
            async fn wait_for_locator(&self, _l: &SemanticLocator, _t: u64) -> Result<ActionOutcome, BotBrowserError> {
                unreachable!()
            }
            async fn capture_screenshot(&self) -> Result<Vec<u8>, BotBrowserError> {
                Ok(Vec::new())
            }
            async fn export_cookies(&self, _d: Option<&str>) -> Result<Vec<BrowserCookie>, BotBrowserError> {
                Ok(Vec::new())
            }
            async fn import_cookies(&self, _c: &[BrowserCookie]) -> Result<usize, BotBrowserError> {
                Ok(0)
            }
            async fn dispatch_pointer_event(&self, _e: PointerInputEvent) -> Result<(), BotBrowserError> {
                Ok(())
            }
            async fn dispatch_key_event(&self, _e: KeyInputEvent) -> Result<(), BotBrowserError> {
                Ok(())
            }
            async fn close(&self) -> Result<(), BotBrowserError> { Ok(()) }
        }

        struct FakeIsolatedTransport;
        #[async_trait]
        impl CdpTransport for FakeIsolatedTransport {
            async fn send_command(
                &self,
                method: &str,
                _params: serde_json::Value,
            ) -> Result<serde_json::Value, BotBrowserError> {
                match method {
                    "Page.navigate" => Ok(json!({ "frameId": "main" })),
                    "Runtime.evaluate" => Ok(json!({ "result": { "value": "https://chatgpt.com/auth/login" } })),
                    _ => Ok(json!({})),
                }
            }
            async fn current_endpoint(&self) -> Result<String, BotBrowserError> {
                Ok("cef://isolated-fingerprint-profile".to_string())
            }
            fn backend_kind_hint(&self) -> BrowserBackendKind {
                BrowserBackendKind::CefEngine
            }
        }

        struct FakeIsolatedFactory {
            calls: Arc<AtomicUsize>,
        }
        #[async_trait]
        impl SessionTransportFactory for FakeIsolatedFactory {
            async fn create_transport(
                &self,
                _session_id: &str,
                _data_dir: &std::path::Path,
                _origin_hint: Option<&NormalizedOrigin>,
                _event_tx: &tokio::sync::broadcast::Sender<BotBrowserEvent>,
            ) -> Result<Arc<dyn CdpTransport>, BotBrowserError> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(Arc::new(FakeIsolatedTransport))
            }
        }

        let tmp = tempfile::tempdir().expect("tempdir");
        let ctx = test_ctx_with_profiles(tmp.path());
        let reg = ctx.browser_sessions.as_ref().unwrap();
        reg.set_page_ledger_dir(tmp.path().join("ledger"));

        let wk_calls = Arc::new(AtomicUsize::new(0));
        let wk_calls_clone = Arc::clone(&wk_calls);
        let wk_factory: NativeBrowserBackendFactory = Arc::new(move |_sid, _origin| {
            let calls = Arc::clone(&wk_calls_clone);
            Box::pin(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(Arc::new(FakeWkBackend) as Arc<dyn BrowserSessionBackend>)
            })
        });
        reg.set_native_backend_factory(Some(wk_factory));

        let mgr = reg.fingerprint_profile_manager().expect("mgr");
        let fp_rec = mgr
            .create_profile(bot_browser::CreateFingerprintProfileInput {
                name: Some("ChatGPT Second Account".to_string()),
                bot_accessible: Some(true),
                ..Default::default()
            })
            .expect("create profile");
        let pid = fp_rec.spec.profile_id.clone();

        // 1. Default tab (no profile_id) still uses native WKWebView factory.
        let default_tab = crate::hermes::tools_web_media::execute_web_media_tool(
            "browser_tabs",
            json!({ "action": "create" }),
            &ctx,
        )
        .await;
        assert!(default_tab.success, "default tab create failed: {}", default_tab.output);
        assert_eq!(wk_calls.load(Ordering::SeqCst), 1);
        let default_st = default_tab.structured.expect("default structured");
        assert_eq!(default_st["backend"].as_str(), Some("wk_web_view"));
        assert_eq!(default_st["isolated"].as_bool(), Some(false));
        let default_tab_id = default_st["tab_id"].as_str().unwrap().to_string();

        // 2. With WKWebView factory active and NO orchestrator, creating a fingerprint tab or
        //    fingerprint TaskSpace MUST fail closed (NEVER invoke WKWebView factory!).
        let fp_no_orch = crate::hermes::tools_web_media::execute_web_media_tool(
            "browser_tabs",
            json!({ "action": "create", "profile_id": &pid }),
            &ctx,
        )
        .await;
        assert!(
            !fp_no_orch.success,
            "fingerprint tab without orchestrator MUST fail closed, got: {}",
            fp_no_orch.output
        );
        assert_eq!(
            wk_calls.load(Ordering::SeqCst),
            1,
            "WKWebView factory MUST NOT be invoked for a fingerprint profile tab!"
        );

        let fp_space_no_orch = crate::hermes::tools_web_media::execute_web_media_tool(
            "browser_tabs",
            json!({ "action": "create_space", "space_name": "ChatGPT 2", "profile_id": &pid }),
            &ctx,
        )
        .await;
        assert!(
            !fp_space_no_orch.success,
            "fingerprint create_space without orchestrator MUST fail closed"
        );
        assert_eq!(wk_calls.load(Ordering::SeqCst), 1);
        assert!(reg.list_task_spaces(None).is_empty());

        // 3. Attach orchestrator (simulating CEF host pool) while WKWebView factory is STILL set!
        //    Creating a fingerprint tab MUST bypass WKWebView, invoke orchestrator with `profile_id`
        //    bound, and report non-WKWebView backend + `profile_id` + `isolated: true`.
        let orch_calls = Arc::new(AtomicUsize::new(0));
        let key_store = FileMasterKeyStore::new(tmp.path().join("orch.key"));
        let vault = Arc::new(
            CredentialVault::open(tmp.path().join("orch.db"), &key_store).expect("orch vault"),
        );
        let orch = Arc::new(BotBrowserOrchestrator::with_transport_factory(
            OrchestratorConfig::new(tmp.path().join("orch_data")),
            vault,
            Arc::new(FakeIsolatedFactory {
                calls: Arc::clone(&orch_calls),
            }),
        ));
        let pool = Arc::new(bot_browser::CefEngineHostPool::new(
            tmp.path().join("orch_data"),
            tmp.path().join("shared_engine"),
        ));
        orch.attach_fingerprint_runtime(
            Arc::clone(&mgr),
            Arc::new(bot_browser::ProxyBridgeManager::new()),
            pool,
        );
        reg.set_orchestrator(Arc::clone(&orch));

        let fp_created = crate::hermes::tools_web_media::execute_web_media_tool(
            "browser_tabs",
            json!({ "action": "create", "profile_id": &pid }),
            &ctx,
        )
        .await;
        assert!(
            fp_created.success,
            "fingerprint tab with orchestrator must succeed: {}",
            fp_created.output
        );
        assert_eq!(
            wk_calls.load(Ordering::SeqCst),
            1,
            "WKWebView factory MUST STILL NOT be called for fingerprint tab!"
        );
        assert_eq!(orch_calls.load(Ordering::SeqCst), 1);
        let fp_st = fp_created.structured.expect("fp structured");
        let fp_tab_id = fp_st["tab_id"].as_str().unwrap().to_string();
        assert_eq!(fp_st["backend"].as_str(), Some("cef_engine"));
        assert_eq!(fp_st["profile_id"].as_str(), Some(pid.as_str()));
        assert_eq!(fp_st["isolated"].as_bool(), Some(true));
        assert_eq!(
            orch.active_session_profile(&fp_tab_id).as_deref(),
            Some(pid.as_str())
        );

        // 4. browser_tabs(list) accurately distinguishes fingerprint tab from WKWebView tab.
        let listed = crate::hermes::tools_web_media::execute_web_media_tool(
            "browser_tabs",
            json!({ "action": "list" }),
            &ctx,
        )
        .await;
        assert!(listed.success);
        let tabs = listed.structured.unwrap()["tabs"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let fp_entry = tabs
            .iter()
            .find(|t| t["tab_id"].as_str() == Some(fp_tab_id.as_str()))
            .expect("fp tab in list");
        assert_eq!(fp_entry["profile_id"].as_str(), Some(pid.as_str()));
        let def_entry = tabs
            .iter()
            .find(|t| t["tab_id"].as_str() == Some(default_tab_id.as_str()))
            .expect("default tab in list");
        assert!(def_entry["profile_id"].is_null());

        // 5. browser_health reports backend, profile_id, and isolated=true for the fingerprint tab.
        let health = crate::hermes::tools_web_media::execute_web_media_tool(
            "browser_health",
            json!({ "session_id": &fp_tab_id }),
            &ctx,
        )
        .await;
        assert!(health.success, "browser_health failed: {}", health.output);
        let health_st = health.structured.expect("health structured");
        assert_eq!(health_st["backend"].as_str(), Some("cef_engine"));
        assert_eq!(health_st["profile_id"].as_str(), Some(pid.as_str()));
        assert_eq!(health_st["isolated"].as_bool(), Some(true));

        // 6. Refuses binding a fingerprint profile onto an existing WKWebView tab.
        let bsub_mgr = BrowserSubagentManager::new(tmp.path().join("bsub_wk"), None, 8);
        let wk_conflict = BrowserSubagentRequest {
            task: "Sign in to second account".to_string(),
            subagent_session_id: None,
            start_url: None,
            target_tab_id: Some(default_tab_id.clone()),
            profile_id: Some(pid.clone()),
            requesters: vec!["alice".to_string()],
            staged_uploads: Vec::new(),
            reference_files: Vec::new(),
            max_iterations: None,
            close_after_turn: false,
        };
        let conflict_err = bsub_mgr
            .get_or_create_session_for_request_with_chat(
                &wk_conflict,
                &["alice".to_string()],
                None,
                Some(reg),
            )
            .err()
            .expect("binding profile_id onto an existing WKWebView tab must fail closed");
        assert!(conflict_err.contains("WKWebView"));
    }
}


