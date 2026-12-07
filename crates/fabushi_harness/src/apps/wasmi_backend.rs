//! Zero-unsafe, zero-JIT WebAssembly execution backend powered by `wasmi 2.0`
//! (iOS App Store Guideline 3.3.2 compliant, deterministic fuel & memory limits,
//! bounded compiled-module cache, and portable `fabushi.wasm.tool/v1` guest ABI helpers).

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use parking_lot::Mutex;
use wasmi::{
    AsContext, AsContextMut, CompilationMode, Config, Engine, Error as WasmiError, Instance,
    Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder, TrapCode, TypedFunc, Val,
    ValType,
};

use super::wasm_runtime::{
    WASM_PAGE_BYTES, ValidatedWasmModule, WasmError, WasmExecutionResult, WasmSandboxBackend,
    WasmSandboxLimits, WasmVal,
};

/// Hard cap on any single UTF-8 JSON result returned by a `.fapp` WASM guest (2 MiB).
pub const MAX_WASM_RESULT_BYTES: usize = 2 * 1024 * 1024;

/// Default maximum number of compiled `wasmi::Module` instances retained in LRU cache.
pub const DEFAULT_WASMI_MODULE_CACHE_CAP: usize = 16;

/// Builds a hardened, deterministic, zero-JIT `wasmi::Config` matching `limits`.
pub(super) fn build_wasmi_config(limits: &WasmSandboxLimits) -> Config {
    let mut cfg = Config::default();
    cfg.consume_fuel(true)
        .set_max_recursion_depth(limits.max_call_depth.max(16))
        .compilation_mode(CompilationMode::Eager)
        .ignore_custom_sections(true)
        .wasm_mutable_global(true)
        .wasm_sign_extension(true)
        .wasm_saturating_float_to_int(true)
        .wasm_multi_value(true)
        .wasm_bulk_memory(true)
        .wasm_reference_types(true)
        .wasm_extended_const(true)
        .wasm_multi_memory(false)
        .wasm_custom_page_sizes(false)
        .wasm_tail_call(false)
        .wasm_wide_arithmetic(false);
    cfg
}

/// Builds a `wasmi::StoreLimits` capping linear memory, tables, and instances.
pub(super) fn build_store_limits(limits: &WasmSandboxLimits) -> StoreLimits {
    let max_mem_bytes = (limits.max_memory_pages as usize).saturating_mul(WASM_PAGE_BYTES);
    StoreLimitsBuilder::new()
        .memory_size(max_mem_bytes)
        .table_elements(16_384)
        .instances(1)
        .tables(4)
        .memories(1)
        .trap_on_grow_failure(false)
        .build()
}

/// Maps any `wasmi::Error` into our canonical Layer-1 [`WasmError`].
pub(super) fn map_wasmi_error(err: WasmiError, limits: &WasmSandboxLimits) -> WasmError {
    if let Some(code) = err.as_trap_code() {
        return match code {
            TrapCode::OutOfFuel => WasmError::FuelExhausted {
                fuel_limit: limits.fuel_budget,
            },
            TrapCode::StackOverflow => WasmError::CallStackOverflow {
                max_depth: limits.max_call_depth,
            },
            TrapCode::GrowthOperationLimited | TrapCode::OutOfSystemMemory => {
                WasmError::MemoryBudgetExceeded {
                    requested_pages: limits.max_memory_pages.saturating_add(1),
                    max_pages: limits.max_memory_pages,
                }
            }
            other => WasmError::Trap {
                reason: format!("wasmi trap: {other}"),
            },
        };
    }
    WasmError::Trap {
        reason: err.to_string(),
    }
}

#[derive(Clone)]
struct CachedModuleEntry {
    engine: Engine,
    module: Module,
}

#[derive(Default)]
struct CacheInner {
    entries: BTreeMap<(String, usize), CachedModuleEntry>,
    order: VecDeque<(String, usize)>,
}

/// Thread-safe bounded compiled `wasmi::Module` cache keyed by `(sha256, max_call_depth)`.
///
/// Each invocation instantiates a fresh `Store` + `Instance` from the cached `Module`
/// for sub-millisecond startup with complete cross-call linear-memory isolation.
pub struct WasmiModuleCache {
    capacity: usize,
    inner: Mutex<CacheInner>,
}

