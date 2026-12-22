"""Tier 4 — Real-World End-User Swipe Workloads Suite (8 comprehensive workload scenarios T4-W01..T4-W08)."""

from __future__ import annotations

import json
import re
import subprocess
from pathlib import Path

from .baseline_compare import _is_nonneg_int, _is_num, compare_before_after
from .common import (
    BASELINE_BACKUP_PATH,
    BASELINE_BEFORE_PATH,
    CEF_PATHS,
    EXPECTED_BEFORE_SHA256,
    LEGACY_BRAND_STRINGS,
    MULTIFILE_PROFILER_FN_RE,
    SWITCH_CYCLE_6_SLUGS,
    RunContext,
    TestCase,
    check,
    check_eq,
    check_git_append_only,
    check_h1_r1_dir,
    check_in,
    check_not_in,
    check_regex,
    expected_linux_dist_ledger_violations,
    extract_fn_body,
    extract_rust_fns_matching,
    get_fleet_summary,
    parse_ledger_closure_output,
    read_workspace_version,
    run_cargo_serialized,
    run_python_script,
    sha256_file,
    strip_rust_cfg_tests,
)
from .vm_probe import run_node_vm_probe


def _harness_joined(ctx: RunContext) -> str:
    return "\n".join(ctx.read_scenes_harness_tree().values())


def _apps_harness_joined(ctx: RunContext) -> str:
    return "\n".join(ctx.read_apps_harness_tree().values())


def _desktop_scenes_joined(ctx: RunContext) -> str:
    return "\n".join(ctx.read_scenes_desktop_tree().values())


def _multifile_profiler_fns(ctx: RunContext) -> list[tuple[str, str]]:
    tree = ctx.read_scenes_harness_tree()
    chunks = [
        strip_rust_cfg_tests(
            ctx.read_repo_file("crates/fabushi_harness/src/scenes/scene_profiler.rs")
        )
    ]
    for rel, text in tree.items():
        name = Path(rel).name
        if name.startswith("fapp_serve") and not name.endswith("_tests.rs"):
            chunks.append(strip_rust_cfg_tests(text))
    return extract_rust_fns_matching("\n".join(chunks), MULTIFILE_PROFILER_FN_RE)


def t4_w01_full_20_scene_chrome158_before_vs_after_speedup(ctx: RunContext) -> None:
    """T4-W01: Full 20-Scene Chrome 158 WebGL2 Before-vs-After Empirical Speedup Gate."""
    check_eq(sha256_file(BASELINE_BEFORE_PATH), EXPECTED_BEFORE_SHA256, "T4-W01: immutable BEFORE sha256 altered")
    check_eq(sha256_file(BASELINE_BACKUP_PATH), EXPECTED_BEFORE_SHA256, "T4-W01: backup BEFORE sha256 altered")
    before = ctx.load_before_json()
    after = ctx.load_after_json()
    rep = compare_before_after(before, after)
    check(rep["ok"], f"T4-W01: 20-scene empirical Before-vs-After gate failed: {rep['failures']}")


def t4_w02_6_scene_switch_cycle_leak_heap_and_zero_hang(ctx: RunContext) -> None:
    """T4-W02: 6-Scene Switch-Cycle Leak, Heap & Zero-Hang Stability Workload."""
    after = ctx.load_after_json()
    sw = after.get("switch_cycle_summary")
    check(isinstance(sw, dict), f"T4-W02: switch_cycle_summary must be a dict, got {type(sw).__name__}")
    check_eq(sw.get("status"), "ok", f"T4-W02: switch-cycle status expected ok, got {sw.get('status')!r}")
    check(sw.get("hung_gpu_killed") is False, f"T4-W02: switch-cycle must not trip GPU hang watchdog (got {sw.get('hung_gpu_killed')!r})")
    steps = sw.get("per_step")
    check(
        isinstance(steps, list) and len(steps) == len(SWITCH_CYCLE_6_SLUGS) and all(isinstance(st, dict) for st in steps),
        f"T4-W02: expected list of {len(SWITCH_CYCLE_6_SLUGS)} switch-cycle step dicts, got {steps!r}",
    )
    check_eq(
        [st.get("slug") for st in steps],
        list(SWITCH_CYCLE_6_SLUGS),
        f"T4-W02: switch-cycle per_step slugs must match canonical {list(SWITCH_CYCLE_6_SLUGS)}",
    )
    for st in steps:
        check_eq(st.get("status"), "ok", f"T4-W02: step `{st.get('slug')}` failed: {st}")
        praf = st.get("paused_raf_callbacks")
        pgl = st.get("paused_gl_draws")
        check(_is_nonneg_int(praf) and praf == 0, f"T4-W02: step `{st.get('slug')}` paused_raf_callbacks must be int 0 (got {praf!r})")
        check(_is_nonneg_int(pgl) and pgl == 0, f"T4-W02: step `{st.get('slug')}` paused_gl_draws must be int 0 (got {pgl!r})")
    js_delta = sw.get("js_heap_delta_bytes")
    vram_delta = sw.get("vram_leak_delta_bytes")
    check(
        _is_num(js_delta) and float(js_delta) <= 150 * 1024 * 1024,
        f"T4-W02: JS heap delta invalid or exceeded 150 MiB: {js_delta!r}",
    )
    check(
        _is_num(vram_delta) and float(vram_delta) <= 64 * 1024 * 1024,
        f"T4-W02: VRAM leak delta invalid or exceeded 64 MiB: {vram_delta!r}",
    )


