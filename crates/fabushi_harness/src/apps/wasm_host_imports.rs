//! Capability-fenced `"fabushi_host"` WASM host imports for headless `.fapp` execution:
//! - Scoped SQLite KV (`storage_get`, `storage_set`, `storage_delete`)
//! - Zero-copy streaming verified host file handles (`file_meta`, `file_read`)
//! - Bounded sanitized event emission (`emit_event`)
//!
//! Strictly `#![forbid(unsafe_code)]`: `file_read` writes directly from the already-opened
//! `std::fs::File` into WASM linear memory via `wasmi::Memory::data_and_store_mut` with
//! deterministic fuel metering and zero host-path exposure.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wasmi::{AsContext, AsContextMut, Caller, Error as WasmiError, Extern, Linker, Memory, Module, StoreLimits, TrapCode};

use super::sync_store::{AppStorageStore, StorageNamespace, SyncStoreError};
use super::wasm_runtime::WasmError;
use crate::miniapp::file_lease::StagedHostFile;
use crate::security::approval::sanitize_tool_arguments;
use crate::security::capability::CapabilityToken;

/// Canonical `fabushi_host` import status codes (non-negative = OK/byte count, negative = error).
pub const HOST_OK: i32 = 0;
pub const HOST_ERR_INVALID_ARGS: i32 = -1;
pub const HOST_ERR_NOT_FOUND: i32 = -2;
pub const HOST_ERR_PERMISSION_DENIED: i32 = -3;
pub const HOST_ERR_BUFFER_TOO_SMALL: i32 = -4;
pub const HOST_ERR_QUOTA_EXCEEDED: i32 = -5;
pub const HOST_ERR_IO_OR_INTERNAL: i32 = -6;
pub const HOST_ERR_LIMIT_EXCEEDED: i32 = -7;

/// Maximum bytes read per single `fabushi_host::file_read` call (1 MiB).
pub const MAX_HOST_FILE_READ_CHUNK_BYTES: usize = 1024 * 1024;
/// Maximum cumulative file bytes read across a single headless invocation (effectively unlimited;
/// per-call chunk size and WASM instruction fuel remain bounded).
pub const MAX_HOST_FILE_TOTAL_READ_BYTES: u64 = i64::MAX as u64;
/// Maximum events emitted by a guest in a single headless invocation.
pub const MAX_HOST_EMITTED_EVENTS: usize = 32;
/// Maximum byte length of an emitted event `kind` identifier.
pub const MAX_HOST_EVENT_KIND_BYTES: usize = 64;
/// Maximum byte length of a single emitted JSON event payload (64 KiB).
pub const MAX_HOST_EVENT_PAYLOAD_BYTES: usize = 64 * 1024;
/// Base fuel cost charged per host import call.
pub const HOST_CALL_BASE_FUEL: u64 = 50;
/// Maximum key length accepted on host storage imports.
const MAX_HOST_STORAGE_KEY_BYTES: usize = 128;
/// Maximum value length accepted on host storage imports (matches `storage.local` 64 KiB cap).
const MAX_HOST_STORAGE_VALUE_BYTES: usize = 65_536;
/// Threshold above which inline base64 is omitted from WASM `_fabushi_files` JSON (use `file_read`).
const WASM_INLINE_B64_KEEP_THRESHOLD_BYTES: u64 = 64 * 1024;

/// Exact set of host functions permitted under import module `"fabushi_host"`.
pub const ALLOWED_HEADLESS_HOST_IMPORTS: &[&str] = &[
    "storage_get",
    "storage_set",
    "storage_delete",
    "file_meta",
    "file_read",
    "emit_event",
];

/// Structured event emitted by a headless `.fapp` WASM instance via `fabushi_host::emit_event`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadlessWasmEmittedEvent {
    pub kind: String,
    pub payload: Value,
}

/// Per-invocation opaque file descriptor table mapping `handle_id: u32` (`1..=N`) to [`StagedHostFile`].
#[derive(Debug, Default)]
pub struct HostFileHandleTable {
    entries: BTreeMap<u32, StagedHostFile>,
}

