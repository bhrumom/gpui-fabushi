"""Empirical Before-vs-After Baseline Validator & Speedup Gate Comparator.

Validates `fabushi.swipe_perf_e2e_baseline/v1` JSON artifacts captured by
`scripts/bench_swipe_scenes_e2e.py` (Headless Chrome 158 WebGL2 Retina 1280x720@2x)
and enforces falsifiable Before-vs-After speedup, stability, leak, and non-regression gates.
"""

from __future__ import annotations

import copy
import json
import math
from pathlib import Path
from typing import Any

from .common import CANONICAL_20_SLUGS, SWITCH_CYCLE_6_SLUGS

EXPECTED_SCHEMA = "fabushi.swipe_perf_e2e_baseline/v1"
REQUIRED_SUMMARY_KEYS = (
    "total_scenes",
    "ok_count",
    "timeout_count",
    "error_count",
    "webgl_scene_count",
    "median_nav_to_first_frame_ready_ms",
    "webgl_median_frame_ms_p50",
    "webgl_total_sync_gpu_stalls",
    "webgl_total_canvas_resize_reallocations",
    "total_paused_raf_callbacks",
    "total_paused_gl_draws",
    "median_warm_resume_p95_ms",
)
REQUIRED_SCENE_KEYS = (
    "slug",
    "status",
    "aot_gpu_load_score",
    "hung_gpu_killed",
    "paused_raf_callbacks",
    "paused_gl_draws",
    "host_mem_peak_anon_mb",
    "frame_ms",
    "nav_to_first_frame_ready_ms",
)
MEASURED_BEFORE_WEBGL_SLUGS = (
    "spectrum-slices",
    "galaxy-space-shooter-swarm",
    "prismhold-realms",
)


def _is_num(val: Any) -> bool:
    return isinstance(val, (int, float)) and not isinstance(val, bool) and math.isfinite(val)


def _is_finite_nonneg_num(val: Any) -> bool:
    return _is_num(val) and float(val) >= 0.0


def _is_int(val: Any) -> bool:
    return isinstance(val, int) and not isinstance(val, bool)


def _is_nonneg_int(val: Any) -> bool:
    return isinstance(val, int) and not isinstance(val, bool) and val >= 0


def _fmt_mb(val: Any) -> str:
    return f"{float(val) / (1024 * 1024):.2f}" if _is_num(val) else f"INVALID({val!r})"