def t4_w03_rapid_50_swipe_tiktok_burst_and_momentum_workload(ctx: RunContext) -> None:
    """T4-W03: Rapid 50-Swipe TikTok Burst, Direction Reversal & Momentum-Tail End-to-End Workload."""
    storm = run_node_vm_probe("pause_zero_gpu_and_storm", repo_root=ctx.repo_root)
    check_eq(storm["pausedRafTicks"], 0, "T4-W03: paused rAF ticks != 0")
    check_eq(storm["pausedGlDraws"], 0, "T4-W03: paused GL draws != 0")
    check(storm["resumedFrame1Ticks"] >= 1, "T4-W03: resume did not deliver Frame 1 on next rAF tick")
    check(storm["timerLeakDelta"] <= 0 and storm["intervalLeakDelta"] <= 0 and storm["listenerLeakDelta"] <= 0, f"T4-W03: 50-swipe storm leaked resources: {storm}")
    br = run_node_vm_probe("bridge_fast_ready_and_lifecycle", repo_root=ctx.repo_root)
    check(br["hostScrollBlockedJsWheel"] and br["swipeLockBlockedMomentum"], "T4-W03: momentum double-jump protection failed")
    wk = ctx.read_repo_file("crates/gpui_telegram_desktop/src/components/bots/macos_wkwebview.rs")
    check_in("scrollWheel:", wk, "T4-W03: macOS native scrollWheel: missing")
    check_in("momentumPhase", wk, "T4-W03: macOS momentumPhase guard missing")


def t4_w04_multifile_heavy_world_cold_to_warm_boot_promotion(ctx: RunContext) -> None:
    """T4-W04: Multi-File Heavy World Cold-to-Warm Boot & Promotion Workload (lanternfall & first-light)."""
    fleet = get_fleet_summary(ctx, verify_node=False)
    for slug in ("lanternfall", "first-light"):
        info = fleet["by_slug"][slug]
        check(info["index_bytes"] < 16384 and info["file_count"] > 10, f"T4-W04: {slug} multi-file structure check")
    harness = _harness_joined(ctx)
    check(len(_multifile_profiler_fns(ctx)) > 0, "T4-W04: multi-file profiler missing")
    check_regex(r"tokio_handle\s*:\s*(?:Option<\s*)?tokio::runtime::Handle", harness, "T4-W04: non-Tokio AOT Tokio handle missing")
    br = run_node_vm_probe("bridge_fast_ready_and_lifecycle", repo_root=ctx.repo_root)
    check(br["hasMutationObserver"] and br["firstFrameReadyWithoutOnload"] and br["notSelfSuspendedAfterPromote"], "T4-W04: fast ready & mid-prewarm promotion failed")


