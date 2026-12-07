//! Low-level `fabushi_host` WASM import FFI bridge (and native thread-local mock host).
//!
//! Isolated here so `wasm_abi.rs`, `manifest.rs`, `bridge.rs`, and `ui.rs` remain `#![forbid(unsafe_code)]`.

pub const HOST_ERR_INVALID_ARGS: i32 = -1;
pub const HOST_ERR_NOT_FOUND: i32 = -2;
pub const HOST_ERR_PERMISSION_DENIED: i32 = -3;
pub const HOST_ERR_BUFFER_TOO_SMALL: i32 = -4;
pub const HOST_ERR_QUOTA_EXCEEDED: i32 = -5;
pub const HOST_ERR_IO_OR_INTERNAL: i32 = -6;
pub const HOST_ERR_LIMIT_EXCEEDED: i32 = -7;

pub const STORAGE_NS_LOCAL: i32 = 0;
pub const STORAGE_NS_SYNC: i32 = 1;
const MAX_STORAGE_READ_BYTES: usize = 1024 * 1024;
const MAX_FILE_META_BYTES: usize = 256 * 1024;
const MAX_FILE_READ_PER_CALL: usize = 1024 * 1024;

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
pub mod native_mock {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    const LOCAL_MAX_VALUE_BYTES: usize = 65_536;
    const SYNC_MAX_VALUE_BYTES: usize = 4096;

    #[derive(Debug, Clone)]
    pub struct MockHostFile {
        pub file_name: String,
        pub mime_type: String,
        pub size_bytes: u64,
        pub sha256: String,
        pub text_preview: Option<String>,
        pub bytes: Vec<u8>,
    }

    #[derive(Default)]
    pub(crate) struct MockHostStore {
        pub(crate) enabled: bool,
        pub(crate) local: BTreeMap<String, String>,
        pub(crate) sync: BTreeMap<String, String>,
        pub(crate) files: BTreeMap<i32, MockHostFile>,
        pub(crate) events: Vec<(String, serde_json::Value)>,
    }

    thread_local! {
        pub(crate) static MOCK_HOST: RefCell<MockHostStore> = RefCell::new(MockHostStore::default());
    }

    /// RAII native mock host for testing `FabushiWasmApp` plugins without a WASM runtime.
    pub struct MockHostContext;

    impl MockHostContext {
        pub fn new() -> Self {
            MOCK_HOST.with(|cell| {
                *cell.borrow_mut() = MockHostStore {
                    enabled: true,
                    ..MockHostStore::default()
                };
            });
            Self
        }

        pub fn register_file(&self, handle_id: i32, file: MockHostFile) {
            MOCK_HOST.with(|cell| {
                cell.borrow_mut().files.insert(handle_id, file);
            });
        }

        pub fn local_snapshot(&self) -> BTreeMap<String, String> {
            MOCK_HOST.with(|cell| cell.borrow().local.clone())
        }

        pub fn sync_snapshot(&self) -> BTreeMap<String, String> {
            MOCK_HOST.with(|cell| cell.borrow().sync.clone())
        }

        pub fn events(&self) -> Vec<(String, serde_json::Value)> {
            MOCK_HOST.with(|cell| cell.borrow().events.clone())
        }
    }

    impl Default for MockHostContext {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Drop for MockHostContext {
        fn drop(&mut self) {
            MOCK_HOST.with(|cell| {
                *cell.borrow_mut() = MockHostStore::default();
            });
        }
    }

    pub(crate) fn raw_storage_get(ns: i32, key: &str) -> Result<Option<String>, i32> {
        MOCK_HOST.with(|cell| {
            let store = cell.borrow();
            if !store.enabled {
                return Err(HOST_ERR_INVALID_ARGS);
            }
            let map = match ns {
                STORAGE_NS_LOCAL => &store.local,
                STORAGE_NS_SYNC => &store.sync,
                _ => return Err(HOST_ERR_INVALID_ARGS),
            };
            Ok(map.get(key).cloned())
        })
    }

    pub(crate) fn raw_storage_set(ns: i32, key: &str, value: &str) -> Result<(), i32> {
        MOCK_HOST.with(|cell| {
            let mut store = cell.borrow_mut();
            if !store.enabled {
                return Err(HOST_ERR_INVALID_ARGS);
            }
            match ns {
                STORAGE_NS_LOCAL => {
                    if value.len() > LOCAL_MAX_VALUE_BYTES {
                        return Err(HOST_ERR_QUOTA_EXCEEDED);
                    }
                    store.local.insert(key.to_string(), value.to_string());
                    Ok(())
                }
                STORAGE_NS_SYNC => {
                    if value.len() > SYNC_MAX_VALUE_BYTES {
                        return Err(HOST_ERR_QUOTA_EXCEEDED);
                    }
                    store.sync.insert(key.to_string(), value.to_string());
                    Ok(())
                }
                _ => Err(HOST_ERR_INVALID_ARGS),
            }
        })
    }

