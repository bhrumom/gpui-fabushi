//! Parameter parsing, guard-step synthesis, and error-to-hard-stop mapping for [`super::BrowserCodeRunner`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::browser_run::{
    BrowserRunStep, BrowserRunStepAction, BrowserRunStepErrorPolicy, HardStopKind, HardStopReceipt,
};
use crate::sandbox::SessionSandbox;
use crate::snapshot_v2::SnapshotCaptureOptions;
use crate::types::{
    BotBrowserError, ClickOptions, ClickPosition, PointerButton, SelectChoice, SemanticLocator,
    SnapshotScope, TakeoverReason, WaitElementState,
};

pub(crate) fn req_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, BotBrowserError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BotBrowserError::ScriptValidation(format!("missing required string '{key}'")))
}

pub(crate) fn parse_timeout_ms(opts: &Value, default_ms: u64) -> u64 {
    opts.get("timeout")
        .or_else(|| opts.get("timeoutMs"))
        .or_else(|| opts.get("timeout_ms"))
        .and_then(Value::as_u64)
        .unwrap_or(default_ms)
        .clamp(50, 30_000)
}

pub(crate) fn parse_wait_state(raw: Option<&str>) -> Result<WaitElementState, BotBrowserError> {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("visible") => Ok(WaitElementState::Visible),
        Some("hidden") => Ok(WaitElementState::Hidden),
        Some("attached") => Ok(WaitElementState::Attached),
        Some("detached") => Ok(WaitElementState::Detached),
        Some(other) => Err(BotBrowserError::ScriptValidation(format!(
            "invalid waitForSelector state '{other}'; expected visible|hidden|attached|detached"
        ))),
    }
}

pub(crate) fn parse_click_options(opts: &Value) -> ClickOptions {
    let button = match opts
        .get("button")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("right") => PointerButton::Right,
        Some("middle") => PointerButton::Middle,
        _ => PointerButton::Left,
    };
    let click_count = opts
        .get("clickCount")
        .or_else(|| opts.get("click_count"))
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .clamp(1, 3) as u8;
    let delay_ms = opts
        .get("delay")
        .or_else(|| opts.get("delayMs"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(2_000);
    let position = opts.get("position").and_then(|p| {
        Some(ClickPosition {
            x: p.get("x")?.as_f64()?,
            y: p.get("y")?.as_f64()?,
        })
    });
    let force = opts.get("force").and_then(Value::as_bool).unwrap_or(false);
    ClickOptions {
        button,
        click_count,
        delay_ms,
        position,
        force,
    }
}

pub(crate) fn parse_snapshot_options(opts: &Value) -> SnapshotCaptureOptions {
    let scope_str = opts.get("scope").and_then(Value::as_str);
    let root_ref = opts
        .get("root")
        .or_else(|| opts.get("root_ref"))
        .and_then(Value::as_str);
    let scope = SnapshotScope::from_str_loose(scope_str, root_ref);
    let mut cap = match scope {
        SnapshotScope::Viewport => SnapshotCaptureOptions::viewport(),
        SnapshotScope::FullPage => SnapshotCaptureOptions::full_page(),
        SnapshotScope::Subtree { root_ref } => SnapshotCaptureOptions::subtree(root_ref),
    };
    if let Some(inc) = opts
        .get("includeStableLocator")
        .or_else(|| opts.get("include_stable_locators"))
        .and_then(Value::as_bool)
    {
        cap.include_stable_locators = inc;
    }
    cap
}

pub(crate) fn parse_js_target_locator(
    target: Option<&Value>,
) -> Result<SemanticLocator, BotBrowserError> {
    let Some(val) = target else {
        return Err(BotBrowserError::ScriptValidation(
            "missing target locator".to_string(),
        ));
    };
    if let Some(raw) = val.as_str() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(BotBrowserError::ScriptValidation(
                "target locator cannot be empty".to_string(),
            ));
        }
        return Ok(SemanticLocator::from_stable_locator(trimmed));
    }
    if val.is_object() {
        let loc: SemanticLocator = serde_json::from_value(val.clone()).map_err(|e| {
            BotBrowserError::ScriptValidation(format!("invalid SemanticLocator object: {e}"))
        })?;
        if loc.is_empty() {
            return Err(BotBrowserError::ScriptValidation(
                "SemanticLocator object has no populated fields".to_string(),
            ));
        }
        return Ok(loc);
    }
    Err(BotBrowserError::ScriptValidation(
        "target must be a locator string or SemanticLocator object".to_string(),
    ))
}