def make_synthetic_passing_after(before: dict[str, Any]) -> dict[str, Any]:
    """Construct a synthetic passing AFTER JSON derived from BEFORE for mutation testing."""
    after = copy.deepcopy(before)
    after["version"] = "2.69.0"
    after["governor_cache_epoch"] = "webgl-gov-v4-adaptive-120hz"
    after["lingering_chrome"] = 0
    for sc in after["scenes"]:
        slug = sc["slug"]
        sc["status"] = "ok"
        sc["hung_gpu_killed"] = False
        sc["paused_raf_callbacks"] = 0
        sc["paused_gl_draws"] = 0
        sc["canvas_resize_reallocations"] = 0
        sc["host_mem_peak_anon_mb"] = min(float(sc.get("host_mem_peak_anon_mb") or 900.0), 1400.0)
        sc["lingering_chrome"] = 0
        sc["sync_gpu_stalls_breakdown"] = {
            "finish": 0,
            "readPixels": 0,
            "getShaderParameter": 0,
            "getProgramParameter": 0,
        }
        if slug == "lanternfall":
            sc["aot_gpu_load_score"] = 92
        elif slug == "first-light":
            sc["aot_gpu_load_score"] = 96
        if slug == "neon-snake":
            sc["nav_to_first_frame_ready_ms"] = 105.0
            sc["frame_ms"] = {"p50": 85.0, "p95": 110.0, "p99": 125.0, "mean": 88.0}
            sc["sync_gpu_stalls"] = 0
        else:
            sc["nav_to_first_frame_ready_ms"] = 1800.0
            sc["frame_ms"] = {"p50": 320.0, "p95": 450.0, "p99": 520.0, "mean": 340.0}
            sc["draw_calls_per_frame"] = {"mean": 90.0, "p95": 110.0}
            sc["shaded_pixels_per_frame"] = {"mean": 4_000_000.0, "p95": 4_500_000.0}
            sc["peak_vram_bytes"] = 80 * 1024 * 1024
            sc["sync_gpu_stalls"] = 0
    after["summary"] = {
        "total_scenes": 20,
        "ok_count": 20,
        "timeout_count": 0,
        "error_count": 0,
        "webgl_scene_count": 19,
        "median_nav_to_first_frame_ready_ms": 1800.0,
        "p95_nav_to_first_frame_ready_ms": 3100.0,
        "webgl_median_frame_ms_p50": 320.0,
        "webgl_median_frame_ms_p95": 450.0,
        "webgl_median_fps_p50": 3.12,
        "webgl_median_draw_calls": 90.0,
        "webgl_median_triangles": 120000.0,
        "webgl_median_shaded_mpix": 4.0,
        "webgl_total_sync_gpu_stalls": 4,
        "webgl_total_canvas_resize_reallocations": 0,
        "total_post_ready_longtasks": 2,
        "total_paused_raf_callbacks": 0,
        "total_paused_gl_draws": 0,
        "median_warm_resume_p95_ms": 42.0,
    }
    after["switch_cycle_summary"] = {
        "status": "ok",
        "hung_gpu_killed": False,
        "elapsed_ms": 22000.0,
        "scenes_cycled": list(SWITCH_CYCLE_6_SLUGS),
        "baseline_vram_bytes": 0,
        "peak_cycle_vram_bytes": 90 * 1024 * 1024,
        "post_cycle_vram_bytes": 8 * 1024 * 1024,
        "vram_leak_delta_bytes": 8 * 1024 * 1024,
        "baseline_js_heap_bytes": 2 * 1024 * 1024,
        "peak_cycle_js_heap_bytes": 80 * 1024 * 1024,
        "post_cycle_js_heap_bytes": 24 * 1024 * 1024,
        "js_heap_delta_bytes": 22 * 1024 * 1024,
        "host_mem_peak_anon_mb": 1150.0,
        "lingering_chrome": 0,
        "per_step": [
            {
                "slug": s,
                "status": "ok",
                "nav_to_first_frame_ready_ms": 950.0,
                "paused_raf_callbacks": 0,
                "paused_gl_draws": 0,
            }
            for s in SWITCH_CYCLE_6_SLUGS
        ],
    }
    return after


_SUMMARY_NONNEG_INT_KEYS = (
    "ok_count",
    "error_count",
    "webgl_scene_count",
    "webgl_total_canvas_resize_reallocations",
    "webgl_total_sync_gpu_stalls",
    "total_paused_raf_callbacks",
    "total_paused_gl_draws",
)
_SUMMARY_OPT_NONNEG_NUM_KEYS = (
    "median_nav_to_first_frame_ready_ms",
    "webgl_median_frame_ms_p50",
    "median_warm_resume_p95_ms",
)
_SCENE_OPT_NONNEG_INT_KEYS = (
    "paused_raf_callbacks",
    "paused_gl_draws",
    "canvas_resize_reallocations",
)


