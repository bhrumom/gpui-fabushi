//! Canonical [`FabushiBrowserRpcHandler`] trait, fail-closed parameter sanitization,
//! and strict typed parsers for all 7 `browser.*` RPC methods.

use async_trait::async_trait;
use bot_browser::{BrowserRunRequest, MAX_BROWSER_RUN_STEPS, SnapshotCaptureOptions, SnapshotScope};
use serde_json::Value;

use super::types::{
    BrowserRpcContext, BrowserRpcError, BrowserSpaceAction, BrowserTabsAction,
    DEFAULT_BROWSER_RPC_TIMEOUT_MS, MAX_BROWSER_CODE_BYTES, MAX_BROWSER_RPC_TIMEOUT_MS,
    MAX_LABEL_CHARS, ParsedEmergencyStopParams, ParsedJsParams, ParsedRunParams,
    ParsedSnapshotParams, ParsedSpacesParams, ParsedTabsParams, UNTRUSTED_BROWSER_RPC_FIELDS,
};
use crate::security::approval::UNTRUSTED_ARG_TRUST_FIELDS;

/// Single authoritative Layer 1 handler for all 7 `browser.*` RPC methods:
/// `browser.status`, `browser.spaces`, `browser.tabs`, `browser.snapshot`,
/// `browser.run`, `browser.js` (alias `browser.code`), and `browser.emergency_stop`.
///
/// Implemented once by [`super::live::LiveBrowserRpcService`] and shared across
/// HTTP `/api/v1/fabushi/rpc`, Official MCP `/mcp`, Local Desktop IPC, and Daemon IPC.
#[async_trait]
pub trait FabushiBrowserRpcHandler: Send + Sync {
    async fn handle_browser_rpc(
        &self,
        ctx: &BrowserRpcContext,
        method: &str,
        params: Value,
    ) -> Result<Value, BrowserRpcError>;
}

fn is_untrusted_trust_key(key: &str) -> bool {
    UNTRUSTED_BROWSER_RPC_FIELDS
        .iter()
        .any(|forbidden| forbidden.eq_ignore_ascii_case(key))
        || UNTRUSTED_ARG_TRUST_FIELDS
            .iter()
            .any(|forbidden| forbidden.eq_ignore_ascii_case(key))
}

fn scan_untrusted_keys(value: &Value, path: &str) -> Result<(), BrowserRpcError> {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                if is_untrusted_trust_key(k) {
                    return Err(BrowserRpcError::PermissionDenied(format!(
                        "rejected untrusted privilege/ownership field '{k}' at '{path}'; host-authoritative policy cannot be overridden by RPC/LLM params"
                    )));
                }
                let child_path = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                scan_untrusted_keys(v, &child_path)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let child_path = format!("{path}[{idx}]");
                scan_untrusted_keys(item, &child_path)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Validates and sanitizes incoming RPC parameters for any `browser.*` call.
///
/// Fails closed with [`BrowserRpcError::PermissionDenied`] if any nested object attempts
/// to inject permission sets, allowed roots, approval decisions, or ownership flags.
pub fn sanitize_browser_rpc_params(method: &str, params: &Value) -> Result<Value, BrowserRpcError> {
    let normalized = match params {
        Value::Null => Value::Object(serde_json::Map::new()),
        Value::Object(_) => params.clone(),
        _ => {
            return Err(BrowserRpcError::InvalidArgument(format!(
                "RPC `{method}` params must be a JSON object"
            )));
        }
    };
    scan_untrusted_keys(&normalized, method)?;
    Ok(normalized)
}

pub fn opt_trimmed_str<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub fn opt_bool(obj: &Value, keys: &[&str]) -> Result<Option<bool>, BrowserRpcError> {
    for key in keys {
        if let Some(val) = obj.get(*key) {
            if val.is_null() {
                continue;
            }
            return val.as_bool().map(Some).ok_or_else(|| {
                BrowserRpcError::InvalidArgument(format!(
                    "parameter '{key}' must be a boolean, got {val}"
                ))
            });
        }
    }
    Ok(None)
}

pub fn opt_timeout_ms(obj: &Value) -> Result<Option<u64>, BrowserRpcError> {
    let Some(val) = obj.get("timeout_ms").or_else(|| obj.get("timeoutMs")) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let raw = val.as_u64().ok_or_else(|| {
        BrowserRpcError::InvalidArgument(format!(
            "parameter 'timeout_ms' must be a positive integer, got {val}"
        ))
    })?;
    if raw == 0 {
        return Err(BrowserRpcError::InvalidArgument(
            "parameter 'timeout_ms' must be >= 1".to_string(),
        ));
    }
    Ok(Some(raw.clamp(500, MAX_BROWSER_RPC_TIMEOUT_MS)))
}

/// Parses a TaskSpace identifier (`42`, `"42"`, `"sp_42"`, `"space_42"`, or `"space-42"`).
pub fn parse_space_id_value(val: &Value) -> Result<Option<u64>, BrowserRpcError> {
    if val.is_null() {
        return Ok(None);
    }
    if let Some(n) = val.as_u64() {
        if n == 0 {
            return Err(BrowserRpcError::InvalidArgument(
                "space_id must be a positive integer (>= 1)".to_string(),
            ));
        }
        return Ok(Some(n));
    }
    let Some(raw) = val.as_str() else {
        return Err(BrowserRpcError::InvalidArgument(format!(
            "invalid space_id '{val}': expected positive integer or 'sp_<N>'"
        )));
    };
    parse_space_id_str(raw).map(Some)
}

pub fn parse_space_id_str(raw: &str) -> Result<u64, BrowserRpcError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BrowserRpcError::InvalidArgument(
            "space_id cannot be empty".to_string(),
        ));
    }
    let digits = trimmed
        .strip_prefix("sp_")
        .or_else(|| trimmed.strip_prefix("space_"))
        .or_else(|| trimmed.strip_prefix("space-"))
        .unwrap_or(trimmed);
    let id = digits.parse::<u64>().map_err(|_| {
        BrowserRpcError::InvalidArgument(format!(
            "invalid space_id '{trimmed}': expected positive integer or 'sp_<N>'"
        ))
    })?;
    if id == 0 {
        return Err(BrowserRpcError::InvalidArgument(
            "space_id must be a positive integer (>= 1)".to_string(),
        ));
    }
    Ok(id)
}