impl Default for WasmiModuleCache {
    fn default() -> Self {
        Self::new()
    }
}

impl WasmiModuleCache {
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_WASMI_MODULE_CACHE_CAP)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            inner: Mutex::new(CacheInner::default()),
        }
    }

    /// Returns a cached compiled `(Engine, Module)` or compiles and inserts it.
    pub fn get_or_compile(
        &self,
        sha256: &str,
        raw_bytes: &[u8],
        limits: &WasmSandboxLimits,
    ) -> Result<(Engine, Module), WasmError> {
        let key = (sha256.to_string(), limits.max_call_depth.max(16));
        {
            let guard = self.inner.lock();
            if let Some(hit) = guard.entries.get(&key) {
                return Ok((hit.engine.clone(), hit.module.clone()));
            }
        }

        let cfg = build_wasmi_config(limits);
        let engine = Engine::new(&cfg);
        let module = Module::new(&engine, raw_bytes).map_err(|e| WasmError::MalformedBinary {
            offset: 0,
            reason: format!("wasmi validation/compilation failed: {e}"),
        })?;

        let mut guard = self.inner.lock();
        if let Some(hit) = guard.entries.get(&key) {
            return Ok((hit.engine.clone(), hit.module.clone()));
        }
        while guard.entries.len() >= self.capacity {
            if let Some(oldest) = guard.order.pop_front() {
                guard.entries.remove(&oldest);
            } else {
                break;
            }
        }
        guard.order.push_back(key.clone());
        guard.entries.insert(
            key,
            CachedModuleEntry {
                engine: engine.clone(),
                module: module.clone(),
            },
        );
        Ok((engine, module))
    }

    /// Number of currently cached compiled modules.
    pub fn len(&self) -> usize {
        self.inner.lock().entries.len()
    }

    /// Returns `true` when the cache contains no compiled modules.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Zero-JIT `wasmi 2.0` execution backend implementing [`WasmSandboxBackend`].
#[derive(Clone, Default)]
pub struct WasmiSandboxBackend {
    cache: Arc<WasmiModuleCache>,
}

impl WasmiSandboxBackend {
    pub fn new() -> Self {
        Self {
            cache: Arc::new(WasmiModuleCache::new()),
        }
    }

    pub fn with_cache(cache: Arc<WasmiModuleCache>) -> Self {
        Self { cache }
    }

    pub fn cache(&self) -> &Arc<WasmiModuleCache> {
        &self.cache
    }
}

struct PureStoreState {
    limits: StoreLimits,
}

impl WasmSandboxBackend for WasmiSandboxBackend {
    fn execute_export(
        &self,
        module: &ValidatedWasmModule,
        export_name: &str,
        args: &[WasmVal],
        limits: &WasmSandboxLimits,
    ) -> Result<WasmExecutionResult, WasmError> {
        if module.initial_memory_pages > limits.max_memory_pages {
            return Err(WasmError::MemoryBudgetExceeded {
                requested_pages: module.initial_memory_pages,
                max_pages: limits.max_memory_pages,
            });
        }
        if module.raw_bytes.is_empty() {
            return Err(WasmError::MalformedBinary {
                offset: 0,
                reason: "ValidatedWasmModule has no raw WASM bytes attached".to_string(),
            });
        }
        let (engine, compiled) =
            self.cache
                .get_or_compile(&module.sha256, &module.raw_bytes, limits)?;
        let mut store = Store::new(
            &engine,
            PureStoreState {
                limits: build_store_limits(limits),
            },
        );
        store.limiter(|s| &mut s.limits);
        store
            .set_fuel(limits.fuel_budget)
            .map_err(|e| map_wasmi_error(e, limits))?;

        let linker = Linker::<PureStoreState>::new(&engine);
        let instance = linker
            .instantiate_and_start(&mut store, &compiled)
            .map_err(|e| map_wasmi_error(e, limits))?;

        let func = instance
            .get_func(&store, export_name)
            .ok_or_else(|| WasmError::ExportNotFound {
                name: export_name.to_string(),
            })?;
        let ty = func.ty(&store);
        if args.len() != ty.params().len() {
            return Err(WasmError::ArgumentMismatch {
                name: export_name.to_string(),
                expected: ty.params().len(),
                got: args.len(),
            });
        }

        let wasmi_args: Vec<Val> = args
            .iter()
            .map(|v| match *v {
                WasmVal::I32(x) => Val::I32(x),
                WasmVal::I64(x) => Val::I64(x),
            })
            .collect();
        let mut raw_results: Vec<Val> = ty
            .results()
            .iter()
            .map(|vt| match vt {
                ValType::I64 => Val::I64(0),
                _ => Val::I32(0),
            })
            .collect();

        func.call(&mut store, &wasmi_args, &mut raw_results)
            .map_err(|e| map_wasmi_error(e, limits))?;

        let fuel_left = store.get_fuel().unwrap_or(0);
        let fuel_consumed = limits.fuel_budget.saturating_sub(fuel_left);
        let memory_bytes_allocated = instance
            .get_memory(&store, "memory")
            .map(|m| m.data_size(&store))
            .unwrap_or_else(|| (module.initial_memory_pages as usize).saturating_mul(WASM_PAGE_BYTES));

        let mut values = Vec::with_capacity(raw_results.len());
        for val in raw_results {
            match val {
                Val::I32(x) => values.push(WasmVal::I32(x)),
                Val::I64(x) => values.push(WasmVal::I64(x)),
                other => {
                    return Err(WasmError::Trap {
                        reason: format!("unsupported scalar return value `{other:?}`"),
                    });
                }
            }
        }

        Ok(WasmExecutionResult {
            values,
            fuel_consumed,
            memory_bytes_allocated,
        })
    }
}