def validate_baseline_json(data: dict[str, Any], label: str = "baseline") -> list[str]:
    """Return a list of schema/integrity validation errors (empty list == VALID)."""
    errors: list[str] = []
    if not isinstance(data, dict):
        return [f"{label}: top-level JSON must be an object"]

    if data.get("schema") != EXPECTED_SCHEMA:
        errors.append(
            f"{label}: schema mismatch (expected {EXPECTED_SCHEMA!r}, got {data.get('schema')!r})"
        )
    dsf = data.get("device_scale_factor")
    if not (_is_num(dsf) and float(dsf) == 2.0):
        errors.append(
            f"{label}: device_scale_factor must be 2 (Retina 2x), got {dsf!r}"
        )
    vp = data.get("viewport")
    if (
        not isinstance(vp, dict)
        or not (_is_nonneg_int(vp.get("width")) and vp.get("width") == 1280)
        or not (_is_nonneg_int(vp.get("height")) and vp.get("height") == 720)
    ):
        errors.append(f"{label}: viewport must be 1280x720, got {vp!r}")

    scenes = data.get("scenes")
    if not isinstance(scenes, list):
        errors.append(f"{label}: missing `scenes` array")
        scenes = []

    if len(scenes) != len(CANONICAL_20_SLUGS):
        errors.append(
            f"{label}: expected {len(CANONICAL_20_SLUGS)} scenes, found {len(scenes)}"
        )
    seen_slugs: list[str] = []
    for idx, sc in enumerate(scenes):
        if not isinstance(sc, dict):
            errors.append(f"{label}: scenes[{idx}] is not an object")
            continue
        slug = sc.get("slug")
        seen_slugs.append(str(slug))
        for k in REQUIRED_SCENE_KEYS:
            if k not in sc:
                errors.append(f"{label}: scene `{slug}` missing required field `{k}`")
        if sc.get("status") not in ("ok", "timeout", "error"):
            errors.append(f"{label}: scene `{slug}` invalid status {sc.get('status')!r}")
        for k in _SCENE_OPT_NONNEG_INT_KEYS:
            if k in sc and not _is_nonneg_int(sc[k]):
                errors.append(
                    f"{label}: scene `{slug}` field `{k}` must be non-negative int, got {sc[k]!r}"
                )
        if "sync_gpu_stalls_breakdown" in sc and sc["sync_gpu_stalls_breakdown"] is not None:
            bd = sc["sync_gpu_stalls_breakdown"]
            if not isinstance(bd, dict):
                errors.append(
                    f"{label}: scene `{slug}` sync_gpu_stalls_breakdown must be object, got {type(bd).__name__}"
                )
            else:
                for bk in ("finish", "readPixels"):
                    if bk in bd and not _is_nonneg_int(bd[bk]):
                        errors.append(
                            f"{label}: scene `{slug}` sync_gpu_stalls_breakdown.{bk} must be non-negative int, got {bd[bk]!r}"
                        )

    if tuple(seen_slugs) != CANONICAL_20_SLUGS:
        missing = [s for s in CANONICAL_20_SLUGS if s not in seen_slugs]
        extra = [s for s in seen_slugs if s not in CANONICAL_20_SLUGS]
        dupes = sorted({s for s in seen_slugs if seen_slugs.count(s) > 1})
        errors.append(
            f"{label}: canonical 20-slug order/set mismatch "
            f"(missing={missing}, extra={extra}, dupes={dupes})"
        )

    summary = data.get("summary")
    if not isinstance(summary, dict):
        errors.append(f"{label}: missing `summary` object")
    else:
        for k in REQUIRED_SUMMARY_KEYS:
            if k not in summary:
                errors.append(f"{label}: summary missing required key `{k}`")
        total_sc = summary.get("total_scenes")
        if not (_is_nonneg_int(total_sc) and total_sc == len(CANONICAL_20_SLUGS)):
            errors.append(
                f"{label}: summary.total_scenes={total_sc!r} != {len(CANONICAL_20_SLUGS)}"
            )
        for k in _SUMMARY_NONNEG_INT_KEYS:
            if k in summary and not _is_nonneg_int(summary[k]):
                errors.append(
                    f"{label}: summary.{k} must be non-negative int, got {summary[k]!r}"
                )
        for k in _SUMMARY_OPT_NONNEG_NUM_KEYS:
            if k in summary and summary[k] is not None and not _is_finite_nonneg_num(summary[k]):
                errors.append(
                    f"{label}: summary.{k} must be null or finite non-negative number, got {summary[k]!r}"
                )

    sw = data.get("switch_cycle_summary")
    if not isinstance(sw, dict):
        errors.append(f"{label}: missing `switch_cycle_summary` object")
    else:
        cycled = sw.get("scenes_cycled")
        if not isinstance(cycled, list) or tuple(cycled) != SWITCH_CYCLE_6_SLUGS:
            errors.append(
                f"{label}: switch_cycle_summary.scenes_cycled must match {list(SWITCH_CYCLE_6_SLUGS)}, got {cycled!r}"
            )
        if sw.get("status") not in ("ok", "timeout", "error"):
            errors.append(f"{label}: switch_cycle_summary invalid status {sw.get('status')!r}")
        for k in ("hung_gpu_killed", "vram_leak_delta_bytes", "js_heap_delta_bytes", "per_step"):
            if k not in sw:
                errors.append(f"{label}: switch_cycle_summary missing `{k}`")
        if "per_step" in sw:
            steps = sw["per_step"]
            if not isinstance(steps, list) or not all(isinstance(st, dict) for st in steps):
                errors.append(
                    f"{label}: switch_cycle_summary.per_step must be a list of objects"
                )

    return errors


