#![forbid(unsafe_code)]

//! Portable WASM ABI helpers and zero-unsafe router for `.fapp` `logic/plugin.wasm` modules.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bridge::HostEvent;
use crate::host_ffi::{
    HOST_ERR_BUFFER_TOO_SMALL, HOST_ERR_INVALID_ARGS, HOST_ERR_IO_OR_INTERNAL,
    HOST_ERR_LIMIT_EXCEEDED, HOST_ERR_NOT_FOUND, HOST_ERR_PERMISSION_DENIED,
    HOST_ERR_QUOTA_EXCEEDED, STORAGE_NS_LOCAL, STORAGE_NS_SYNC, call_emit_event, call_file_meta,
    call_file_read, call_storage_delete, call_storage_get, call_storage_set,
};
#[cfg(not(target_arch = "wasm32"))]
pub use crate::host_ffi::native_mock::{MockHostContext, MockHostFile};
use crate::ui::UiSchema;

/// Canonical error code returned when a headless WASM tool requires live WebMCP UI.
pub const REQUIRES_UI_CODE: &str = "REQUIRES_UI";
/// Error-string prefix recognized by [`WasmAppRouter`] to emit a structured `REQUIRES_UI` envelope.
pub const REQUIRES_UI_ERR_PREFIX: &str = "REQUIRES_UI:";

/// Formats a `FabushiWasmApp::handle_tool` error string that signals [`WasmAppRouter`]
/// to emit `{"ok": false, "requiresUi": true, "code": "REQUIRES_UI", ...}`.
pub fn requires_ui_error(reason: impl AsRef<str>) -> String {
    format!("{REQUIRES_UI_ERR_PREFIX}{}", reason.as_ref().trim())
}

/// Builds a canonical `REQUIRES_UI` JSON response envelope directly.
pub fn requires_ui_envelope(app_id: &str, tool: &str, reason: &str) -> Value {
    json!({
        "ok": false,
        "appId": app_id,
        "requiresUi": true,
        "code": REQUIRES_UI_CODE,
        "tool": tool,
        "error": reason,
    })
}

/// Shared host storage namespace passed to `fabushi_host::storage_*` imports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostStorageNamespace {
    /// App-local SQLite namespace (`ns = 0`, 64 KiB/value).
    Local,
    /// Cross-device synced SQLite namespace (`ns = 1`, 4 KiB/value).
    Sync,
}

impl HostStorageNamespace {
    pub const fn as_raw(self) -> i32 {
        match self {
            Self::Local => STORAGE_NS_LOCAL,
            Self::Sync => STORAGE_NS_SYNC,
        }
    }
}

/// Typed error codes returned by `fabushi_host` WASM imports (`-1..-7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostImportError {
    InvalidArgs,
    NotFound,
    PermissionDenied,
    BufferTooSmall,
    QuotaExceeded,
    IoOrInternal,
    LimitExceeded,
    Unknown(i32),
}

impl HostImportError {
    pub const fn from_code(code: i32) -> Self {
        match code {
            HOST_ERR_INVALID_ARGS => Self::InvalidArgs,
            HOST_ERR_NOT_FOUND => Self::NotFound,
            HOST_ERR_PERMISSION_DENIED => Self::PermissionDenied,
            HOST_ERR_BUFFER_TOO_SMALL => Self::BufferTooSmall,
            HOST_ERR_QUOTA_EXCEEDED => Self::QuotaExceeded,
            HOST_ERR_IO_OR_INTERNAL => Self::IoOrInternal,
            HOST_ERR_LIMIT_EXCEEDED => Self::LimitExceeded,
            other => Self::Unknown(other),
        }
    }

    pub const fn code(self) -> i32 {
        match self {
            Self::InvalidArgs => HOST_ERR_INVALID_ARGS,
            Self::NotFound => HOST_ERR_NOT_FOUND,
            Self::PermissionDenied => HOST_ERR_PERMISSION_DENIED,
            Self::BufferTooSmall => HOST_ERR_BUFFER_TOO_SMALL,
            Self::QuotaExceeded => HOST_ERR_QUOTA_EXCEEDED,
            Self::IoOrInternal => HOST_ERR_IO_OR_INTERNAL,
            Self::LimitExceeded => HOST_ERR_LIMIT_EXCEEDED,
            Self::Unknown(c) => c,
        }
    }
}

impl fmt::Display for HostImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "fabushi_host error {:?} (code={})", self, self.code())
    }
}

impl std::error::Error for HostImportError {}

/// Metadata returned by `fabushi_host::file_meta(handle_id)` for zero-copy streaming file handles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostFileMeta {
    pub handle_id: i32,
    pub file_name: String,
    pub mime_type: String,
    pub size_bytes: u64,
    #[serde(default)]
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_preview: Option<String>,
}