pub(crate) fn parse_select_choices(raw: Option<&Value>) -> Result<Vec<SelectChoice>, BotBrowserError> {
    let Some(val) = raw else {
        return Ok(Vec::new());
    };
    if val.is_null() {
        return Ok(Vec::new());
    }
    let parse_one = |item: &Value| -> Result<SelectChoice, BotBrowserError> {
        if let Some(s) = item.as_str() {
            return Ok(SelectChoice::Value(s.to_string()));
        }
        if let Some(i) = item.as_u64() {
            return Ok(SelectChoice::Index(i as usize));
        }
        if let Some(obj) = item.as_object() {
            if let Some(v) = obj.get("value").and_then(Value::as_str) {
                return Ok(SelectChoice::Value(v.to_string()));
            }
            if let Some(l) = obj.get("label").and_then(Value::as_str) {
                return Ok(SelectChoice::Label(l.to_string()));
            }
            if let Some(i) = obj.get("index").and_then(Value::as_u64) {
                return Ok(SelectChoice::Index(i as usize));
            }
        }
        Err(BotBrowserError::ScriptValidation(format!(
            "invalid selectOption choice: {item}"
        )))
    };
    if let Some(arr) = val.as_array() {
        arr.iter().map(parse_one).collect()
    } else {
        Ok(vec![parse_one(val)?])
    }
}

pub(crate) fn parse_string_array(val: Option<&Value>) -> Result<Vec<String>, BotBrowserError> {
    let Some(v) = val else {
        return Err(BotBrowserError::ScriptValidation(
            "expected non-empty file path list".to_string(),
        ));
    };
    if let Some(s) = v.as_str() {
        return Ok(vec![s.to_string()]);
    }
    if let Some(arr) = v.as_array() {
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let Some(s) = item.as_str() else {
                return Err(BotBrowserError::ScriptValidation(
                    "file path entries must be strings".to_string(),
                ));
            };
            out.push(s.to_string());
        }
        return Ok(out);
    }
    Err(BotBrowserError::ScriptValidation(
        "file paths must be a string or string array".to_string(),
    ))
}

pub(crate) fn resolve_sandboxed_upload_paths(
    sandbox: Option<&SessionSandbox>,
    raw_paths: &[String],
) -> Result<Vec<PathBuf>, BotBrowserError> {
    let Some(sb) = sandbox else {
        return Err(BotBrowserError::Sandbox(
            "file upload requires a bound SessionSandbox with staged uploads/".to_string(),
        ));
    };
    let uploads_dir = sb.uploads_dir();
    let normalized_names: Vec<String> = raw_paths
        .iter()
        .map(|raw| {
            let p = Path::new(raw);
            if p.is_absolute() {
                if let Ok(rel) = p.strip_prefix(&uploads_dir) {
                    if let Some(s) = rel.to_str() {
                        return s.to_string();
                    }
                }
            }
            raw.clone()
        })
        .collect();
    sb.resolve_upload_batch(&normalized_names)
}

pub(crate) fn split_chord_key_and_modifiers(chord: &str) -> (String, Vec<String>) {
    let parts: Vec<&str> = chord
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() <= 1 {
        return (chord.trim().to_string(), Vec::new());
    }
    let key = parts[parts.len() - 1].to_string();
    let mods = parts[..parts.len() - 1]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    (key, mods)
}