    pub(crate) fn raw_storage_delete(ns: i32, key: &str) -> Result<(), i32> {
        MOCK_HOST.with(|cell| {
            let mut store = cell.borrow_mut();
            if !store.enabled {
                return Err(HOST_ERR_INVALID_ARGS);
            }
            let map = match ns {
                STORAGE_NS_LOCAL => &mut store.local,
                STORAGE_NS_SYNC => &mut store.sync,
                _ => return Err(HOST_ERR_INVALID_ARGS),
            };
            map.remove(key);
            Ok(())
        })
    }

    pub(crate) fn raw_file_meta(handle_id: i32) -> Result<String, i32> {
        MOCK_HOST.with(|cell| {
            let store = cell.borrow();
            if !store.enabled {
                return Err(HOST_ERR_INVALID_ARGS);
            }
            let Some(file) = store.files.get(&handle_id) else {
                return Err(HOST_ERR_NOT_FOUND);
            };
            let val = serde_json::json!({
                "handle_id": handle_id,
                "file_name": file.file_name,
                "mime_type": file.mime_type,
                "size_bytes": file.size_bytes,
                "sha256": file.sha256,
                "text_preview": file.text_preview,
            });
            serde_json::to_string(&val).map_err(|_| HOST_ERR_IO_OR_INTERNAL)
        })
    }

    pub(crate) fn raw_file_read(handle_id: i32, offset: i64, buf: &mut [u8]) -> Result<usize, i32> {
        if offset < 0 {
            return Err(HOST_ERR_INVALID_ARGS);
        }
        if buf.is_empty() {
            return Ok(0);
        }
        MOCK_HOST.with(|cell| {
            let store = cell.borrow();
            if !store.enabled {
                return Err(HOST_ERR_INVALID_ARGS);
            }
            let Some(file) = store.files.get(&handle_id) else {
                return Err(HOST_ERR_NOT_FOUND);
            };
            let off = offset as usize;
            if off >= file.bytes.len() {
                return Ok(0);
            }
            let req = buf.len().min(MAX_FILE_READ_PER_CALL);
            let n = req.min(file.bytes.len() - off);
            buf[..n].copy_from_slice(&file.bytes[off..off + n]);
            Ok(n)
        })
    }

    pub(crate) fn raw_emit_event(kind: &str, payload_json: &str) -> Result<(), i32> {
        MOCK_HOST.with(|cell| {
            let mut store = cell.borrow_mut();
            if !store.enabled {
                return Err(HOST_ERR_INVALID_ARGS);
            }
            let val: serde_json::Value =
                serde_json::from_str(payload_json).unwrap_or(serde_json::Value::Null);
            store.events.push((kind.to_string(), val));
            Ok(())
        })
    }
}

pub(crate) fn call_storage_get(ns: i32, key: &str) -> Result<Option<String>, i32> {
    #[cfg(target_arch = "wasm32")]
    {
        let kb = key.as_bytes();
        let needed = unsafe { storage_get(ns, kb.as_ptr() as i32, kb.len() as i32, 0, 0) };
        if needed == HOST_ERR_NOT_FOUND {
            return Ok(None);
        }
        if needed < 0 {
            return Err(needed);
        }
        if needed == 0 {
            return Ok(Some(String::new()));
        }
        let n = needed as usize;
        if n > MAX_STORAGE_READ_BYTES {
            return Err(HOST_ERR_LIMIT_EXCEEDED);
        }
        let mut buf = vec![0u8; n];
        let written = unsafe {
            storage_get(
                ns,
                kb.as_ptr() as i32,
                kb.len() as i32,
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
        native_mock::raw_storage_get(ns, key)
    }
}

pub(crate) fn call_storage_set(ns: i32, key: &str, value: &str) -> Result<(), i32> {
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
        native_mock::raw_storage_set(ns, key, value)
    }
}

pub(crate) fn call_storage_delete(ns: i32, key: &str) -> Result<(), i32> {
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
        native_mock::raw_storage_delete(ns, key)
    }
}

pub(crate) fn call_file_meta(handle_id: i32) -> Result<String, i32> {
    #[cfg(target_arch = "wasm32")]
    {
        let needed = unsafe { file_meta(handle_id, 0, 0) };
        if needed < 0 {
            return Err(needed);
        }
        let n = needed as usize;
        if n == 0 || n > MAX_FILE_META_BYTES {
            return Err(HOST_ERR_LIMIT_EXCEEDED);
        }
        let mut buf = vec![0u8; n];
        let written = unsafe { file_meta(handle_id, buf.as_mut_ptr() as i32, buf.len() as i32) };
        if written < 0 {
            return Err(written);
        }
        buf.truncate((written as usize).min(buf.len()));
        String::from_utf8(buf).map_err(|_| HOST_ERR_IO_OR_INTERNAL)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        native_mock::raw_file_meta(handle_id)
    }
}

pub(crate) fn call_file_read(handle_id: i32, offset: i64, buf: &mut [u8]) -> Result<usize, i32> {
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
        native_mock::raw_file_read(handle_id, offset, buf)
    }
}

pub(crate) fn call_emit_event(kind: &str, payload_json: &str) -> Result<(), i32> {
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
        native_mock::raw_emit_event(kind, payload_json)
    }
}