pub fn extract_optional_space_id(obj: &Value) -> Result<Option<u64>, BrowserRpcError> {
    if let Some(val) = obj
        .get("space_id")
        .or_else(|| obj.get("spaceId"))
        .or_else(|| obj.get("id"))
    {
        return parse_space_id_value(val);
    }
    Ok(None)
}

pub fn extract_optional_tab_id(obj: &Value) -> Option<String> {
    for key in ["tab_id", "tabId", "tab", "namespaced_tab_id"] {
        if let Some(v) = obj.get(key) {
            if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                return Some(s.to_string());
            }
            if let Some(n) = v.as_u64() {
                return Some(n.to_string());
            }
        }
    }
    None
}

/// Parses a Chrome tab selector: either raw numeric ID (`42`) or namespaced
/// `chrome:<member_hash8>:<device_hash6>:<tab_id>`.
pub fn parse_chrome_tab_selector(raw: &str) -> Option<(u64, Option<String>)> {
    let trimmed = raw.trim();
    if let Ok(num) = trimmed.parse::<u64>() {
        return Some((num, None));
    }
    let mut parts = trimmed.split(':');
    let (prefix, mh, dh, tid_raw) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || prefix != "chrome" || mh.len() != 8 || dh.len() != 6 {
        return None;
    }
    Some((tid_raw.parse::<u64>().ok()?, Some(trimmed.to_string())))
}

pub fn parse_spaces_params(params: &Value) -> Result<ParsedSpacesParams, BrowserRpcError> {
    let action_raw = opt_trimmed_str(params, &["action"]).unwrap_or("list");
    let action = match action_raw.to_ascii_lowercase().as_str() {
        "list" => BrowserSpaceAction::List,
        "create" => BrowserSpaceAction::Create,
        "claim" => BrowserSpaceAction::Claim,
        "hand_off" | "hand-off" | "handoff" => BrowserSpaceAction::HandOff,
        "take_over" | "take-over" | "takeover" => BrowserSpaceAction::TakeOver,
        "finish" | "close" => BrowserSpaceAction::Finish,
        other => {
            return Err(BrowserRpcError::InvalidArgument(format!(
                "unknown browser.spaces action '{other}'; expected one of: list, create, claim, hand_off, take_over, finish"
            )));
        }
    };
    let space_id = extract_optional_space_id(params)?;
    let name = opt_trimmed_str(params, &["name", "title"])
        .map(|s| s.chars().take(MAX_LABEL_CHARS).collect::<String>());
    let keep = opt_bool(params, &["keep", "keep_tabs"])?.unwrap_or(false);
    let url = opt_trimmed_str(params, &["url", "initial_url"]).map(str::to_string);
    let profile_id = opt_trimmed_str(params, &["profile_id", "profileId"]).map(str::to_string);

    if matches!(
        action,
        BrowserSpaceAction::Claim
            | BrowserSpaceAction::HandOff
            | BrowserSpaceAction::TakeOver
            | BrowserSpaceAction::Finish
    ) && space_id.is_none()
    {
        return Err(BrowserRpcError::InvalidArgument(format!(
            "browser.spaces action '{}' requires 'space_id'",
            action.as_str()
        )));
    }

    Ok(ParsedSpacesParams {
        action,
        space_id,
        name,
        keep,
        url,
        profile_id,
    })
}

