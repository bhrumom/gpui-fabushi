//! Thin WebAssembly C-ABI adapter over `fabushi_miniapp`.
//!
//! All business logic, state transitions, sutras, country coordinates, achievements,
//! 2D/3D globe spherical projection, Zen Buddha/incense/smoke geometry, `fabushi.host.v1`
//! AI tool handlers, slash commands, and L1 declarative UI projections live in Rust.

mod bridge_v1;
mod effects;
mod globe;

use crate::bridge_v1::{
    export_storage_state, export_ui_schema, handle_slash_command, hydrate_storage_state,
    invoke_tool, list_flagship_tools_json, OfflineStorageSnapshot, SlashCommandRequest,
    ToolInvocationRequest, UiSchemaRequest,
};
use crate::effects::{decode_http_payload, translate_effect, WasmEffect};
use crate::globe::{compute_globe_slices, GLOBE_COLS, GLOBE_ROWS};
use fabushi_miniapp::scene_math::CanvasDrawCmd;
use fabushi_miniapp::state::{
    DispatchResult, FabushiClientState, HttpResponsePayload, UiCommand, ViewModelSnapshot,
};
use serde::Serialize;
use std::alloc::{alloc, dealloc, Layout};
use std::cell::RefCell;

#[derive(Serialize)]
struct WasmDispatchEnvelope {
    ui_revision: u64,
    snapshot: ViewModelSnapshot,
    draw_commands: Vec<serde_json::Value>,
    effects: Vec<WasmEffect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

struct WasmRuntime {
    state: FabushiClientState,
    last_now_ms: f64,
    ui_revision: u64,
    last_result_len: usize,
    globe_slices: Vec<f32>,
    last_transferring: bool,
    last_country: String,
    last_toast: Option<String>,
}

impl WasmRuntime {
    fn new() -> Self {
        Self {
            state: FabushiClientState::new(0.0),
            last_now_ms: 0.0,
            ui_revision: 1,
            last_result_len: 0,
            globe_slices: Vec::with_capacity(GLOBE_COLS * GLOBE_ROWS * 8),
            last_transferring: false,
            last_country: String::new(),
            last_toast: None,
        }
    }
}

thread_local! {
    static RUNTIME: RefCell<WasmRuntime> = RefCell::new(WasmRuntime::new());
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_alloc(size: usize) -> *mut u8 {
    let layout = match Layout::from_size_align(size.max(1), 1) {
        Ok(l) => l,
        Err(_) => return std::ptr::null_mut(),
    };
    unsafe { alloc(layout) }
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_dealloc(ptr: *mut u8, size: usize) {
    if ptr.is_null() {
        return;
    }
    if let Ok(layout) = Layout::from_size_align(size.max(1), 1) {
        unsafe { dealloc(ptr, layout) };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_result_len() -> usize {
    RUNTIME.with(|rt| rt.borrow().last_result_len)
}

#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_globe_slices_ptr() -> *const f32 {
    RUNTIME.with(|rt| rt.borrow().globe_slices.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_globe_slices_len() -> usize {
    RUNTIME.with(|rt| rt.borrow().globe_slices.len())
}

fn read_utf8<'a>(ptr: *const u8, len: usize) -> Result<&'a str, String> {
    if ptr.is_null() || len == 0 {
        return Err("empty input buffer".to_string());
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    std::str::from_utf8(slice).map_err(|e| format!("invalid utf-8: {e}"))
}

fn alloc_result_string(rt: &mut WasmRuntime, json_str: &str) -> *mut u8 {
    let bytes = json_str.as_bytes();
    let ptr = wasm_alloc(bytes.len());
    if ptr.is_null() {
        rt.last_result_len = 0;
        return std::ptr::null_mut();
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
    }
    rt.last_result_len = bytes.len();
    ptr
}

fn alloc_json_value(rt: &mut WasmRuntime, val: &serde_json::Value) -> *mut u8 {
    let json = serde_json::to_string(val)
        .unwrap_or_else(|e| format!(r#"{{"ok":false,"error":"serialize error: {e}"}}"#));
    alloc_result_string(rt, &json)
}

fn sanitize_pos(v: f64, fallback: f64) -> f64 {
    if v.is_finite() && v > 0.0 {
        v
    } else {
        fallback
    }
}

fn sanitize_nonneg(v: f64, fallback: f64) -> f64 {
    if v.is_finite() && v >= 0.0 {
        v
    } else {
        fallback
    }
}

fn serialize_result(
    rt: &mut WasmRuntime,
    res: DispatchResult,
    bump_revision: bool,
    error: Option<String>,
) -> *mut u8 {
    let should_bump = bump_revision
        || !res.effects.is_empty()
        || res.snapshot.is_transferring != rt.last_transferring
        || (res.snapshot.is_transferring
            && res.snapshot.current_sending_country != rt.last_country)
        || res.snapshot.toast_message != rt.last_toast;

    if should_bump {
        rt.ui_revision = rt.ui_revision.wrapping_add(1);
    }
    rt.last_transferring = res.snapshot.is_transferring;
    rt.last_country = res.snapshot.current_sending_country.clone();
    rt.last_toast = res.snapshot.toast_message.clone();

    rt.globe_slices.clear();
    let mut draw_commands = Vec::with_capacity(res.draw_commands.len());
    for cmd in res.draw_commands {
        let mut val = serde_json::to_value(&cmd).unwrap_or(serde_json::Value::Null);
        if let CanvasDrawCmd::DrawGlobeTextureSphere {
            cx,
            cy,
            radius,
            rotation_lon_deg,
            tilt_lat_deg,
            ..
        } = &cmd
        {
            let slice_count = compute_globe_slices(
                *cx,
                *cy,
                *radius,
                *rotation_lon_deg,
                *tilt_lat_deg,
                &mut rt.globe_slices,
            );
            if let Some(obj) = val.as_object_mut() {
                obj.insert("slice_count".to_string(), serde_json::json!(slice_count));
            }
        }
        draw_commands.push(val);
    }

    let effects: Vec<WasmEffect> = res.effects.into_iter().map(translate_effect).collect();
    let envelope = WasmDispatchEnvelope {
        ui_revision: rt.ui_revision,
        snapshot: res.snapshot,
        draw_commands,
        effects,
        error,
    };

    let json = serde_json::to_string(&envelope)
        .unwrap_or_else(|e| format!(r#"{{"ui_revision":0,"error":"serialize error: {e}"}}"#));
    alloc_result_string(rt, &json)
}

fn current_tick(rt: &mut WasmRuntime) -> DispatchResult {
    let (now, w, h) = (
        rt.last_now_ms,
        rt.state.last_viewport_w,
        rt.state.last_viewport_h,
    );
    rt.state.tick(0.0, now, w, h)
}

#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_init(
    now_ms: f64,
    tz_offset_minutes: i32,
    width: f64,
    height: f64,
) -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        let safe_now = sanitize_nonneg(now_ms, 0.0);
        let safe_w = sanitize_pos(width, 420.0);
        let safe_h = sanitize_pos(height, 780.0);
        rt.state = FabushiClientState::new(safe_now);
        rt.state.tz_offset_minutes = tz_offset_minutes;
        rt.state.last_viewport_w = safe_w;
        rt.state.last_viewport_h = safe_h;
        rt.last_now_ms = safe_now;
        let res = rt.state.dispatch(UiCommand::InitBootstrap);
        serialize_result(&mut rt, res, true, None)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_set_initial_tab(ptr: *const u8, len: usize) -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        if let Ok(tab) = read_utf8(ptr, len) {
            rt.state.set_initial_tab_from_query(tab);
        }
        let res = current_tick(&mut rt);
        serialize_result(&mut rt, res, true, None)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_tick(
    dt_ms: f64,
    now_ms: f64,
    width: f64,
    height: f64,
) -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        let safe_now = sanitize_nonneg(now_ms, rt.last_now_ms + 33.0);
        let safe_dt = if dt_ms.is_finite() && dt_ms >= 0.0 {
            dt_ms.min(250.0)
        } else {
            (safe_now - rt.last_now_ms).clamp(0.0, 250.0)
        };
        rt.last_now_ms = safe_now;
        let safe_w = sanitize_pos(width, rt.state.last_viewport_w);
        let safe_h = sanitize_pos(height, rt.state.last_viewport_h);
        let res = rt.state.tick(safe_dt, safe_now, safe_w, safe_h);
        serialize_result(&mut rt, res, false, None)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_dispatch(ptr: *const u8, len: usize) -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        match read_utf8(ptr, len) {
            Ok(raw) => match serde_json::from_str::<UiCommand>(raw) {
                Ok(cmd) => {
                    let bump = !matches!(cmd, UiCommand::SetComposerText { .. });
                    let res = rt.state.dispatch(cmd);
                    serialize_result(&mut rt, res, bump, None)
                }
                Err(err) => {
                    let res = current_tick(&mut rt);
                    serialize_result(
                        &mut rt,
                        res,
                        false,
                        Some(format!("invalid UiCommand JSON: {err}")),
                    )
                }
            },
            Err(err) => {
                let res = current_tick(&mut rt);
                serialize_result(&mut rt, res, false, Some(err))
            }
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_apply_http(ptr: *const u8, len: usize) -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        match read_utf8(ptr, len) {
            Ok(raw) => match decode_http_payload(raw) {
                Ok(payload) => {
                    let res = rt.state.apply_http_effect(payload);
                    serialize_result(&mut rt, res, true, None)
                }
                Err(err) => {
                    let res = rt.state.apply_http_effect(HttpResponsePayload::Error {
                        message: err.clone(),
                    });
                    serialize_result(&mut rt, res, true, Some(err))
                }
            },
            Err(err) => {
                let res = current_tick(&mut rt);
                serialize_result(&mut rt, res, false, Some(err))
            }
        }
    })
}

/// Lists declared flagship AI/WebMCP tools (`fabushi.host.v1`).
#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_list_tools() -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        let val = list_flagship_tools_json();
        alloc_json_value(&mut rt, &val)
    })
}

/// Executes a `fabushi.host.v1` / WebMCP tool directly inside WASM (`dedicate_merit`,
/// `select_country`, `open_zen_room`, `get_offering_summary`, plus legacy `fabushi_*` tools).
#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_invoke_tool(ptr: *const u8, len: usize) -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        let out = match read_utf8(ptr, len)
            .and_then(|s| serde_json::from_str::<ToolInvocationRequest>(s).map_err(|e| e.to_string()))
            .and_then(|req| invoke_tool(&mut rt.state, req))
        {
            Ok(result) => {
                rt.ui_revision = rt.ui_revision.wrapping_add(1);
                serde_json::json!({ "ok": true, "result": result })
            }
            Err(err) => serde_json::json!({ "ok": false, "error": err }),
        };
        alloc_json_value(&mut rt, &out)
    })
}

/// Executes flagship slash commands (`/dharma`, `/zen`) offline in WASM and returns L1 UI cards.
#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_handle_slash(ptr: *const u8, len: usize) -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        let out = match read_utf8(ptr, len)
            .and_then(|s| serde_json::from_str::<SlashCommandRequest>(s).map_err(|e| e.to_string()))
            .and_then(|req| handle_slash_command(&mut rt.state, req))
        {
            Ok(result) => {
                rt.ui_revision = rt.ui_revision.wrapping_add(1);
                serde_json::json!({ "ok": true, "result": result })
            }
            Err(err) => serde_json::json!({ "ok": false, "error": err }),
        };
        alloc_json_value(&mut rt, &out)
    })
}