/// Reads a UTF-8 value from the host-managed app storage namespace.
pub fn host_storage_get(
    ns: HostStorageNamespace,
    key: &str,
) -> Result<Option<String>, HostImportError> {
    call_storage_get(ns.as_raw(), key).map_err(HostImportError::from_code)
}

/// Writes a UTF-8 value into the host-managed app storage namespace.
pub fn host_storage_set(
    ns: HostStorageNamespace,
    key: &str,
    value: &str,
) -> Result<(), HostImportError> {
    call_storage_set(ns.as_raw(), key, value).map_err(HostImportError::from_code)
}

/// Deletes a key from the host-managed app storage namespace.
pub fn host_storage_delete(
    ns: HostStorageNamespace,
    key: &str,
) -> Result<(), HostImportError> {
    call_storage_delete(ns.as_raw(), key).map_err(HostImportError::from_code)
}

/// Reads authoritative file metadata for a host-leased streaming file handle (`_fabushi_files[].handle_id`).
pub fn host_file_meta(handle_id: i32) -> Result<HostFileMeta, HostImportError> {
    let raw = call_file_meta(handle_id).map_err(HostImportError::from_code)?;
    serde_json::from_str(&raw).map_err(|_| HostImportError::IoOrInternal)
}

/// Streams a chunk of bytes from a host-leased file handle starting at `offset` (up to 1 MiB/call).
pub fn host_file_read(
    handle_id: i32,
    offset: i64,
    buf: &mut [u8],
) -> Result<usize, HostImportError> {
    call_file_read(handle_id, offset, buf).map_err(HostImportError::from_code)
}

/// Emits a structured host event (e.g. `"state_invalidated"` or `"ai.state"`).
pub fn host_emit_event(kind: &str, payload: &Value) -> Result<(), HostImportError> {
    let serialized = serde_json::to_string(payload).map_err(|_| HostImportError::InvalidArgs)?;
    call_emit_event(kind, &serialized).map_err(HostImportError::from_code)
}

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

    /// Executes an AI / WebMCP tool call. Return `Err(requires_ui_error(...))` to trigger
    /// automatic fallback to the live WebMCP WebView surface.
    fn handle_tool(&mut self, call: WasmToolCall) -> Result<Value, String>;

    /// Executes a registered `/slash` command.
    fn handle_slash(&mut self, call: WasmSlashCall) -> Result<Value, String>;

    /// Renders an L1 Declarative UI projection (`"full"`, `"message_card"`, `"context_inspector"`).
    fn render_ui(&self, surface: &str) -> UiSchema;

    /// Reads a declared `miniapp://` resource URI headlessly.
    fn read_resource(&self, uri: &str) -> Result<Value, String> {
        Err(format!("unknown resource URI '{uri}'"))
    }

    /// Handles an inbound `fabushi.host.v1` host event (e.g. `host.themeChanged`, `host.stateInvalidated`).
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

    fn format_tool_outcome(&self, tool: &str, outcome: Result<Value, String>) -> Value {
        match outcome {
            Ok(result) => json!({ "ok": true, "appId": self.app.app_id(), "result": result }),
            Err(error) => {
                if let Some(reason) = error.strip_prefix(REQUIRES_UI_ERR_PREFIX) {
                    requires_ui_envelope(self.app.app_id(), tool, reason.trim())
                } else {
                    json!({ "ok": false, "appId": self.app.app_id(), "error": error })
                }
            }
        }
    }

    pub fn dispatch_tool_json(&mut self, raw_json: &str) -> String {
        let out = match serde_json::from_str::<WasmToolCall>(raw_json) {
            Ok(call) => {
                let tool_name = call.tool.clone();
                let res = self.app.handle_tool(call);
                self.format_tool_outcome(&tool_name, res)
            }
            Err(e) => json!({
                "ok": false,
                "appId": self.app.app_id(),
                "error": format!("invalid tool call JSON: {e}")
            }),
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
    /// `{"op": "ai_tool" | "read_resource" | "slash_command" | "render_ui" | "event" | "list_tools", ...}`.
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
                let call = WasmToolCall {
                    tool: tool.clone(),
                    args,
                };
                let res = self.app.handle_tool(call);
                self.format_tool_outcome(&tool, res).to_string()
            }
            "read_resource" | "resource" => {
                let uri = val
                    .get("uri")
                    .or_else(|| val.get("resource"))
                    .or_else(|| val.get("args").and_then(|a| a.get("uri")))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                match self.app.read_resource(uri) {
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