impl HostFileHandleTable {
    /// Registers `staged_files` under deterministic per-invocation IDs `1..=N` and returns
    /// sanitized guest-facing `_fabushi_files` entries enriched with `handle_id`.
    pub fn from_staged_files(staged_files: Vec<StagedHostFile>) -> (Self, Vec<Value>) {
        let mut entries = BTreeMap::new();
        let mut guest_files = Vec::with_capacity(staged_files.len());
        for (idx, file) in staged_files.into_iter().enumerate() {
            let handle_id = (idx as u32).saturating_add(1);
            let att = file.attachment();
            let keep_inline =
                att.inline_content_available && att.size_bytes <= WASM_INLINE_B64_KEEP_THRESHOLD_BYTES;
            let entry_json = json!({
                "handle_id": handle_id,
                "file_name": att.file_name,
                "mime_type": att.mime_type,
                "size_bytes": att.size_bytes,
                "sha256": att.sha256,
                "encoding": if keep_inline { att.encoding.as_str() } else { "host_handle" },
                "content_base64": if keep_inline { att.content_base64.clone() } else { None },
                "text_preview": att.text_preview,
                "inline_content_available": keep_inline,
                "streaming_handle_available": true,
            });
            guest_files.push(entry_json);
            entries.insert(handle_id, file);
        }
        (Self { entries }, guest_files)
    }

    pub fn meta_json(&self, handle_id: u32) -> Option<Value> {
        self.entries
            .get(&handle_id)
            .map(|f| f.to_wasm_handle_meta_json(handle_id))
    }

    pub fn read_at(&mut self, handle_id: u32, offset: u64, dst: &mut [u8]) -> Result<usize, i32> {
        let Some(file) = self.entries.get_mut(&handle_id) else {
            return Err(HOST_ERR_NOT_FOUND);
        };
        file.read_at(offset, dst).map_err(|_| HOST_ERR_IO_OR_INTERNAL)
    }
}

/// Host-side per-invocation state stored inside `wasmi::Store<WasmHostState>`.
pub struct WasmHostState {
    pub app_id: String,
    pub storage: Arc<AppStorageStore>,
    pub cap_token: CapabilityToken,
    pub files: HostFileHandleTable,
    pub store_limits: StoreLimits,
    pub state_mutated: bool,
    pub mutated_keys: Vec<String>,
    pub emitted_events: Vec<HeadlessWasmEmittedEvent>,
    pub bytes_read_from_files: u64,
}

impl WasmHostState {
    fn record_mutated_key(&mut self, key: &str) {
        self.state_mutated = true;
        if !self.mutated_keys.iter().any(|k| k == key) {
            self.mutated_keys.push(key.to_string());
        }
    }
}

/// Categorized import rejection reason when checking headless WASM compatibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadlessImportRejection {
    /// Module imports browser-JS bindings (`wbg`, `__wbindgen_placeholder__`, `env`) -> fallback to WebMCP.
    BrowserJsGlue(Vec<String>),
    /// Module imports a disallowed host function or unknown namespace -> fail closed.
    Disallowed(String),
}

/// Verifies that every import of `module` is one of the 6 allowed `"fabushi_host"` functions.
pub fn verify_headless_imports(module: &Module) -> Result<(), HeadlessImportRejection> {
    let mut js_glue_imports = Vec::new();
    for import in module.imports() {
        let m = import.module();
        let n = import.name();
        if m == "fabushi_host" {
            if !ALLOWED_HEADLESS_HOST_IMPORTS.contains(&n) {
                return Err(HeadlessImportRejection::Disallowed(format!("{m}.{n}")));
            }
        } else if matches!(m, "wbg" | "__wbindgen_placeholder__" | "env") {
            js_glue_imports.push(format!("{m}.{n}"));
        } else {
            return Err(HeadlessImportRejection::Disallowed(format!("{m}.{n}")));
        }
    }
    if !js_glue_imports.is_empty() {
        return Err(HeadlessImportRejection::BrowserJsGlue(js_glue_imports));
    }
    Ok(())
}

/// Registers all 6 capability-fenced `"fabushi_host"` imports on `linker`.
pub fn link_fabushi_host_imports(linker: &mut Linker<WasmHostState>) -> Result<(), WasmError> {
    link_storage_imports(linker)?;
    link_file_imports(linker)?;
    link_event_import(linker)?;
    Ok(())
}