pub fn parse_tabs_params(params: &Value) -> Result<ParsedTabsParams, BrowserRpcError> {
    let open_url = opt_trimmed_str(params, &["open_url", "open", "url"]).map(str::to_string);
    let close_tab = opt_trimmed_str(params, &["close_tab", "close"]).map(str::to_string);
    let switch_tab = opt_trimmed_str(params, &["switch_tab", "switch"]).map(str::to_string);
    let explicit_action = opt_trimmed_str(params, &["action"]);

    let action = match explicit_action.map(|a| a.to_ascii_lowercase()) {
        Some(ref a) if a == "list" => BrowserTabsAction::List,
        Some(ref a) if a == "open" || a == "new" => BrowserTabsAction::Open,
        Some(ref a) if a == "close" => BrowserTabsAction::Close,
        Some(ref a) if a == "switch" || a == "activate" || a == "focus" => {
            BrowserTabsAction::Switch
        }
        Some(other) => {
            return Err(BrowserRpcError::InvalidArgument(format!(
                "unknown browser.tabs action '{other}'; expected one of: list, open, close, switch"
            )));
        }
        None => {
            if open_url.is_some() && close_tab.is_some() {
                return Err(BrowserRpcError::InvalidArgument(
                    "cannot combine 'open_url' and 'close_tab' in one browser.tabs call"
                        .to_string(),
                ));
            }
            if open_url.is_some() {
                BrowserTabsAction::Open
            } else if close_tab.is_some() {
                BrowserTabsAction::Close
            } else if switch_tab.is_some() {
                BrowserTabsAction::Switch
            } else {
                BrowserTabsAction::List
            }
        }
    };

    let tab_id = close_tab
        .or(switch_tab)
        .or_else(|| extract_optional_tab_id(params));
    let space_id = extract_optional_space_id(params)?;
    let session_id = opt_trimmed_str(params, &["session_id", "sessionId"]).map(str::to_string);
    let profile_id = opt_trimmed_str(params, &["profile_id", "profileId"]).map(str::to_string);
    let source = match opt_trimmed_str(params, &["source"]) {
        None => None,
        Some(raw) => {
            let norm = raw.to_ascii_lowercase();
            if !matches!(norm.as_str(), "all" | "extension" | "cef") {
                return Err(BrowserRpcError::InvalidArgument(format!(
                    "invalid browser.tabs source '{norm}'; expected all|extension|cef"
                )));
            }
            Some(norm)
        }
    };
    let timeout_ms = opt_timeout_ms(params)?;

    if action == BrowserTabsAction::Open && open_url.is_none() {
        return Err(BrowserRpcError::InvalidArgument(
            "browser.tabs action 'open' requires 'url' (or 'open_url')".to_string(),
        ));
    }
    if matches!(action, BrowserTabsAction::Close | BrowserTabsAction::Switch) && tab_id.is_none() {
        return Err(BrowserRpcError::InvalidArgument(format!(
            "browser.tabs action '{}' requires 'tab_id'",
            action.as_str()
        )));
    }

    Ok(ParsedTabsParams {
        action,
        space_id,
        session_id,
        url: open_url,
        tab_id,
        source,
        timeout_ms,
        profile_id,
    })
}

