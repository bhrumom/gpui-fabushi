//! Zero-unsafe WebAssembly binary validator and deterministic fuel/memory-budgeted
//! portable logic sandbox (`WasmLogicRuntime`) for `.fapp` `logic/plugin.wasm` modules.
//!
//! Runs identically on Desktop, iOS (zero JIT — App Store 3.3.2 compliant), Android,
//! and offline CI without external JIT engines, while exposing [`WasmSandboxBackend`]
//! so hosts may optionally attach specialized runtimes behind the same capability-fenced API.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub use super::wasm_interp::DeterministicWasmInterpreter;
pub use super::wasmi_backend::{
    DEFAULT_WASMI_MODULE_CACHE_CAP, MAX_WASM_RESULT_BYTES, WasmiModuleCache, WasmiSandboxBackend,
};

/// Default hard resource bounds for `.fapp` WASM modules.
pub const DEFAULT_WASM_MAX_MODULE_BYTES: usize = 16 * 1024 * 1024;
pub const DEFAULT_WASM_MAX_MEMORY_PAGES: u32 = 256; // 16 MiB linear memory
pub const DEFAULT_WASM_MAX_FUNCTIONS: usize = 16_384;
pub const DEFAULT_WASM_MAX_EXPORTS: usize = 4_096;
pub const DEFAULT_WASM_DEFAULT_FUEL: u64 = 100_000;
pub const DEFAULT_WASM_MAX_CALL_DEPTH: usize = 64;
pub const WASM_PAGE_BYTES: usize = 65_536;

/// Resource bounds tuned for full Rust `wasm32-unknown-unknown` headless `.fapp` tool invocations
/// (e.g. `serde_json` + streaming file handles under zero-JIT `wasmi`).
pub const DEFAULT_HEADLESS_WASM_FUEL: u64 = 50_000_000;
pub const DEFAULT_HEADLESS_WASM_MAX_CALL_DEPTH: usize = 512;
pub const DEFAULT_HEADLESS_WASM_MAX_MEMORY_PAGES: u32 = 512; // 32 MiB linear memory

/// Allowed WASM import module namespaces for portable `.fapp` logic plugins.
pub const ALLOWED_WASM_IMPORT_MODULES: &[&str] = &["fabushi_host", "env", "wbg", "__wbindgen_placeholder__"];

/// Errors raised during WASM validation or fuel/memory-budgeted execution.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum WasmError {
    #[error("WASM module size {size} exceeds maximum allowed {max} bytes")]
    ModuleTooLarge { size: usize, max: usize },
    #[error("invalid WASM magic header or unsupported binary version")]
    InvalidMagicOrVersion,
    #[error("malformed WASM binary at byte offset {offset}: {reason}")]
    MalformedBinary { offset: usize, reason: String },
    #[error("out-of-order WASM section id {section_id}")]
    OutOfOrderSection { section_id: u8 },
    #[error("disallowed WASM import `{module}.{name}`")]
    DisallowedImport { module: String, name: String },
    #[error("WASM linear memory limit exceeded: requested {requested_pages} pages (max {max_pages})")]
    MemoryBudgetExceeded { requested_pages: u32, max_pages: u32 },
    #[error("WASM function count {count} exceeds maximum {max}")]
    TooManyFunctions { count: usize, max: usize },
    #[error("WASM export `{name}` not found")]
    ExportNotFound { name: String },
    #[error("WASM argument mismatch for `{name}`: expected {expected} args, got {got}")]
    ArgumentMismatch {
        name: String,
        expected: usize,
        got: usize,
    },
    #[error("WASM execution halted: fuel budget exhausted ({fuel_limit} steps)")]
    FuelExhausted { fuel_limit: u64 },
    #[error("WASM execution trapped: {reason}")]
    Trap { reason: String },
    #[error("WASM call stack depth exceeded limit ({max_depth})")]
    CallStackOverflow { max_depth: usize },
    #[error("unsupported WASM opcode `0x{opcode:02x}` in deterministic interpreter")]
    UnsupportedOpcode { opcode: u8 },
}

/// Resource and import sandbox limits enforced by [`WasmLogicRuntime`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmSandboxLimits {
    pub max_module_bytes: usize,
    pub max_memory_pages: u32,
    pub max_functions: usize,
    pub max_exports: usize,
    pub fuel_budget: u64,
    pub max_call_depth: usize,
    pub allowed_import_modules: BTreeSet<String>,
}