fn link_storage_imports(linker: &mut Linker<WasmHostState>) -> Result<(), WasmError> {
    linker
        .func_wrap(
            "fabushi_host",
            "storage_get",
            |mut caller: Caller<'_, WasmHostState>,
             ns: i32,
             key_ptr: i32,
             key_len: i32,
             out_ptr: i32,
             out_cap: i32|
             -> Result<i32, WasmiError> {
                charge_host_fuel(&mut caller, HOST_CALL_BASE_FUEL)?;
                let Some(namespace) = parse_namespace(ns) else {
                    return Ok(HOST_ERR_INVALID_ARGS);
                };
                if !caller.data().cap_token.is_toolset_allowed(namespace.as_str()) {
                    return Ok(HOST_ERR_PERMISSION_DENIED);
                }
                let Some(mem) = guest_memory(&caller) else {
                    return Ok(HOST_ERR_IO_OR_INTERNAL);
                };
                let Ok(key) = read_guest_utf8(&caller, mem, key_ptr, key_len, MAX_HOST_STORAGE_KEY_BYTES) else {
                    return Ok(HOST_ERR_INVALID_ARGS);
                };
                let app_id = caller.data().app_id.clone();
                let storage = Arc::clone(&caller.data().storage);
                let items = match storage.get_items(&app_id, namespace, &[key.clone()]) {
                    Ok(m) => m,
                    Err(SyncStoreError::InvalidKey { .. }) => return Ok(HOST_ERR_INVALID_ARGS),
                    Err(_) => return Ok(HOST_ERR_IO_OR_INTERNAL),
                };
                let Some(value) = items.get(&key) else {
                    return Ok(HOST_ERR_NOT_FOUND);
                };
                let bytes = value.as_bytes();
                charge_host_fuel(&mut caller, (bytes.len() as u64) / 256)?;
                Ok(write_or_probe_guest_buf(&mut caller, mem, out_ptr, out_cap, bytes))
            },
        )
        .map_err(linker_err)?;

    linker
        .func_wrap(
            "fabushi_host",
            "storage_set",
            |mut caller: Caller<'_, WasmHostState>,
             ns: i32,
             key_ptr: i32,
             key_len: i32,
             val_ptr: i32,
             val_len: i32|
             -> Result<i32, WasmiError> {
                charge_host_fuel(&mut caller, HOST_CALL_BASE_FUEL)?;
                let Some(namespace) = parse_namespace(ns) else {
                    return Ok(HOST_ERR_INVALID_ARGS);
                };
                if !caller.data().cap_token.is_toolset_allowed(namespace.as_str()) {
                    return Ok(HOST_ERR_PERMISSION_DENIED);
                }
                let Some(mem) = guest_memory(&caller) else {
                    return Ok(HOST_ERR_IO_OR_INTERNAL);
                };
                let Ok(key) = read_guest_utf8(&caller, mem, key_ptr, key_len, MAX_HOST_STORAGE_KEY_BYTES) else {
                    return Ok(HOST_ERR_INVALID_ARGS);
                };
                if val_ptr < 0 || val_len < 0 {
                    return Ok(HOST_ERR_INVALID_ARGS);
                }
                if (val_len as usize) > MAX_HOST_STORAGE_VALUE_BYTES {
                    return Ok(HOST_ERR_QUOTA_EXCEEDED);
                }
                let Ok(val) = read_guest_utf8(&caller, mem, val_ptr, val_len, MAX_HOST_STORAGE_VALUE_BYTES) else {
                    return Ok(HOST_ERR_INVALID_ARGS);
                };
                charge_host_fuel(&mut caller, (val.len() as u64) / 256)?;
                let app_id = caller.data().app_id.clone();
                let storage = Arc::clone(&caller.data().storage);
                let mut map = BTreeMap::new();
                map.insert(key.clone(), val);
                match storage.set_items(&app_id, namespace, &map) {
                    Ok(_) => {
                        caller.data_mut().record_mutated_key(&key);
                        Ok(HOST_OK)
                    }
                    Err(SyncStoreError::QuotaExceeded { .. }) => Ok(HOST_ERR_QUOTA_EXCEEDED),
                    Err(SyncStoreError::InvalidKey { .. }) => Ok(HOST_ERR_INVALID_ARGS),
                    Err(_) => Ok(HOST_ERR_IO_OR_INTERNAL),
                }
            },
        )
        .map_err(linker_err)?;

    linker
        .func_wrap(
            "fabushi_host",
            "storage_delete",
            |mut caller: Caller<'_, WasmHostState>,
             ns: i32,
             key_ptr: i32,
             key_len: i32|
             -> Result<i32, WasmiError> {
                charge_host_fuel(&mut caller, HOST_CALL_BASE_FUEL)?;
                let Some(namespace) = parse_namespace(ns) else {
                    return Ok(HOST_ERR_INVALID_ARGS);
                };
                if !caller.data().cap_token.is_toolset_allowed(namespace.as_str()) {
                    return Ok(HOST_ERR_PERMISSION_DENIED);
                }
                let Some(mem) = guest_memory(&caller) else {
                    return Ok(HOST_ERR_IO_OR_INTERNAL);
                };
                let Ok(key) = read_guest_utf8(&caller, mem, key_ptr, key_len, MAX_HOST_STORAGE_KEY_BYTES) else {
                    return Ok(HOST_ERR_INVALID_ARGS);
                };
                let app_id = caller.data().app_id.clone();
                let storage = Arc::clone(&caller.data().storage);
                match storage.remove_items(&app_id, namespace, &[key.clone()]) {
                    Ok(_) => {
                        caller.data_mut().record_mutated_key(&key);
                        Ok(HOST_OK)
                    }
                    Err(SyncStoreError::InvalidKey { .. }) => Ok(HOST_ERR_INVALID_ARGS),
                    Err(_) => Ok(HOST_ERR_IO_OR_INTERNAL),
                }
            },
        )
        .map_err(linker_err)?;
    Ok(())
}

