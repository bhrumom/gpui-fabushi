//! Comprehensive Layer-1 tests for zero-JIT `wasmi` execution, `fabushi_host` imports
//! (`storage_*`, zero-copy streaming `file_meta`/`file_read`, `emit_event`), automatic
//! WebMCP fallback routing, `WasmOnly`, Circuit Breaker fault quarantine, and Mobile FFI.

use std::fs;
use std::sync::Arc;

use serde_json::json;
use tempfile::TempDir;

use super::tests::sample_manifest;
use super::*;
use crate::miniapp::file_attachment::{
    WebMcpFileResolutionPolicy, resolve_webmcp_file_arguments_staged,
};
use crate::miniapp::file_lease::{DEFAULT_HEADLESS_MAX_FILE_BYTES, HostFileLeaseRegistry};

// ---------------------------------------------------------------------------
// Minimal pure-Rust WebAssembly binary encoder for deterministic test fixtures
// ---------------------------------------------------------------------------

fn push_uleb(out: &mut Vec<u8>, mut val: usize) {
    loop {
        let mut byte = (val & 0x7F) as u8;
        val >>= 7;
        if val != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if val == 0 {
            break;
        }
    }
}

fn push_sleb_i32(out: &mut Vec<u8>, mut val: i32) {
    loop {
        let byte = (val & 0x7F) as u8;
        val >>= 7;
        let done = (val == 0 && (byte & 0x40) == 0) || (val == -1 && (byte & 0x40) != 0);
        if done {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn push_sleb_i64(out: &mut Vec<u8>, mut val: i64) {
    loop {
        let byte = (val & 0x7F) as u8;
        val >>= 7;
        let done = (val == 0 && (byte & 0x40) == 0) || (val == -1 && (byte & 0x40) != 0);
        if done {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn push_str(out: &mut Vec<u8>, s: &str) {
    push_uleb(out, s.len());
    out.extend_from_slice(s.as_bytes());
}

fn push_section(wasm: &mut Vec<u8>, id: u8, body: &[u8]) {
    wasm.push(id);
    push_uleb(wasm, body.len());
    wasm.extend_from_slice(body);
}

fn push_func_body(code: &mut Vec<u8>, locals: &[(usize, u8)], instrs: &[u8]) {
    let mut body = Vec::new();
    push_uleb(&mut body, locals.len());
    for &(cnt, ty) in locals {
        push_uleb(&mut body, cnt);
        body.push(ty);
    }
    body.extend_from_slice(instrs);
    body.push(0x0B); // end
    push_uleb(code, body.len());
    code.extend_from_slice(&body);
}

pub(super) fn push_i32_const(instrs: &mut Vec<u8>, v: i32) {
    instrs.push(0x41);
    push_sleb_i32(instrs, v);
}

fn push_i64_const(instrs: &mut Vec<u8>, v: i64) {
    instrs.push(0x42);
    push_sleb_i64(instrs, v);
}

fn push_call(instrs: &mut Vec<u8>, func_idx: usize) {
    instrs.push(0x10);
    push_uleb(instrs, func_idx);
}

const VT_I32: u8 = 0x7F;
const VT_I64: u8 = 0x7E;

pub(super) fn build_abi_wasm(
    imports: &[(&str, &str, usize)],
    extra_types: &[(&[u8], &[u8])],
    invoke_locals: &[(usize, u8)],
    invoke_instrs: &[u8],
    data_segments: &[(i32, &[u8])],
    min_pages: usize,
    max_pages: usize,
) -> Vec<u8> {
    let mut wasm = vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00];

    // Standard ABI types:
    // type 0: (i32) -> (i32)       [alloc]
    // type 1: (i32, i32) -> ()     [dealloc]
    // type 2: () -> (i32)          [result_len]
    // type 3: (i32, i32) -> (i32)  [fabushi_app_invoke]
    let mut types_sec = Vec::new();
    push_uleb(&mut types_sec, 4 + extra_types.len());
    for (params, results) in [
        (&[VT_I32][..], &[VT_I32][..]),
        (&[VT_I32, VT_I32][..], &[][..]),
        (&[][..], &[VT_I32][..]),
        (&[VT_I32, VT_I32][..], &[VT_I32][..]),
    ]
    .into_iter()
    .chain(extra_types.iter().copied())
    {
        types_sec.push(0x60);
        push_uleb(&mut types_sec, params.len());
        types_sec.extend_from_slice(params);
        push_uleb(&mut types_sec, results.len());
        types_sec.extend_from_slice(results);
    }
    push_section(&mut wasm, 1, &types_sec);

    if !imports.is_empty() {
        let mut imp_sec = Vec::new();
        push_uleb(&mut imp_sec, imports.len());
        for &(m, n, ty_idx) in imports {
            push_str(&mut imp_sec, m);
            push_str(&mut imp_sec, n);
            imp_sec.push(0x00); // func import
            push_uleb(&mut imp_sec, ty_idx);
        }
        push_section(&mut wasm, 2, &imp_sec);
    }

    // Defined funcs: alloc(0), dealloc(1), result_len(2), invoke(3)
    let mut func_sec = Vec::new();
    push_uleb(&mut func_sec, 4);
    func_sec.extend_from_slice(&[0, 1, 2, 3]);
    push_section(&mut wasm, 3, &func_sec);

    // Memory section (min_pages..=max_pages)
    let mut mem_sec = Vec::new();
    push_uleb(&mut mem_sec, 1);
    mem_sec.push(0x01); // has max
    push_uleb(&mut mem_sec, min_pages);
    push_uleb(&mut mem_sec, max_pages);
    push_section(&mut wasm, 5, &mem_sec);

    // Globals: g0 = bump_ptr (4096), g1 = last_result_len (0)
    let mut glob_sec = Vec::new();
    push_uleb(&mut glob_sec, 2);
    glob_sec.extend_from_slice(&[VT_I32, 0x01]);
    push_i32_const(&mut glob_sec, 4096);
    glob_sec.push(0x0B);
    glob_sec.extend_from_slice(&[VT_I32, 0x01]);
    push_i32_const(&mut glob_sec, 0);
    glob_sec.push(0x0B);
    push_section(&mut wasm, 6, &glob_sec);

    // Exports
    let base = imports.len();
    let mut exp_sec = Vec::new();
    push_uleb(&mut exp_sec, 5);
    push_str(&mut exp_sec, "memory");
    exp_sec.push(0x02);
    push_uleb(&mut exp_sec, 0);
    for (name, idx) in [
        ("fabushi_app_alloc", base),
        ("fabushi_app_dealloc", base + 1),
        ("fabushi_app_result_len", base + 2),
        ("fabushi_app_invoke", base + 3),
    ] {
        push_str(&mut exp_sec, name);
        exp_sec.push(0x00);
        push_uleb(&mut exp_sec, idx);
    }
    push_section(&mut wasm, 7, &exp_sec);

    // Code section
    let mut code_sec = Vec::new();
    push_uleb(&mut code_sec, 4);
    // alloc: g0 += size; return old g0
    push_func_body(
        &mut code_sec,
        &[(1, VT_I32)],
        &[0x23, 0x00, 0x22, 0x01, 0x20, 0x00, 0x6A, 0x24, 0x00, 0x20, 0x01],
    );
    // dealloc: no-op
    push_func_body(&mut code_sec, &[], &[]);
    // result_len: return g1
    push_func_body(&mut code_sec, &[], &[0x23, 0x01]);
    // fabushi_app_invoke
    push_func_body(&mut code_sec, invoke_locals, invoke_instrs);
    push_section(&mut wasm, 10, &code_sec);

    // Data section
    if !data_segments.is_empty() {
        let mut data_sec = Vec::new();
        push_uleb(&mut data_sec, data_segments.len());
        for &(offset, bytes) in data_segments {
            data_sec.push(0x00); // active, memory 0
            push_i32_const(&mut data_sec, offset);
            data_sec.push(0x0B);
            push_uleb(&mut data_sec, bytes.len());
            data_sec.extend_from_slice(bytes);
        }
        push_section(&mut wasm, 11, &data_sec);
    }

    wasm
}

fn static_json_wasm(json_payload: &str) -> Vec<u8> {
    let mut instrs = Vec::new();
    push_i32_const(&mut instrs, json_payload.len() as i32);
    instrs.extend_from_slice(&[0x24, 0x01]); // global.set 1
    push_i32_const(&mut instrs, 64);
    build_abi_wasm(&[], &[], &[], &instrs, &[(64, json_payload.as_bytes())], 1, 4)
}

fn spin_invoke_wasm() -> Vec<u8> {
    // loop { br 0 } unreachable
    let instrs = vec![0x03, 0x40, 0x0C, 0x00, 0x0B, 0x00];
    build_abi_wasm(&[], &[], &[], &instrs, &[], 1, 4)
}

fn install_test_wasm_app(
    installer: &FabushiAppInstaller,
    manifest: FabushiAppManifestV1,
    wasm_bytes: Option<Vec<u8>>,
) {
    let (sk, vk) = generate_ed25519_keypair().unwrap();
    let policy = FappVerificationPolicy::default().with_trusted_key("test-k1", vk);
    let mut builder = FappPackageBuilder::new(manifest).expect("valid manifest");
    builder
        .add_file("ui/web/index.html", b"<html><body>ok</body></html>".to_vec())
        .unwrap();
    if let Some(wasm) = wasm_bytes {
        builder.add_file("logic/plugin.wasm", wasm).unwrap();
    }
    let bytes = builder.build_signed(&sk, "test-k1").expect("sign fapp");
    installer
        .install_from_bytes(&bytes, &policy, &InstallOptions::default())
        .expect("install test fapp");
}

pub(super) fn minimal_manifest(id: &str, slug: &str, with_wasm: bool) -> FabushiAppManifestV1 {
    let mut m = sample_manifest(id, slug, "1.0.0");
    m.icon = None;
    m.entry.ui_schema = None;
    m.entry.logic_wasm = with_wasm.then(|| "logic/plugin.wasm".to_string());
    m.contributions.skills.clear();
    m.contributions.workflows.clear();
    m
}

#[test]
fn wasmi_and_deterministic_interpreter_both_execute_and_meter_fuel() {
    let add_bytes = super::tests::sample_wasm_add_module();
    let spin_bytes = super::tests::sample_wasm_infinite_loop_module();

    for rt in [
        WasmLogicRuntime::with_wasmi(WasmSandboxLimits::default()),
        WasmLogicRuntime::with_deterministic_interpreter(WasmSandboxLimits::default()),
    ] {
        let m = rt.validate(&add_bytes).expect("validate add");
        let res = rt
            .execute_export(&m, "add", &[WasmVal::I32(17), WasmVal::I32(25)])
            .expect("execute add");
        assert_eq!(res.values, vec![WasmVal::I32(42)]);
        assert!(res.fuel_consumed > 0);
    }

    let strict_limits = WasmSandboxLimits {
        fuel_budget: 200,
        ..WasmSandboxLimits::default()
    };
    for rt in [
        WasmLogicRuntime::with_wasmi(strict_limits.clone()),
        WasmLogicRuntime::with_deterministic_interpreter(strict_limits),
    ] {
        let spin = rt.validate(&spin_bytes).expect("validate spin");
        assert!(matches!(
            rt.execute_export(&spin, "spin", &[]),
            Err(WasmError::FuelExhausted { fuel_limit: 200 })
        ));
    }

    // Bounded WasmiModuleCache hits on repeat compile and evicts oldest past capacity.
    let cache = WasmiModuleCache::with_capacity(1);
    let limits = WasmSandboxLimits::for_headless_tool();
    let m1 = validate_wasm_module(&add_bytes, &limits).unwrap();
    let m2 = validate_wasm_module(&spin_bytes, &limits).unwrap();
    assert!(cache.get_or_compile(&m1.sha256, &add_bytes, &limits).is_ok());
    assert_eq!(cache.len(), 1);
    assert!(cache.get_or_compile(&m1.sha256, &add_bytes, &limits).is_ok());
    assert_eq!(cache.len(), 1);
    assert!(cache.get_or_compile(&m2.sha256, &spin_bytes, &limits).is_ok());
    assert_eq!(cache.len(), 1);
}

#[test]
fn headless_wasm_storage_and_event_imports_enforce_capabilities_and_isolation() {
    let tmp = TempDir::new().unwrap();
    let installer = Arc::new(FabushiAppInstaller::open(tmp.path().join("apps")).unwrap());
    let storage = Arc::new(AppStorageStore::open(tmp.path().join("storage.db"), "dev-1").unwrap());

    // App A has storage.local ONLY (no storage.sync!)
    let mut m_a = minimal_manifest("com.fabushi.storetest", "storetest", true);
    m_a.capabilities.required = vec!["storage.local".to_string(), "ai.tools".to_string()];
    m_a.capabilities.optional.clear();

    // WASM module calls storage_set(local), storage_set(sync -> -3), storage_get(local -> 10), emit_event
    // type 4: (i32, i32, i32, i32, i32) -> (i32) [storage_set, storage_get]
    // type 5: (i32, i32, i32, i32) -> (i32)      [emit_event]
    let resp_template = br#"{"ok":true,"result":{"syncDenied":0}}"#;
    assert_eq!(resp_template[34], b'0');
    let mut instrs = Vec::new();
    // local 2 = storage_set(0, "k1"@64, 2, "hello-wasm"@80, 10)
    push_i32_const(&mut instrs, 0);
    push_i32_const(&mut instrs, 64);
    push_i32_const(&mut instrs, 2);
    push_i32_const(&mut instrs, 80);
    push_i32_const(&mut instrs, 10);
    push_call(&mut instrs, 0);
    instrs.extend_from_slice(&[0x21, 0x02]); // local.set 2
    // local 3 = storage_set(1, "k1"@64, 2, "hello-wasm"@80, 10) -> expect -3
    push_i32_const(&mut instrs, 1);
    push_i32_const(&mut instrs, 64);
    push_i32_const(&mut instrs, 2);
    push_i32_const(&mut instrs, 80);
    push_i32_const(&mut instrs, 10);
    push_call(&mut instrs, 0);
    instrs.extend_from_slice(&[0x21, 0x03]); // local.set 3
    // local 4 = storage_get(0, "k1"@64, 2, 512, 64) -> expect 10
    push_i32_const(&mut instrs, 0);
    push_i32_const(&mut instrs, 64);
    push_i32_const(&mut instrs, 2);
    push_i32_const(&mut instrs, 512);
    push_i32_const(&mut instrs, 64);
    push_call(&mut instrs, 1);
    instrs.extend_from_slice(&[0x21, 0x04]); // local.set 4
    // assert local 2 == 0 and local 4 == 10 else unreachable
    instrs.extend_from_slice(&[0x20, 0x02, 0x45, 0x04, 0x40, 0x05, 0x00, 0x0B]);
    instrs.extend_from_slice(&[0x20, 0x04]);
    push_i32_const(&mut instrs, 10);
    instrs.extend_from_slice(&[0x46, 0x04, 0x40, 0x05, 0x00, 0x0B]);
    // emit_event("state_invalidated"@128, 17, "{\"key\":\"k1\"}"@160, 12)
    push_i32_const(&mut instrs, 128);
    push_i32_const(&mut instrs, 17);
    push_i32_const(&mut instrs, 160);
    push_i32_const(&mut instrs, 12);
    push_call(&mut instrs, 2);
    instrs.push(0x1A); // drop
    // Patch byte at 256 + 34 ('0') to '0' + (local 3 == -3)
    push_i32_const(&mut instrs, 256 + 34);
    push_i32_const(&mut instrs, 48);
    instrs.extend_from_slice(&[0x20, 0x03]);
    push_i32_const(&mut instrs, HOST_ERR_PERMISSION_DENIED);
    instrs.extend_from_slice(&[0x46, 0x6A, 0x3A, 0x00, 0x00]); // i32.eq, i32.add, i32.store8
    // Return response at 256
    push_i32_const(&mut instrs, resp_template.len() as i32);
    instrs.extend_from_slice(&[0x24, 0x01]);
    push_i32_const(&mut instrs, 256);

    let wasm = build_abi_wasm(
        &[
            ("fabushi_host", "storage_set", 4),
            ("fabushi_host", "storage_get", 4),
            ("fabushi_host", "emit_event", 5),
        ],
        &[
            (&[VT_I32, VT_I32, VT_I32, VT_I32, VT_I32], &[VT_I32]),
            (&[VT_I32, VT_I32, VT_I32, VT_I32], &[VT_I32]),
        ],
        &[(3, VT_I32)],
        &instrs,
        &[
            (64, b"k1"),
            (80, b"hello-wasm"),
            (128, b"state_invalidated"),
            (160, br#"{"key":"k1"}"#),
            (256, resp_template),
        ],
        1,
        4,
    );

    install_test_wasm_app(&installer, m_a, Some(wasm));
    let bridge = HostBridgeDispatcher::new(
        Arc::clone(&installer),
        Arc::clone(&storage),
        AppPlatform::Desktop,
    );

    let out = bridge.invoke_headless_tool("com.fabushi.storetest", "summarize_day", json!({}), vec![]);
    let HeadlessWasmOutcome::Executed(exec) = out else {
        panic!("expected Executed, got {out:?}");
    };
    assert_eq!(exec.result["syncDenied"], 1);
    assert!(exec.state_mutated);
    assert_eq!(exec.mutated_keys, vec!["k1".to_string()]);
    assert_eq!(exec.emitted_events.len(), 1);
    assert_eq!(exec.emitted_events[0].kind, "state_invalidated");

    // Verify SQLite persisted k1 for storetest and isolated from other apps.
    let read_a = storage
        .get_items("com.fabushi.storetest", StorageNamespace::Local, &["k1".to_string()])
        .unwrap();
    assert_eq!(read_a.get("k1").map(String::as_str), Some("hello-wasm"));
    let read_other = storage
        .get_items("com.fabushi.other", StorageNamespace::Local, &["k1".to_string()])
        .unwrap();
    assert!(read_other.is_empty());
}

#[test]
fn headless_wasm_streams_5mib_file_zero_copy_via_host_file_handles() {
    let tmp = TempDir::new().unwrap();
    let installer = Arc::new(FabushiAppInstaller::open(tmp.path().join("apps")).unwrap());
    let storage = Arc::new(AppStorageStore::open(tmp.path().join("storage.db"), "dev-1").unwrap());

    // Write a 5 MiB binary file (> 4 MiB WebMCP base64 cap)
    let file_len: usize = 5 * 1024 * 1024;
    let payload = vec![0x5Au8; file_len];
    let file_path = tmp.path().join("big_dharma.bin");
    fs::write(&file_path, &payload).unwrap();

    let mut policy = WebMcpFileResolutionPolicy::for_workspace(tmp.path());
    policy.max_file_bytes = DEFAULT_HEADLESS_MAX_FILE_BYTES;
    let staged = resolve_webmcp_file_arguments_staged(
        &json!({ "file_path": "big_dharma.bin" }),
        &policy,
    )
    .expect("resolve 5 MiB file");

    let reg = HostFileLeaseRegistry::new();
    let leases = reg.mint_leases(staged.staged_files);
    let taken_files = reg.take_leases(&leases);
    assert_eq!(taken_files.len(), 1);

    // WASM calls file_meta(1), file_read(999 -> -2), and streams all 5 MiB in 64 KiB chunks.
    // type 4: (i32, i32, i32) -> (i32)       [file_meta]
    // type 5: (i32, i64, i32, i32) -> (i32)  [file_read]
    // locals: local 2 = offset (i64), local 3 = n (i32), local 4 = meta_len (i32), local 5 = bad_rc (i32)
    let resp = br#"{"ok":true,"result":{"streamed":true}}"#;
    let mut instrs = Vec::new();
    // file_meta(1, 512, 2048) -> local 4
    push_i32_const(&mut instrs, 1);
    push_i32_const(&mut instrs, 512);
    push_i32_const(&mut instrs, 2048);
    push_call(&mut instrs, 0);
    instrs.extend_from_slice(&[0x21, 0x04]);
    // file_read(999, 0i64, 65536, 16) -> local 5 (expect -2 NOT_FOUND)
    push_i32_const(&mut instrs, 999);
    push_i64_const(&mut instrs, 0);
    push_i32_const(&mut instrs, 65536);
    push_i32_const(&mut instrs, 16);
    push_call(&mut instrs, 1);
    instrs.extend_from_slice(&[0x21, 0x05]);
    // offset = 0
    push_i64_const(&mut instrs, 0);
    instrs.extend_from_slice(&[0x21, 0x02]);
    // loop { n = file_read(1, offset, 65536, 65536); if n > 0 { offset += n; br 1; } }
    instrs.extend_from_slice(&[0x03, 0x40]); // loop
    push_i32_const(&mut instrs, 1);
    instrs.extend_from_slice(&[0x20, 0x02]); // local.get offset
    push_i32_const(&mut instrs, 65536);
    push_i32_const(&mut instrs, 65536);
    push_call(&mut instrs, 1);
    instrs.extend_from_slice(&[0x22, 0x03]); // local.tee n
    push_i32_const(&mut instrs, 0);
    instrs.extend_from_slice(&[0x4A, 0x04, 0x40]); // i32.gt_s, if
    instrs.extend_from_slice(&[0x20, 0x02, 0x20, 0x03, 0xAD, 0x7C, 0x21, 0x02]); // offset += u64(n)
    instrs.extend_from_slice(&[0x0C, 0x01, 0x0B, 0x0B]); // br 1, end if, end loop
    // assert meta_len > 0, bad_rc == -2, offset == file_len
    instrs.extend_from_slice(&[0x20, 0x04]);
    push_i32_const(&mut instrs, 0);
    instrs.extend_from_slice(&[0x4A, 0x04, 0x40, 0x05, 0x00, 0x0B]);
    instrs.extend_from_slice(&[0x20, 0x05]);
    push_i32_const(&mut instrs, HOST_ERR_NOT_FOUND);
    instrs.extend_from_slice(&[0x46, 0x04, 0x40, 0x05, 0x00, 0x0B]);
    instrs.extend_from_slice(&[0x20, 0x02]);
    push_i64_const(&mut instrs, file_len as i64);
    instrs.extend_from_slice(&[0x51, 0x04, 0x40, 0x05, 0x00, 0x0B]); // i64.eq
    // Return static OK JSON
    push_i32_const(&mut instrs, resp.len() as i32);
    instrs.extend_from_slice(&[0x24, 0x01]);
    push_i32_const(&mut instrs, 64);

    let wasm = build_abi_wasm(
        &[("fabushi_host", "file_meta", 4), ("fabushi_host", "file_read", 5)],
        &[
            (&[VT_I32, VT_I32, VT_I32], &[VT_I32]),
            (&[VT_I32, VT_I64, VT_I32, VT_I32], &[VT_I32]),
        ],
        &[(1, VT_I64), (3, VT_I32)],
        &instrs,
        &[(64, resp)],
        4,
        8,
    );

    let m = minimal_manifest("com.fabushi.stream", "stream", true);
    install_test_wasm_app(&installer, m, Some(wasm));
    let bridge = HostBridgeDispatcher::new(
        Arc::clone(&installer),
        Arc::clone(&storage),
        AppPlatform::Desktop,
    );

    let out = bridge.invoke_headless_tool(
        "com.fabushi.stream",
        "summarize_day",
        staged.sanitized_args,
        taken_files,
    );
    let HeadlessWasmOutcome::Executed(exec) = out else {
        panic!("expected Executed, got {out:?}");
    };
    assert_eq!(exec.result["streamed"], true);
    assert_eq!(exec.bytes_read_from_files, file_len as u64);
    assert!(exec.fuel_consumed > 0);
}

#[test]
fn headless_wasm_handles_fallback_wasm_only_validation_traps_quarantine_and_mobile_ffi() {
    let tmp = TempDir::new().unwrap();
    let installer = Arc::new(FabushiAppInstaller::open(tmp.path().join("apps")).unwrap());
    let storage = Arc::new(AppStorageStore::open(tmp.path().join("storage.db"), "dev-1").unwrap());
    let bridge = HostBridgeDispatcher::new(
        Arc::clone(&installer),
        Arc::clone(&storage),
        AppPlatform::Desktop,
    );

    // 1. Contradictory requires_ui=true + execution_mode=wasm_only rejected by validate_manifest.
    let mut bad_m = minimal_manifest("com.fabushi.contradict", "contradict", true);
    bad_m.contributions.ai_tools[0].requires_ui = Some(true);
    bad_m.contributions.ai_tools[0].execution_mode = Some(AiToolExecutionMode::WasmOnly);
    assert!(matches!(
        validate_manifest(&bad_m),
        Err(ManifestError::InvalidContribution { .. })
    ));

    // 2. Pure HTML app (no logic_wasm) yields NoLogicWasmEntrypoint.
    install_test_wasm_app(
        &installer,
        minimal_manifest("com.fabushi.htmlonly", "htmlonly", false),
        None,
    );
    assert!(!bridge.can_invoke_tool_headlessly("com.fabushi.htmlonly", "summarize_day"));
    assert!(matches!(
        bridge.invoke_headless_tool("com.fabushi.htmlonly", "summarize_day", json!({}), vec![]),
        HeadlessWasmOutcome::FallbackToWebMcp {
            reason: HeadlessWasmFallbackReason::NoLogicWasmEntrypoint,
            ..
        }
    ));

    // 3. Guest returning requiresUi=true falls back in Auto mode, errors in WasmOnly mode.
    let req_ui_wasm =
        static_json_wasm(r#"{"ok":false,"requiresUi":true,"code":"REQUIRES_UI","error":"needs canvas"}"#);
    let mut m_ui = minimal_manifest("com.fabushi.req-ui", "req-ui", true);
    m_ui.contributions.ai_tools.push(AiToolContribution {
        name: "strict_wasm".to_string(),
        description: "Must never fall back".to_string(),
        input_schema: json!({"type":"object"}),
        output_schema: json!({"type":"object"}),
        risk_level: "low".to_string(),
        requires_approval: false,
        requires_ui: Some(false),
        execution_mode: Some(AiToolExecutionMode::WasmOnly),
    });
    m_ui.contributions.ai_tools.push(AiToolContribution {
        name: "ui_declared".to_string(),
        description: "Declared UI-only".to_string(),
        input_schema: json!({"type":"object"}),
        output_schema: json!({"type":"object"}),
        risk_level: "low".to_string(),
        requires_approval: false,
        requires_ui: Some(true),
        execution_mode: None,
    });
    install_test_wasm_app(&installer, m_ui, Some(req_ui_wasm));
    assert!(!bridge.can_invoke_tool_headlessly("com.fabushi.req-ui", "ui_declared"));
    assert!(!bridge.can_invoke_tool_headlessly("com.fabushi.req-ui", "page_inspect"));
    assert!(matches!(
        bridge.invoke_headless_tool("com.fabushi.req-ui", "summarize_day", json!({}), vec![]),
        HeadlessWasmOutcome::FallbackToWebMcp {
            reason: HeadlessWasmFallbackReason::WasmRequestedUi,
            ..
        }
    ));
    assert!(matches!(
        bridge.invoke_headless_tool("com.fabushi.req-ui", "strict_wasm", json!({}), vec![]),
        HeadlessWasmOutcome::ToolError(_)
    ));

    // 4. Browser wbg import triggers UnsupportedHostImports fallback (not a crash).
    let wbg_wasm = build_abi_wasm(
        &[("wbg", "__wbindgen_throw", 1)],
        &[],
        &[],
        &[0x41, 0x40],
        &[],
        1,
        4,
    );
    install_test_wasm_app(
        &installer,
        minimal_manifest("com.fabushi.wbgapp", "wbgapp", true),
        Some(wbg_wasm),
    );
    assert!(matches!(
        bridge.invoke_headless_tool("com.fabushi.wbgapp", "summarize_day", json!({}), vec![]),
        HeadlessWasmOutcome::FallbackToWebMcp {
            reason: HeadlessWasmFallbackReason::UnsupportedHostImports,
            ..
        }
    ));

    // 5. Fuel exhaustion trips Circuit Breaker after 3 faults -> Quarantined.
    install_test_wasm_app(
        &installer,
        minimal_manifest("com.fabushi.spin", "spin", true),
        Some(spin_invoke_wasm()),
    );
    let tight = WasmSandboxLimits {
        fuel_budget: 500,
        ..WasmSandboxLimits::for_headless_tool()
    };
    for _ in 0..3 {
        let out = bridge.invoke_headless_request(HeadlessWasmToolRequest {
            app_id: "com.fabushi.spin".to_string(),
            op: HeadlessWasmOp::AiTool,
            tool_name: "summarize_day".to_string(),
            args: json!({}),
            staged_files: vec![],
            limits: Some(tight.clone()),
        });
        assert!(matches!(out, HeadlessWasmOutcome::SandboxFault(_)));
    }
    assert_eq!(
        installer.get_installed("com.fabushi.spin").unwrap().status,
        InstalledAppStatus::Quarantined
    );
    assert!(matches!(
        bridge.invoke_headless_tool("com.fabushi.spin", "summarize_day", json!({}), vec![]),
        HeadlessWasmOutcome::FallbackToWebMcp {
            reason: HeadlessWasmFallbackReason::AppQuarantined,
            ..
        }
    ));

    // 6. On-disk tampered logic/plugin.wasm fails closed with SandboxFault.
    let ok_wasm = static_json_wasm(r#"{"ok":true,"result":{"answer":42}}"#);
    let (sk, vk) = generate_ed25519_keypair().unwrap();
    let mut b_ok = FappPackageBuilder::new(minimal_manifest("com.fabushi.okapp", "okapp", true)).unwrap();
    b_ok.add_file("ui/web/index.html", b"<html></html>".to_vec()).unwrap();
    b_ok.add_file("logic/plugin.wasm", ok_wasm).unwrap();
    let ok_pkg = b_ok.build_signed(&sk, "k-mob").unwrap();
    let pol = FappVerificationPolicy::default().with_trusted_key("k-mob", vk);
    installer.install_from_bytes(&ok_pkg, &pol, &InstallOptions::default()).unwrap();

    // Mobile FFI invoke_headless_tool + list_headless_tools roundtrip.
    let mobile = FabushiMobileAppCore::new(
        tmp.path().join("mob_root").to_string_lossy().into_owned(),
        "ios".to_string(),
    )
    .unwrap();
    mobile
        .add_trusted_public_key("k-mob".to_string(), hex::encode(vk.to_bytes()))
        .unwrap();
    mobile.install_package(ok_pkg, false).unwrap();
    let mob_out = mobile
        .invoke_headless_tool(
            "com.fabushi.okapp".to_string(),
            "summarize_day".to_string(),
            "{}".to_string(),
            vec![],
        )
        .expect("mobile headless invoke");
    assert!(mob_out.contains("\"answer\":42"));
    let mob_tools = mobile
        .list_headless_tools("com.fabushi.okapp".to_string())
        .expect("mobile list tools");
    assert!(mob_tools.contains("\"status\":\"executed\""));

    // Tamper active slot WASM on disk -> SandboxFault (fail-closed!).
    let slot_wasm = installer
        .active_slot_dir("com.fabushi.okapp")
        .unwrap()
        .join("logic/plugin.wasm");
    fs::write(&slot_wasm, b"tampered-wasm").unwrap();
    assert!(matches!(
        bridge.invoke_headless_tool("com.fabushi.okapp", "summarize_day", json!({}), vec![]),
        HeadlessWasmOutcome::SandboxFault(_)
    ));
}
