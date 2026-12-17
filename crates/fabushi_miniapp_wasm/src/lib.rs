//! Thin WebAssembly C-ABI adapter over `fabushi_miniapp`.
//!
//! All business logic, state transitions, sutras, country coordinates, achievements,
//! 2D/3D globe spherical projection, Zen Buddha/incense/smoke geometry, `fabushi.host.v1`
//! AI tool handlers, slash commands, and L1 declarative UI projections live in Rust.

mod bridge_v1;
mod effects;
mod globe;

pub(crate) mod fabushi_host_ffi {
    pub const HOST_ERR_INVALID_ARGS: i32 = -1;
    pub const HOST_ERR_NOT_FOUND: i32 = -2;
    pub const HOST_ERR_QUOTA_EXCEEDED: i32 = -5;
    pub const HOST_ERR_IO_OR_INTERNAL: i32 = -6;
    pub const HOST_ERR_LIMIT_EXCEEDED: i32 = -7;

    pub const STORAGE_NS_LOCAL: i32 = 0;
    pub const STORAGE_NS_SYNC: i32 = 1;
    pub const SYNC_STORAGE_MAX_VALUE_BYTES: usize = 4096;
    pub const LOCAL_STORAGE_MAX_VALUE_BYTES: usize = 65_536;
    const MAX_FILE_READ_PER_CALL: usize = 1024 * 1024;
    const MAX_STORAGE_READ_BYTES: usize = 1024 * 1024;
    const MAX_FILE_META_BYTES: usize = 256 * 1024;

    #[cfg(target_arch = "wasm32")]
    #[link(wasm_import_module = "fabushi_host")]
    unsafe extern "C" {
        fn storage_get(ns: i32, key_ptr: i32, key_len: i32, out_ptr: i32, out_cap: i32) -> i32;
        fn storage_set(ns: i32, key_ptr: i32, key_len: i32, val_ptr: i32, val_len: i32) -> i32;
        fn storage_delete(ns: i32, key_ptr: i32, key_len: i32) -> i32;
        fn file_meta(handle_id: i32, out_ptr: i32, out_cap: i32) -> i32;
        fn file_read(handle_id: i32, offset: i64, out_ptr: i32, out_len: i32) -> i32;
        fn emit_event(kind_ptr: i32, kind_len: i32, payload_ptr: i32, payload_len: i32) -> i32;
    }

    #[cfg(not(target_arch = "wasm32"))]
    mod mock_host {
        use super::*;
        use std::cell::RefCell;
        use std::collections::BTreeMap;

        const MAX_FILE_BYTES_PER_INVOCATION: u64 = i64::MAX as u64;

        #[derive(Debug, Clone)]
        pub struct MockFileEntry {
            pub file_name: String,
            pub mime_type: String,
            pub size_bytes: u64,
            pub sha256: String,
            pub text_preview: Option<String>,
            pub bytes: Vec<u8>,
        }

        #[derive(Default)]
        pub struct MockHostState {
            pub enabled: bool,
            pub local: BTreeMap<String, String>,
            pub sync: BTreeMap<String, String>,
            pub files: BTreeMap<i32, MockFileEntry>,
            pub sparse_actual_sizes: BTreeMap<i32, u64>,
            pub events: Vec<(String, serde_json::Value)>,
            pub bytes_read_total: u64,
        }

        thread_local! {
            pub static MOCK_HOST: RefCell<MockHostState> = RefCell::new(MockHostState::default());
        }

        pub fn raw_storage_get(ns: i32, key: &str) -> Result<Option<String>, i32> {
            MOCK_HOST.with(|cell| {
                let host = cell.borrow();
                if !host.enabled {
                    return Err(HOST_ERR_INVALID_ARGS);
                }
                let map = match ns {
                    STORAGE_NS_LOCAL => &host.local,
                    STORAGE_NS_SYNC => &host.sync,
                    _ => return Err(HOST_ERR_INVALID_ARGS),
                };
                Ok(map.get(key).cloned())
            })
        }

        pub fn raw_storage_set(ns: i32, key: &str, value: &str) -> Result<(), i32> {
            MOCK_HOST.with(|cell| {
                let mut host = cell.borrow_mut();
                if !host.enabled {
                    return Err(HOST_ERR_INVALID_ARGS);
                }
                match ns {
                    STORAGE_NS_LOCAL => {
                        if value.len() > LOCAL_STORAGE_MAX_VALUE_BYTES {
                            return Err(HOST_ERR_QUOTA_EXCEEDED);
                        }
                        host.local.insert(key.to_string(), value.to_string());
                        Ok(())
                    }
                    STORAGE_NS_SYNC => {
                        if value.len() > SYNC_STORAGE_MAX_VALUE_BYTES {
                            return Err(HOST_ERR_QUOTA_EXCEEDED);
                        }
                        host.sync.insert(key.to_string(), value.to_string());
                        Ok(())
                    }
                    _ => Err(HOST_ERR_INVALID_ARGS),
                }
            })
        }

        pub fn raw_storage_delete(ns: i32, key: &str) -> Result<(), i32> {
            MOCK_HOST.with(|cell| {
                let mut host = cell.borrow_mut();
                if !host.enabled {
                    return Err(HOST_ERR_INVALID_ARGS);
                }
                let map = match ns {
                    STORAGE_NS_LOCAL => &mut host.local,
                    STORAGE_NS_SYNC => &mut host.sync,
                    _ => return Err(HOST_ERR_INVALID_ARGS),
                };
                map.remove(key);
                Ok(())
            })
        }

        pub fn raw_file_meta(handle_id: i32) -> Result<String, i32> {
            MOCK_HOST.with(|cell| {
                let host = cell.borrow();
                if !host.enabled {
                    return Err(HOST_ERR_INVALID_ARGS);
                }
                let Some(entry) = host.files.get(&handle_id) else {
                    return Err(HOST_ERR_NOT_FOUND);
                };
                let val = serde_json::json!({
                    "handle_id": handle_id,
                    "file_name": entry.file_name,
                    "mime_type": entry.mime_type,
                    "size_bytes": entry.size_bytes,
                    "sha256": entry.sha256,
                    "text_preview": entry.text_preview,
                });
                serde_json::to_string(&val).map_err(|_| HOST_ERR_IO_OR_INTERNAL)
            })
        }

        pub fn raw_file_read(handle_id: i32, offset: i64, buf: &mut [u8]) -> Result<usize, i32> {
            if offset < 0 {
                return Err(HOST_ERR_INVALID_ARGS);
            }
            if buf.is_empty() {
                return Ok(0);
            }
            MOCK_HOST.with(|cell| {
                let mut host = cell.borrow_mut();
                if !host.enabled {
                    return Err(HOST_ERR_INVALID_ARGS);
                }
                let Some(entry) = host.files.get(&handle_id) else {
                    return Err(HOST_ERR_NOT_FOUND);
                };
                let sparse_len = host.sparse_actual_sizes.get(&handle_id).copied();
                let req = buf.len().min(MAX_FILE_READ_PER_CALL);
                if let Some(actual_len) = sparse_len {
                    let off = offset as u64;
                    if off >= actual_len {
                        return Ok(0);
                    }
                    let n = (req as u64).min(actual_len - off) as usize;
                    let next_total = host.bytes_read_total.saturating_add(n as u64);
                    if next_total > MAX_FILE_BYTES_PER_INVOCATION {
                        return Err(HOST_ERR_LIMIT_EXCEEDED);
                    }
                    let head_len = entry.bytes.len() as u64;
                    for i in 0..n {
                        let pos = off + i as u64;
                        buf[i] = if pos < head_len {
                            entry.bytes[pos as usize]
                        } else {
                            ((pos ^ 0x5A) & 0xFF) as u8
                        };
                    }
                    host.bytes_read_total = next_total;
                    return Ok(n);
                }
                let off = offset as usize;
                if off >= entry.bytes.len() {
                    return Ok(0);
                }
                let avail = entry.bytes.len() - off;
                let n = req.min(avail);
                let next_total = host.bytes_read_total.saturating_add(n as u64);
                if next_total > MAX_FILE_BYTES_PER_INVOCATION {
                    return Err(HOST_ERR_LIMIT_EXCEEDED);
                }
                buf[..n].copy_from_slice(&entry.bytes[off..off + n]);
                host.bytes_read_total = next_total;
                Ok(n)
            })
        }

