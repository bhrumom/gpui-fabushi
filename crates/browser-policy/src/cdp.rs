//! DevTools Protocol allow-list and parameter guards shared between desktop and browser-engine.

/// Canonical allow-list of DevTools Protocol (`CDP`) methods permitted by [`check_cdp`] when the
/// browser engine enforces URL policy (`engine_has_policy == true`).
pub const ALLOWED_CDP_METHODS: &[&str] = &[
    "Accessibility.getFullAXTree",
    "Accessibility.getPartialAXTree",
    "DOM.describeNode",
    "DOM.enable",
    "DOM.focus",
    "DOM.getBoxModel",
    "DOM.getContentQuads",
    "DOM.getDocument",
    "DOM.getFrameOwner",
    "DOM.querySelector",
    "DOM.querySelectorAll",
    "DOM.resolveNode",
    "DOM.scrollIntoViewIfNeeded",
    "Input.dispatchKeyEvent",
    "Input.dispatchMouseEvent",
    "Input.insertText",
    "Network.disable",
    "Network.enable",
    "Network.getResponseBody",
    "Page.captureScreenshot",
    "Page.getFrameTree",
    "Page.getLayoutMetrics",
    "Page.handleJavaScriptDialog",
    "Page.setInterceptFileChooserDialog",
    "Page.stopLoading",
    "Runtime.callFunctionOn",
    "Runtime.evaluate",
    "Runtime.releaseObject",
];

/// Validates a DevTools Protocol call against the canonical 28-method [`ALLOWED_CDP_METHODS`]
/// allow-list and strict parameter guards. Enforced identically by the app, harness, and sidecar.
pub fn check_cdp(method: &str, params: &serde_json::Value, engine_has_policy: bool) -> Result<(), String> {
    if !engine_has_policy {
        return match method {
            "Accessibility.getFullAXTree" | "Page.captureScreenshot" => Ok(()),
            "Runtime.evaluate" => check_runtime_params(method, params),
            _ => Err(format!("DevTools method '{method}' requires an updated browser engine that enforces URL policy.")),
        };
    }
    match method {
        "DOM.getDocument" | "DOM.describeNode" => check_no_pierce(method, params),
        "Accessibility.getFullAXTree"
        | "Accessibility.getPartialAXTree"
        | "DOM.enable"
        | "DOM.getBoxModel"
        | "DOM.getContentQuads"
        | "DOM.scrollIntoViewIfNeeded"
        | "DOM.focus"
        | "DOM.getFrameOwner"
        | "DOM.querySelector"
        | "DOM.querySelectorAll"
        | "Input.insertText"
        | "Network.enable"
        | "Network.disable"
        | "Network.getResponseBody"
        | "Page.getFrameTree"
        | "Page.getLayoutMetrics"
        | "Page.captureScreenshot"
        | "Page.handleJavaScriptDialog"
        | "Page.stopLoading"
        | "Runtime.releaseObject" => Ok(()),
        "Page.setInterceptFileChooserDialog" => check_file_chooser_intercept_params(params),
        "DOM.resolveNode" => check_no_context_params(method, params),
        "Input.dispatchMouseEvent" => check_mouse_params(params),
        "Runtime.evaluate" | "Runtime.callFunctionOn" => check_runtime_params(method, params),
        "Input.dispatchKeyEvent" => check_key_params(params),
        _ => Err(format!("DevTools method '{method}' is not permitted in the built-in browser.")),
    }
}

fn check_file_chooser_intercept_params(params: &serde_json::Value) -> Result<(), String> {
    let Some(obj) = params.as_object() else {
        return Err(
            "DevTools method 'Page.setInterceptFileChooserDialog' requires an object with only '{ enabled: bool }'."
                .into(),
        );
    };
    if obj.len() != 1 || !obj.get("enabled").is_some_and(serde_json::Value::is_boolean) {
        return Err(
            "DevTools method 'Page.setInterceptFileChooserDialog' only permits '{ enabled: bool }'."
                .into(),
        );
    }
    Ok(())
}