def t4_w05_cloud_feed_entry_etag304_single_hash_and_active_first(ctx: RunContext) -> None:
    """T4-W05: Cloud Feed Entry, ETag 304 Refresh, Single-Hash Hydration & Active-First Bandwidth Workload."""
    fleet = get_fleet_summary(ctx, verify_node=False)
    iot = fleet["by_slug"]["inside-one-token"]
    check(iot["size_bytes"] > 7_000_000, "T4-W05: inside-one-token.fapp (8.2MB) present & verified")
    ss = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/app_shell/shell_scenes.rs")
    ws = _desktop_scenes_joined(ctx)
    harness = _harness_joined(ctx) + "\n" + _apps_harness_joined(ctx)
    check_in("list_fapp_catalog_if_modified", ss, "T4-W05: ETag 304 catalog sync missing")
    cover_body = extract_fn_body(ss, "fetch_plugin_cover_from_server")
    check(cover_body is not None, "T4-W05: fetch_plugin_cover_from_server not found")
    check_in('not(target_os = "macos")', cover_body, "T4-W05: macOS CPU RGBA cover decode skip missing in fetch_plugin_cover_from_server")
    check_regex(r"PreHashedFappBytes|Verified(?:Fapp|Archive|Blob)Bytes|verified_sha256", harness, "T4-W05: single-hash proof propagation missing")
    prefetch_body = extract_fn_body(ws, "schedule_background_cloud_prefetches")
    check(prefetch_body is not None, "T4-W05: schedule_background_cloud_prefetches not found")
    check_regex(
        r"downloading_plugin_ids\.contains\s*\(|is_fapp_ready_for_loopback\s*\(|active_slide_downloading|active_needs_download|active_is_downloading|active_hydrating",
        prefetch_body,
        "T4-W05: active-first bandwidth gating missing in schedule_background_cloud_prefetches",
    )


def t4_w06_complete_106_fapp_fleet_integrity_dpr_and_syntax(ctx: RunContext) -> None:
    """T4-W06: Complete 106-.fapp Fleet Integrity, DPR Compliance, Ed25519, SAST & Zero-Syntax-Error Workload."""
    fleet = get_fleet_summary(ctx, verify_node=True)
    check_eq(fleet["package_count"], 106, "T4-W06: expected 106 packages")
    check(len(fleet["errors"]) == 0, f"T4-W06: fleet verification/node --check errors: {fleet['errors'][:5]}")
    bypass = [slug for slug, info in fleet["by_slug"].items() if not info["has_dpr_ref"]]
    check(len(bypass) <= 10, f"T4-W06: {len(bypass)}/106 bundles still bypass devicePixelRatio (target <= 10)")
    for slug in ("galaxy-space-shooter-swarm", "light-park-minimax"):
        check(fleet["by_slug"][slug]["uses_vendor_three"], f"T4-W06: {slug} inline Three.js not externalized")


def t4_w07_headless_gpui_stress_render_budget_and_cef_recycler(ctx: RunContext) -> None:
    """T4-W07: Headless GPUI ScenesWorkspace Stress, Render-Budget & Cross-Platform CEF Recycler Workload."""
    ws = _desktop_scenes_joined(ctx)
    surf = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/browser/engine_surface.rs")
    check_regex(r"cef_pool\.recycle_outside|cef_pool\.take_recycled_handle", ws, "T4-W07: CEF recycler missing")
    check_in("swipe_browse_passthrough", surf, "T4-W07: CEF swipe_browse_passthrough missing")
    rc1, o1, e1 = run_cargo_serialized(
        ctx, ["test", "--offline", "-p", "gpui_telegram_desktop", "--test", "fabushi_scenes_desktop_tests", "--", "--test-threads=1"]
    )
    check_eq(rc1, 0, f"T4-W07: fabushi_scenes_desktop_tests failed:\n{o1[-600:]}\n{e1[-600:]}")
    rc2, o2, e2 = run_cargo_serialized(
        ctx, ["test", "--offline", "-p", "gpui_telegram_desktop", "--test", "fabushi_scenes_perf_tests", "--", "--test-threads=1"]
    )
    check_eq(rc2, 0, f"T4-W07: fabushi_scenes_perf_tests failed:\n{o2[-600:]}\n{e2[-600:]}")