pub fn parse_snapshot_params(params: &Value) -> Result<ParsedSnapshotParams, BrowserRpcError> {
    let scope_raw = opt_trimmed_str(params, &["scope"]).unwrap_or("viewport");
    let scope_norm = scope_raw.to_ascii_lowercase().replace('-', "_");
    let root_ref = opt_trimmed_str(params, &["root_ref", "rootRef"]).map(str::to_string);
    let root_selector =
        opt_trimmed_str(params, &["root_selector", "rootSelector"]).map(str::to_string);
    let include_stable_locators =
        opt_bool(params, &["include_stable_locators", "includeStableLocators"])?.unwrap_or(true);
    let include_compact_tree =
        opt_bool(params, &["include_compact_tree", "includeCompactTree"])?.unwrap_or(true);
    let include_ax_tree = opt_bool(params, &["include_ax_tree", "includeAxTree"])?.unwrap_or(true);
    let all_frames = opt_bool(params, &["all_frames", "allFrames"])?.unwrap_or(false);

    let scope = match scope_norm.as_str() {
        "viewport" => SnapshotScope::Viewport,
        "full_page" | "fullpage" => SnapshotScope::FullPage,
        "subtree" => {
            let Some(ref_id) = root_ref.clone() else {
                return Err(BrowserRpcError::InvalidArgument(
                    "browser.snapshot with scope='subtree' requires non-empty 'root_ref'"
                        .to_string(),
                ));
            };
            SnapshotScope::Subtree { root_ref: ref_id }
        }
        other => {
            return Err(BrowserRpcError::InvalidArgument(format!(
                "invalid browser.snapshot scope '{other}'; expected viewport|full_page|subtree"
            )));
        }
    };

    let options = SnapshotCaptureOptions {
        scope,
        root_selector,
        include_stable_locators,
        include_compact_tree,
        include_ax_tree,
    };

    Ok(ParsedSnapshotParams {
        tab_id: extract_optional_tab_id(params),
        space_id: extract_optional_space_id(params)?,
        session_id: opt_trimmed_str(params, &["session_id", "sessionId"]).map(str::to_string),
        options,
        scope_name: if scope_norm == "fullpage" {
            "full_page".to_string()
        } else {
            scope_norm
        },
        all_frames,
        timeout_ms: opt_timeout_ms(params)?,
    })
}

pub fn parse_run_params(params: &Value) -> Result<ParsedRunParams, BrowserRpcError> {
    let distill = opt_bool(params, &["distill", "record_trace"])?.unwrap_or(false);
    let space_id = extract_optional_space_id(params)?;
    let tab_id = extract_optional_tab_id(params);
    let session_id = opt_trimmed_str(params, &["session_id", "sessionId"]).map(str::to_string);
    let timeout_ms = opt_timeout_ms(params)?;

    let raw_request = params.get("request").unwrap_or(params);
    let mut request: BrowserRunRequest = if let Some(arr) = raw_request.as_array() {
        serde_json::from_value(serde_json::json!({ "steps": arr })).map_err(|e| {
            BrowserRpcError::InvalidArgument(format!("invalid browser.run steps array: {e}"))
        })?
    } else {
        serde_json::from_value(raw_request.clone()).map_err(|e| {
            BrowserRpcError::InvalidArgument(format!("invalid browser.run request: {e}"))
        })?
    };

    if request.steps.is_empty() {
        return Err(BrowserRpcError::InvalidArgument(
            "browser.run requires at least 1 step in 'steps'".to_string(),
        ));
    }
    if request.steps.len() > MAX_BROWSER_RUN_STEPS {
        return Err(BrowserRpcError::InvalidArgument(format!(
            "browser.run step count {} exceeds limit ({MAX_BROWSER_RUN_STEPS})",
            request.steps.len()
        )));
    }
    if distill {
        request.record_trace = true;
    }

    Ok(ParsedRunParams {
        request,
        space_id,
        tab_id,
        session_id,
        timeout_ms,
        distill,
    })
}

pub fn parse_js_params(
    params: &Value,
    max_code_bytes: usize,
) -> Result<ParsedJsParams, BrowserRpcError> {
    let limit = max_code_bytes.clamp(1024, MAX_BROWSER_CODE_BYTES);
    let code = opt_trimmed_str(params, &["code", "script", "source"]).ok_or_else(|| {
        BrowserRpcError::InvalidArgument(
            "browser.js requires a non-empty 'code' (or 'script') string".to_string(),
        )
    })?;
    if code.len() > limit {
        return Err(BrowserRpcError::InvalidArgument(format!(
            "browser.js code size {} bytes exceeds maximum {} bytes",
            code.len(),
            limit
        )));
    }
    let timeout_ms = opt_timeout_ms(params)?.or(Some(DEFAULT_BROWSER_RPC_TIMEOUT_MS));
    let distill = opt_bool(params, &["distill", "record_trace"])?.unwrap_or(false);
    let args = params.get("args").cloned().filter(|v| !v.is_null());

    Ok(ParsedJsParams {
        code: code.to_string(),
        space_id: extract_optional_space_id(params)?,
        tab_id: extract_optional_tab_id(params),
        session_id: opt_trimmed_str(params, &["session_id", "sessionId"]).map(str::to_string),
        timeout_ms,
        distill,
        args,
    })
}

pub fn parse_emergency_stop_params(
    params: &Value,
) -> Result<ParsedEmergencyStopParams, BrowserRpcError> {
    let reason = opt_trimmed_str(params, &["reason", "message"])
        .unwrap_or("Emergency stop triggered via Fabushi Browser RPC")
        .chars()
        .take(MAX_LABEL_CHARS)
        .collect::<String>();
    let space_id = extract_optional_space_id(params)?;
    Ok(ParsedEmergencyStopParams { reason, space_id })
}