fn check_mouse_params(params: &serde_json::Value) -> Result<(), String> {
    if let Some(btn) = params.get("button").and_then(serde_json::Value::as_str)
        && btn.eq_ignore_ascii_case("middle")
    {
        return Err("DevTools method 'Input.dispatchMouseEvent' does not permit middle-click paste.".into());
    }
    if let Some(btns) = params.get("buttons").and_then(serde_json::Value::as_i64)
        && (btns & 4) != 0
    {
        return Err("DevTools method 'Input.dispatchMouseEvent' does not permit middle-button paste.".into());
    }
    Ok(())
}

fn check_no_context_params(method: &str, params: &serde_json::Value) -> Result<(), String> {
    for field in ["contextId", "executionContextId", "uniqueContextId"] {
        if params.get(field).is_some_and(|v| !v.is_null()) {
            return Err(format!(
                "DevTools method '{method}' cannot target an explicit execution context ('{field}')."
            ));
        }
    }
    Ok(())
}

/// A pierced walk crosses into frames and shadow roots, extensions' included; official never
/// pierces (`packages/plugin-browser/src/rpc.ts:292-664` has no raw DOM at all).
fn check_no_pierce(method: &str, params: &serde_json::Value) -> Result<(), String> {
    match params.get("pierce") {
        None | Some(serde_json::Value::Null | serde_json::Value::Bool(false)) => Ok(()),
        Some(_) => Err(format!("DevTools method '{method}' cannot pierce frames or shadow roots.")),
    }
}

fn check_runtime_params(method: &str, params: &serde_json::Value) -> Result<(), String> {
    for flag in ["includeCommandLineAPI", "userGesture", "allowUnsafeEvalBlockedByCSP"] {
        if let Some(v) = params.get(flag)
            && !v.is_null()
            && v != &serde_json::Value::Bool(false)
        {
            return Err(format!("DevTools method '{method}' cannot enable {flag}."));
        }
    }
    check_no_context_params(method, params)
}

fn check_bounded_key_int(params: &serde_json::Value, field: &str, max: i64) -> Result<u64, String> {
    let Some(val) = params.get(field) else { return Ok(0) };
    if val.is_null() {
        return Ok(0);
    }
    let Some(n) = val.as_i64() else {
        return Err(format!(
            "DevTools method 'Input.dispatchKeyEvent' requires '{field}' to be an integer in 0..={max}."
        ));
    };
    if !(0..=max).contains(&n) {
        return Err(format!(
            "DevTools method 'Input.dispatchKeyEvent' requires '{field}' to be in 0..={max}."
        ));
    }
    Ok(n as u64)
}

fn check_key_params(params: &serde_json::Value) -> Result<(), String> {
    if params.get("commands").is_some_and(|v| !v.is_null()) {
        return Err("DevTools method 'Input.dispatchKeyEvent' does not permit editing commands.".into());
    }
    let modifiers = check_bounded_key_int(params, "modifiers", 15)?;
    let wvk = check_bounded_key_int(params, "windowsVirtualKeyCode", 255)?;
    let nvk = check_bounded_key_int(params, "nativeVirtualKeyCode", 255)?;
    let shortcuts = (modifiers & 6) != 0;
    let ctrl = (modifiers & 2) != 0;
    let shift = (modifiers & 8) != 0;
    let key = params.get("key").and_then(serde_json::Value::as_str).unwrap_or("");
    let code = params.get("code").and_then(serde_json::Value::as_str).unwrap_or("");
    let is_cvx = matches!(key, "c" | "C" | "v" | "V" | "x" | "X")
        || code.eq_ignore_ascii_case("KeyC")
        || code.eq_ignore_ascii_case("KeyV")
        || code.eq_ignore_ascii_case("KeyX")
        || matches!(wvk, 67 | 86 | 88)
        || matches!(nvk, 67 | 86 | 88);
    let is_insert = key.eq_ignore_ascii_case("Insert")
        || code.eq_ignore_ascii_case("Insert")
        || wvk == 45
        || nvk == 45;
    let is_del_or_f10 = key.eq_ignore_ascii_case("Delete")
        || code.eq_ignore_ascii_case("Delete")
        || key.eq_ignore_ascii_case("F10")
        || code.eq_ignore_ascii_case("F10")
        || matches!(wvk, 46 | 121)
        || matches!(nvk, 46 | 121);
    let is_menu = key.eq_ignore_ascii_case("ContextMenu")
        || code.eq_ignore_ascii_case("ContextMenu")
        || wvk == 93
        || nvk == 93;
    if (shortcuts && is_cvx) || (is_insert && (shift || ctrl)) || (shift && is_del_or_f10) || is_menu {
        return Err("DevTools method 'Input.dispatchKeyEvent' cannot send clipboard or context-menu shortcuts.".into());
    }
    Ok(())
}

