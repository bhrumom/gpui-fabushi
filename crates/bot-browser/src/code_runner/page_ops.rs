//! `page.*` RPC execution handlers for [`super::BrowserCodeRunner`].

use std::collections::HashMap;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Value, json};

use super::dispatch::DispatchHost;
use super::params::{
    parse_click_options, parse_js_target_locator, parse_select_choices, parse_snapshot_options,
    parse_string_array, parse_timeout_ms, parse_wait_state, req_str,
    resolve_sandboxed_upload_paths, split_chord_key_and_modifiers,
};
use crate::backend::{
    BrowserSessionBackend, format_key_chord_with_modifiers, parse_modifier_names,
    resolve_key_chord,
};
use crate::browser_run::BrowserRunGuard;
use crate::sandbox::SessionSandbox;
use crate::script_app::RecordedActionKind;
use crate::types::{
    BotBrowserError, BrowserSnapshot, ClickOptions, FillOptions, PointerButton, SelectChoice,
    WaitElementState,
};

pub(crate) struct PageExecOutput {
    pub(crate) rpc_return: Value,
    pub(crate) receipt_value: Option<Value>,
    pub(crate) url: Option<String>,
    pub(crate) detail: Option<String>,
    pub(crate) cursor_x: Option<f64>,
    pub(crate) cursor_y: Option<f64>,
    pub(crate) snapshot: Option<BrowserSnapshot>,
    pub(crate) screenshot_b64: Option<String>,
    pub(crate) recorded_action: Option<RecordedActionKind>,
}

