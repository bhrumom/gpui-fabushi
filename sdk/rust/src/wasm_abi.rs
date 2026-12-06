#![forbid(unsafe_code)]

//! Portable WASM ABI helpers and zero-unsafe router for `.fapp` `logic/plugin.wasm` modules.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bridge::HostEvent;
use crate::ui::UiSchema;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmToolDescriptor {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmToolCall {
    pub tool: String,
    #[serde(default)]
    pub args: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmSlashCall {
    pub command: String,
    #[serde(default)]
    pub args: String,
}

/// Core trait implemented by third-party Rust `.fapp` plugins.
///
/// Works identically in unit tests, native hosts, and `wasm32-unknown-unknown` `cdylib` bundles.
pub trait FabushiWasmApp: Default {
    /// Canonical reverse-DNS app ID (e.g. `"com.example.zen-counter"`).
    fn app_id(&self) -> &'static str;

    /// Lists AI / WebMCP tools exposed by this app.
    fn list_tools(&self) -> Vec<WasmToolDescriptor>;

    /// Executes an AI / WebMCP tool call.
    fn handle_tool(&mut self, call: WasmToolCall) -> Result<Value, String>;

    /// Executes a registered `/slash` command.
    fn handle_slash(&mut self, call: WasmSlashCall) -> Result<Value, String>;

    /// Renders an L1 Declarative UI projection (`"full"`, `"message_card"`, `"context_inspector"`).
    fn render_ui(&self, surface: &str) -> UiSchema;

    /// Handles an inbound `fabushi.host.v1` host event (e.g. `host.themeChanged`, `host.syncUpdated`).
    fn on_host_event(&mut self, _event: HostEvent) -> Result<Value, String> {
        Ok(json!({ "acknowledged": true }))
    }
}

/// Zero-unsafe JSON dispatcher wrapping any [`FabushiWasmApp`].
///
/// Used both inside `cdylib` WASM exports and directly in host/SDK integration tests.
pub struct WasmAppRouter<A: FabushiWasmApp> {
    app: A,
}

impl<A: FabushiWasmApp> Default for WasmAppRouter<A> {
    fn default() -> Self {
        Self::new(A::default())
    }
}

impl<A: FabushiWasmApp> WasmAppRouter<A> {
    pub fn new(app: A) -> Self {
        Self { app }
    }

    pub fn app(&self) -> &A {
        &self.app
    }

    pub fn app_mut(&mut self) -> &mut A {
        &mut self.app
    }

    pub fn dispatch_tool_json(&mut self, raw_json: &str) -> String {
        let out = match serde_json::from_str::<WasmToolCall>(raw_json)
            .map_err(|e| format!("invalid tool call JSON: {e}"))
            .and_then(|call| self.app.handle_tool(call))
        {
            Ok(result) => json!({ "ok": true, "appId": self.app.app_id(), "result": result }),
            Err(error) => json!({ "ok": false, "appId": self.app.app_id(), "error": error }),
        };
        serde_json::to_string(&out).unwrap_or_else(|e| format!(r#"{{"ok":false,"error":"{e}"}}"#))
    }

    pub fn dispatch_slash_json(&mut self, raw_json: &str) -> String {
        let out = match serde_json::from_str::<WasmSlashCall>(raw_json)
            .map_err(|e| format!("invalid slash call JSON: {e}"))
            .and_then(|call| self.app.handle_slash(call))
        {
            Ok(result) => json!({ "ok": true, "appId": self.app.app_id(), "result": result }),
            Err(error) => json!({ "ok": false, "appId": self.app.app_id(), "error": error }),
        };
        serde_json::to_string(&out).unwrap_or_else(|e| format!(r#"{{"ok":false,"error":"{e}"}}"#))
    }

    pub fn export_ui_json(&self, surface: &str) -> String {
        let schema = self.app.render_ui(surface);
        serde_json::to_string(&schema).unwrap_or_else(|e| format!(r#"{{"error":"{e}"}}"#))
    }

    pub fn list_tools_json(&self) -> String {
        let out = json!({
            "appId": self.app.app_id(),
            "tools": self.app.list_tools(),
        });
        serde_json::to_string(&out).unwrap_or_else(|e| format!(r#"{{"error":"{e}"}}"#))
    }

    pub fn dispatch_event_json(&mut self, raw_json: &str) -> String {
        let out = match serde_json::from_str::<HostEvent>(raw_json)
            .map_err(|e| format!("invalid host event JSON: {e}"))
            .and_then(|ev| self.app.on_host_event(ev))
        {
            Ok(result) => json!({ "ok": true, "result": result }),
            Err(error) => json!({ "ok": false, "error": error }),
        };
        serde_json::to_string(&out).unwrap_or_else(|e| format!(r#"{{"ok":false,"error":"{e}"}}"#))
    }

    /// Unified Contract `#6` `fabushi_app_invoke` dispatcher routing
    /// `{"op": "ai_tool" | "slash_command" | "render_ui" | "event" | "list_tools", ...}`.
    pub fn dispatch_invoke_json(&mut self, raw_json: &str) -> String {
        let val: Value = match serde_json::from_str(raw_json) {
            Ok(v) => v,
            Err(e) => {
                return json!({ "ok": false, "appId": self.app.app_id(), "error": format!("invalid invoke JSON: {e}") }).to_string();
            }
        };
        let op = val
            .get("op")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match op.as_str() {
            "ai_tool" | "tool" => {
                let tool = val
                    .get("tool")
                    .or_else(|| val.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let args = val.get("args").or_else(|| val.get("params")).cloned().unwrap_or_else(|| json!({}));
                let call = WasmToolCall { tool, args };
                match self.app.handle_tool(call) {
                    Ok(result) => json!({ "ok": true, "appId": self.app.app_id(), "result": result }).to_string(),
                    Err(error) => json!({ "ok": false, "appId": self.app.app_id(), "error": error }).to_string(),
                }
            }
            "slash_command" | "slash" => {
                let command = val.get("command").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let args = val.get("args").and_then(|v| v.as_str()).unwrap_or("").to_string();
                match self.app.handle_slash(WasmSlashCall { command, args }) {
                    Ok(result) => json!({ "ok": true, "appId": self.app.app_id(), "result": result }).to_string(),
                    Err(error) => json!({ "ok": false, "appId": self.app.app_id(), "error": error }).to_string(),
                }
            }
            "render_ui" | "ui_schema" => {
                let surface = val.get("surface").and_then(|v| v.as_str()).unwrap_or("full");
                let schema = self.app.render_ui(surface);
                json!({ "ok": true, "appId": self.app.app_id(), "result": schema }).to_string()
            }
            "event" | "host_event" => {
                let ev = HostEvent::new(
                    val.get("event").and_then(|v| v.as_str()).unwrap_or(""),
                    val.get("payload").cloned().unwrap_or_else(|| json!({})),
                );
                match self.app.on_host_event(ev) {
                    Ok(result) => json!({ "ok": true, "appId": self.app.app_id(), "result": result }).to_string(),
                    Err(error) => json!({ "ok": false, "appId": self.app.app_id(), "error": error }).to_string(),
                }
            }
            "list_tools" => {
                json!({ "ok": true, "appId": self.app.app_id(), "result": { "tools": self.app.list_tools() } }).to_string()
            }
            other => {
                json!({ "ok": false, "appId": self.app.app_id(), "error": format!("unsupported invoke op '{other}'") }).to_string()
            }
        }
    }
}

/// Generates standard C-ABI exports for any [`FabushiWasmApp`] implementation:
/// - Contract `#6` canonical exports: `fabushi_app_alloc`, `fabushi_app_dealloc`,
///   `fabushi_app_result_len`, `fabushi_app_invoke`
/// - Flagship compatibility exports: `wasm_alloc`, `wasm_dealloc`, `fabushi_wasm_result_len`,
///   `fabushi_wasm_list_tools`, `fabushi_wasm_invoke_tool`, `fabushi_wasm_handle_slash`,
///   `fabushi_wasm_export_ui_schema`
#[macro_export]
macro_rules! export_fabushi_wasm_app {
    ($app_ty:ty) => {
        mod __fabushi_wasm_exports {
            use super::$app_ty;
            use $crate::wasm_abi::WasmAppRouter;
            use std::alloc::{Layout, alloc, dealloc};
            use std::cell::RefCell;

            struct Slot {
                router: WasmAppRouter<$app_ty>,
                last_len: usize,
            }

            thread_local! {
                static SLOT: RefCell<Slot> = RefCell::new(Slot {
                    router: WasmAppRouter::default(),
                    last_len: 0,
                });
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn wasm_alloc(size: usize) -> *mut u8 {
                match Layout::from_size_align(size.max(1), 1) {
                    Ok(layout) => unsafe { alloc(layout) },
                    Err(_) => std::ptr::null_mut(),
                }
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn fabushi_app_alloc(size: usize) -> *mut u8 {
                wasm_alloc(size)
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
            pub extern "C" fn fabushi_app_dealloc(ptr: *mut u8, size: usize) {
                wasm_dealloc(ptr, size)
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn fabushi_wasm_result_len() -> usize {
                SLOT.with(|s| s.borrow().last_len)
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn fabushi_app_result_len() -> usize {
                fabushi_wasm_result_len()
            }

            fn write_out(slot: &mut Slot, payload: &str) -> *mut u8 {
                let bytes = payload.as_bytes();
                let ptr = wasm_alloc(bytes.len());
                if ptr.is_null() {
                    slot.last_len = 0;
                    return std::ptr::null_mut();
                }
                unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len()) };
                slot.last_len = bytes.len();
                ptr
            }

            fn read_in<'a>(ptr: *const u8, len: usize) -> Result<&'a str, String> {
                if ptr.is_null() || len == 0 {
                    return Ok("");
                }
                let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
                std::str::from_utf8(slice).map_err(|e| format!("invalid utf-8: {e}"))
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn fabushi_app_invoke(ptr: *const u8, len: usize) -> *mut u8 {
                SLOT.with(|cell| {
                    let mut slot = cell.borrow_mut();
                    let out = match read_in(ptr, len) {
                        Ok(s) => slot.router.dispatch_invoke_json(s),
                        Err(e) => format!(r#"{{"ok":false,"error":"{e}"}}"#),
                    };
                    write_out(&mut slot, &out)
                })
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn fabushi_wasm_list_tools() -> *mut u8 {
                SLOT.with(|cell| {
                    let mut slot = cell.borrow_mut();
                    let json = slot.router.list_tools_json();
                    write_out(&mut slot, &json)
                })
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn fabushi_wasm_invoke_tool(ptr: *const u8, len: usize) -> *mut u8 {
                SLOT.with(|cell| {
                    let mut slot = cell.borrow_mut();
                    let out = match read_in(ptr, len) {
                        Ok(s) => slot.router.dispatch_tool_json(s),
                        Err(e) => format!(r#"{{"ok":false,"error":"{e}"}}"#),
                    };
                    write_out(&mut slot, &out)
                })
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn fabushi_wasm_handle_slash(ptr: *const u8, len: usize) -> *mut u8 {
                SLOT.with(|cell| {
                    let mut slot = cell.borrow_mut();
                    let out = match read_in(ptr, len) {
                        Ok(s) => slot.router.dispatch_slash_json(s),
                        Err(e) => format!(r#"{{"ok":false,"error":"{e}"}}"#),
                    };
                    write_out(&mut slot, &out)
                })
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn fabushi_wasm_export_ui_schema(ptr: *const u8, len: usize) -> *mut u8 {
                SLOT.with(|cell| {
                    let mut slot = cell.borrow_mut();
                    let surface = read_in(ptr, len).unwrap_or("full");
                    let out = slot.router.export_ui_json(surface);
                    write_out(&mut slot, &out)
                })
            }
        }
    };
}