        pub fn raw_emit_event(kind: &str, payload_json: &str) -> Result<(), i32> {
            MOCK_HOST.with(|cell| {
                let mut host = cell.borrow_mut();
                if !host.enabled {
                    return Ok(());
                }
                let val: serde_json::Value =
                    serde_json::from_str(payload_json).unwrap_or(serde_json::Value::Null);
                host.events.push((kind.to_string(), val));
                Ok(())
            })
        }

        #[cfg(test)]
        pub mod test_support {
            use super::*;

            pub struct MockHostGuard;

            impl MockHostGuard {
                pub fn new() -> Self {
                    MOCK_HOST.with(|cell| {
                        let mut host = cell.borrow_mut();
                        *host = MockHostState {
                            enabled: true,
                            ..MockHostState::default()
                        };
                    });
                    Self
                }

                pub fn put_local(&self, key: &str, value: &str) {
                    MOCK_HOST.with(|cell| {
                        cell.borrow_mut()
                            .local
                            .insert(key.to_string(), value.to_string());
                    });
                }

                pub fn put_sync(&self, key: &str, value: &str) {
                    MOCK_HOST.with(|cell| {
                        cell.borrow_mut()
                            .sync
                            .insert(key.to_string(), value.to_string());
                    });
                }

                pub fn get_local(&self, key: &str) -> Option<String> {
                    MOCK_HOST.with(|cell| cell.borrow().local.get(key).cloned())
                }

                pub fn get_sync(&self, key: &str) -> Option<String> {
                    MOCK_HOST.with(|cell| cell.borrow().sync.get(key).cloned())
                }

                pub fn register_file(&self, handle_id: i32, entry: MockFileEntry) {
                    MOCK_HOST.with(|cell| {
                        let mut host = cell.borrow_mut();
                        host.sparse_actual_sizes.remove(&handle_id);
                        host.files.insert(handle_id, entry);
                    });
                }

                pub fn register_sparse_file(
                    &self,
                    handle_id: i32,
                    entry: MockFileEntry,
                    actual_size: u64,
                ) {
                    MOCK_HOST.with(|cell| {
                        let mut host = cell.borrow_mut();
                        host.files.insert(handle_id, entry);
                        host.sparse_actual_sizes.insert(handle_id, actual_size);
                    });
                }

                pub fn events(&self) -> Vec<(String, serde_json::Value)> {
                    MOCK_HOST.with(|cell| cell.borrow().events.clone())
                }

                pub fn clear_events(&self) {
                    MOCK_HOST.with(|cell| cell.borrow_mut().events.clear());
                }

                pub fn bytes_read_total(&self) -> u64 {
                    MOCK_HOST.with(|cell| cell.borrow().bytes_read_total)
                }
            }

            impl Drop for MockHostGuard {
                fn drop(&mut self) {
                    MOCK_HOST.with(|cell| {
                        *cell.borrow_mut() = MockHostState::default();
                    });
                }
            }
        }
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub use mock_host::{MockFileEntry, test_support::MockHostGuard};

    pub fn host_storage_get(ns: i32, key: &str) -> Result<Option<String>, i32> {
        #[cfg(target_arch = "wasm32")]
        {
            let key_bytes = key.as_bytes();
            let needed = unsafe {
                storage_get(
                    ns,
                    key_bytes.as_ptr() as i32,
                    key_bytes.len() as i32,
                    0,
                    0,
                )
            };
            if needed == HOST_ERR_NOT_FOUND {
                return Ok(None);
            }
            if needed < 0 {
                return Err(needed);
            }
            if needed == 0 {
                return Ok(Some(String::new()));
            }
            let needed_usize = needed as usize;
            if needed_usize > MAX_STORAGE_READ_BYTES {
                return Err(HOST_ERR_LIMIT_EXCEEDED);
            }
            let mut buf = vec![0u8; needed_usize];
            let written = unsafe {
                storage_get(
                    ns,
                    key_bytes.as_ptr() as i32,
                    key_bytes.len() as i32,
                    buf.as_mut_ptr() as i32,
                    buf.len() as i32,
                )
            };
            if written < 0 {
                return Err(written);
            }
            buf.truncate((written as usize).min(buf.len()));
            String::from_utf8(buf)
                .map(Some)
                .map_err(|_| HOST_ERR_IO_OR_INTERNAL)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = (MAX_STORAGE_READ_BYTES, MAX_FILE_META_BYTES);
            mock_host::raw_storage_get(ns, key)
        }
    }

    pub fn host_storage_set(ns: i32, key: &str, value: &str) -> Result<(), i32> {
        #[cfg(target_arch = "wasm32")]
        {
            let kb = key.as_bytes();
            let vb = value.as_bytes();
            let rc = unsafe {
                storage_set(
                    ns,
                    kb.as_ptr() as i32,
                    kb.len() as i32,
                    vb.as_ptr() as i32,
                    vb.len() as i32,
                )
            };
            if rc < 0 { Err(rc) } else { Ok(()) }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            mock_host::raw_storage_set(ns, key, value)
        }
    }