def _has_comparable_structure(data: Any) -> bool:
    """Return True iff `data` has top-level dict, summary dict, switch_cycle_summary dict, and 20 canonical scene dicts."""
    if not isinstance(data, dict):
        return False
    scenes = data.get("scenes")
    if not isinstance(scenes, list) or len(scenes) != len(CANONICAL_20_SLUGS):
        return False
    if not all(isinstance(s, dict) for s in scenes):
        return False
    if tuple(str(s.get("slug")) for s in scenes) != CANONICAL_20_SLUGS:
        return False
    if not isinstance(data.get("summary"), dict):
        return False
    if not isinstance(data.get("switch_cycle_summary"), dict):
        return False
    return True


def _scene_map(data: dict[str, Any]) -> dict[str, dict[str, Any]]:
    return {s["slug"]: s for s in data.get("scenes", []) if isinstance(s, dict) and "slug" in s}


def _nested_num(obj: dict[str, Any], *keys: str) -> float | None:
    cur: Any = obj
    for k in keys:
        if not isinstance(cur, dict):
            return None
        cur = cur.get(k)
    return float(cur) if _is_num(cur) else None


def _nested_nonneg_num(obj: dict[str, Any], *keys: str) -> float | None:
    cur: Any = obj
    for k in keys:
        if not isinstance(cur, dict):
            return None
        cur = cur.get(k)
    return float(cur) if _is_finite_nonneg_num(cur) else None