/// Resolved portable C-ABI allocator & memory handles for a guest `.fapp` WASM instance.
#[derive(Clone, Copy)]
pub(super) struct GuestMemoryAbi {
    pub(super) memory: Memory,
    alloc_fn: TypedFunc<i32, i32>,
    dealloc_fn: Option<TypedFunc<(i32, i32), ()>>,
    result_len_fn: TypedFunc<(), i32>,
}

impl GuestMemoryAbi {
    /// Auto-detects canonical SDK (`fabushi_app_*`) or flagship (`wasm_*` / `fabushi_wasm_*`) ABI.
    pub(super) fn resolve<T>(
        store: impl AsContext<Data = T>,
        instance: &Instance,
    ) -> Option<Self> {
        let memory = instance.get_memory(store.as_context(), "memory")?;
        let alloc_fn = ["fabushi_app_alloc", "wasm_alloc", "fabushi_alloc"]
            .iter()
            .find_map(|name| instance.get_typed_func::<i32, i32>(store.as_context(), name).ok())?;
        let dealloc_fn = ["fabushi_app_dealloc", "wasm_dealloc", "fabushi_dealloc"]
            .iter()
            .find_map(|name| instance.get_typed_func::<(i32, i32), ()>(store.as_context(), name).ok());
        let result_len_fn = ["fabushi_app_result_len", "fabushi_wasm_result_len"]
            .iter()
            .find_map(|name| instance.get_typed_func::<(), i32>(store.as_context(), name).ok())?;
        Some(Self {
            memory,
            alloc_fn,
            dealloc_fn,
            result_len_fn,
        })
    }

    /// Invokes optional `fabushi_wasm_init(now_ms, tz_offset_minutes, 420.0, 780.0)` once
    /// if exported by the guest (e.g. flagship `com.fabushi.global-dharma`), freeing output.
    pub(super) fn maybe_run_wasm_init<T>(
        &self,
        mut store: impl AsContextMut<Data = T>,
        instance: &Instance,
        now_ms: f64,
        tz_offset_minutes: i32,
        limits: &WasmSandboxLimits,
    ) -> Result<(), WasmError> {
        let Ok(init_fn) =
            instance.get_typed_func::<(f64, i32, f64, f64), i32>(store.as_context(), "fabushi_wasm_init")
        else {
            return Ok(());
        };
        let out_ptr = init_fn
            .call(store.as_context_mut(), (now_ms, tz_offset_minutes, 420.0, 780.0))
            .map_err(|e| map_wasmi_error(e, limits))?;
        let out_len = self
            .result_len_fn
            .call(store.as_context_mut(), ())
            .map_err(|e| map_wasmi_error(e, limits))?;
        self.free_guest_buf(store.as_context_mut(), out_ptr, out_len);
        Ok(())
    }