    pub fn host_storage_delete(ns: i32, key: &str) -> Result<(), i32> {
        #[cfg(target_arch = "wasm32")]
        {
            let kb = key.as_bytes();
            let rc = unsafe { storage_delete(ns, kb.as_ptr() as i32, kb.len() as i32) };
            if rc < 0 && rc != HOST_ERR_NOT_FOUND {
                Err(rc)
            } else {
                Ok(())
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            mock_host::raw_storage_delete(ns, key)
        }
    }

    pub fn host_file_meta(handle_id: i32) -> Result<String, i32> {
        #[cfg(target_arch = "wasm32")]
        {
            let needed = unsafe { file_meta(handle_id, 0, 0) };
            if needed < 0 {
                return Err(needed);
            }
            let needed_usize = needed as usize;
            if needed_usize == 0 || needed_usize > MAX_FILE_META_BYTES {
                return Err(HOST_ERR_LIMIT_EXCEEDED);
            }
            let mut buf = vec![0u8; needed_usize];
            let written = unsafe { file_meta(handle_id, buf.as_mut_ptr() as i32, buf.len() as i32) };
            if written < 0 {
                return Err(written);
            }
            buf.truncate((written as usize).min(buf.len()));
            String::from_utf8(buf).map_err(|_| HOST_ERR_IO_OR_INTERNAL)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            mock_host::raw_file_meta(handle_id)
        }
    }

    pub fn host_file_read(handle_id: i32, offset: i64, buf: &mut [u8]) -> Result<usize, i32> {
        if buf.is_empty() {
            return Ok(0);
        }
        #[cfg(target_arch = "wasm32")]
        {
            let req = buf.len().min(MAX_FILE_READ_PER_CALL) as i32;
            let n = unsafe { file_read(handle_id, offset, buf.as_mut_ptr() as i32, req) };
            if n < 0 {
                Err(n)
            } else {
                Ok((n as usize).min(buf.len()))
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            mock_host::raw_file_read(handle_id, offset, buf)
        }
    }

    pub fn host_emit_event(kind: &str, payload_json: &str) -> Result<(), i32> {
        #[cfg(target_arch = "wasm32")]
        {
            let kb = kind.as_bytes();
            let pb = payload_json.as_bytes();
            let rc = unsafe {
                emit_event(
                    kb.as_ptr() as i32,
                    kb.len() as i32,
                    pb.as_ptr() as i32,
                    pb.len() as i32,
                )
            };
            if rc < 0 { Err(rc) } else { Ok(()) }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            mock_host::raw_emit_event(kind, payload_json)
        }
    }
}

use crate::bridge_v1::{
    dispatch_app_invoke, export_storage_state, export_ui_schema, handle_slash_command,
    hydrate_storage_state_logic_only, invoke_tool_outcome, list_flagship_tools_json,
    OfflineStorageSnapshot, SlashCommandRequest, ToolExecutionOutcome, ToolInvocationRequest,
    UiSchemaRequest,
};
use crate::effects::{decode_http_payload, translate_effect, WasmEffect};
use crate::globe::{compute_globe_2d_slices, compute_globe_slices};
use fabushi_miniapp::scene_math::{
    shortest_longitude_delta, CanvasDrawCmd, HomeFrameLite, ZenFrameLite,
};
use fabushi_miniapp::state::{
    AppTab, DispatchResult, FabushiClientState, FrameTickResult, HttpActionEffect,
    HttpResponsePayload, LiveMetricsSnapshot, RenderMode, UiCommand, ViewModelSnapshot,
};
use serde::{Deserialize, Serialize};
use std::alloc::{alloc, dealloc, Layout};
use std::cell::RefCell;

const TICK_FLAG_WANT_SCENE: u32 = 1 << 0;
const TICK_FLAG_FORCE_SNAPSHOT: u32 = 1 << 1;

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
struct DispatchLiteHint {
    #[serde(default = "default_true")]
    want_scene: bool,
}

#[derive(Serialize)]
#[serde(untagged)]
enum SerializedDrawCmd<'a> {
    Globe {
        cmd: &'static str,
        cx: f64,
        cy: f64,
        radius: f64,
        rotation_lon_deg: f64,
        tilt_lat_deg: f64,
        asset: &'a str,
        is_3d: bool,
        slice_count: usize,
    },
    Other(&'a CanvasDrawCmd),
}

#[derive(Serialize)]
struct WasmDispatchEnvelope<'a> {
    ui_revision: u64,
    snapshot: ViewModelSnapshot,
    live_metrics: LiveMetricsSnapshot,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    draw_commands: Vec<SerializedDrawCmd<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    home_frame: Option<HomeFrameLite>,
    #[serde(skip_serializing_if = "Option::is_none")]
    zen_frame: Option<ZenFrameLite>,
    effects: Vec<WasmEffect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Serialize)]
struct WasmFrameEnvelope<'a> {
    ui_revision: u64,
    live_metrics: LiveMetricsSnapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    snapshot: Option<ViewModelSnapshot>,
    draw_commands: Vec<SerializedDrawCmd<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    effects: Vec<WasmEffect>,
}

/// Ultra-compact tick envelope (~350-900 bytes JSON) omitting both static catalogs
/// and verbose `CanvasDrawCmd` arrays; JS renders via cached sprites & precomputed LUT sphere.
#[derive(Serialize)]
struct WasmTickLiteEnvelope {
    ui_revision: u64,
    live_metrics: LiveMetricsSnapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    snapshot: Option<ViewModelSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    home_frame: Option<HomeFrameLite>,
    #[serde(skip_serializing_if = "Option::is_none")]
    zen_frame: Option<ZenFrameLite>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    effects: Vec<WasmEffect>,
}

#[derive(Default, Clone, Copy)]
struct GlobeSliceCache {
    valid: bool,
    is_3d: bool,
    cx: f64,
    cy: f64,
    radius: f64,
    rot_lon_deg: f64,
    tilt_lat_deg: f64,
    slice_count: usize,
}

impl GlobeSliceCache {
    fn matches(
        &self,
        is_3d: bool,
        cx: f64,
        cy: f64,
        radius: f64,
        rot_lon_deg: f64,
        tilt_lat_deg: f64,
    ) -> bool {
        self.valid
            && self.is_3d == is_3d
            && (self.cx - cx).abs() < 0.25
            && (self.cy - cy).abs() < 0.25
            && (self.radius - radius).abs() < 0.25
            && shortest_longitude_delta(self.rot_lon_deg, rot_lon_deg).abs() < 0.25
            && (self.tilt_lat_deg - tilt_lat_deg).abs() < 0.25
    }
}

struct WasmRuntime {
    state: FabushiClientState,
    last_now_ms: f64,
    ui_revision: u64,
    last_result_len: usize,
    globe_slices: Vec<f32>,
    globe_cache: GlobeSliceCache,
    last_authenticated: bool,
    last_transferring: bool,
    last_toast: Option<String>,
    last_achievement_id: Option<String>,
    last_in_session: bool,
    last_reflection_open: bool,
}

impl WasmRuntime {
    fn new() -> Self {
        Self {
            state: FabushiClientState::new(0.0),
            last_now_ms: 0.0,
            ui_revision: 1,
            last_result_len: 0,
            globe_slices: Vec::new(),
            globe_cache: GlobeSliceCache::default(),
            last_authenticated: false,
            last_transferring: false,
            last_toast: None,
            last_achievement_id: None,
            last_in_session: false,
            last_reflection_open: false,
        }
    }

    fn sync_structural_hud_revision(&mut self, force_bump: bool) -> bool {
        let cur_ach = self
            .state
            .recent_unlocked_achievement
            .as_ref()
            .map(|a| a.id.clone());
        let changed = force_bump
            || self.state.authenticated != self.last_authenticated
            || self.state.is_transferring != self.last_transferring
            || self.state.toast_message != self.last_toast
            || cur_ach != self.last_achievement_id
            || self.state.is_in_session != self.last_in_session
            || self.state.is_reflection_open != self.last_reflection_open;

        if changed {
            self.ui_revision = self.ui_revision.wrapping_add(1);
        }
        self.last_authenticated = self.state.authenticated;
        self.last_transferring = self.state.is_transferring;
        self.last_toast = self.state.toast_message.clone();
        self.last_achievement_id = cur_ach;
        self.last_in_session = self.state.is_in_session;
        self.last_reflection_open = self.state.is_reflection_open;
        changed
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

fn prepare_draw_commands<'a>(
    rt: &mut WasmRuntime,
    cmds: &'a [CanvasDrawCmd],
) -> Vec<SerializedDrawCmd<'a>> {
    let mut has_globe = false;
    let mut out = Vec::with_capacity(cmds.len());
    for cmd in cmds {
        if let CanvasDrawCmd::DrawGlobeTextureSphere {
            cx,
            cy,
            radius,
            rotation_lon_deg,
            tilt_lat_deg,
            asset,
            is_3d,
        } = cmd
        {
            has_globe = true;
            let slice_count = if rt.globe_cache.matches(
                *is_3d,
                *cx,
                *cy,
                *radius,
                *rotation_lon_deg,
                *tilt_lat_deg,
            ) {
                rt.globe_cache.slice_count
            } else {
                let count = if *is_3d {
                    compute_globe_slices(
                        *cx,
                        *cy,
                        *radius,
                        *rotation_lon_deg,
                        *tilt_lat_deg,
                        &mut rt.globe_slices,
                    )
                } else {
                    compute_globe_2d_slices(
                        *cx,
                        *cy,
                        *radius,
                        *rotation_lon_deg,
                        &mut rt.globe_slices,
                    )
                };
                rt.globe_cache = GlobeSliceCache {
                    valid: true,
                    is_3d: *is_3d,
                    cx: *cx,
                    cy: *cy,
                    radius: *radius,
                    rot_lon_deg: *rotation_lon_deg,
                    tilt_lat_deg: *tilt_lat_deg,
                    slice_count: count,
                };
                count
            };
            out.push(SerializedDrawCmd::Globe {
                cmd: "draw_globe_texture_sphere",
                cx: *cx,
                cy: *cy,
                radius: *radius,
                rotation_lon_deg: *rotation_lon_deg,
                tilt_lat_deg: *tilt_lat_deg,
                asset: asset.as_str(),
                is_3d: *is_3d,
                slice_count,
            });
        } else {
            out.push(SerializedDrawCmd::Other(cmd));
        }
    }
    if !has_globe {
        rt.globe_slices.clear();
        rt.globe_cache.valid = false;
    }
    out
}