fn link_file_imports(linker: &mut Linker<WasmHostState>) -> Result<(), WasmError> {
    linker
        .func_wrap(
            "fabushi_host",
            "file_meta",
            |mut caller: Caller<'_, WasmHostState>,
             handle_id: i32,
             out_ptr: i32,
             out_cap: i32|
             -> Result<i32, WasmiError> {
                charge_host_fuel(&mut caller, HOST_CALL_BASE_FUEL)?;
                if handle_id <= 0 {
                    return Ok(HOST_ERR_INVALID_ARGS);
                }
                let Some(mem) = guest_memory(&caller) else {
                    return Ok(HOST_ERR_IO_OR_INTERNAL);
                };
                let Some(meta_val) = caller.data().files.meta_json(handle_id as u32) else {
                    return Ok(HOST_ERR_NOT_FOUND);
                };
                let Ok(bytes) = serde_json::to_vec(&meta_val) else {
                    return Ok(HOST_ERR_IO_OR_INTERNAL);
                };
                Ok(write_or_probe_guest_buf(&mut caller, mem, out_ptr, out_cap, &bytes))
            },
        )
        .map_err(linker_err)?;

    linker
        .func_wrap(
            "fabushi_host",
            "file_read",
            |mut caller: Caller<'_, WasmHostState>,
             handle_id: i32,
             offset: i64,
             out_ptr: i32,
             out_len: i32|
             -> Result<i32, WasmiError> {
                charge_host_fuel(&mut caller, HOST_CALL_BASE_FUEL)?;
                if handle_id <= 0 || offset < 0 || out_ptr < 0 || out_len < 0 {
                    return Ok(HOST_ERR_INVALID_ARGS);
                }
                let req_len = out_len as usize;
                if req_len > MAX_HOST_FILE_READ_CHUNK_BYTES {
                    return Ok(HOST_ERR_LIMIT_EXCEEDED);
                }
                if req_len == 0 {
                    return Ok(0);
                }
                let Some(mem) = guest_memory(&caller) else {
                    return Ok(HOST_ERR_IO_OR_INTERNAL);
                };
                let start = out_ptr as usize;
                let Some(end) = start.checked_add(req_len) else {
                    return Ok(HOST_ERR_INVALID_ARGS);
                };
                let bytes_read = {
                    let (mem_bytes, state) = mem.data_and_store_mut(caller.as_context_mut());
                    if state.bytes_read_from_files.saturating_add(req_len as u64)
                        > MAX_HOST_FILE_TOTAL_READ_BYTES
                    {
                        return Ok(HOST_ERR_LIMIT_EXCEEDED);
                    }
                    let Some(dst) = mem_bytes.get_mut(start..end) else {
                        return Ok(HOST_ERR_INVALID_ARGS);
                    };
                    match state.files.read_at(handle_id as u32, offset as u64, dst) {
                        Ok(n) => {
                            state.bytes_read_from_files =
                                state.bytes_read_from_files.saturating_add(n as u64);
                            n
                        }
                        Err(code) => return Ok(code),
                    }
                };
                charge_host_fuel(&mut caller, (bytes_read as u64) / 256)?;
                Ok(i32::try_from(bytes_read).unwrap_or(HOST_ERR_IO_OR_INTERNAL))
            },
        )
        .map_err(linker_err)?;
    Ok(())
}