pub(crate) fn build_guard_step(method: &str, params: &Value) -> BrowserRunStep {
    let action = match method {
        "page.goto" => BrowserRunStepAction::Navigate {
            url: params
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        },
        "page.reload" => BrowserRunStepAction::Reload,
        "page.back" => BrowserRunStepAction::GoBack,
        "page.forward" => BrowserRunStepAction::GoForward,
        "page.click" => BrowserRunStepAction::Click {
            locator: parse_js_target_locator(params.get("target")).unwrap_or_default(),
        },
        "page.dblclick" => BrowserRunStepAction::DblClick {
            locator: parse_js_target_locator(params.get("target")).unwrap_or_default(),
        },
        "page.rightClick" => BrowserRunStepAction::RightClick {
            locator: parse_js_target_locator(params.get("target")).unwrap_or_default(),
        },
        "page.hover" => BrowserRunStepAction::Hover {
            locator: parse_js_target_locator(params.get("target")).unwrap_or_default(),
        },
        "page.dragAndDrop" => BrowserRunStepAction::Drag {
            source: parse_js_target_locator(params.get("src")).ok(),
            target: parse_js_target_locator(params.get("dst")).ok(),
            from_x: None,
            from_y: None,
            to_x: None,
            to_y: None,
        },
        "page.fill" => {
            let loc = parse_js_target_locator(params.get("target")).unwrap_or_default();
            let is_secret = loc.is_sensitive_hint();
            BrowserRunStepAction::Fill {
                locator: loc,
                value: params
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                is_secret,
            }
        }
        "page.selectOption" => BrowserRunStepAction::SelectOption {
            locator: parse_js_target_locator(params.get("target")).unwrap_or_default(),
            label: None,
            value: None,
            index: None,
        },
        "page.press" | "page.keyboard.press" | "page.keyboard.down" | "page.keyboard.up" => {
            BrowserRunStepAction::PressKey {
                key: params
                    .get("chord")
                    .or_else(|| params.get("key"))
                    .and_then(Value::as_str)
                    .unwrap_or("Enter")
                    .to_string(),
                locator: params
                    .get("target")
                    .filter(|v| !v.is_null())
                    .and_then(|v| parse_js_target_locator(Some(v)).ok()),
                modifiers: Vec::new(),
            }
        }
        "page.keyboard.type" | "page.keyboard.insertText" => BrowserRunStepAction::PressKey {
            key: "Text".to_string(),
            locator: None,
            modifiers: Vec::new(),
        },
        "page.pasteRich" => BrowserRunStepAction::PasteRich {
            locator: parse_js_target_locator(params.get("target")).unwrap_or_default(),
            text: params
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            html: params.get("html").and_then(Value::as_str).map(ToString::to_string),
        },
        "page.setInputFiles" | "page.setFileChooserFiles" => BrowserRunStepAction::UploadFiles {
            locator: parse_js_target_locator(params.get("target")).unwrap_or_default(),
            paths: parse_string_array(params.get("paths")).unwrap_or_default(),
        },
        "page.acceptDialog" => BrowserRunStepAction::HandleDialog {
            accept: true,
            prompt_text: params
                .get("promptText")
                .and_then(Value::as_str)
                .map(ToString::to_string),
        },
        "page.dismissDialog" => BrowserRunStepAction::HandleDialog {
            accept: false,
            prompt_text: None,
        },
        "page.fetch" => BrowserRunStepAction::PageFetch {
            url: params
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            method: params
                .get("opts")
                .and_then(|o| o.get("method"))
                .and_then(Value::as_str)
                .map(ToString::to_string),
            headers: HashMap::new(),
            body: None,
        },
        "page.mouse.click" | "page.mouse.down" | "page.mouse.up" => {
            BrowserRunStepAction::ClickCoords {
                x: params.get("x").and_then(Value::as_f64).unwrap_or(0.0),
                y: params.get("y").and_then(Value::as_f64).unwrap_or(0.0),
                button: None,
                click_count: None,
            }
        }
        "page.evaluate" => BrowserRunStepAction::EvalReadonly {
            expression: params
                .get("expression")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        },
        "page.screenshot" => BrowserRunStepAction::Screenshot { full_page: false },
        _ => BrowserRunStepAction::Snapshot {
            options: SnapshotCaptureOptions::viewport(),
        },
    };
    BrowserRunStep {
        action,
        label: Some(method.to_string()),
        if_visible: None,
        on_error: BrowserRunStepErrorPolicy::Abort,
        save_as: None,
    }
}

pub(crate) fn error_to_code_runner_hard_stop(
    err: &BotBrowserError,
    step_index: usize,
    method: &str,
) -> Option<HardStopReceipt> {
    match err {
        BotBrowserError::OriginApprovalRequired {
            origin,
            host,
            is_loopback,
            display_warning,
        } => {
            let reason = TakeoverReason::DomainApproval {
                origin: origin.clone(),
                host: host.clone(),
                is_loopback: *is_loopback,
                display_warning: display_warning.clone(),
            };
            Some(HardStopReceipt {
                code: reason.code().to_string(),
                reason: HardStopKind::Takeover(reason),
                step_index,
                step_name: method.to_string(),
                guidance: format!(
                    "Domain approval required for {origin} ({host}). Ask the user to approve this origin before continuing."
                ),
                current_url: Some(origin.clone()),
            })
        }
        BotBrowserError::ControlCancelled(msg) => Some(HardStopReceipt {
            code: "USER_CONTROL_ACTIVE".to_string(),
            reason: HardStopKind::UserControl {
                origin: String::new(),
                reason: msg.clone(),
            },
            step_index,
            step_name: method.to_string(),
            guidance: format!(
                "Browser automation stopped because user took control: {msg}. Wait for user handback before resuming."
            ),
            current_url: None,
        }),
        BotBrowserError::DialogBlocked {
            dialog_type,
            message,
        } => Some(HardStopReceipt {
            code: "DIALOG_BLOCKED".to_string(),
            reason: HardStopKind::DialogBlocked {
                origin: String::new(),
                dialog_type: dialog_type.clone(),
                message: message.clone(),
            },
            step_index,
            step_name: method.to_string(),
            guidance: format!(
                "A JavaScript {dialog_type} dialog ('{message}') is blocking the page. Call page.acceptDialog() or page.dismissDialog()."
            ),
            current_url: None,
        }),
        _ => None,
    }
}