fn serialize_logic_result(
    rt: &mut WasmRuntime,
    effects_raw: Vec<HttpActionEffect>,
    bump_revision: bool,
    error: Option<String>,
) -> *mut u8 {
    // Only bump `ui_revision` on genuine structural HUD changes — NEVER on progress ticks.
    let _ = rt.sync_structural_hud_revision(bump_revision);

    let snapshot = rt.state.snapshot();
    let live_metrics = rt.state.live_metrics();
    let (w, h) = (rt.state.last_viewport_w, rt.state.last_viewport_h);
    let home_frame = rt.state.render_home_frame_lite(w, h);
    let zen_frame = rt.state.render_zen_frame_lite(w, h);
    let effects: Vec<WasmEffect> = effects_raw.into_iter().map(translate_effect).collect();
    let envelope = WasmDispatchEnvelope {
        ui_revision: rt.ui_revision,
        snapshot,
        live_metrics,
        draw_commands: Vec::new(),
        home_frame,
        zen_frame,
        effects,
        error,
    };

    let json = serde_json::to_string(&envelope)
        .unwrap_or_else(|e| format!(r#"{{"ui_revision":0,"error":"serialize error: {e}"}}"#));
    alloc_result_string(rt, &json)
}

fn serialize_result(
    rt: &mut WasmRuntime,
    res: DispatchResult,
    bump_revision: bool,
    error: Option<String>,
) -> *mut u8 {
    // Legacy full-tick serializer retained for backward-compatible `fabushi_wasm_tick`.
    let _ = rt.sync_structural_hud_revision(bump_revision);

    let live_metrics = rt.state.live_metrics();
    let draw_commands_owned = res.draw_commands;
    let draw_commands = prepare_draw_commands(rt, &draw_commands_owned);
    let (w, h) = (rt.state.last_viewport_w, rt.state.last_viewport_h);
    let home_frame = rt.state.render_home_frame_lite(w, h);
    let zen_frame = rt.state.render_zen_frame_lite(w, h);
    let effects: Vec<WasmEffect> = res.effects.into_iter().map(translate_effect).collect();
    let envelope = WasmDispatchEnvelope {
        ui_revision: rt.ui_revision,
        snapshot: res.snapshot,
        live_metrics,
        draw_commands,
        home_frame,
        zen_frame,
        effects,
        error,
    };

    let json = serde_json::to_string(&envelope)
        .unwrap_or_else(|e| format!(r#"{{"ui_revision":0,"error":"serialize error: {e}"}}"#));
    alloc_result_string(rt, &json)
}

fn serialize_frame_result(rt: &mut WasmRuntime, res: FrameTickResult) -> *mut u8 {
    let should_bump = rt.sync_structural_hud_revision(false);
    let snapshot = if should_bump {
        Some(rt.state.snapshot())
    } else {
        None
    };
    let draw_commands_owned = res.draw_commands;
    let draw_commands = prepare_draw_commands(rt, &draw_commands_owned);
    let effects: Vec<WasmEffect> = res.effects.into_iter().map(translate_effect).collect();
    let envelope = WasmFrameEnvelope {
        ui_revision: rt.ui_revision,
        live_metrics: res.live_metrics,
        snapshot,
        draw_commands,
        effects,
    };

    let json = serde_json::to_string(&envelope)
        .unwrap_or_else(|e| format!(r#"{{"ui_revision":0,"error":"serialize error: {e}"}}"#));
    alloc_result_string(rt, &json)
}

fn serialize_tick_lite(
    rt: &mut WasmRuntime,
    effects_raw: Vec<HttpActionEffect>,
    want_scene: bool,
    force_snapshot: bool,
) -> *mut u8 {
    let structural_changed = rt.sync_structural_hud_revision(false);
    let snapshot = if structural_changed || force_snapshot {
        Some(rt.state.snapshot())
    } else {
        None
    };
    let (w, h) = (rt.state.last_viewport_w, rt.state.last_viewport_h);
    let (home_frame, zen_frame) = if want_scene {
        (
            rt.state.render_home_frame_lite(w, h),
            rt.state.render_zen_frame_lite(w, h),
        )
    } else {
        (None, None)
    };
    let effects: Vec<WasmEffect> = effects_raw.into_iter().map(translate_effect).collect();
    let envelope = WasmTickLiteEnvelope {
        ui_revision: rt.ui_revision,
        live_metrics: rt.state.live_metrics(),
        snapshot,
        home_frame,
        zen_frame,
        effects,
    };
    let json = serde_json::to_string(&envelope)
        .unwrap_or_else(|e| format!(r#"{{"ui_revision":0,"error":"serialize error: {e}"}}"#));
    alloc_result_string(rt, &json)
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
        rt.globe_cache.valid = false;
        rt.globe_slices.clear();
        rt.last_transferring = false;
        rt.last_toast = None;
        rt.last_achievement_id = None;
        rt.last_in_session = false;
        rt.last_reflection_open = false;
        let effects = rt.state.dispatch_logic_only(UiCommand::InitBootstrap);
        serialize_logic_result(&mut rt, effects, true, None)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_set_initial_tab(ptr: *const u8, len: usize) -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        if let Ok(tab) = read_utf8(ptr, len) {
            rt.state.set_initial_tab_from_query(tab);
        }
        serialize_logic_result(&mut rt, Vec::new(), true, None)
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

/// Lightweight frame tick returning ONLY `{ ui_revision, live_metrics, draw_commands }`
/// (~1-5 KB instead of ~75 KB) unless `ui_revision` bumps (in which case full `snapshot` is attached).
#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_tick_frame(
    dt_ms: f64,
    now_ms: f64,
    width: f64,
    height: f64,
) -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        let safe_now = sanitize_nonneg(now_ms, rt.last_now_ms + 33.0);
        let safe_dt = if dt_ms.is_finite() && dt_ms >= 0.0 {
            dt_ms.min(1000.0)
        } else {
            (safe_now - rt.last_now_ms).clamp(0.0, 1000.0)
        };
        rt.last_now_ms = safe_now;
        let safe_w = sanitize_pos(width, rt.state.last_viewport_w);
        let safe_h = sanitize_pos(height, rt.state.last_viewport_h);
        let res = rt.state.tick_frame(safe_dt, safe_now, safe_w, safe_h);
        serialize_frame_result(&mut rt, res)
    })
}

/// Ultra-low-overhead tick fast path (~350-900 B JSON, zero draw_commands, zero globe slices).
/// `flags`: bit 0 = `TICK_FLAG_WANT_SCENE` (advance visual animation + emit compact lite frame),
/// bit 1 = `TICK_FLAG_FORCE_SNAPSHOT` (include full `ViewModelSnapshot`).
#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_tick_lite(
    dt_ms: f64,
    now_ms: f64,
    width: f64,
    height: f64,
    flags: u32,
) -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        let safe_now = sanitize_nonneg(now_ms, rt.last_now_ms + 100.0);
        let safe_dt = if dt_ms.is_finite() && dt_ms >= 0.0 {
            dt_ms.min(2000.0)
        } else {
            (safe_now - rt.last_now_ms).clamp(0.0, 2000.0)
        };
        rt.last_now_ms = safe_now;
        let safe_w = sanitize_pos(width, rt.state.last_viewport_w);
        let safe_h = sanitize_pos(height, rt.state.last_viewport_h);
        let want_scene = (flags & TICK_FLAG_WANT_SCENE) != 0;
        let force_snapshot = (flags & TICK_FLAG_FORCE_SNAPSHOT) != 0;
        let effects = rt
            .state
            .tick_logic_only(safe_dt, safe_now, safe_w, safe_h, want_scene);
        serialize_tick_lite(&mut rt, effects, want_scene, force_snapshot)
    })
}

/// Zero-serialization fast path for updating composer text on every keystroke without
/// cloning full snapshots, recomputing globe slices, or triggering canvas redraws.
#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_set_composer_text(ptr: *const u8, len: usize) -> u32 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        if ptr.is_null() || len == 0 {
            rt.state.composer_text.clear();
            return 1;
        }
        match read_utf8(ptr, len) {
            Ok(text) => {
                rt.state.composer_text = text.to_string();
                1
            }
            Err(_) => 0,
        }
    })
}