def compare_before_after(before: dict[str, Any], after: dict[str, Any]) -> dict[str, Any]:
    """Evaluate all 8 falsifiable Before-vs-After empirical speedup & hygiene gates."""
    checks: list[dict[str, Any]] = []
    failures: list[str] = []

    def record(name: str, passed: bool, detail: str) -> None:
        checks.append({"name": name, "passed": passed, "detail": detail})
        if not passed:
            failures.append(f"{name}: {detail}")

    b_errs = validate_baseline_json(before, "before")
    a_errs = validate_baseline_json(after, "after")
    schema_errs = list(b_errs) + list(a_errs)
    if not schema_errs:
        b_dpr = before.get("device_scale_factor")
        a_dpr = after.get("device_scale_factor")
        if not (_is_num(b_dpr) and _is_num(a_dpr) and float(b_dpr) == float(a_dpr) == 2.0):
            schema_errs.append(f"DPR parity mismatch: before={b_dpr!r}, after={a_dpr!r}")
        if before.get("viewport") != after.get("viewport"):
            schema_errs.append(
                f"viewport mismatch: before={before.get('viewport')!r}, after={after.get('viewport')!r}"
            )
    record(
        "schema_and_dpr_parity",
        len(schema_errs) == 0,
        "valid schema & DPR=2 1280x720 parity" if not schema_errs else "; ".join(schema_errs),
    )
    if not _has_comparable_structure(before) or not _has_comparable_structure(after):
        return {"ok": False, "checks": checks, "failures": failures, "metrics": {}}

    b_sum = before["summary"]
    a_sum = after["summary"]
    b_map = _scene_map(before)
    a_map = _scene_map(after)

    # Gate 1: Zero GPU watchdog hangs & completion rate >= 15/20, 0 errors, cross-verified against scenes[]
    b_hung = sum(1 for s in before["scenes"] if s.get("hung_gpu_killed") is True)
    a_hung = sum(1 for s in after["scenes"] if s.get("hung_gpu_killed") is True)
    a_hung_bad = sum(1 for s in after["scenes"] if not isinstance(s.get("hung_gpu_killed"), bool))
    a_ok_raw = a_sum.get("ok_count")
    a_err_raw = a_sum.get("error_count")
    actual_ok = sum(1 for s in after["scenes"] if s.get("status") == "ok")
    actual_err = sum(1 for s in after["scenes"] if s.get("status") == "error")
    g1_ok = (
        a_hung == 0
        and a_hung_bad == 0
        and _is_nonneg_int(a_ok_raw)
        and _is_nonneg_int(a_err_raw)
        and a_ok_raw == actual_ok
        and a_err_raw == actual_err
        and actual_err == 0
        and actual_ok >= 15
    )
    record(
        "zero_watchdog_hangs_and_completion",
        g1_ok,
        f"after ok={a_ok_raw!r}/20 (actual_ok={actual_ok}, before {b_sum.get('ok_count')!r}/20), "
        f"hung={a_hung} (invalid_hung={a_hung_bad}, before {b_hung}), "
        f"errors={a_err_raw!r} (actual_err={actual_err})",
    )

    # Gate 2: Multi-file AOT profiling fix (`lanternfall` & `first-light` >= 70 vs BEFORE 14)
    lf_b = b_map["lanternfall"].get("aot_gpu_load_score")
    lf_a = a_map["lanternfall"].get("aot_gpu_load_score")
    fl_b = b_map["first-light"].get("aot_gpu_load_score")
    fl_a = a_map["first-light"].get("aot_gpu_load_score")
    g2_ok = (
        _is_finite_nonneg_num(lf_a)
        and _is_finite_nonneg_num(fl_a)
        and float(lf_a) >= 70.0
        and float(fl_a) >= 70.0
    )
    record(
        "multifile_aot_profiling_fixed",
        g2_ok,
        f"lanternfall aot={lf_a!r} (before {lf_b!r}), first-light aot={fl_a!r} (before {fl_b!r}); target >= 70",
    )

    # Gate 3: Median boot latency reduced >= 40% AND <= 5000 ms (strictly non-negative finite)
    b_boot = b_sum.get("median_nav_to_first_frame_ready_ms")
    a_boot = a_sum.get("median_nav_to_first_frame_ready_ms")
    boot_cap = min(5000.0, float(b_boot) * 0.60) if _is_finite_nonneg_num(b_boot) else 5000.0
    g3_ok = _is_finite_nonneg_num(a_boot) and float(a_boot) <= boot_cap
    record(
        "boot_latency_improved",
        g3_ok,
        f"after median boot={a_boot!r}ms vs before={b_boot!r}ms (cap <= {boot_cap:.1f}ms)",
    )

    # Gate 4: Median WebGL frame_ms p50 >= 2.0x faster AND <= 4000 ms + per-scene measured heavy checks
    b_fms = b_sum.get("webgl_median_frame_ms_p50")
    a_fms = a_sum.get("webgl_median_frame_ms_p50")
    fms_cap = min(4000.0, float(b_fms) / 2.0) if _is_finite_nonneg_num(b_fms) else 4000.0
    per_scene_issues: list[str] = []
    for slug in MEASURED_BEFORE_WEBGL_SLUGS:
        bs, as_ = b_map[slug], a_map[slug]
        if as_.get("status") != "ok":
            per_scene_issues.append(f"{slug} status={as_.get('status')!r} (expected ok)")
            continue
        bf = _nested_nonneg_num(bs, "frame_ms", "p50")
        af = _nested_nonneg_num(as_, "frame_ms", "p50")
        bd = _nested_nonneg_num(bs, "draw_calls_per_frame", "mean")
        ad = _nested_nonneg_num(as_, "draw_calls_per_frame", "mean")
        bp = _nested_nonneg_num(bs, "shaded_pixels_per_frame", "mean")
        ap = _nested_nonneg_num(as_, "shaded_pixels_per_frame", "mean")
        bv = _nested_nonneg_num(bs, "peak_vram_bytes")
        av = _nested_nonneg_num(as_, "peak_vram_bytes")
        bst = bs.get("sync_gpu_stalls", 0)
        ast = as_.get("sync_gpu_stalls", 0)
        improved_any = (
            (bf is not None and af is not None and af < bf * 0.85)
            or (bd is not None and ad is not None and ad < bd * 0.85)
            or (bp is not None and ap is not None and ap < bp * 0.85)
            or (bv is not None and av is not None and av < bv * 0.85)
            or (
                _is_finite_nonneg_num(bst)
                and _is_finite_nonneg_num(ast)
                and float(bst) > 0.0
                and float(ast) < float(bst) * 0.5
            )
        )
        if not improved_any:
            per_scene_issues.append(
                f"{slug} showed no material speedup/workload drop (frame_ms {bf}->{af}, draws {bd}->{ad})"
            )
    g4_ok = _is_finite_nonneg_num(a_fms) and float(a_fms) <= fms_cap and not per_scene_issues
    record(
        "webgl_frametime_and_workload_improved",
        g4_ok,
        f"after webgl frame_ms p50={a_fms!r}ms vs before={b_fms!r}ms (cap <= {fms_cap:.1f}ms)"
        + (f"; issues={per_scene_issues}" if per_scene_issues else ""),
    )

    # Gate 5: 0 steady canvas reallocs, >= 70% drop per-scene sync stalls + 0 finish/readPixels steady stalls,
    #         warm_resume p95 <= min(2500ms, 0.5x BEFORE), 0 paused rAF/GL (cross-verified with scenes[])
    a_reallocs = a_sum.get("webgl_total_canvas_resize_reallocations")
    b_stalls = b_sum.get("webgl_total_sync_gpu_stalls")
    a_stalls = a_sum.get("webgl_total_sync_gpu_stalls")
    b_webgl_n = b_sum.get("webgl_scene_count")
    a_webgl_n = a_sum.get("webgl_scene_count")
    a_p_raf = a_sum.get("total_paused_raf_callbacks")
    a_p_gl = a_sum.get("total_paused_gl_draws")
    b_resume = b_sum.get("median_warm_resume_p95_ms")
    a_resume = a_sum.get("median_warm_resume_p95_ms")

    stalls_types_ok = (
        _is_nonneg_int(b_stalls)
        and _is_nonneg_int(a_stalls)
        and _is_nonneg_int(b_webgl_n)
        and b_webgl_n >= 1
        and _is_nonneg_int(a_webgl_n)
        and a_webgl_n >= 1
    )
    if stalls_types_ok:
        b_stalls_per_scene = float(b_stalls) / float(b_webgl_n)
        a_stalls_per_scene = float(a_stalls) / float(a_webgl_n)
        stall_per_scene_cap = b_stalls_per_scene * 0.30
        stalls_ok = a_stalls_per_scene <= stall_per_scene_cap
        stalls_detail = (
            f"stalls/scene={a_stalls_per_scene:.2f} (<={stall_per_scene_cap:.2f} vs before {b_stalls_per_scene:.2f}; "
            f"total {a_stalls}/{a_webgl_n} vs {b_stalls}/{b_webgl_n})"
        )
    else:
        stalls_ok = False
        stalls_detail = (
            f"stalls/scene=INVALID (after={a_stalls!r}/{a_webgl_n!r}, before={b_stalls!r}/{b_webgl_n!r})"
        )

    scene_p_raf_sum = 0
    scene_p_gl_sum = 0
    scene_realloc_sum = 0
    scene_g5_issues: list[str] = []
    for s in after["scenes"]:
        slug = s.get("slug")
        praf = s.get("paused_raf_callbacks")
        if _is_nonneg_int(praf):
            scene_p_raf_sum += praf
        else:
            scene_g5_issues.append(f"{slug}:paused_raf={praf!r}")
        pgl = s.get("paused_gl_draws")
        if _is_nonneg_int(pgl):
            scene_p_gl_sum += pgl
        else:
            scene_g5_issues.append(f"{slug}:paused_gl={pgl!r}")
        if "canvas_resize_reallocations" in s:
            cre = s.get("canvas_resize_reallocations")
            if _is_nonneg_int(cre):
                scene_realloc_sum += cre
            else:
                scene_g5_issues.append(f"{slug}:reallocs={cre!r}")
        bd = s.get("sync_gpu_stalls_breakdown")
        if not isinstance(bd, dict):
            scene_g5_issues.append(f"{slug}:breakdown={bd!r}")
        else:
            fin = bd.get("finish", 0)
            rp = bd.get("readPixels", 0)
            if not _is_nonneg_int(fin) or fin != 0:
                scene_g5_issues.append(f"{slug}:finish={fin!r}")
            if not _is_nonneg_int(rp) or rp != 0:
                scene_g5_issues.append(f"{slug}:readPixels={rp!r}")

    reallocs_ok = (
        _is_nonneg_int(a_reallocs)
        and a_reallocs == 0
        and scene_realloc_sum == 0
        and a_reallocs == scene_realloc_sum
    )
    p_raf_ok = (
        _is_nonneg_int(a_p_raf)
        and a_p_raf == 0
        and scene_p_raf_sum == 0
        and a_p_raf == scene_p_raf_sum
    )
    p_gl_ok = (
        _is_nonneg_int(a_p_gl)
        and a_p_gl == 0
        and scene_p_gl_sum == 0
        and a_p_gl == scene_p_gl_sum
    )
    resume_cap = min(2500.0, float(b_resume) * 0.50) if _is_finite_nonneg_num(b_resume) else 2500.0
    resume_ok = _is_finite_nonneg_num(a_resume) and float(a_resume) <= resume_cap
    g5_ok = (
        reallocs_ok
        and stalls_ok
        and resume_ok
        and p_raf_ok
        and p_gl_ok
        and not scene_g5_issues
    )
    record(
        "steady_stability_stalls_resume_and_pause",
        g5_ok,
        f"reallocs={a_reallocs!r} (scene_sum={scene_realloc_sum}, ==0), {stalls_detail}, "
        f"warm_resume_p95={a_resume!r}ms (<={resume_cap:.1f}ms), "
        f"paused_raf={a_p_raf!r} (scene_sum={scene_p_raf_sum}), "
        f"paused_gl={a_p_gl!r} (scene_sum={scene_p_gl_sum})"
        + (f"; scene_issues={scene_g5_issues[:6]}" if scene_g5_issues else ""),
    )

    # Gate 6: Light control (`neon-snake`) non-regression (strictly finite non-negative dict frame_ms.p50)
    bn = b_map["neon-snake"]
    an = a_map["neon-snake"]
    bn_fms_raw = _nested_nonneg_num(bn, "frame_ms", "p50")
    bn_fms = bn_fms_raw if bn_fms_raw is not None else 100.0
    an_frame_ms = an.get("frame_ms")
    an_fms = _nested_nonneg_num(an, "frame_ms", "p50") if isinstance(an_frame_ms, dict) else None
    g6_ok = (
        an.get("status") == "ok"
        and isinstance(an_frame_ms, dict)
        and an_fms is not None
        and an_fms <= bn_fms * 1.5
    )
    record(
        "light_control_non_regression",
        g6_ok,
        f"neon-snake status={an.get('status')!r}, frame_ms p50={an_fms!r}ms (cap <= {bn_fms * 1.5:.1f}ms)",
    )

    # Gate 7: 6-scene switch-cycle completes cleanly with exact canonical slug sequence & bounded leaks
    asw = after["switch_cycle_summary"]
    steps = asw.get("per_step")
    steps_is_valid_list = (
        isinstance(steps, list)
        and len(steps) == len(SWITCH_CYCLE_6_SLUGS)
        and all(isinstance(st, dict) for st in steps)
    )
    step_errs: list[str] = []
    slugs_match = False
    if not steps_is_valid_list:
        step_errs.append(f"invalid_per_step={type(steps).__name__}")
    else:
        actual_step_slugs = [st.get("slug") for st in steps]
        slugs_match = actual_step_slugs == list(SWITCH_CYCLE_6_SLUGS)
        if not slugs_match:
            step_errs.append(f"slug_order_mismatch={actual_step_slugs!r}")
        for st in steps:
            praf = st.get("paused_raf_callbacks", 0)
            pgl = st.get("paused_gl_draws", 0)
            praf_ok = _is_nonneg_int(praf) and praf == 0
            pgl_ok = _is_nonneg_int(pgl) and pgl == 0
            if st.get("status") != "ok" or not praf_ok or not pgl_ok:
                step_errs.append(
                    f"{st.get('slug')!r}:status={st.get('status')!r},praf={praf!r},pgl={pgl!r}"
                )
    js_delta = asw.get("js_heap_delta_bytes")
    vram_delta = asw.get("vram_leak_delta_bytes")
    g7_ok = (
        asw.get("status") == "ok"
        and asw.get("hung_gpu_killed") is False
        and steps_is_valid_list
        and slugs_match
        and not step_errs
        and _is_num(js_delta)
        and float(js_delta) <= 150 * 1024 * 1024
        and _is_num(vram_delta)
        and float(vram_delta) <= 64 * 1024 * 1024
    )
    record(
        "switch_cycle_clean_and_bounded_leaks",
        g7_ok,
        f"status={asw.get('status')!r}, hung={asw.get('hung_gpu_killed')!r}, "
        f"js_delta_mb={_fmt_mb(js_delta)}, "
        f"vram_delta_mb={_fmt_mb(vram_delta)}, step_errs={step_errs}",
    )

    # Gate 8: Resource hygiene (explicit nonneg int lingering_chrome == 0 everywhere; finite nonneg anon <= 4096 MB everywhere)
    lingering_issues: list[str] = []
    has_top_lingering = "lingering_chrome" in after
    if not has_top_lingering:
        lingering_issues.append("top:missing")
    else:
        top_lc = after.get("lingering_chrome")
        if not (_is_nonneg_int(top_lc) and top_lc == 0):
            lingering_issues.append(f"top:{top_lc!r}")
    if "lingering_chrome" in asw:
        sw_lc = asw.get("lingering_chrome")
        if not (_is_nonneg_int(sw_lc) and sw_lc == 0):
            lingering_issues.append(f"switch_cycle:{sw_lc!r}")
    for s in after["scenes"]:
        if "lingering_chrome" in s:
            sc_lc = s.get("lingering_chrome")
            if not (_is_nonneg_int(sc_lc) and sc_lc == 0):
                lingering_issues.append(f"{s.get('slug')}:{sc_lc!r}")

    anon_peaks: list[float] = []
    anon_issues: list[str] = []
    for s in after["scenes"]:
        v = s.get("host_mem_peak_anon_mb")
        if _is_finite_nonneg_num(v):
            anon_peaks.append(float(v))
        else:
            anon_issues.append(f"{s.get('slug')}:{v!r}")
    if "host_mem_peak_anon_mb" in asw:
        v = asw.get("host_mem_peak_anon_mb")
        if _is_finite_nonneg_num(v):
            anon_peaks.append(float(v))
        else:
            anon_issues.append(f"switch_cycle:{v!r}")
    all_anon_valid = (len(anon_issues) == 0) and (len(anon_peaks) >= len(after["scenes"]))
    max_anon = max(anon_peaks) if anon_peaks else None
    g8_ok = (
        len(lingering_issues) == 0
        and all_anon_valid
        and max_anon is not None
        and max_anon <= 4096.0
    )
    max_anon_str = f"{max_anon:.1f}" if (all_anon_valid and max_anon is not None) else f"INVALID({anon_issues[:4]})"
    record(
        "resource_hygiene",
        g8_ok,
        f"lingering_chrome_present={has_top_lingering}, lingering_issues={lingering_issues[:6]}, "
        f"max_peak_anon_mb={max_anon_str} (<=4096.0)",
    )

    metrics = {
        "before_ok": b_sum.get("ok_count") if _is_nonneg_int(b_sum.get("ok_count")) else None,
        "after_ok": a_ok_raw if _is_nonneg_int(a_ok_raw) else None,
        "before_hung": b_hung,
        "after_hung": a_hung,
        "before_median_boot_ms": float(b_boot) if _is_finite_nonneg_num(b_boot) else None,
        "after_median_boot_ms": float(a_boot) if _is_finite_nonneg_num(a_boot) else None,
        "before_webgl_frame_ms_p50": float(b_fms) if _is_finite_nonneg_num(b_fms) else None,
        "after_webgl_frame_ms_p50": float(a_fms) if _is_finite_nonneg_num(a_fms) else None,
        "before_sync_stalls": b_stalls if _is_nonneg_int(b_stalls) else None,
        "after_sync_stalls": a_stalls if _is_nonneg_int(a_stalls) else None,
        "after_warm_resume_p95_ms": float(a_resume) if _is_finite_nonneg_num(a_resume) else None,
        "after_max_peak_anon_mb": round(max_anon, 2) if (all_anon_valid and max_anon is not None) else None,
    }
    return {"ok": len(failures) == 0, "checks": checks, "failures": failures, "metrics": metrics}



def load_and_compare(before_path: Path, after_path: Path) -> dict[str, Any]:
    before = json.loads(before_path.read_text(encoding="utf-8"))
    after = json.loads(after_path.read_text(encoding="utf-8"))
    return compare_before_after(before, after)