impl PageExecOutput {
    fn ok(rpc_return: Value) -> Self {
        Self {
            rpc_return,
            receipt_value: None,
            url: None,
            detail: None,
            cursor_x: None,
            cursor_y: None,
            snapshot: None,
            screenshot_b64: None,
            recorded_action: None,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_page_rpc(
    host: &DispatchHost<'_>,
    backend: &dyn BrowserSessionBackend,
    sandbox: Option<&SessionSandbox>,
    guard: &dyn BrowserRunGuard,
    space_id: u64,
    page_label: &str,
    method: &str,
    params: &Value,
) -> Result<PageExecOutput, BotBrowserError> {
    let opts = params.get("opts").unwrap_or(&Value::Null);
    match method {
        "page.goto" => {
            let url = req_str(params, "url")?;
            let nav = backend.navigate(url).await?;
            if let Some(wait_until) = opts.get("waitUntil").and_then(Value::as_str) {
                wait_for_load_state_impl(backend, guard, wait_until, opts).await?;
            }
            if let DispatchHost::Borrowed { spaces, .. } = host {
                if !nav.title.is_empty() {
                    if let Some(sp) = spaces.lock().spaces.get_mut(&space_id) {
                        for p in &mut sp.pages {
                            if p.label == page_label {
                                p.title = nav.title.clone();
                            }
                        }
                    }
                }
            }
            let val = json!({ "url": nav.url, "title": nav.title, "origin": nav.origin });
            let mut out = PageExecOutput::ok(val.clone());
            out.receipt_value = Some(val);
            out.url = Some(nav.url);
            out.recorded_action = Some(RecordedActionKind::Navigate {
                url: url.to_string(),
            });
            Ok(out)
        }
        "page.reload" => {
            backend.reload().await?;
            if let Some(wait_until) = opts.get("waitUntil").and_then(Value::as_str) {
                wait_for_load_state_impl(backend, guard, wait_until, opts).await?;
            }
            let cur = backend.current_url().await.unwrap_or_default();
            let mut out = PageExecOutput::ok(json!({ "ok": true, "url": cur }));
            out.url = Some(cur);
            Ok(out)
        }
        "page.back" => {
            backend.go_back().await?;
            let cur = backend.current_url().await.unwrap_or_default();
            let mut out = PageExecOutput::ok(json!({ "ok": true, "url": cur }));
            out.url = Some(cur);
            Ok(out)
        }
        "page.forward" => {
            backend.go_forward().await?;
            let cur = backend.current_url().await.unwrap_or_default();
            let mut out = PageExecOutput::ok(json!({ "ok": true, "url": cur }));
            out.url = Some(cur);
            Ok(out)
        }
        "page.url" => {
            let cur = backend.current_url().await?;
            let mut out = PageExecOutput::ok(Value::String(cur.clone()));
            out.url = Some(cur);
            Ok(out)
        }
        "page.title" => {
            let title = backend.page_title().await?;
            Ok(PageExecOutput::ok(Value::String(title)))
        }
        "page.snapshot" => {
            let snap_opts = parse_snapshot_options(opts);
            let snap = backend.snapshot_dom_with_options(&snap_opts).await?;
            let val = serde_json::to_value(&snap).unwrap_or(Value::Null);
            let mut out = PageExecOutput::ok(val);
            out.url = Some(snap.url.clone());
            out.detail = Some(format!(
                "rev={} elements={}",
                snap.snapshot_rev,
                snap.interactive_elements.len()
            ));
            out.snapshot = Some(snap);
            Ok(out)
        }
        "page.screenshot" => {
            let full_page = opts
                .get("fullPage")
                .or_else(|| opts.get("full_page"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let png = if full_page {
                if let Some(bridge) = backend.cdp_bridge() {
                    bridge.capture_screenshot_png(true).await?
                } else {
                    backend.capture_screenshot().await?
                }
            } else {
                backend.capture_screenshot().await?
            };
            let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
            let mut out = PageExecOutput::ok(json!({
                "bytes": png.len(),
                "fullPage": full_page,
                "pngBase64": b64,
            }));
            out.detail = Some(format!("bytes={}", png.len()));
            out.screenshot_b64 = Some(b64);
            out.recorded_action = Some(RecordedActionKind::Screenshot {
                name: None,
                full_page: Some(full_page),
            });
            Ok(out)
        }
        "page.click" | "page.dblclick" | "page.rightClick" => {
            let locator = parse_js_target_locator(params.get("target"))?;
            let mut click_opts = parse_click_options(opts);
            if method == "page.dblclick" {
                click_opts.click_count = 2;
            } else if method == "page.rightClick" {
                click_opts.button = PointerButton::Right;
            }
            let res = if click_opts == ClickOptions::left() {
                backend.click_locator(&locator).await?
            } else {
                backend
                    .click_locator_with_options(&locator, &click_opts)
                    .await?
            };
            let mut out = PageExecOutput::ok(serde_json::to_value(&res).unwrap_or(Value::Null));
            out.cursor_x = res.x;
            out.cursor_y = res.y;
            out.detail = res.matched_selector;
            out.recorded_action = Some(RecordedActionKind::Click { locator });
            Ok(out)
        }
        "page.hover" => {
            let locator = parse_js_target_locator(params.get("target"))?;
            let res = backend.hover_locator(&locator).await?;
            let mut out = PageExecOutput::ok(serde_json::to_value(&res).unwrap_or(Value::Null));
            out.cursor_x = res.x;
            out.cursor_y = res.y;
            out.detail = res.matched_selector;
            out.recorded_action = Some(RecordedActionKind::Hover { locator });
            Ok(out)
        }
        "page.dragAndDrop" => {
            let src = parse_js_target_locator(params.get("src"))?;
            let dst = parse_js_target_locator(params.get("dst"))?;
            let res = backend.drag_locator(&src, &dst).await?;
            let mut out = PageExecOutput::ok(serde_json::to_value(&res).unwrap_or(Value::Null));
            out.cursor_x = res.x;
            out.cursor_y = res.y;
            out.recorded_action = Some(RecordedActionKind::Drag {
                source: Some(src),
                target: Some(dst),
                from_x: None,
                from_y: None,
                to_x: None,
                to_y: None,
            });
            Ok(out)
        }
        "page.fill" => {
            let locator = parse_js_target_locator(params.get("target"))?;
            let val = params.get("value").and_then(Value::as_str).unwrap_or("");
            let clear_first = opts
                .get("clearFirst")
                .or_else(|| opts.get("clear_first"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if locator.is_sensitive_hint() {
                return Err(BotBrowserError::PermissionDenied(
                    "Refusing to fill password/OTP/secret field in browser_code; use CredentialVault tools."
                        .to_string(),
                ));
            }
            let res = if clear_first {
                backend.fill_locator(&locator, val, false).await?
            } else {
                backend
                    .fill_locator_with_options(
                        &locator,
                        val,
                        &FillOptions {
                            is_secret: false,
                            clear_first: false,
                        },
                    )
                    .await?
            };
            let mut out = PageExecOutput::ok(serde_json::to_value(&res).unwrap_or(Value::Null));
            out.cursor_x = res.x;
            out.cursor_y = res.y;
            out.detail = res.matched_selector;
            out.recorded_action = Some(RecordedActionKind::Fill {
                locator,
                value: val.to_string(),
                is_secret: false,
                vault_key_hint: None,
                parameter_name_hint: None,
            });
            Ok(out)
        }
        "page.selectOption" => {
            let locator = parse_js_target_locator(params.get("target"))?;
            let choices = parse_select_choices(params.get("choices"))?;
            let res = if choices.len() == 1 {
                match &choices[0] {
                    SelectChoice::Label(lbl) => {
                        backend
                            .select_option_locator(&locator, Some(lbl.as_str()), None, None)
                            .await?
                    }
                    SelectChoice::Value(val) => {
                        backend
                            .select_option_locator(&locator, None, Some(val.as_str()), None)
                            .await?
                    }
                    SelectChoice::Index(idx) => {
                        backend
                            .select_option_locator(&locator, None, None, Some(*idx))
                            .await?
                    }
                }
            } else {
                backend.select_options_multi(&locator, &choices).await?
            };
            let (rec_val, rec_lbl, rec_idx) = match choices.first() {
                Some(SelectChoice::Value(v)) => (Some(v.clone()), None, None),
                Some(SelectChoice::Label(l)) => (None, Some(l.clone()), None),
                Some(SelectChoice::Index(i)) => (None, None, Some(*i)),
                None => (None, None, None),
            };
            let mut out = PageExecOutput::ok(serde_json::to_value(&res).unwrap_or(Value::Null));
            out.cursor_x = res.x;
            out.cursor_y = res.y;
            out.recorded_action = Some(RecordedActionKind::SelectOption {
                locator,
                value: rec_val,
                label: rec_lbl,
                index: rec_idx,
            });
            Ok(out)
        }
        "page.press" => {
            let chord = req_str(params, "chord")?;
            let target_loc = match params.get("target") {
                Some(v) if !v.is_null() => Some(parse_js_target_locator(Some(v))?),
                _ => None,
            };
            let (key, modifiers) = split_chord_key_and_modifiers(chord);
            let mod_mask = parse_modifier_names(&modifiers)?;
            let spec = resolve_key_chord(&key, mod_mask)?;
            let res = backend
                .press_key_with_options(&key, target_loc.as_ref(), mod_mask)
                .await?;
            let mut out = PageExecOutput::ok(serde_json::to_value(&res).unwrap_or(Value::Null));
            out.cursor_x = res.x;
            out.cursor_y = res.y;
            out.recorded_action = Some(RecordedActionKind::PressKey {
                key: format_key_chord_with_modifiers(&spec),
            });
            Ok(out)
        }
        "page.scroll" => {
            let dx = params.get("dx").and_then(Value::as_f64).unwrap_or(0.0);
            let dy = params.get("dy").and_then(Value::as_f64).unwrap_or(0.0);
            let res = match params.get("target") {
                Some(v) if !v.is_null() => {
                    let loc = parse_js_target_locator(Some(v))?;
                    backend.scroll_target_into_view_or_container(&loc).await?
                }
                _ => backend.scroll(dx, dy).await?,
            };
            let mut out = PageExecOutput::ok(serde_json::to_value(&res).unwrap_or(Value::Null));
            out.cursor_x = res.x;
            out.cursor_y = res.y;
            out.recorded_action = Some(RecordedActionKind::Scroll {
                delta_x: dx,
                delta_y: dy,
            });
            Ok(out)
        }
        "page.pasteRich" => {
            let locator = parse_js_target_locator(params.get("target"))?;
            let text = params.get("text").and_then(Value::as_str).unwrap_or("");
            let html = params.get("html").and_then(Value::as_str);
            if locator.is_sensitive_hint() {
                return Err(BotBrowserError::PermissionDenied(
                    "Refusing to paste into sensitive credential field in browser_code."
                        .to_string(),
                ));
            }
            let res = backend.paste_rich_text(&locator, text, html).await?;
            let mut out = PageExecOutput::ok(serde_json::to_value(&res).unwrap_or(Value::Null));
            out.cursor_x = res.x;
            out.cursor_y = res.y;
            out.recorded_action = Some(RecordedActionKind::PasteRich {
                locator,
                text: text.to_string(),
                html: html.map(ToString::to_string),
            });
            Ok(out)
        }
        "page.setInputFiles" => {
            let locator = parse_js_target_locator(params.get("target"))?;
            let raw_paths = parse_string_array(params.get("paths"))?;
            let verified = resolve_sandboxed_upload_paths(sandbox, &raw_paths)?;
            let res = backend.upload_sandboxed_files(&locator, &verified).await?;
            let mut out = PageExecOutput::ok(serde_json::to_value(&res).unwrap_or(Value::Null));
            out.recorded_action = Some(RecordedActionKind::UploadFiles {
                locator,
                paths: raw_paths,
            });
            Ok(out)
        }
        "page.waitForFileChooser" => {
            let timeout_ms = parse_timeout_ms(opts, 8_000);
            let ev = backend.wait_for_file_chooser(timeout_ms).await?;
            Ok(PageExecOutput::ok(
                serde_json::to_value(&ev).unwrap_or(Value::Null),
            ))
        }
        "page.setFileChooserFiles" => {
            let backend_node_id = params
                .get("backendNodeId")
                .and_then(Value::as_i64)
                .ok_or_else(|| {
                    BotBrowserError::ScriptValidation("missing backendNodeId".to_string())
                })?;
            let raw_paths = parse_string_array(params.get("paths"))?;
            let verified = resolve_sandboxed_upload_paths(sandbox, &raw_paths)?;
            let res = backend
                .set_file_chooser_files(backend_node_id, &verified)
                .await?;
            Ok(PageExecOutput::ok(
                serde_json::to_value(&res).unwrap_or(Value::Null),
            ))
        }
        "page.acceptDialog" => {
            let prompt = params.get("promptText").and_then(Value::as_str);
            let res = backend.handle_js_dialog(true, prompt).await?;
            let mut out = PageExecOutput::ok(serde_json::to_value(&res).unwrap_or(Value::Null));
            out.recorded_action = Some(RecordedActionKind::HandleDialog {
                accept: true,
                prompt_text: prompt.map(ToString::to_string),
            });
            Ok(out)
        }
        "page.dismissDialog" => {
            let res = backend.handle_js_dialog(false, None).await?;
            let mut out = PageExecOutput::ok(serde_json::to_value(&res).unwrap_or(Value::Null));
            out.recorded_action = Some(RecordedActionKind::HandleDialog {
                accept: false,
                prompt_text: None,
            });
            Ok(out)
        }
        "page.waitForSelector" => {
            let locator = parse_js_target_locator(params.get("target"))?;
            let timeout_ms = parse_timeout_ms(opts, 8_000);
            let state = parse_wait_state(opts.get("state").and_then(Value::as_str))?;
            let res = if state == WaitElementState::Visible {
                backend.wait_for_locator(&locator, timeout_ms).await?
            } else {
                backend
                    .wait_for_locator_state(&locator, state, timeout_ms)
                    .await?
            };
            let mut out = PageExecOutput::ok(serde_json::to_value(&res).unwrap_or(Value::Null));
            out.cursor_x = res.x;
            out.cursor_y = res.y;
            out.recorded_action = Some(RecordedActionKind::WaitFor {
                locator,
                timeout_ms,
            });
            Ok(out)
        }
        "page.waitForURL" => {
            let pattern = req_str(params, "pattern")?;
            let timeout_ms = parse_timeout_ms(opts, 8_000);
            let matched = backend.wait_for_url_match(pattern, timeout_ms).await?;
            let mut out = PageExecOutput::ok(Value::String(matched.clone()));
            out.url = Some(matched);
            out.recorded_action = Some(RecordedActionKind::WaitForUrl {
                pattern: pattern.to_string(),
                timeout_ms: Some(timeout_ms),
            });
            Ok(out)
        }
        "page.waitForFunction" => {
            let expr = req_str(params, "expression")?;
            let timeout_ms = parse_timeout_ms(opts, 8_000);
            let polling_ms = opts
                .get("polling")
                .or_else(|| opts.get("pollingMs"))
                .and_then(Value::as_u64)
                .unwrap_or(100)
                .clamp(25, 2_000);
            let eval_res = backend
                .wait_for_function(expr, timeout_ms, polling_ms)
                .await?;
            Ok(PageExecOutput::ok(eval_res.value))
        }
        "page.waitForLoadState" => {
            let load_state = params
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("load");
            wait_for_load_state_impl(backend, guard, load_state, opts).await?;
            Ok(PageExecOutput::ok(json!({ "ok": true, "state": load_state })))
        }
        "page.waitForEvent" => {
            let event = req_str(params, "event")?.trim().to_ascii_lowercase();
            let timeout_ms = parse_timeout_ms(opts, 8_000);
            match event.as_str() {
                "popup" => {
                    let pop = backend.wait_for_popup(timeout_ms).await?;
                    let registered = match host {
                        DispatchHost::Owned(h) => h
                            .register_popup_page(space_id, page_label, &pop)
                            .await
                            .ok()
                            .flatten(),
                        DispatchHost::Borrowed { .. } => None,
                    };
                    let val = if let Some(tab) = registered {
                        json!({
                            "spaceId": space_id,
                            "label": tab.label,
                            "targetId": tab.target_id,
                            "url": pop.url,
                            "title": pop.title,
                            "openedBy": "agent",
                        })
                    } else {
                        serde_json::to_value(&pop).unwrap_or(Value::Null)
                    };
                    Ok(PageExecOutput::ok(val))
                }
                "download" => {
                    let rec = backend.wait_for_download(timeout_ms).await?;
                    Ok(PageExecOutput::ok(
                        serde_json::to_value(&rec).unwrap_or(Value::Null),
                    ))
                }
                other => Err(BotBrowserError::ScriptValidation(format!(
                    "unsupported waitForEvent event '{other}'; expected 'popup' or 'download'"
                ))),
            }
        }
        "page.evaluate" => {
            let expr = req_str(params, "expression")?;
            let res = backend.evaluate_readonly_isolated(expr).await?;
            let mut out = PageExecOutput::ok(res.value.clone());
            out.receipt_value = Some(res.value);
            Ok(out)
        }
        "page.fetch" => {
            let url = req_str(params, "url")?;
            let method_str = opts
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("GET");
            let mut headers = HashMap::new();
            if let Some(obj) = opts.get("headers").and_then(Value::as_object) {
                for (k, v) in obj {
                    if let Some(s) = v.as_str() {
                        headers.insert(k.clone(), s.to_string());
                    }
                }
            }
            let body = opts.get("body").and_then(Value::as_str);
            let resp = backend.page_fetch(url, method_str, &headers, body).await?;
            let val = serde_json::to_value(&resp).unwrap_or(Value::Null);
            let mut out = PageExecOutput::ok(val.clone());
            out.receipt_value = Some(val);
            out.detail = Some(format!("status={}", resp.status));
            Ok(out)
        }
        _ => execute_input_device_rpc(backend, method, params, opts).await,
    }
}

async fn execute_input_device_rpc(
    backend: &dyn BrowserSessionBackend,
    method: &str,
    params: &Value,
    opts: &Value,
) -> Result<PageExecOutput, BotBrowserError> {
    match method {
        "page.mouse.click" => {
            let x = params.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let y = params.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            let click_opts = parse_click_options(opts);
            let res = backend.click_coords_with_options(x, y, &click_opts).await?;
            let mut out = PageExecOutput::ok(serde_json::to_value(&res).unwrap_or(Value::Null));
            out.cursor_x = Some(x);
            out.cursor_y = Some(y);
            Ok(out)
        }
        "page.mouse.move" => {
            let x = params.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let y = params.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            let steps = opts
                .get("steps")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .clamp(1, 50) as u32;
            let res = backend.mouse_move_steps(x, y, steps).await?;
            let mut out = PageExecOutput::ok(serde_json::to_value(&res).unwrap_or(Value::Null));
            out.cursor_x = Some(x);
            out.cursor_y = Some(y);
            Ok(out)
        }
        "page.mouse.down" => {
            let x = params.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let y = params.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            let click_opts = parse_click_options(opts);
            let res = backend
                .mouse_down(x, y, click_opts.button, click_opts.click_count)
                .await?;
            Ok(PageExecOutput::ok(
                serde_json::to_value(&res).unwrap_or(Value::Null),
            ))
        }
        "page.mouse.up" => {
            let x = params.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let y = params.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            let click_opts = parse_click_options(opts);
            let res = backend
                .mouse_up(x, y, click_opts.button, click_opts.click_count)
                .await?;
            Ok(PageExecOutput::ok(
                serde_json::to_value(&res).unwrap_or(Value::Null),
            ))
        }
        "page.mouse.wheel" => {
            let x = params.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let y = params.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            let dx = params.get("dx").and_then(Value::as_f64).unwrap_or(0.0);
            let dy = params.get("dy").and_then(Value::as_f64).unwrap_or(0.0);
            let res = backend.mouse_wheel_at(x, y, dx, dy).await?;
            Ok(PageExecOutput::ok(
                serde_json::to_value(&res).unwrap_or(Value::Null),
            ))
        }
        "page.keyboard.down" => {
            let key = req_str(params, "key")?;
            let res = backend.keyboard_down(key).await?;
            Ok(PageExecOutput::ok(
                serde_json::to_value(&res).unwrap_or(Value::Null),
            ))
        }
        "page.keyboard.up" => {
            let key = req_str(params, "key")?;
            let res = backend.keyboard_up(key).await?;
            Ok(PageExecOutput::ok(
                serde_json::to_value(&res).unwrap_or(Value::Null),
            ))
        }
        "page.keyboard.press" => {
            let chord = req_str(params, "chord")?;
            let (key, modifiers) = split_chord_key_and_modifiers(chord);
            let mod_mask = parse_modifier_names(&modifiers)?;
            let res = backend.press_key_with_options(&key, None, mod_mask).await?;
            Ok(PageExecOutput::ok(
                serde_json::to_value(&res).unwrap_or(Value::Null),
            ))
        }
        "page.keyboard.type" => {
            let text = params.get("text").and_then(Value::as_str).unwrap_or("");
            let delay_ms = opts
                .get("delay")
                .or_else(|| opts.get("delayMs"))
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .min(250);
            let res = backend.keyboard_type(text, delay_ms).await?;
            Ok(PageExecOutput::ok(
                serde_json::to_value(&res).unwrap_or(Value::Null),
            ))
        }
        "page.keyboard.insertText" => {
            let text = params.get("text").and_then(Value::as_str).unwrap_or("");
            let res = backend.keyboard_type(text, 0).await?;
            Ok(PageExecOutput::ok(
                serde_json::to_value(&res).unwrap_or(Value::Null),
            ))
        }
        other => Err(BotBrowserError::Unsupported(format!(
            "unsupported browser_code RPC method '{other}'"
        ))),
    }
}

async fn wait_for_load_state_impl(
    backend: &dyn BrowserSessionBackend,
    guard: &dyn BrowserRunGuard,
    load_state: &str,
    opts: &Value,
) -> Result<(), BotBrowserError> {
    let timeout_ms = parse_timeout_ms(opts, 8_000);
    let normalized = load_state.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "networkidle" | "network_idle" => {
            let idle_ms = opts
                .get("idleMs")
                .or_else(|| opts.get("idle_ms"))
                .and_then(Value::as_u64)
                .unwrap_or(500)
                .clamp(100, 10_000);
            let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
            let mut quiet_since: Option<Instant> = None;
            loop {
                if guard.is_cancelled().await {
                    return Err(BotBrowserError::ControlCancelled(
                        "cancelled during waitForLoadState(networkidle)".to_string(),
                    ));
                }
                if backend.inflight_network_count() == 0 {
                    let qs = *quiet_since.get_or_insert_with(Instant::now);
                    if qs.elapsed() >= Duration::from_millis(idle_ms) {
                        return Ok(());
                    }
                } else {
                    quiet_since = None;
                }
                if tokio::time::Instant::now() >= deadline {
                    return Err(BotBrowserError::Cdp(format!(
                        "timed out after {timeout_ms}ms waiting for networkidle"
                    )));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        "domcontentloaded" => {
            let expr = "document.readyState === 'interactive' || document.readyState === 'complete'";
            let _ = backend.wait_for_function(expr, timeout_ms, 60).await?;
            Ok(())
        }
        "commit" => Ok(()),
        _ => {
            let expr = "document.readyState === 'complete'";
            let _ = backend.wait_for_function(expr, timeout_ms, 60).await?;
            Ok(())
        }
    }
}