/// Zero-snapshot fast path for interactive globe/Buddha dragging (~350-800 B JSON vs ~75 KB).
#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_drag_scene(
    dx: f64,
    dy: f64,
    width: f64,
    height: f64,
) -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        let safe_w = sanitize_pos(width, rt.state.last_viewport_w);
        let safe_h = sanitize_pos(height, rt.state.last_viewport_h);
        rt.state.last_viewport_w = safe_w;
        rt.state.last_viewport_h = safe_h;
        if dx.is_finite() && dy.is_finite() {
            match rt.state.active_tab {
                AppTab::Home => {
                    let is_3d =
                        rt.state.home_render_mode == RenderMode::ThreeD && rt.state.can_use_3d();
                    rt.state.globe_scene.drag(dx, dy, is_3d);
                }
                AppTab::ZenRoom => {
                    rt.state.zen_scene.drag(dx, dy);
                }
                AppTab::Profile => {}
            }
        }
        serialize_tick_lite(&mut rt, Vec::new(), true, false)
    })
}

/// Returns a full `WasmDispatchEnvelope` snapshot on demand without advancing simulation time.
#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_snapshot() -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        serialize_logic_result(&mut rt, Vec::new(), false, None)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_dispatch(ptr: *const u8, len: usize) -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        match read_utf8(ptr, len) {
            Ok(raw) => match serde_json::from_str::<UiCommand>(raw) {
                Ok(cmd) => {
                    let bump = !matches!(
                        cmd,
                        UiCommand::SetComposerText { .. }
                            | UiCommand::DragScene { .. }
                            | UiCommand::TransferChunkAcked { .. }
                            | UiCommand::TransferLocalProgress { .. }
                    );
                    let effects = rt.state.dispatch_logic_only(cmd);
                    serialize_logic_result(&mut rt, effects, bump, None)
                }
                Err(err) => serialize_logic_result(
                    &mut rt,
                    Vec::new(),
                    false,
                    Some(format!("invalid UiCommand JSON: {err}")),
                ),
            },
            Err(err) => serialize_logic_result(&mut rt, Vec::new(), false, Some(err)),
        }
    })
}

/// Zero-snapshot lightweight command dispatcher (~400 B - 1 KB vs ~55-75 KB) for high-frequency
/// transfer progress commands (`TransferChunkAcked` / `TransferLocalProgress`) and `ClearToast`.
/// Honors optional `"want_scene": false` inside the JSON payload (default `true` for compat)
/// so hidden/background/scrolling/profile tabs skip `home_frame`/`zen_frame` generation entirely,
/// while safely falling back to `dispatch_logic_only` + `serialize_logic_result` for structural commands.
#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_dispatch_lite(ptr: *const u8, len: usize) -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        match read_utf8(ptr, len) {
            Ok(raw) => {
                let want_scene = serde_json::from_str::<DispatchLiteHint>(raw)
                    .map(|h| h.want_scene)
                    .unwrap_or(true);
                match serde_json::from_str::<UiCommand>(raw) {
                    Ok(cmd) => match cmd {
                        progress @ (UiCommand::TransferChunkAcked { .. }
                        | UiCommand::TransferLocalProgress { .. }) => {
                            let _ = rt.state.apply_progress_command(progress);
                            serialize_tick_lite(&mut rt, Vec::new(), want_scene, false)
                        }
                        UiCommand::ClearToast => {
                            rt.state.toast_message = None;
                            rt.last_toast = None;
                            serialize_tick_lite(&mut rt, Vec::new(), false, false)
                        }
                        other => {
                            let bump = !matches!(
                                other,
                                UiCommand::SetComposerText { .. } | UiCommand::DragScene { .. }
                            );
                            let effects = rt.state.dispatch_logic_only(other);
                            serialize_logic_result(&mut rt, effects, bump, None)
                        }
                    },
                    Err(err) => serialize_logic_result(
                        &mut rt,
                        Vec::new(),
                        false,
                        Some(format!("invalid UiCommand JSON: {err}")),
                    ),
                }
            }
            Err(err) => serialize_logic_result(&mut rt, Vec::new(), false, Some(err)),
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
                    let effects = rt.state.apply_http_effect_logic_only(payload);
                    serialize_logic_result(&mut rt, effects, true, None)
                }
                Err(err) => {
                    let effects =
                        rt.state
                            .apply_http_effect_logic_only(HttpResponsePayload::Error {
                                message: err.clone(),
                            });
                    serialize_logic_result(&mut rt, effects, true, Some(err))
                }
            },
            Err(err) => serialize_logic_result(&mut rt, Vec::new(), false, Some(err)),
        }
    })
}

/// Contract `#6` allocator alias for portable headless WASM runtimes.
#[unsafe(no_mangle)]
pub extern "C" fn fabushi_app_alloc(size: usize) -> *mut u8 {
    wasm_alloc(size)
}

/// Contract `#6` deallocator alias for portable headless WASM runtimes.
#[unsafe(no_mangle)]
pub extern "C" fn fabushi_app_dealloc(ptr: *mut u8, size: usize) {
    wasm_dealloc(ptr, size)
}

/// Contract `#6` result-length alias for portable headless WASM runtimes.
#[unsafe(no_mangle)]
pub extern "C" fn fabushi_app_result_len() -> usize {
    fabushi_wasm_result_len()
}