    /// Calls a `(ptr: i32, len: i32) -> i32` UTF-8 JSON export and reads its bounded output string.
    pub(super) fn call_json_export<T>(
        &self,
        mut store: impl AsContextMut<Data = T>,
        func: TypedFunc<(i32, i32), i32>,
        input_json: &str,
        limits: &WasmSandboxLimits,
    ) -> Result<String, WasmError> {
        let in_bytes = input_json.as_bytes();
        let in_len = i32::try_from(in_bytes.len()).map_err(|_| WasmError::Trap {
            reason: "input JSON exceeds i32 length".to_string(),
        })?;
        let in_ptr = if in_len > 0 {
            let ptr = self
                .alloc_fn
                .call(store.as_context_mut(), in_len)
                .map_err(|e| map_wasmi_error(e, limits))?;
            if ptr <= 0 {
                return Err(WasmError::Trap {
                    reason: "guest allocator returned null pointer".to_string(),
                });
            }
            self.memory
                .write(store.as_context_mut(), ptr as usize, in_bytes)
                .map_err(|e| WasmError::Trap {
                    reason: format!("failed writing guest input buffer: {e}"),
                })?;
            ptr
        } else {
            0
        };

        let call_res = func.call(store.as_context_mut(), (in_ptr, in_len));
        if in_ptr > 0 {
            self.free_guest_buf(store.as_context_mut(), in_ptr, in_len);
        }
        let out_ptr = call_res.map_err(|e| map_wasmi_error(e, limits))?;
        self.take_guest_result_string(store.as_context_mut(), out_ptr, limits)
    }

    /// Calls a `() -> i32` UTF-8 JSON export (e.g. `fabushi_wasm_list_tools`) and reads its output.
    pub(super) fn call_noarg_json_export<T>(
        &self,
        mut store: impl AsContextMut<Data = T>,
        func: TypedFunc<(), i32>,
        limits: &WasmSandboxLimits,
    ) -> Result<String, WasmError> {
        let out_ptr = func
            .call(store.as_context_mut(), ())
            .map_err(|e| map_wasmi_error(e, limits))?;
        self.take_guest_result_string(store.as_context_mut(), out_ptr, limits)
    }

    fn take_guest_result_string<T>(
        &self,
        mut store: impl AsContextMut<Data = T>,
        out_ptr: i32,
        limits: &WasmSandboxLimits,
    ) -> Result<String, WasmError> {
        let out_len = self
            .result_len_fn
            .call(store.as_context_mut(), ())
            .map_err(|e| map_wasmi_error(e, limits))?;
        if out_ptr <= 0 || out_len < 0 {
            return Err(WasmError::Trap {
                reason: format!("guest returned invalid result pointer/length ({out_ptr}, {out_len})"),
            });
        }
        let len_usize = out_len as usize;
        if len_usize > MAX_WASM_RESULT_BYTES {
            self.free_guest_buf(store.as_context_mut(), out_ptr, out_len);
            return Err(WasmError::Trap {
                reason: format!(
                    "guest result length {len_usize} exceeds max {MAX_WASM_RESULT_BYTES} bytes"
                ),
            });
        }
        let start = out_ptr as usize;
        let mem_size = self.memory.data_size(store.as_context());
        let Some(end) = start.checked_add(len_usize) else {
            return Err(WasmError::Trap {
                reason: "guest result slice arithmetic overflow".to_string(),
            });
        };
        if end > mem_size {
            return Err(WasmError::Trap {
                reason: format!("guest result slice [{start}..{end}) out of bounds (mem={mem_size})"),
            });
        }
        let mut buf = vec![0u8; len_usize];
        let read_res = self.memory.read(store.as_context(), start, &mut buf);
        self.free_guest_buf(store.as_context_mut(), out_ptr, out_len);
        read_res.map_err(|e| WasmError::Trap {
            reason: format!("failed reading guest result bytes: {e}"),
        })?;
        String::from_utf8(buf).map_err(|e| WasmError::Trap {
            reason: format!("guest result is not valid UTF-8: {e}"),
        })
    }

    fn free_guest_buf<T>(&self, mut store: impl AsContextMut<Data = T>, ptr: i32, len: i32) {
        if ptr > 0 && len > 0 {
            if let Some(dealloc_fn) = self.dealloc_fn {
                let _ = dealloc_fn.call(store.as_context_mut(), (ptr, len));
            }
        }
    }
}