def t4_w08_end_to_end_v269_release_and_guardrails_certification(ctx: RunContext) -> None:
    """T4-W08: End-to-End v2.69.0 Release Readiness, 3-Guardrail, Append-Only Docs & Untouched CEF_PATHS Certification."""
    for script, args in (
        ("scripts/check_opencode_guardrails.py", []),
        ("scripts/check_fabushi_harness_guardrails.py", []),
    ):
        rc, out, err = run_python_script(ctx, script, args)
        check_eq(rc, 0, f"T4-W08: {script} failed:\n{out}\n{err}")

    rc_led, out_led, err_led = run_python_script(
        ctx, "scripts/verify_ledger_closure.py", ["--ci-without-upstream", "--skip-cargo"], timeout=360
    )
    ok_led, det_led = parse_ledger_closure_output(
        rc_led,
        out_led,
        err_led,
        expected_linux_dist_violations=expected_linux_dist_ledger_violations(ctx.repo_root),
    )
    check(ok_led, f"T4-W08: verify_ledger_closure.py failed: {det_led}")

    v_h1 = check_h1_r1_dir(ctx.repo_root / "crates" / "fabushi_harness" / "src", max_lines=800, check_simulate=True)
    check(not v_h1, f"T4-W08: fabushi_harness H1/H2/R1 violations: {v_h1[:5]}")

    ok_app, det_app = check_git_append_only(("TEST_INFRA.md", "TEST_READY.md"), ctx.repo_root)
    check(ok_app, f"T4-W08: {det_app}")

    # Lockstep 2.69.0 across Cargo.toml, Cargo.lock, installers, whats_new
    cargo = ctx.read_repo_file("Cargo.toml")
    check_eq(read_workspace_version(cargo), "2.69.0", "T4-W08: Cargo.toml workspace version != 2.69.0")
    lock = ctx.read_repo_file("Cargo.lock")
    for pkg in ("fabushi_harness", "gpui_telegram_desktop", "gpui_telegram_server"):
        m = re.search(rf'name\s*=\s*"{pkg}"\s*\nversion\s*=\s*"([^"]+)"', lock)
        check(m is not None, f"T4-W08: package `{pkg}` missing from Cargo.lock")
        check_eq(m.group(1), "2.69.0", f"T4-W08: Cargo.lock version for `{pkg}` != 2.69.0")
    check_in('"2.69.0"', ctx.read_repo_file("scripts/macos/FabushiInstaller.swift"), "T4-W08: FabushiInstaller.swift != 2.69.0")
    check_in('version: str = "2.69.0"', ctx.read_repo_file("scripts/macos/generate_dmg_background.py"), "T4-W08: generate_dmg_background.py != 2.69.0")
    check_in('#define AppVersion "2.69.0"', ctx.read_repo_file("scripts/windows/FabushiSetup.iss"), "T4-W08: FabushiSetup.iss != 2.69.0")
    wn = json.loads(ctx.read_repo_file("crates/gpui_telegram_desktop/assets/whats_new_releases.json"))[0]
    check_eq(wn.get("version"), "2.69.0", "T4-W08: whats_new top version != 2.69.0")
    wn_str = json.dumps(wn, ensure_ascii=False)
    for legacy in LEGACY_BRAND_STRINGS:
        check_not_in(legacy, wn_str, f"T4-W08: legacy brand `{legacy}` in whats_new")

    # Untouched CEF_PATHS & inherited/
    proc = subprocess.run(
        ["git", "diff", "--name-only", "origin/main", "--", *CEF_PATHS, "inherited/"],
        cwd=ctx.repo_root,
        capture_output=True,
        text=True,
        timeout=30,
    )
    check_eq(proc.stdout.strip(), "", f"T4-W08: forbidden paths modified: {proc.stdout.strip()}")


def build_tier4_tests() -> list[TestCase]:
    return [
        TestCase("T4-W01", 4, "SP-F14", "Full 20-Scene Chrome 158 WebGL2 Before-vs-After Empirical Speedup Gate", t4_w01_full_20_scene_chrome158_before_vs_after_speedup, requires_after_json=True),
        TestCase("T4-W02", 4, "SP-F14", "6-Scene Switch-Cycle Leak, Heap & Zero-Hang Stability Workload", t4_w02_6_scene_switch_cycle_leak_heap_and_zero_hang, requires_after_json=True),
        TestCase("T4-W03", 4, "SP-F07", "Rapid 50-Swipe TikTok Burst, Reversal & Momentum-Tail Workload", t4_w03_rapid_50_swipe_tiktok_burst_and_momentum_workload),
        TestCase("T4-W04", 4, "SP-F03", "Multi-File Heavy World Cold-to-Warm Boot & Promotion Workload", t4_w04_multifile_heavy_world_cold_to_warm_boot_promotion),
        TestCase("T4-W05", 4, "SP-F11", "Cloud Feed Entry, ETag 304, Single-Hash & Active-First Bandwidth Workload", t4_w05_cloud_feed_entry_etag304_single_hash_and_active_first),
        TestCase("T4-W06", 4, "SP-F12", "Complete 106-.fapp Fleet Integrity, DPR, Ed25519, SAST & node --check Workload", t4_w06_complete_106_fapp_fleet_integrity_dpr_and_syntax),
        TestCase("T4-W07", 4, "SP-F10", "Headless GPUI ScenesWorkspace Stress, Render-Budget & CEF Recycler Workload", t4_w07_headless_gpui_stress_render_budget_and_cef_recycler, requires_cargo=True),
        TestCase("T4-W08", 4, "SP-F16", "End-to-End v2.69.0 Release, 3-Guardrail, Append-Only & CEF_PATHS Certification", t4_w08_end_to_end_v269_release_and_guardrails_certification),
    ]