/// Unified Contract `#6` headless dispatcher supporting `op`:
/// `"ai_tool"`, `"read_resource"`, `"list_tools"`, `"slash_command"`, `"render_ui"`.
#[unsafe(no_mangle)]
pub extern "C" fn fabushi_app_invoke(ptr: *const u8, len: usize) -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        let out = match read_utf8(ptr, len) {
            Ok(raw) => {
                let (changed, val) = dispatch_app_invoke(&mut rt.state, raw);
                if changed {
                    rt.ui_revision = rt.ui_revision.wrapping_add(1);
                }
                val
            }
            Err(err) => serde_json::json!({ "ok": false, "error": err }),
        };
        alloc_json_value(&mut rt, &out)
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
/// `stop_dharma`, `select_country`, `open_zen_room`, `get_offering_summary`, plus `fabushi_*` tools).
#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_invoke_tool(ptr: *const u8, len: usize) -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        let out = match read_utf8(ptr, len)
            .and_then(|s| serde_json::from_str::<ToolInvocationRequest>(s).map_err(|e| e.to_string()))
        {
            Ok(req) => match invoke_tool_outcome(&mut rt.state, req) {
                ToolExecutionOutcome::Ok(result) => {
                    rt.ui_revision = rt.ui_revision.wrapping_add(1);
                    serde_json::json!({ "ok": true, "result": result })
                }
                ToolExecutionOutcome::RequiresUi { tool, reason } => serde_json::json!({
                    "ok": false,
                    "requiresUi": true,
                    "code": "REQUIRES_UI",
                    "tool": tool,
                    "error": reason
                }),
                ToolExecutionOutcome::Error(err) => {
                    serde_json::json!({ "ok": false, "error": err })
                }
            },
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
                let effects = hydrate_storage_state_logic_only(&mut rt.state, snap);
                serialize_logic_result(&mut rt, effects, true, None)
            }
            Err(err) => serialize_logic_result(&mut rt, Vec::new(), false, Some(err)),
        }
    })
}