impl Default for WasmSandboxLimits {
    fn default() -> Self {
        Self {
            max_module_bytes: DEFAULT_WASM_MAX_MODULE_BYTES,
            max_memory_pages: DEFAULT_WASM_MAX_MEMORY_PAGES,
            max_functions: DEFAULT_WASM_MAX_FUNCTIONS,
            max_exports: DEFAULT_WASM_MAX_EXPORTS,
            fuel_budget: DEFAULT_WASM_DEFAULT_FUEL,
            max_call_depth: DEFAULT_WASM_MAX_CALL_DEPTH,
            allowed_import_modules: ALLOWED_WASM_IMPORT_MODULES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        }
    }
}

impl WasmSandboxLimits {
    /// Preset sized for full Rust `wasm32-unknown-unknown` headless `.fapp` tool invocations
    /// (50M fuel, 512 call depth, 32 MiB linear memory, `"fabushi_host"` import namespace).
    pub fn for_headless_tool() -> Self {
        Self {
            max_module_bytes: DEFAULT_WASM_MAX_MODULE_BYTES,
            max_memory_pages: DEFAULT_HEADLESS_WASM_MAX_MEMORY_PAGES,
            max_functions: DEFAULT_WASM_MAX_FUNCTIONS,
            max_exports: DEFAULT_WASM_MAX_EXPORTS,
            fuel_budget: DEFAULT_HEADLESS_WASM_FUEL,
            max_call_depth: DEFAULT_HEADLESS_WASM_MAX_CALL_DEPTH,
            allowed_import_modules: ALLOWED_WASM_IMPORT_MODULES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WasmValType {
    I32,
    I64,
    F32,
    F64,
    Other(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WasmVal {
    I32(i32),
    I64(i64),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmFuncType {
    pub params: Vec<WasmValType>,
    pub results: Vec<WasmValType>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmImport {
    pub module: String,
    pub name: String,
    pub kind: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmExport {
    pub name: String,
    pub kind: u8,
    pub index: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ParsedCodeBody {
    pub(super) local_count: usize,
    pub(super) instructions: Vec<u8>,
}

/// Verified metadata and parsed bytecode summary for a `.fapp` WASM module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidatedWasmModule {
    pub sha256: String,
    pub byte_len: usize,
    pub types: Vec<WasmFuncType>,
    pub imports: Vec<WasmImport>,
    pub imported_func_count: usize,
    pub defined_func_type_indices: Vec<u32>,
    pub exports: Vec<WasmExport>,
    pub initial_memory_pages: u32,
    pub max_memory_pages: Option<u32>,
    #[serde(skip)]
    pub(super) code_bodies: Vec<ParsedCodeBody>,
    #[serde(skip)]
    pub(super) raw_bytes: Arc<Vec<u8>>,
}

impl ValidatedWasmModule {
    pub fn exported_function_names(&self) -> Vec<String> {
        self.exports
            .iter()
            .filter(|e| e.kind == 0)
            .map(|e| e.name.clone())
            .collect()
    }
}

/// Outcome of a single metered WASM export execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WasmExecutionResult {
    pub values: Vec<WasmVal>,
    pub fuel_consumed: u64,
    pub memory_bytes_allocated: usize,
}

/// Pluggable execution backend trait for portable WASM logic plugins.
pub trait WasmSandboxBackend: Send + Sync {
    fn execute_export(
        &self,
        module: &ValidatedWasmModule,
        export_name: &str,
        args: &[WasmVal],
        limits: &WasmSandboxLimits,
    ) -> Result<WasmExecutionResult, WasmError>;
}

/// Portable, zero-JIT WASM logic validator and metered execution runtime.
#[derive(Clone)]
pub struct WasmLogicRuntime {
    limits: WasmSandboxLimits,
    backend: Arc<dyn WasmSandboxBackend>,
}

impl Default for WasmLogicRuntime {
    fn default() -> Self {
        Self::new(WasmSandboxLimits::default())
    }
}

impl WasmLogicRuntime {
    pub fn new(limits: WasmSandboxLimits) -> Self {
        Self::with_wasmi(limits)
    }

    pub fn with_wasmi(limits: WasmSandboxLimits) -> Self {
        Self {
            limits,
            backend: Arc::new(WasmiSandboxBackend::default()),
        }
    }

    pub fn with_deterministic_interpreter(limits: WasmSandboxLimits) -> Self {
        Self {
            limits,
            backend: Arc::new(DeterministicWasmInterpreter),
        }
    }

    pub fn with_backend(
        limits: WasmSandboxLimits,
        backend: Arc<dyn WasmSandboxBackend>,
    ) -> Self {
        Self { limits, backend }
    }

    pub fn limits(&self) -> &WasmSandboxLimits {
        &self.limits
    }

    pub fn validate(&self, bytes: &[u8]) -> Result<ValidatedWasmModule, WasmError> {
        validate_wasm_module(bytes, &self.limits)
    }

    pub fn execute_export(
        &self,
        module: &ValidatedWasmModule,
        export_name: &str,
        args: &[WasmVal],
    ) -> Result<WasmExecutionResult, WasmError> {
        self.backend
            .execute_export(module, export_name, args, &self.limits)
    }
}

/// Pure-Rust, zero-unsafe, zero-JIT deterministic WASM interpreter with strict fuel & call-depth limits.

/// Validates a WebAssembly MVP/1.0 binary against structural, import, and memory limits.
pub fn validate_wasm_module(
    bytes: &[u8],
    limits: &WasmSandboxLimits,
) -> Result<ValidatedWasmModule, WasmError> {
    if bytes.len() > limits.max_module_bytes {
        return Err(WasmError::ModuleTooLarge {
            size: bytes.len(),
            max: limits.max_module_bytes,
        });
    }
    if bytes.len() < 8 || &bytes[0..4] != b"\0asm" || &bytes[4..8] != b"\x01\0\0\0" {
        return Err(WasmError::InvalidMagicOrVersion);
    }

    let mut pos = 8usize;
    let mut last_section_order = 0u8;
    let mut types = Vec::new();
    let mut imports = Vec::new();
    let mut imported_func_count = 0usize;
    let mut defined_func_type_indices = Vec::new();
    let mut exports = Vec::new();
    let mut initial_memory_pages = 0u32;
    let mut max_memory_pages = None;
    let mut code_bodies = Vec::new();

    while pos < bytes.len() {
        let sec_id = bytes[pos];
        pos += 1;
        let sec_len = read_leb_u32_slice(bytes, &mut pos)? as usize;
        let sec_end = pos
            .checked_add(sec_len)
            .filter(|&e| e <= bytes.len())
            .ok_or(WasmError::MalformedBinary {
                offset: pos,
                reason: "section extends past EOF".to_string(),
            })?;
        let sec = &bytes[pos..sec_end];
        pos = sec_end;

        if sec_id != 0 {
            let order_rank = if sec_id == 12 { 10 } else if sec_id >= 10 { sec_id + 1 } else { sec_id };
            if order_rank <= last_section_order || sec_id > 12 {
                return Err(WasmError::OutOfOrderSection { section_id: sec_id });
            }
            last_section_order = order_rank;
        }

        let mut sp = 0usize;
        match sec_id {
            1 => {
                // Type section
                let count = read_leb_u32_slice(sec, &mut sp)? as usize;
                for _ in 0..count {
                    let form = read_byte(sec, &mut sp)?;
                    if form != 0x60 {
                        return Err(WasmError::MalformedBinary {
                            offset: sp,
                            reason: format!("expected functype 0x60, got 0x{form:02x}"),
                        });
                    }
                    let p_len = read_leb_u32_slice(sec, &mut sp)? as usize;
                    let mut params = Vec::with_capacity(p_len.min(64));
                    for _ in 0..p_len {
                        params.push(decode_valtype(read_byte(sec, &mut sp)?));
                    }
                    let r_len = read_leb_u32_slice(sec, &mut sp)? as usize;
                    let mut results = Vec::with_capacity(r_len.min(16));
                    for _ in 0..r_len {
                        results.push(decode_valtype(read_byte(sec, &mut sp)?));
                    }
                    types.push(WasmFuncType { params, results });
                }
            }
            2 => {
                // Import section
                let count = read_leb_u32_slice(sec, &mut sp)? as usize;
                for _ in 0..count {
                    let module_name = read_wasm_name(sec, &mut sp)?;
                    let field_name = read_wasm_name(sec, &mut sp)?;
                    if !limits.allowed_import_modules.contains(&module_name) {
                        return Err(WasmError::DisallowedImport {
                            module: module_name,
                            name: field_name,
                        });
                    }
                    let kind = read_byte(sec, &mut sp)?;
                    match kind {
                        0x00 => {
                            let _ty_idx = read_leb_u32_slice(sec, &mut sp)?;
                            imported_func_count += 1;
                        }
                        0x01 => {
                            let _elem_ty = read_byte(sec, &mut sp)?;
                            let _ = read_limits(sec, &mut sp)?;
                        }
                        0x02 => {
                            let (init, max) = read_limits(sec, &mut sp)?;
                            check_memory_limits(init, max, limits.max_memory_pages)?;
                            initial_memory_pages = initial_memory_pages.max(init);
                            max_memory_pages = max;
                        }
                        0x03 => {
                            let _val_ty = read_byte(sec, &mut sp)?;
                            let _mutability = read_byte(sec, &mut sp)?;
                        }
                        _ => {
                            return Err(WasmError::MalformedBinary {
                                offset: sp,
                                reason: format!("invalid import kind 0x{kind:02x}"),
                            });
                        }
                    }
                    imports.push(WasmImport {
                        module: module_name,
                        name: field_name,
                        kind,
                    });
                }
            }
            3 => {
                // Function section
                let count = read_leb_u32_slice(sec, &mut sp)? as usize;
                if imported_func_count + count > limits.max_functions {
                    return Err(WasmError::TooManyFunctions {
                        count: imported_func_count + count,
                        max: limits.max_functions,
                    });
                }
                for _ in 0..count {
                    defined_func_type_indices.push(read_leb_u32_slice(sec, &mut sp)?);
                }
            }
            5 => {
                // Memory section
                let count = read_leb_u32_slice(sec, &mut sp)? as usize;
                for _ in 0..count {
                    let (init, max) = read_limits(sec, &mut sp)?;
                    check_memory_limits(init, max, limits.max_memory_pages)?;
                    initial_memory_pages = initial_memory_pages.max(init);
                    max_memory_pages = max;
                }
            }
            7 => {
                // Export section
                let count = read_leb_u32_slice(sec, &mut sp)? as usize;
                if count > limits.max_exports {
                    return Err(WasmError::MalformedBinary {
                        offset: sp,
                        reason: format!("export count {count} exceeds max {}", limits.max_exports),
                    });
                }
                let mut seen = BTreeMap::new();
                for _ in 0..count {
                    let name = read_wasm_name(sec, &mut sp)?;
                    let kind = read_byte(sec, &mut sp)?;
                    let index = read_leb_u32_slice(sec, &mut sp)?;
                    if seen.insert(name.clone(), ()).is_some() {
                        return Err(WasmError::MalformedBinary {
                            offset: sp,
                            reason: format!("duplicate export `{name}`"),
                        });
                    }
                    exports.push(WasmExport { name, kind, index });
                }
            }
            10 => {
                // Code section
                let count = read_leb_u32_slice(sec, &mut sp)? as usize;
                if count != defined_func_type_indices.len() {
                    return Err(WasmError::MalformedBinary {
                        offset: sp,
                        reason: format!(
                            "code body count {count} does not match function count {}",
                            defined_func_type_indices.len()
                        ),
                    });
                }
                for _ in 0..count {
                    let body_len = read_leb_u32_slice(sec, &mut sp)? as usize;
                    let body_end = sp.checked_add(body_len).filter(|&e| e <= sec.len()).ok_or(
                        WasmError::MalformedBinary {
                            offset: sp,
                            reason: "code body extends past section".to_string(),
                        },
                    )?;
                    let body_slice = &sec[sp..body_end];
                    sp = body_end;
                    let mut bp = 0usize;
                    let local_groups = read_leb_u32_slice(body_slice, &mut bp)? as usize;
                    let mut local_count = 0usize;
                    for _ in 0..local_groups {
                        let n = read_leb_u32_slice(body_slice, &mut bp)? as usize;
                        let _ty = read_byte(body_slice, &mut bp)?;
                        local_count = local_count.saturating_add(n);
                    }
                    code_bodies.push(ParsedCodeBody {
                        local_count,
                        instructions: body_slice[bp..].to_vec(),
                    });
                }
            }
            _ => {}
        }
    }

    let mut hasher = Sha256::new();
    hasher.update(bytes);
    Ok(ValidatedWasmModule {
        sha256: hex::encode(hasher.finalize()),
        byte_len: bytes.len(),
        types,
        imports,
        imported_func_count,
        defined_func_type_indices,
        exports,
        initial_memory_pages,
        max_memory_pages,
        code_bodies,
        raw_bytes: Arc::new(bytes.to_vec()),
    })
}

fn check_memory_limits(init: u32, max: Option<u32>, cap: u32) -> Result<(), WasmError> {
    if init > cap {
        return Err(WasmError::MemoryBudgetExceeded {
            requested_pages: init,
            max_pages: cap,
        });
    }
    if let Some(m) = max {
        if m < init {
            return Err(WasmError::MalformedBinary {
                offset: 0,
                reason: "memory max < initial".to_string(),
            });
        }
        if m > cap {
            return Err(WasmError::MemoryBudgetExceeded {
                requested_pages: m,
                max_pages: cap,
            });
        }
    }
    Ok(())
}

fn decode_valtype(b: u8) -> WasmValType {
    match b {
        0x7F => WasmValType::I32,
        0x7E => WasmValType::I64,
        0x7D => WasmValType::F32,
        0x7C => WasmValType::F64,
        other => WasmValType::Other(other),
    }
}

fn read_byte(buf: &[u8], pos: &mut usize) -> Result<u8, WasmError> {
    let b = *buf.get(*pos).ok_or(WasmError::MalformedBinary {
        offset: *pos,
        reason: "unexpected EOF".to_string(),
    })?;
    *pos += 1;
    Ok(b)
}

fn read_limits(buf: &[u8], pos: &mut usize) -> Result<(u32, Option<u32>), WasmError> {
    let flags = read_byte(buf, pos)?;
    let init = read_leb_u32_slice(buf, pos)?;
    let max = match flags {
        0x00 => None,
        0x01 | 0x03 => Some(read_leb_u32_slice(buf, pos)?),
        _ => {
            return Err(WasmError::MalformedBinary {
                offset: *pos,
                reason: format!("invalid limits flag 0x{flags:02x}"),
            });
        }
    };
    Ok((init, max))
}

fn read_wasm_name(buf: &[u8], pos: &mut usize) -> Result<String, WasmError> {
    let len = read_leb_u32_slice(buf, pos)? as usize;
    let end = pos
        .checked_add(len)
        .filter(|&e| e <= buf.len())
        .ok_or(WasmError::MalformedBinary {
            offset: *pos,
            reason: "name extends past EOF".to_string(),
        })?;
    let s = std::str::from_utf8(&buf[*pos..end]).map_err(|_| WasmError::MalformedBinary {
        offset: *pos,
        reason: "invalid UTF-8 in WASM name".to_string(),
    })?;
    *pos = end;
    Ok(s.to_string())
}

pub(super) fn read_leb_u32_slice(buf: &[u8], pos: &mut usize) -> Result<u32, WasmError> {
    let mut result = 0u32;
    let mut shift = 0u32;
    for _ in 0..5 {
        let byte = read_byte(buf, pos)?;
        result |= u32::from(byte & 0x7F) << shift;
        if (byte & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
    }
    Err(WasmError::MalformedBinary {
        offset: *pos,
        reason: "u32 LEB128 overflow".to_string(),
    })
}

pub(super) fn read_leb_i32_slice(buf: &[u8], pos: &mut usize) -> Result<i32, WasmError> {
    let mut result = 0i32;
    let mut shift = 0u32;
    for _ in 0..5 {
        let byte = read_byte(buf, pos)?;
        result |= i32::from(byte & 0x7F) << shift;
        shift += 7;
        if (byte & 0x80) == 0 {
            if shift < 32 && (byte & 0x40) != 0 {
                result |= !0i32 << shift;
            }
            return Ok(result);
        }
    }
    Err(WasmError::MalformedBinary {
        offset: *pos,
        reason: "i32 LEB128 overflow".to_string(),
    })
}

pub(super) fn read_leb_i64_slice(buf: &[u8], pos: &mut usize) -> Result<i64, WasmError> {
    let mut result = 0i64;
    let mut shift = 0u32;
    for _ in 0..10 {
        let byte = read_byte(buf, pos)?;
        result |= i64::from(byte & 0x7F) << shift;
        shift += 7;
        if (byte & 0x80) == 0 {
            if shift < 64 && (byte & 0x40) != 0 {
                result |= !0i64 << shift;
            }
            return Ok(result);
        }
    }
    Err(WasmError::MalformedBinary {
        offset: *pos,
        reason: "i64 LEB128 overflow".to_string(),
    })
}