/// Validates parameters for host-internal `Page.createIsolatedWorld` calls (admitted only on
/// typed/host-internal CDP paths, never on raw `check_cdp`).
///
/// Strictly enforces:
/// - `params` is a JSON object with only `{ frameId, worldName, grantUniveralAccess?, grantUniversalAccess? }`.
/// - `frameId` is a non-empty bounded string and never an extension origin/scheme.
/// - `worldName` is a non-empty bounded (`<= 128` chars) control-char-free string.
/// - `grantUniveralAccess` (Chromium CDP's actual spelling) and `grantUniversalAccess` must be
///   omitted, `null`, or `false` (`true` or any other value is rejected fail-closed).
pub fn check_create_isolated_world_params(params: &serde_json::Value) -> Result<(), String> {
    let Some(obj) = params.as_object() else {
        return Err(
            "DevTools method 'Page.createIsolatedWorld' requires a JSON object with 'frameId' and 'worldName'."
                .into(),
        );
    };
    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "frameId" | "worldName" | "grantUniveralAccess" | "grantUniversalAccess"
        ) {
            return Err(format!(
                "DevTools method 'Page.createIsolatedWorld' does not permit parameter '{key}'."
            ));
        }
    }
    let Some(frame_id) = obj.get("frameId").and_then(serde_json::Value::as_str) else {
        return Err("DevTools method 'Page.createIsolatedWorld' requires a string 'frameId'.".into());
    };
    let trimmed_frame = frame_id.trim();
    if trimmed_frame.is_empty()
        || trimmed_frame.len() > 256
        || trimmed_frame.chars().any(char::is_control)
    {
        return Err(
            "DevTools method 'Page.createIsolatedWorld' requires a non-empty, control-free 'frameId'."
                .into(),
        );
    }
    if crate::extension_origin(trimmed_frame) {
        return Err(
            "DevTools method 'Page.createIsolatedWorld' cannot target an extension frame.".into(),
        );
    }

    let Some(world_name) = obj.get("worldName").and_then(serde_json::Value::as_str) else {
        return Err("DevTools method 'Page.createIsolatedWorld' requires a non-empty 'worldName'.".into());
    };
    let trimmed_world = world_name.trim();
    if trimmed_world.is_empty()
        || trimmed_world.chars().count() > 128
        || trimmed_world.chars().any(char::is_control)
    {
        return Err(
            "DevTools method 'Page.createIsolatedWorld' requires a non-empty 'worldName' (<= 128 chars, no control chars)."
                .into(),
        );
    }

    for grant_key in ["grantUniveralAccess", "grantUniversalAccess"] {
        if let Some(val) = obj.get(grant_key)
            && !val.is_null()
            && val != &serde_json::Value::Bool(false)
        {
            return Err(format!(
                "DevTools method 'Page.createIsolatedWorld' cannot enable '{grant_key}'."
            ));
        }
    }

    Ok(())
}

/// Validates a host-internal `Page.createIsolatedWorld` request together with the target frame's
/// authoritative URL (when known by the host), rejecting extension frames and `file://` frames
/// fail-closed.
pub fn check_host_create_isolated_world(
    params: &serde_json::Value,
    frame_url: Option<&str>,
) -> Result<(), String> {
    if let Some(url) = frame_url {
        let trimmed = url.trim();
        if crate::extension_origin(trimmed) {
            return Err(
                "DevTools method 'Page.createIsolatedWorld' cannot target an extension frame.".into(),
            );
        }
        if crate::is_file_scheme(trimmed) {
            return Err(
                "DevTools method 'Page.createIsolatedWorld' cannot target a file:// frame.".into(),
            );
        }
    }
    check_create_isolated_world_params(params)
}