/// Exports the ordered 249+ global country direct-broadcast targets (GeoIP IPv4 UDP + HTTPS endpoints).
#[unsafe(no_mangle)]
pub extern "C" fn fabushi_wasm_global_targets() -> *mut u8 {
    RUNTIME.with(|cell| {
        let mut rt = cell.borrow_mut();
        let targets = fabushi_miniapp::countries::global_country_targets();
        let val = serde_json::to_value(&targets).unwrap_or(serde_json::Value::Array(Vec::new()));
        alloc_json_value(&mut rt, &val)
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
        // Modern init/dispatch omit legacy draw_commands & dead globe_slices computation.
        assert!(
            init_val.get("draw_commands").is_none(),
            "init must omit legacy draw_commands bloat"
        );
        assert!(init_val["home_frame"].is_object());
        assert_eq!(
            fabushi_wasm_globe_slices_len(),
            0,
            "init must not compute unused legacy globe_slices"
        );
        assert_eq!(
            init_val["effects"][0]["url"],
            "/api/v1/fabushi-miniapp/bootstrap"
        );

        let disp_val = call_str(fabushi_wasm_dispatch, r#"{"type":"activate_dharma_mode"}"#);
        assert_eq!(disp_val["snapshot"]["is_dharma_composer_mode"], true);
        assert!(disp_val.get("draw_commands").is_none());

        // Legacy `fabushi_wasm_tick` retains draw_commands + 2D globe slices for C-ABI compat.
        let tick_ptr = fabushi_wasm_tick(33.0, 1_000_033.0, 420.0, 780.0);
        let tick_json = unsafe { take_result(tick_ptr) };
        let tick_val: serde_json::Value = serde_json::from_str(&tick_json).unwrap();
        assert!(tick_val["draw_commands"].as_array().unwrap().len() > 10);
        assert!(
            init_json.len() + 5_000 < tick_json.len(),
            "init ({} B) must save >5KB of legacy draw_commands vs legacy tick ({} B)",
            init_json.len(),
            tick_json.len()
        );
        let slice_floats = fabushi_wasm_globe_slices_len();
        assert!(
            slice_floats == 8 || slice_floats == 16,
            "legacy 2D globe tick must use 1-2 fast slices, got {slice_floats} floats"
        );

        let frame_ptr = fabushi_wasm_tick_frame(33.0, 1_000_066.0, 420.0, 780.0);
        let frame_json = unsafe { take_result(frame_ptr) };
        assert!(
            frame_json.len() * 2 < tick_json.len()
                && tick_json.len().saturating_sub(frame_json.len()) > 40_000,
            "lightweight tick_frame ({} B) must omit the >40KB ViewModelSnapshot from legacy tick ({} B)",
            frame_json.len(),
            tick_json.len()
        );
        let frame_val: serde_json::Value = serde_json::from_str(&frame_json).unwrap();
        assert!(frame_val.get("snapshot").is_none());
        assert!(frame_val["live_metrics"].is_object());
        assert!(frame_val["draw_commands"].as_array().unwrap().len() > 10);

        let snap_val: serde_json::Value =
            serde_json::from_str(&unsafe { take_result(fabushi_wasm_snapshot()) }).unwrap();
        assert_eq!(snap_val["snapshot"]["active_tab"], "home");
        assert!(snap_val.get("draw_commands").is_none());

        let apply_val = call_str(
            fabushi_wasm_apply_http,
            r#"{"response_type":"ai_chat_reply","payload":{"reply":"南无阿弥陀佛"}}"#,
        );
        assert_eq!(apply_val["snapshot"]["ai_messages"][0]["text"], "南无阿弥陀佛");
        assert!(apply_val.get("draw_commands").is_none());
    }

    #[test]
    fn compute_globe_slices_handles_tilt_and_seam_wrapping() {
        let mut buf = Vec::new();
        let count = compute_globe_slices(210.0, 260.0, 140.0, 179.0, 12.0, &mut buf);
        assert!(
            (150..=320).contains(&count),
            "20x14 3D globe should emit ~220-240 slices, got {count}"
        );
        assert_eq!(buf.len(), count * 8);
        assert!(buf.iter().all(|v| v.is_finite()));

        let mut buf_2d = Vec::new();
        let count_2d = compute_globe_2d_slices(210.0, 260.0, 140.0, 179.0, &mut buf_2d);
        assert!(count_2d == 1 || count_2d == 2);
        assert_eq!(buf_2d.len(), count_2d * 8);
        assert!(buf_2d.iter().all(|v| v.is_finite()));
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
        assert_eq!(ded["result"]["status"], "staged_for_upload");
        assert_eq!(ded["result"]["dispatched"], false);
        assert_eq!(ded["result"]["requires_network_upload"], true);
        assert_eq!(ded["result"]["transmitted_bytes"], 0);
        assert!(ded["result"]["verified_local_bytes"].as_u64().unwrap() > 1000);
        assert_eq!(ded["result"]["sha256"].as_str().unwrap().len(), 64);
        assert_eq!(ded["result"]["sutra"], "金刚经");

        let zen = call_str(
            fabushi_wasm_handle_slash,
            r#"{"command":"/zen","args":"count 7 金刚经"}"#,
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

    #[test]
    fn tick_lite_slashes_payload_over_50x_and_never_bumps_ui_revision_on_chunk_acks() {
        let init_ptr = fabushi_wasm_init(10_000.0, 480, 420.0, 780.0);
        let _ = unsafe { take_result(init_ptr) };

        call_str(fabushi_wasm_dispatch, r#"{"type":"activate_dharma_mode"}"#);
        call_str(
            fabushi_wasm_dispatch,
            r#"{"type":"select_dharma_sutra","title":"金刚经"}"#,
        );
        // Verify global direct targets export carries >= 249 countries with GeoIP UDP + HTTPS endpoints.
        let targets_json = unsafe { take_result(fabushi_wasm_global_targets()) };
        let targets_val: serde_json::Value = serde_json::from_str(&targets_json).unwrap();
        let targets_arr = targets_val.as_array().unwrap();
        assert!(targets_arr.len() >= 249);
        assert_eq!(targets_arr[0]["code"], "CN");
        assert_eq!(targets_arr[0]["udp_ip"], "1.0.1.0");
        assert_eq!(targets_arr[0]["udp_port"], 9999);
        assert!(!targets_arr[0]["https_endpoints"].as_array().unwrap().is_empty());

        // Direct global HTTPS (no-cors) / offline UDP send emits start_real_broadcast even before login.
        let submit = call_str(fabushi_wasm_dispatch, r#"{"type":"submit_composer"}"#);
        assert_eq!(submit["effects"][0]["kind"], "start_real_broadcast");

        let started = call_str(
            fabushi_wasm_dispatch,
            r#"{"type":"transfer_session_started","session_id":"sess_1","content_title":"金刚经","content_kind":"佛典经文","target_countries":["ALL"],"total_bytes":1048576,"chunk_size_bytes":524288,"total_chunks":2}"#,
        );
        let rev0 = started["ui_revision"].as_u64().unwrap();
        assert_eq!(started["snapshot"]["is_transferring"], true);

        // Per-country delivery ACK MUST NOT bump ui_revision (avoids HUD rebuild & focus steal).
        let chunk_ack = call_str(
            fabushi_wasm_dispatch,
            r#"{"type":"transfer_chunk_acked","session_id":"sess_1","chunk_index":0,"chunk_bytes":524288,"received_bytes":524288,"total_bytes":1048576,"throughput_bps":2097152,"country_code":"JP"}"#,
        );
        assert_eq!(
            chunk_ack["ui_revision"].as_u64().unwrap(),
            rev0,
            "TransferChunkAcked MUST NOT bump ui_revision"
        );
        assert_eq!(chunk_ack["live_metrics"]["verified_bytes_sent"], 524288);
        assert_eq!(chunk_ack["live_metrics"]["transfer_chunks_acked"], 1);
        assert_eq!(chunk_ack["live_metrics"]["current_sending_country"], "日本");

        // Compare legacy full tick vs v2.11.2 4-arg tick_frame vs ultra-lean 5-arg tick_lite.
        let legacy_json = unsafe { take_result(fabushi_wasm_tick(33.0, 10_033.0, 420.0, 780.0)) };
        let frame_json =
            unsafe { take_result(fabushi_wasm_tick_frame(33.0, 10_066.0, 420.0, 780.0)) };
        let lite_visual_json = unsafe {
            take_result(fabushi_wasm_tick_lite(
                100.0,
                10_166.0,
                420.0,
                780.0,
                TICK_FLAG_WANT_SCENE,
            ))
        };
        let lite_bg_json = unsafe {
            take_result(fabushi_wasm_tick_lite(1650.0, 11_816.0, 420.0, 780.0, 0))
        };

        assert!(
            legacy_json.len() > 40_000,
            "baseline legacy tick should be heavy (>40 KB), got {} B",
            legacy_json.len()
        );
        assert!(
            lite_visual_json.len() * 5 < frame_json.len(),
            "lite visual tick ({} B) should be >5x smaller than draw_commands tick_frame ({} B)",
            lite_visual_json.len(),
            frame_json.len()
        );
        assert!(
            lite_visual_json.len() * 45 < legacy_json.len(),
            "visual lite tick should be >45x smaller: lite={} B vs legacy={} B",
            lite_visual_json.len(),
            legacy_json.len()
        );
        assert!(
            lite_bg_json.len() * 50 < legacy_json.len(),
            "background logic-only tick should be >50x smaller: bg={} B vs legacy={} B",
            lite_bg_json.len(),
            legacy_json.len()
        );

        let bg_val: serde_json::Value = serde_json::from_str(&lite_bg_json).unwrap();
        // Zero fake timer increments: verified_bytes_sent remains strictly what the server ACKed!
        assert_eq!(bg_val["live_metrics"]["verified_bytes_sent"], 524288);
        assert_eq!(
            bg_val["ui_revision"].as_u64().unwrap(),
            rev0,
            "tick MUST NOT bump ui_revision during active streaming"
        );
        assert!(bg_val.get("snapshot").is_none());
        assert!(bg_val.get("home_frame").is_none());

        // Fast-path composer text update & drag must never bump ui_revision.
        let txt = "《僧伽吒经》如是我闻";
        let p = wasm_alloc(txt.len());
        unsafe { std::ptr::copy_nonoverlapping(txt.as_ptr(), p, txt.len()) };
        assert_eq!(fabushi_wasm_set_composer_text(p, txt.len()), 1);
        wasm_dealloc(p, txt.len());

        let drag_json =
            unsafe { take_result(fabushi_wasm_drag_scene(18.0, -6.0, 420.0, 780.0)) };
        assert!(drag_json.len() * 40 < legacy_json.len());
        let drag_val: serde_json::Value = serde_json::from_str(&drag_json).unwrap();
        assert_eq!(drag_val["ui_revision"].as_u64().unwrap(), rev0);
        assert!(drag_val["home_frame"].is_object());
    }

    #[test]
    fn contract_6_fabushi_app_exports_route_tools_resources_and_requires_ui() {
        let init_ptr = fabushi_wasm_init(1_796_601_600_000.0, 480, 420.0, 780.0);
        let _ = unsafe { take_result(init_ptr) };

        let invoke_app = |payload: &str| -> serde_json::Value {
            let p = fabushi_app_alloc(payload.len());
            unsafe { std::ptr::copy_nonoverlapping(payload.as_ptr(), p, payload.len()) };
            let out = fabushi_app_invoke(p, payload.len());
            fabushi_app_dealloc(p, payload.len());
            let len = fabushi_app_result_len();
            assert!(!out.is_null() && len > 0);
            let bytes = unsafe { std::slice::from_raw_parts(out, len) };
            let s = std::str::from_utf8(bytes).expect("utf8").to_string();
            fabushi_app_dealloc(out, len);
            serde_json::from_str(&s).expect("json")
        };

        let listed = invoke_app(r#"{"op":"list_tools"}"#);
        assert_eq!(listed["ok"], true);
        assert_eq!(listed["result"]["tools"].as_array().unwrap().len(), 5);

        let res = invoke_app(r#"{"op":"read_resource","uri":"miniapp://fabushi/sutras"}"#);
        assert_eq!(res["ok"], true);
        assert_eq!(res["result"]["total"], 8);

        let ui_only = invoke_app(r#"{"op":"ai_tool","tool":"fabushi_switch_tab","args":{"tab":"zen_room"}}"#);
        assert_eq!(ui_only["ok"], false);
        assert_eq!(ui_only["requiresUi"], true);
        assert_eq!(ui_only["code"], "REQUIRES_UI");
    }

    #[test]
    fn dispatch_lite_compresses_progress_payload_over_40x_and_falls_back_cleanly() {
        let init_ptr = fabushi_wasm_init(20_000.0, 480, 420.0, 780.0);
        let _ = unsafe { take_result(init_ptr) };

        let started = call_str(
            fabushi_wasm_dispatch,
            r#"{"type":"transfer_session_started","session_id":"lite_s1","content_title":"金刚经","content_kind":"佛典经文","target_countries":["ALL"],"total_bytes":1048576,"chunk_size_bytes":262144,"total_chunks":4}"#,
        );
        let rev0 = started["ui_revision"].as_u64().unwrap();

        let ack_payload = r#"{"type":"transfer_chunk_acked","session_id":"lite_s1","chunk_index":0,"chunk_bytes":262144,"received_bytes":262144,"total_bytes":1048576,"throughput_bps":2097152,"country_code":"JP"}"#;
        let p_full = wasm_alloc(ack_payload.len());
        unsafe { std::ptr::copy_nonoverlapping(ack_payload.as_ptr(), p_full, ack_payload.len()) };
        let full_out = fabushi_wasm_dispatch(p_full, ack_payload.len());
        wasm_dealloc(p_full, ack_payload.len());
        let full_json = unsafe { take_result(full_out) };

        let ack_payload_2 = r#"{"type":"transfer_chunk_acked","session_id":"lite_s1","chunk_index":1,"chunk_bytes":262144,"received_bytes":524288,"total_bytes":1048576,"throughput_bps":2621440,"country_code":"US"}"#;
        let p_lite = wasm_alloc(ack_payload_2.len());
        unsafe { std::ptr::copy_nonoverlapping(ack_payload_2.as_ptr(), p_lite, ack_payload_2.len()) };
        let lite_out = fabushi_wasm_dispatch_lite(p_lite, ack_payload_2.len());
        wasm_dealloc(p_lite, ack_payload_2.len());
        let lite_json = unsafe { take_result(lite_out) };

        // Full `fabushi_wasm_dispatch` is now ~50.6KB (down from ~75KB after omitting legacy draw_commands),
        // and `dispatch_lite` with scene (~1.38KB) is still >30x smaller (and >45x smaller with want_scene:false).
        assert!(
            full_json.len() < 60_000,
            "full dispatch without legacy draw_commands should be <60KB, got {} B",
            full_json.len()
        );
        assert!(
            lite_json.len() < 1_600 && lite_json.len() * 30 < full_json.len(),
            "dispatch_lite ({} B) must be <1.6KB and >30x smaller than full dispatch ({} B)",
            lite_json.len(),
            full_json.len()
        );
        let lite_val: serde_json::Value = serde_json::from_str(&lite_json).unwrap();
        assert_eq!(lite_val["ui_revision"].as_u64().unwrap(), rev0);
        assert!(lite_val.get("snapshot").is_none());
        assert!(lite_val.get("draw_commands").is_none());
        assert_eq!(lite_val["live_metrics"]["verified_bytes_sent"], 524288);
        assert_eq!(lite_val["live_metrics"]["transfer_chunks_acked"], 2);
        assert_eq!(lite_val["live_metrics"]["global_sent_count"], 2);
        assert_eq!(lite_val["live_metrics"]["current_sending_country"], "美国");
        assert!(lite_val["home_frame"].is_object());

        let local_val = call_str(
            fabushi_wasm_dispatch_lite,
            r#"{"type":"transfer_local_progress","session_id":"lite_s1","loopback_rounds":4,"field_pulses":2,"bytes_delta":65536,"throughput_bps":3000000}"#,
        );
        assert_eq!(local_val["ui_revision"].as_u64().unwrap(), rev0);
        assert!(local_val.get("snapshot").is_none());
        assert_eq!(local_val["live_metrics"]["loopback_count"], 4);
        assert_eq!(local_val["live_metrics"]["field_broadcast_count"], 2);
        assert_eq!(local_val["live_metrics"]["verified_bytes_sent"], 589824);

        // Non-progress commands fall back safely to full snapshot envelope (still omitting draw_commands).
        let fallback_val = call_str(fabushi_wasm_dispatch_lite, r#"{"type":"toggle_looping"}"#);
        assert_eq!(fallback_val["snapshot"]["is_looping"], true);
        assert!(fallback_val.get("draw_commands").is_none());
        assert!(fallback_val["ui_revision"].as_u64().unwrap() > rev0);
    }

    #[test]
    fn dispatch_lite_want_scene_false_omits_frames_and_clear_toast_stays_lite() {
        let init_ptr = fabushi_wasm_init(30_000.0, 480, 420.0, 780.0);
        let _ = unsafe { take_result(init_ptr) };

        let started = call_str(
            fabushi_wasm_dispatch,
            r#"{"type":"transfer_session_started","session_id":"lite_bg1","content_title":"金刚经","content_kind":"佛典经文","target_countries":["ALL"],"total_bytes":1048576,"chunk_size_bytes":262144,"total_chunks":4}"#,
        );
        let rev0 = started["ui_revision"].as_u64().unwrap();

        let ack_bg = r#"{"type":"transfer_chunk_acked","session_id":"lite_bg1","chunk_index":0,"chunk_bytes":262144,"received_bytes":262144,"total_bytes":1048576,"throughput_bps":2097152,"country_code":"JP","want_scene":false}"#;
        let p = wasm_alloc(ack_bg.len());
        unsafe { std::ptr::copy_nonoverlapping(ack_bg.as_ptr(), p, ack_bg.len()) };
        let out = fabushi_wasm_dispatch_lite(p, ack_bg.len());
        wasm_dealloc(p, ack_bg.len());
        let bg_json = unsafe { take_result(out) };

        let ack_scene = r#"{"type":"transfer_chunk_acked","session_id":"lite_bg1","chunk_index":1,"chunk_bytes":262144,"received_bytes":524288,"total_bytes":1048576,"throughput_bps":2097152,"country_code":"US","want_scene":true}"#;
        let p2 = wasm_alloc(ack_scene.len());
        unsafe { std::ptr::copy_nonoverlapping(ack_scene.as_ptr(), p2, ack_scene.len()) };
        let out2 = fabushi_wasm_dispatch_lite(p2, ack_scene.len());
        wasm_dealloc(p2, ack_scene.len());
        let scene_json = unsafe { take_result(out2) };

        assert!(
            bg_json.len() < 1_200 && bg_json.len() + 200 < scene_json.len(),
            "want_scene:false ({} B) must be <1.2KB and >200B smaller than want_scene:true ({} B)",
            bg_json.len(),
            scene_json.len()
        );
        let bg_val: serde_json::Value = serde_json::from_str(&bg_json).unwrap();
        assert_eq!(bg_val["ui_revision"].as_u64().unwrap(), rev0);
        assert!(bg_val.get("snapshot").is_none());
        assert!(bg_val.get("home_frame").is_none());
        assert!(bg_val.get("zen_frame").is_none());
        assert!(bg_val.get("draw_commands").is_none());
        assert_eq!(bg_val["live_metrics"]["verified_bytes_sent"], 262144);
        assert_eq!(bg_val["live_metrics"]["current_sending_country"], "日本");

        let local_bg = call_str(
            fabushi_wasm_dispatch_lite,
            r#"{"type":"transfer_local_progress","session_id":"lite_bg1","loopback_rounds":8,"field_pulses":1,"bytes_delta":65536,"throughput_bps":2500000,"want_scene":false}"#,
        );
        assert!(local_bg.get("home_frame").is_none());
        assert!(local_bg.get("zen_frame").is_none());
        assert_eq!(local_bg["live_metrics"]["loopback_count"], 8);

        // Complete transfer (sets toast_message), then clear_toast via dispatch_lite:
        // must clear WASM toast_message without bumping ui_revision or cloning snapshot.
        let completed = call_str(
            fabushi_wasm_dispatch,
            r#"{"type":"transfer_completed","session_id":"lite_bg1","verified_bytes":327680,"sha256":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","delivered_nodes":["JP"],"total_transfer_bytes":327680,"total_transfer_count":1,"leaderboard":null}"#,
        );
        assert!(completed["snapshot"]["toast_message"].is_string());
        let rev_after_done = completed["ui_revision"].as_u64().unwrap();

        let cleared = call_str(
            fabushi_wasm_dispatch_lite,
            r#"{"type":"clear_toast","want_scene":false}"#,
        );
        assert_eq!(cleared["ui_revision"].as_u64().unwrap(), rev_after_done);
        assert!(cleared.get("snapshot").is_none());
        assert!(cleared.get("home_frame").is_none());

        let snap_after = serde_json::from_str::<serde_json::Value>(&unsafe {
            take_result(fabushi_wasm_snapshot())
        })
        .unwrap();
        assert!(snap_after["snapshot"]["toast_message"].is_null());
        assert!(snap_after.get("draw_commands").is_none());
    }
}
