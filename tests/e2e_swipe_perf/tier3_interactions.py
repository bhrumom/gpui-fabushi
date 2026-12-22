"""Tier 3 — Cross-Feature Pairwise Interactions Suite (16 genuine seam tests T3-X01..T3-X16)."""

from __future__ import annotations

import json
import re
import subprocess
from pathlib import Path

from .baseline_compare import compare_before_after, validate_baseline_json
from .common import (
    CANONICAL_20_SLUGS,
    CEF_PATHS,
    MULTIFILE_PROFILER_FN_RE,
    RunContext,
    TestCase,
    check,
    check_eq,
    check_git_append_only,
    check_in,
    check_not_in,
    check_regex,
    extract_fn_body,
    extract_rust_fns_matching,
    extract_scenes_js_bundle,
    get_fleet_summary,
    read_workspace_version,
    run_python_script,
    strip_rust_cfg_tests,
    strip_rust_comments,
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


def _vm_cached(ctx: RunContext, scenario: str, config: dict | None = None) -> dict:
    key = f"vm:{scenario}:{json.dumps(config or {}, sort_keys=True)}"
    if key not in ctx.cache:
        ctx.cache[key] = run_node_vm_probe(scenario, repo_root=ctx.repo_root, config=config)
    return ctx.cache[key]


def t3_x01_f01_x_f02_drs_and_glsl_rt_coherence(ctx: RunContext) -> None:
    drs = _vm_cached(ctx, "adaptive_drs_hysteresis")
    glsl = _vm_cached(ctx, "glsl_evasion_12_patterns")
    check(drs["steppedDown"] and drs["midDrawResizeCount"] == 0, "T3-X01: DRS must step down pre-draw without black-flash mutation")
    check(glsl["uZeroPlusCapped"] and glsl["symConv16Capped"] and glsl["bigRtClamped"], "T3-X01: GLSL loop caps + RT clamping must operate coherently with Governor v4")


def t3_x02_f01_x_f03_multifile_lanternfall_drives_governor_v4(ctx: RunContext) -> None:
    fleet = get_fleet_summary(ctx, verify_node=False)
    lf = fleet["by_slug"]["lanternfall"]
    check(lf["index_bytes"] < 16384 and lf["code_bytes"] > 200_000, "T3-X02: lanternfall multi-file structure confirmed")
    check(len(_multifile_profiler_fns(ctx)) > 0, "T3-X02: multi-file profiler must feed AOT score into Governor v4")
    drs = _vm_cached(ctx, "dpr_bypass_and_budget", {"mode": "auto"})
    check(drs["budgetScaled"] and str(drs.get("version") or "").startswith("webgl-gov-v4"), "T3-X02: Governor v4 must scale DPR-bypassing heavy worlds")


def t3_x03_f03_x_f04_multifile_aot_preprepare_from_non_tokio_thread(ctx: RunContext) -> None:
    src = _harness_joined(ctx)
    check(len(_multifile_profiler_fns(ctx)) > 0, "T3-X03: multi-file profiler required")
    check_regex(r"tokio_handle\s*:\s*(?:Option<\s*)?tokio::runtime::Handle", src, "T3-X03: Tokio handle retained in RuntimeServerState")
    tree = ctx.read_scenes_harness_tree()
    ram_chunks = [
        strip_rust_comments(strip_rust_cfg_tests(text))
        for rel, text in tree.items()
        if Path(rel).name.startswith("ram_stream") and not Path(rel).name.endswith("_tests.rs")
    ]
    check(bool(ram_chunks), "T3-X03: ram_stream*.rs files not found")
    check_not_in("Handle::try_current()", "\n".join(ram_chunks), "T3-X03: non-Tokio thread AOT pre-prepare must not silently drop")


def t3_x04_f04_x_f05_preprepared_html_and_mutation_observer_ready(ctx: RunContext) -> None:
    desktop = _desktop_scenes_joined(ctx) + "\n" + ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/app_shell/shell_scenes.rs")
    check_in(".set_feed_sequence(", desktop, "T3-X04: desktop must wire set_feed_sequence for AOT pre-prepare")
    br = _vm_cached(ctx, "bridge_fast_ready_and_lifecycle")
    check(br["hasMutationObserver"] and br["firstFrameReadyWithoutOnload"], "T3-X04: pre-prepared HTML must signal fast MutationObserver first_frame_ready")


def t3_x05_f05_x_f07_native_scroll_wheel_and_bridge_ownership_lock(ctx: RunContext) -> None:
    wk = ctx.read_repo_file("crates/gpui_telegram_desktop/src/components/bots/macos_wkwebview.rs")
    check_in("scrollWheel:", wk, "T3-X05: macOS GPUIWKWebView::scrollWheel: required")
    br = _vm_cached(ctx, "bridge_fast_ready_and_lifecycle")
    check(br["hostScrollBlockedJsWheel"] and br["swipeLockBlockedMomentum"], "T3-X05: host scroll ownership & swipeLockUntil must eliminate split-brain double-jumps")


def t3_x06_f07_x_f08_finger_drag_animation_only_and_cached_cgimage(ctx: RunContext) -> None:
    deck_m = ctx.read_repo_file("crates/gpui_telegram_desktop/native/macos_scene_deck.m")
    ws = _desktop_scenes_joined(ctx)
    check_in("settlingDuration", deck_m, "T3-X06: velocity-seeded CASpringAnimation must use true settlingDuration")
    check_regex(r"NSCache|posterImageCache|cgimage_cache|dispatch_async\s*\(\s*dispatch_get_global_queue", deck_m, "T3-X06: off-thread cached CGImageRef required during finger drag")
    check_regex(
        r"pending_settle_resume|deferred_(?:swipe_)?resume|swipe_settle_resume|animation_only|resume_after_settle|on_swipe_settle|settle_resume",
        ws,
        "T3-X06: animation-only window must keep swipe spring free of JS/shader stalls",
    )


def t3_x07_f08_x_f09_deferred_resume_1deep_prewarm_and_shared_store(ctx: RunContext) -> None:
    ws = _desktop_scenes_joined(ctx)
    wk = ctx.read_repo_file("crates/gpui_telegram_desktop/src/components/bots/macos_wkwebview.rs")
    pool_rs = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/scenes/pool.rs")
    check(
        re.search(r"^[ \t]*(?!//)[^\n]*scene_slot_isolated\s*\(", ws, re.M) is None,
        "T3-X07: loopback slots must share ONE persistent WKWebsiteDataStore",
    )
    m_delay = re.search(
        r"pub\s+const\s+(?:PREWARM_STABILIZE(?:_DELAY)?_MS|PREWARM_STABLE_DELAY_MS)\s*:\s*u(?:64|32|size)\s*=\s*([0-9_]+)\s*;",
        pool_rs,
    )
    check(
        m_delay is not None and int(m_delay.group(1).replace("_", "")) >= 1200,
        f"T3-X07: 1-deep prewarm stabilization delay in pool.rs must be >= 1200ms (got {m_delay.group(1) if m_delay else None})",
    )
    pres_body = extract_fn_body(wk, "set_slot_presentation")
    check(
        pres_body is not None and ("last_scene_presentation" in pres_body or "last_deck_role" in pres_body),
        "T3-X07: dirty-checked presentation must avoid XPC/CATransaction storm during prewarm",
    )


def t3_x08_f09_x_f10_cross_platform_pool_recycling_parity(ctx: RunContext) -> None:
    ws = _desktop_scenes_joined(ctx)
    check_in("wk_pool.recycle_outside", ws, "T3-X08: macOS wk_pool recycles slots")
    check_regex(r"cef_pool\.recycle_outside|cef_pool\.take_recycled_handle", ws, "T3-X08: Linux/Win cef_pool must match macOS recycling parity")


def t3_x09_f06_x_f11_single_hash_active_first_etag304_unified_cover(ctx: RunContext) -> None:
    ss = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/app_shell/shell_scenes.rs")
    ws = _desktop_scenes_joined(ctx)
    harness = _harness_joined(ctx) + "\n" + _apps_harness_joined(ctx)
    check_in("list_fapp_catalog_if_modified", ss, "T3-X09: ETag 304 catalog sync required")
    check_regex(r"PreHashedFappBytes|Verified(?:Fapp|Archive|Blob)Bytes|verified_sha256", harness, "T3-X09: single-hash proof propagation required")
    prefetch_body = extract_fn_body(ws, "schedule_background_cloud_prefetches")
    check(prefetch_body is not None, "T3-X09: schedule_background_cloud_prefetches not found")
    check_regex(
        r"downloading_plugin_ids\.contains\s*\(|is_fapp_ready_for_loopback\s*\(|active_slide_downloading|active_needs_download|active_is_downloading|active_hydrating",
        prefetch_body,
        "T3-X09: active-first bandwidth gating required inside schedule_background_cloud_prefetches",
    )


def t3_x10_f01_x_f12_fleet_dpr_compliance_under_governor_v4(ctx: RunContext) -> None:
    fleet = get_fleet_summary(ctx, verify_node=False)
    bypass = [slug for slug, info in fleet["by_slug"].items() if not info["has_dpr_ref"]]
    check(len(bypass) <= 10, f"T3-X10: fleet DPR bypass count={len(bypass)} exceeds target <=10")
    drs = _vm_cached(ctx, "dpr_bypass_and_budget", {"mode": "auto"})
    check(drs["budgetScaled"], "T3-X10: Governor v4 still enforces canvas/RT budget even on bypassing bundles")


def t3_x11_f02_x_f12_fleet_heavy_worlds_and_hardened_glsl_rt_caps(ctx: RunContext) -> None:
    fleet = get_fleet_summary(ctx, verify_node=False)
    for slug in ("galaxy-space-shooter-swarm", "light-park-minimax"):
        check(fleet["by_slug"][slug]["uses_vendor_three"], f"T3-X11: {slug} must use shared /vendor/three@0.180.0/")
    glsl = _vm_cached(ctx, "glsl_evasion_12_patterns")
    check(glsl["uZeroPlusCapped"] and glsl["uZeroDirectCapped"] and glsl["uN0DirectCapped"] and glsl["bvhNodesCapped"], "T3-X11: hardened GLSL optimizer must cap evading loops in heavy fleet worlds")


def t3_x12_f06_x_f12_inside_one_token_and_106_signed_catalog_parity(ctx: RunContext) -> None:
    fleet = get_fleet_summary(ctx, verify_node=False)
    check_eq(fleet["package_count"], 106, "T3-X12: 106 signed packages expected")
    check(len(fleet["errors"]) == 0, f"T3-X12: fleet signing/SHA-256 errors: {fleet['errors'][:5]}")
    iot = fleet["by_slug"]["inside-one-token"]
    check(iot["size_bytes"] > 7_000_000, "T3-X12: inside-one-token.fapp verified at full multi-MB size")
    harness = _harness_joined(ctx) + "\n" + _apps_harness_joined(ctx)
    check_regex(r"PreHashedFappBytes|Verified(?:Fapp|Archive|Blob)Bytes|verified_sha256", harness, "T3-X12: single-hash hydration required for large .fapp archives")


def t3_x13_f05_x_f09_eviction_suppresses_error_without_release_webgl(ctx: RunContext) -> None:
    br = _vm_cached(ctx, "bridge_fast_ready_and_lifecycle")
    check(br["evictSuppressedContextLost"], "T3-X13: bridge setEvicting(true) must suppress false webglcontextlost")
    ws = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/scenes/workspace.rs")
    park_body = extract_fn_body(ws, "park_and_release_recycled_slot")
    check(park_body is not None and "SCENE_RELEASE_WEBGL_JS" not in strip_rust_comments(park_body), "T3-X13: recycle path must not fire SCENE_RELEASE_WEBGL_JS")


def t3_x14_f12_x_f13_20_scene_benchmark_fleet_catalog_alignment(ctx: RunContext) -> None:
    before = ctx.load_before_json()
    check(not validate_baseline_json(before, "before"), "T3-X14: BEFORE baseline JSON valid")
    fleet = get_fleet_summary(ctx, verify_node=False)
    for sc in before["scenes"]:
        slug = sc["slug"]
        check(slug in fleet["by_slug"], f"T3-X14: benchmark slug `{slug}` missing from catalog")
        check_eq(sc["app_id"], fleet["by_slug"][slug]["id"], f"T3-X14: app_id drift on `{slug}`")


def t3_x15_f13_x_f14_before_after_empirical_comparison_pipeline(ctx: RunContext) -> None:
    before = ctx.load_before_json()
    after = ctx.load_after_json()
    rep = compare_before_after(before, after)
    check(rep["ok"], f"T3-X15: Before-vs-After empirical comparison pipeline failed: {rep['failures']}")


def t3_x16_f15_x_f16_guardrails_lockstep_v269_and_untouched_cef_gate(ctx: RunContext) -> None:
    rc1, o1, e1 = run_python_script(ctx, "scripts/check_opencode_guardrails.py")
    check_eq(rc1, 0, f"T3-X16: check_opencode_guardrails failed: {o1}\n{e1}")
    rc2, o2, e2 = run_python_script(ctx, "scripts/check_fabushi_harness_guardrails.py")
    check_eq(rc2, 0, f"T3-X16: check_fabushi_harness_guardrails failed: {o2}\n{e2}")
    ok_app, det_app = check_git_append_only(("TEST_INFRA.md", "TEST_READY.md"), ctx.repo_root)
    check(ok_app, f"T3-X16: {det_app}")
    cargo = ctx.read_repo_file("Cargo.toml")
    check_eq(read_workspace_version(cargo), "2.69.0", "T3-X16: Cargo.toml workspace version must be 2.69.0")
    proc = subprocess.run(
        ["git", "diff", "--name-only", "origin/main", "--", *CEF_PATHS],
        cwd=ctx.repo_root,
        capture_output=True,
        text=True,
        timeout=30,
    )
    check_eq(proc.stdout.strip(), "", "T3-X16: CEF_PATHS must remain untouched")


def build_tier3_tests() -> list[TestCase]:
    return [
        TestCase("T3-X01", 3, "SP-F01", "SP-F01 x SP-F02: Adaptive DRS + hardened GLSL/RT governance coherence", t3_x01_f01_x_f02_drs_and_glsl_rt_coherence),
        TestCase("T3-X02", 3, "SP-F03", "SP-F01 x SP-F03: Multi-file lanternfall profile drives Governor v4", t3_x02_f01_x_f03_multifile_lanternfall_drives_governor_v4),
        TestCase("T3-X03", 3, "SP-F04", "SP-F03 x SP-F04: Multi-file AOT pre-prepare from non-Tokio thread", t3_x03_f03_x_f04_multifile_aot_preprepare_from_non_tokio_thread),
        TestCase("T3-X04", 3, "SP-F05", "SP-F04 x SP-F05: Pre-prepared HTML + MutationObserver fast ready", t3_x04_f04_x_f05_preprepared_html_and_mutation_observer_ready),
        TestCase("T3-X05", 3, "SP-F07", "SP-F05 x SP-F07: Native scrollWheel: + setHostScrollOwnership + setSwipeLockUntil", t3_x05_f05_x_f07_native_scroll_wheel_and_bridge_ownership_lock),
        TestCase("T3-X06", 3, "SP-F08", "SP-F07 x SP-F08: Finger-tracked drag + animation-only window + cached CGImageRef", t3_x06_f07_x_f08_finger_drag_animation_only_and_cached_cgimage),
        TestCase("T3-X07", 3, "SP-F09", "SP-F08 x SP-F09: Deferred resume + 1-deep stable prewarm + shared loopback store", t3_x07_f08_x_f09_deferred_resume_1deep_prewarm_and_shared_store),
        TestCase("T3-X08", 3, "SP-F10", "SP-F09 x SP-F10: Cross-platform pool recycling parity (macOS wk_pool vs CEF)", t3_x08_f09_x_f10_cross_platform_pool_recycling_parity),
        TestCase("T3-X09", 3, "SP-F11", "SP-F06 x SP-F11: Single-hash active-first hydration + ETag 304 + cover dedup", t3_x09_f06_x_f11_single_hash_active_first_etag304_unified_cover),
        TestCase("T3-X10", 3, "SP-F12", "SP-F01 x SP-F12: Fleet DPR-aware bundles under Governor v4 budget", t3_x10_f01_x_f12_fleet_dpr_compliance_under_governor_v4),
        TestCase("T3-X11", 3, "SP-F12", "SP-F02 x SP-F12: Fleet heavy worlds under hardened GLSL/RT caps", t3_x11_f02_x_f12_fleet_heavy_worlds_and_hardened_glsl_rt_caps),
        TestCase("T3-X12", 3, "SP-F06", "SP-F06 x SP-F12: inside-one-token & 106 signed .fapp catalog hash parity", t3_x12_f06_x_f12_inside_one_token_and_106_signed_catalog_parity),
        TestCase("T3-X13", 3, "SP-F09", "SP-F05 x SP-F09: Eviction setEvicting(true) without SCENE_RELEASE_WEBGL_JS", t3_x13_f05_x_f09_eviction_suppresses_error_without_release_webgl),
        TestCase("T3-X14", 3, "SP-F13", "SP-F12 x SP-F13: 20-scene BEFORE baseline aligned with 106-bundle catalog", t3_x14_f12_x_f13_20_scene_benchmark_fleet_catalog_alignment),
        TestCase("T3-X15", 3, "SP-F14", "SP-F13 x SP-F14: BEFORE baseline + AFTER empirical comparison pipeline", t3_x15_f13_x_f14_before_after_empirical_comparison_pipeline, requires_after_json=True),
        TestCase("T3-X16", 3, "SP-F16", "SP-F15 x SP-F16: 3 guardrails + lockstep v2.69.0 + untouched CEF_PATHS gate", t3_x16_f15_x_f16_guardrails_lockstep_v269_and_untouched_cef_gate),
    ]