/// Projects current live state to an L1 Declarative `MiniAppUiSchema` (`message_card`,
/// `context_inspector`, or `full`).
#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_export_ui_schema(ptr: *const u8, len: usize) -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        let surface = if ptr.is_null() || len == 0 {
            String::new()
        } else {
            read_utf8(ptr, len)
                .ok()
                .and_then(|s| serde_json::from_str::<UiSchemaRequest>(s).ok())
                .map(|r| r.surface)
                .unwrap_or_default()
        };
        let vm = rt.state.snapshot();
        let schema = export_ui_schema(&vm, &surface);
        alloc_json_value(&mut rt, &schema)
    })
}

/// Exports durable offline user state for `fabushi.host.v1` `storage.local`/`storage.sync`.
#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_export_storage_state() -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        let snap = export_storage_state(&rt.state);
        let val = serde_json::to_value(&snap).unwrap_or(serde_json::Value::Null);
        alloc_json_value(&mut rt, &val)
    })
}

/// Hydrates runtime state from Local-First `storage.local` / `storage.sync` JSON snapshot.
#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_hydrate_storage_state(ptr: *const u8, len: usize) -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        match read_utf8(ptr, len).and_then(|s| {
            serde_json::from_str::<OfflineStorageSnapshot>(s)
                .map_err(|e| format!("invalid offline storage snapshot: {e}"))
        }) {
            Ok(snap) => {
                let res = hydrate_storage_state(&mut rt.state, snap);
                serialize_result(&mut rt, res, true, None)
            }
            Err(err) => {
                let res = current_tick(&mut rt);
                serialize_result(&mut rt, res, false, Some(err))
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe fn take_result(ptr: *mut u8) -> String {
        let len = fabushi_wasm_result_len();
        assert!(!ptr.is_null());
        assert!(len > 0);
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
        let s = std::str::from_utf8(bytes).expect("valid utf8").to_string();
        wasm_dealloc(ptr, len);
        s
    }

    fn call_str(func: extern "C" fn(*const u8, usize) -> *mut u8, payload: &str) -> serde_json::Value {
        let p = wasm_alloc(payload.len());
        unsafe { std::ptr::copy_nonoverlapping(payload.as_ptr(), p, payload.len()) };
        let out = func(p, payload.len());
        wasm_dealloc(p, payload.len());
        serde_json::from_str(&unsafe { take_result(out) }).expect("valid json")
    }

    #[test]
    fn c_abi_init_tick_dispatch_and_apply_http_work_end_to_end() {
        let init_ptr = fabushi_wasm_init(1_000_000.0, 480, 420.0, 780.0);
        let init_json = unsafe { take_result(init_ptr) };
        let init_val: serde_json::Value = serde_json::from_str(&init_json).unwrap();
        assert_eq!(init_val["snapshot"]["active_tab"], "home");
        assert!(fabushi_wasm_globe_slices_len() > 100);
        assert_eq!(
            init_val["effects"][0]["url"],
            "/api/v1/fabushi-miniapp/bootstrap"
        );

        let disp_val = call_str(fabushi_wasm_dispatch, r#"{"type":"activate_dharma_mode"}"#);
        assert_eq!(disp_val["snapshot"]["is_dharma_composer_mode"], true);

        let tick_ptr = fabushi_wasm_tick(33.0, 1_000_033.0, 420.0, 780.0);
        let tick_val: serde_json::Value =
            serde_json::from_str(&unsafe { take_result(tick_ptr) }).unwrap();
        assert!(tick_val["draw_commands"].as_array().unwrap().len() > 10);

        let apply_val = call_str(
            fabushi_wasm_apply_http,
            r#"{"response_type":"ai_chat_reply","payload":{"reply":"南无阿弥陀佛"}}"#,
        );
        assert_eq!(apply_val["snapshot"]["ai_messages"][0]["text"], "南无阿弥陀佛");
    }

    #[test]
    fn compute_globe_slices_handles_tilt_and_seam_wrapping() {
        let mut buf = Vec::new();
        let count = compute_globe_slices(210.0, 260.0, 140.0, 179.0, 12.0, &mut buf);
        assert!(count > 400);
        assert_eq!(buf.len(), count * 8);
        assert!(buf.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn tick_does_not_bump_ui_revision_on_progress_timer_or_steady_toast() {
        let init_ptr = fabushi_wasm_init(1_000.0, 480, 420.0, 780.0);
        let _ = unsafe { take_result(init_ptr) };

        call_str(fabushi_wasm_dispatch, r#"{"type":"activate_dharma_mode"}"#);
        call_str(
            fabushi_wasm_dispatch,
            r#"{"type":"select_dharma_sutra","title":"心经"}"#,
        );
        let started = call_str(fabushi_wasm_dispatch, r#"{"type":"submit_composer"}"#);
        let rev0 = started["ui_revision"].as_u64().unwrap();
        let t1: serde_json::Value = serde_json::from_str(&unsafe {
            take_result(fabushi_wasm_tick(250.0, 1_250.0, 420.0, 780.0))
        })
        .unwrap();
        assert_eq!(t1["ui_revision"].as_u64().unwrap(), rev0);

        let _ = call_str(
            fabushi_wasm_dispatch,
            r#"{"type":"select_tab","tab":"zen_room"}"#,
        );
        let locked = call_str(
            fabushi_wasm_dispatch,
            r#"{"type":"select_and_lock_practice","title":"金刚经"}"#,
        );
        let rev_toast = locked["ui_revision"].as_u64().unwrap();
        let _ = call_str(fabushi_wasm_dispatch, r#"{"type":"start_practice_session"}"#);
        let rev_sess = serde_json::from_str::<serde_json::Value>(&unsafe {
            take_result(fabushi_wasm_tick(33.0, 1_283.0, 420.0, 780.0))
        })
        .unwrap()["ui_revision"]
            .as_u64()
            .unwrap();
        assert!(rev_sess >= rev_toast);

        for now in [2_500.0, 2_750.0, 3_000.0, 3_250.0] {
            let t: serde_json::Value = serde_json::from_str(&unsafe {
                take_result(fabushi_wasm_tick(250.0, now, 420.0, 780.0))
            })
            .unwrap();
            assert_eq!(t["ui_revision"], rev_sess);
            if now == 3_250.0 {
                assert_eq!(t["snapshot"]["session_elapsed_secs"], 1);
            }
        }
    }

    #[test]
    fn host_v1_tools_slash_commands_ui_schema_and_offline_storage_roundtrip() {
        let init_ptr = fabushi_wasm_init(5_000.0, 480, 420.0, 780.0);
        let _ = unsafe { take_result(init_ptr) };

        let tools_val: serde_json::Value =
            serde_json::from_str(&unsafe { take_result(fabushi_wasm_list_tools()) }).unwrap();
        let tool_names: Vec<&str> = tools_val["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(tool_names.contains(&"dedicate_merit"));
        assert!(tool_names.contains(&"select_country"));
        assert!(tool_names.contains(&"open_zen_room"));
        assert!(tool_names.contains(&"get_offering_summary"));

        let sel = call_str(
            fabushi_wasm_invoke_tool,
            r#"{"tool":"select_country","args":{"countryCode":"JP"}}"#,
        );
        assert_eq!(sel["ok"], true);
        assert_eq!(sel["result"]["selectedCode"], "JP");

        let ded = call_str(
            fabushi_wasm_invoke_tool,
            r#"{"tool":"dedicate_merit","args":{"sutra":"金刚经","targetCountry":"JP"}}"#,
        );
        assert_eq!(ded["ok"], true);
        assert_eq!(ded["result"]["dispatched"], true);
        assert_eq!(ded["result"]["sutra"], "金刚经");

        let zen = call_str(
            fabushi_wasm_handle_slash,
            r#"{"command":"/zen","args":"count 7"}"#,
        );
        assert_eq!(zen["ok"], true);
        assert_eq!(zen["result"]["result"]["chantCount"], 7);
        assert_eq!(zen["result"]["contextInspector"]["title"], "今日法布施与共修统计");

        let card = call_str(
            fabushi_wasm_export_ui_schema,
            r#"{"surface":"message_card"}"#,
        );
        assert_eq!(card["title"], "🪷 全球法布施功德回向卡");

        let exported = unsafe { take_result(fabushi_wasm_export_storage_state()) };
        let hydrated = call_str(fabushi_wasm_hydrate_storage_state, &exported);
        assert_eq!(hydrated["error"], serde_json::Value::Null);
        assert_eq!(hydrated["snapshot"]["country_list"][0], "JP");
    }
}