fn link_event_import(linker: &mut Linker<WasmHostState>) -> Result<(), WasmError> {
    linker
        .func_wrap(
            "fabushi_host",
            "emit_event",
            |mut caller: Caller<'_, WasmHostState>,
             kind_ptr: i32,
             kind_len: i32,
             payload_ptr: i32,
             payload_len: i32|
             -> Result<i32, WasmiError> {
                charge_host_fuel(&mut caller, HOST_CALL_BASE_FUEL)?;
                if caller.data().emitted_events.len() >= MAX_HOST_EMITTED_EVENTS {
                    return Ok(HOST_ERR_LIMIT_EXCEEDED);
                }
                let Some(mem) = guest_memory(&caller) else {
                    return Ok(HOST_ERR_IO_OR_INTERNAL);
                };
                let Ok(kind) =
                    read_guest_utf8(&caller, mem, kind_ptr, kind_len, MAX_HOST_EVENT_KIND_BYTES)
                else {
                    return Ok(HOST_ERR_INVALID_ARGS);
                };
                let valid_kind = !kind.is_empty()
                    && kind
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
                if !valid_kind {
                    return Ok(HOST_ERR_INVALID_ARGS);
                }
                let payload = if payload_len == 0 {
                    json!({})
                } else {
                    let Ok(raw) = read_guest_utf8(
                        &caller,
                        mem,
                        payload_ptr,
                        payload_len,
                        MAX_HOST_EVENT_PAYLOAD_BYTES,
                    ) else {
                        return Ok(HOST_ERR_INVALID_ARGS);
                    };
                    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
                        return Ok(HOST_ERR_INVALID_ARGS);
                    };
                    sanitize_tool_arguments(&parsed).value
                };
                if kind == "state_invalidated" || kind == "host.stateInvalidated" {
                    caller.data_mut().state_mutated = true;
                }
                caller
                    .data_mut()
                    .emitted_events
                    .push(HeadlessWasmEmittedEvent { kind, payload });
                Ok(HOST_OK)
            },
        )
        .map_err(linker_err)?;
    Ok(())
}

fn parse_namespace(ns: i32) -> Option<StorageNamespace> {
    match ns {
        0 => Some(StorageNamespace::Local),
        1 => Some(StorageNamespace::Sync),
        _ => None,
    }
}

fn guest_memory(caller: &Caller<'_, WasmHostState>) -> Option<Memory> {
    match caller.get_export("memory") {
        Some(Extern::Memory(mem)) => Some(mem),
        _ => None,
    }
}

fn charge_host_fuel(caller: &mut Caller<'_, WasmHostState>, cost: u64) -> Result<(), WasmiError> {
    if cost == 0 {
        return Ok(());
    }
    if let Ok(rem) = caller.get_fuel() {
        if rem < cost {
            let _ = caller.set_fuel(0);
            return Err(WasmiError::from(TrapCode::OutOfFuel));
        }
        let _ = caller.set_fuel(rem - cost);
    }
    Ok(())
}

fn read_guest_utf8(
    caller: &Caller<'_, WasmHostState>,
    mem: Memory,
    ptr: i32,
    len: i32,
    max_len: usize,
) -> Result<String, ()> {
    if ptr < 0 || len < 0 {
        return Err(());
    }
    let len_u = len as usize;
    if len_u > max_len {
        return Err(());
    }
    if len_u == 0 {
        return Ok(String::new());
    }
    let start = ptr as usize;
    let end = start.checked_add(len_u).ok_or(())?;
    let data = mem.data(caller.as_context());
    let slice = data.get(start..end).ok_or(())?;
    std::str::from_utf8(slice).map(ToString::to_string).map_err(|_| ())
}

fn write_or_probe_guest_buf(
    caller: &mut Caller<'_, WasmHostState>,
    mem: Memory,
    out_ptr: i32,
    out_cap: i32,
    bytes: &[u8],
) -> i32 {
    let Ok(len_i32) = i32::try_from(bytes.len()) else {
        return HOST_ERR_LIMIT_EXCEEDED;
    };
    if out_cap == 0 {
        return len_i32;
    }
    if out_ptr < 0 || out_cap < 0 {
        return HOST_ERR_INVALID_ARGS;
    }
    if bytes.len() > out_cap as usize {
        return HOST_ERR_BUFFER_TOO_SMALL;
    }
    if bytes.is_empty() {
        return 0;
    }
    match mem.write(caller.as_context_mut(), out_ptr as usize, bytes) {
        Ok(()) => len_i32,
        Err(_) => HOST_ERR_INVALID_ARGS,
    }
}

fn linker_err<E: std::fmt::Display>(err: E) -> WasmError {
    WasmError::Trap {
        reason: format!("failed linking fabushi_host import: {err}"),
    }
}
