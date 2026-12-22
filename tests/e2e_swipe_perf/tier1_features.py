"""Tier 1 — Feature Coverage Suite (80 tests: strictly 5 distinct tests per feature SP-F01..SP-F16)."""

from __future__ import annotations

import json
import re
import subprocess
from pathlib import Path

from .baseline_compare import compare_before_after, validate_baseline_json
from .common import (
    BASELINE_BACKUP_PATH,
    BASELINE_BEFORE_PATH,
    CEF_PATHS,
    EXPECTED_BEFORE_SHA256,
    LEGACY_BRAND_STRINGS,
    MULTIFILE_PROFILER_FN_RE,
    RunContext,
    TestCase,
    check,
    check_eq,
    check_git_append_only,
    check_h1_r1_dir,
    check_in,
    check_not_in,
    check_objc_arc_selectors,
    check_regex,
    expected_linux_dist_ledger_violations,
    extract_fn_body,
    extract_rust_enclosing_fns,
    extract_rust_fns_matching,
    extract_rust_let_stmt,
    get_fleet_summary,
    parse_ledger_closure_output,
    read_workspace_version,
    run_cargo_serialized,
    run_python_script,
    sha256_file,
    strip_c_comments,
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


def _multifile_profiler_scope(ctx: RunContext) -> tuple[str, list[tuple[str, str]]]:
    """Return `(scene_profiler_prod, extracted_multifile_profiler_fns)` scoped to prod profiler & fapp_serve* files."""
    tree = ctx.read_scenes_harness_tree()
    prof_prod = strip_rust_cfg_tests(
        ctx.read_repo_file("crates/fabushi_harness/src/scenes/scene_profiler.rs")
    )
    serve_chunks: list[str] = [prof_prod]
    for rel, text in tree.items():
        name = Path(rel).name
        if name.endswith("_tests.rs") or name.startswith("tests"):
            continue
        if name.startswith("fapp_serve"):
            serve_chunks.append(strip_rust_cfg_tests(text))
    combined = "\n".join(serve_chunks)
    fns = extract_rust_fns_matching(combined, MULTIFILE_PROFILER_FN_RE)
    return prof_prod, fns


def _vm_cached(ctx: RunContext, scenario: str, config: dict | None = None) -> dict:
    key = f"vm:{scenario}:{json.dumps(config or {}, sort_keys=True)}"
    if key not in ctx.cache:
        ctx.cache[key] = run_node_vm_probe(scenario, repo_root=ctx.repo_root, config=config)
    return ctx.cache[key]


# ---------------------------------------------------------------------------
# SP-F01: Universal DPR/Canvas Scaling & Glitch-Free Adaptive DRS
# ---------------------------------------------------------------------------


def t1_f01_01_dpr_bypass_closed_auto(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "dpr_bypass_and_budget", {"mode": "auto"})
    check(
        res["budgetScaled"],
        f"SP-F01: DPR-bypassing 1920x1080 canvas not scaled under auto heavy profile (effectivePixels={res['effectivePixels']})",
    )
    check(res["preserveDbDisabled"], "SP-F01: preserveDrawingBuffer must be forced false")


def t1_f01_02_dpr_budget_tiers_monotonic(ctx: RunContext) -> None:
    auto_r = _vm_cached(ctx, "dpr_bypass_and_budget", {"mode": "auto"})
    turbo_r = _vm_cached(ctx, "dpr_bypass_and_budget", {"mode": "turbo"})
    ext_r = _vm_cached(ctx, "dpr_bypass_and_budget", {"mode": "extreme"})
    check(
        turbo_r["budgetScaled"] and ext_r["budgetScaled"],
        f"SP-F01: turbo/extreme must scale 1920x1080 bypass canvas (turbo={turbo_r['effectivePixels']}, ext={ext_r['effectivePixels']})",
    )
    check(
        ext_r["effectivePixels"] <= turbo_r["effectivePixels"] <= auto_r["effectivePixels"],
        f"SP-F01: resolution budgets must be monotonic extreme<=turbo<=auto "
        f"({ext_r['effectivePixels']} <= {turbo_r['effectivePixels']} <= {auto_r['effectivePixels']})",
    )


def t1_f01_03_adaptive_drs_hysteresis_stepdown(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "adaptive_drs_hysteresis")
    check(
        res["steppedDown"],
        f"SP-F01: adaptive DRS did not step down after >1.5s at 45ms/frame "
        f"(initial={res['initialDrs']}, after={res['afterSlowDrs']})",
    )
    check(
        res["transitionsIn2s"] <= 1,
        f"SP-F01: DRS thrashed during cooldown window ({res['transitionsIn2s']} transitions in 2s)",
    )


def t1_f01_04_zero_mid_draw_black_flash_mutation(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "adaptive_drs_hysteresis")
    check_eq(
        res["midDrawResizeCount"],
        0,
        "SP-F01: canvas width/height MUST NEVER be mutated mid-draw (prevents black flashes)",
    )
    check(
        str(res.get("version") or "").startswith("webgl-gov-v4"),
        f"SP-F01: expected Governor v4 cache epoch `webgl-gov-v4*`, got {res.get('version')!r}",
    )


def t1_f01_05_crisp_zero_gl_wrapper_passthrough(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "crisp_zero_overhead")
    check_eq(res["isActive"], False, "SP-F01: crisp mode must report policy.active === false")
    for fn_key in (
        "bindFramebufferUnwrapped",
        "viewportUnwrapped",
        "scissorUnwrapped",
        "activeTextureUnwrapped",
        "bindTextureUnwrapped",
        "drawElementsUnwrapped",
    ):
        check(
            res[fn_key],
            f"SP-F01: crisp mode must NOT wrap WebGL prototype (`{fn_key}` was wrapped)",
        )


# ---------------------------------------------------------------------------
# SP-F02: Hardened GLSL Fragment Loop, Oversized RT & Shadow Governance
# ---------------------------------------------------------------------------


def t1_f02_01_glsl_anti_unroll_uniforms(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "glsl_evasion_12_patterns")
    check(res["uZeroPlusCapped"], f"SP-F02: failed to cap `0 + uZero` loop: {res['cases']['uZeroPlus']}")
    check(res["uZeroDirectCapped"], f"SP-F02: failed to cap `uZero` loop: {res['cases']['uZeroDirect']}")
    check(res["uN0DirectCapped"], f"SP-F02: failed to cap `uN0` loop: {res['cases']['uN0Direct']}")


def t1_f02_02_glsl_symmetric_convolution_loops(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "glsl_evasion_12_patterns")
    check(res["symConv16Capped"], f"SP-F02: failed to cap `-16..<=16` convolution: {res['cases']['symConv16']}")
    check(res["symConv24Capped"], f"SP-F02: failed to cap `-24..<=24` convolution: {res['cases']['symConv24']}")


def t1_f02_03_glsl_one_based_spaced_and_expr_bounds(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "glsl_evasion_12_patterns")
    check(res["oneToLt48Capped"], f"SP-F02: failed to cap `1..<48`: {res['cases']['oneToLt48']}")
    check(res["spacedLoopCapped"], f"SP-F02: failed to cap spaced `for ( int vi = 0 ... )`: {res['cases']['spacedLoop']}")
    check(res["exprSamplesCapped"], f"SP-F02: failed to cap `SAMPLES+24`: {res['cases']['exprSamplesPlus']}")


def t1_f02_04_glsl_bvh_traversal_capped_lights_preserved(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "glsl_evasion_12_patterns")
    check(res["bvhNodesCapped"], f"SP-F02: failed to cap BVH `fetch(uNodes)` 600-iter loop: {res['cases']['bvhNodes']}")
    check(res["lightsPreserved"], "SP-F02: uniform light array loop `uLights[i]` MUST NOT be truncated")


def t1_f02_05_oversized_rt_and_shadow_cadence(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "glsl_evasion_12_patterns")
    check(
        res["bigRtClamped"],
        f"SP-F02: 4096x2048 HalfFloat RT was not clamped in auto heavy mode: {res['bigRtAlloc']}",
    )
    gov_src = _harness_joined(ctx)
    check_regex(
        r"shadowPassesSkipped\s*\+=\s*1|shadowCadence|shadowSkip",
        gov_src,
        "SP-F02: adaptive shadow-pass cadence throttling missing from scenes governor",
    )


# ---------------------------------------------------------------------------
# SP-F03: Multi-File External-JS .fapp AOT Profiling
# ---------------------------------------------------------------------------


def t1_f03_01_multifile_profiler_exists(ctx: RunContext) -> None:
    prof_prod, fns = _multifile_profiler_scope(ctx)
    check(
        len(fns) > 0,
        "SP-F03: missing multi-file scene profiler function in scene_profiler.rs / fapp_serve*.rs",
    )
    prof_scope = prof_prod + "\n" + "\n".join(body for _, body in fns)
    check_regex(
        r"16\s*\*\s*1024|16_384|16384|MULTI_FILE_PROFILE_INDEX_THRESHOLD_BYTES",
        prof_scope,
        "SP-F03: missing <16 KiB index.html trigger threshold for multi-file .fapp profiling",
    )


def t1_f03_02_multifile_js_mjs_aggregation(ctx: RunContext) -> None:
    prof_prod, fns = _multifile_profiler_scope(ctx)
    check(
        len(fns) > 0,
        "SP-F03: missing multi-file scene profiler function in scene_profiler.rs / fapp_serve*.rs",
    )
    prof_bodies = "\n".join(body for _, body in fns)
    prof_scope = prof_prod + "\n" + prof_bodies
    check_regex(
        r'(?:\.ends_with\s*\(\s*"\.js"\s*\)|eq_ignore_ascii_case\s*\(\s*"js"\s*\))'
        r'[\s\S]{0,160}'
        r'(?:\.ends_with\s*\(\s*"\.mjs"\s*\)|eq_ignore_ascii_case\s*\(\s*"mjs"\s*\))',
        prof_scope,
        "SP-F03: multi-file profiler must aggregate sibling .js/.mjs assets",
    )
    check_regex(
        r"package_sha256",
        prof_bodies,
        "SP-F03: multi-file AOT profile must be cached by package_sha256 inside profiler resolver",
    )


def t1_f03_03_lanternfall_bundle_profile_target(ctx: RunContext) -> None:
    fleet = get_fleet_summary(ctx, verify_node=False)
    lf = fleet["by_slug"]["lanternfall"]
    check(lf["index_bytes"] < 16384, f"SP-F03: lanternfall index.html expected <16 KiB, got {lf['index_bytes']}")
    check(lf["code_bytes"] > 200_000, f"SP-F03: lanternfall external JS expected >200 KB, got {lf['code_bytes']}")
    _, fns = _multifile_profiler_scope(ctx)
    check(
        len(fns) > 0,
        "SP-F03: multi-file profiler required to raise lanternfall score from 14 to >=70",
    )


def t1_f03_04_first_light_and_whopper_multifile_targets(ctx: RunContext) -> None:
    fleet = get_fleet_summary(ctx, verify_node=False)
    for slug in ("first-light", "whopper-ad-recreation"):
        info = fleet["by_slug"][slug]
        check(info["index_bytes"] < 16384, f"SP-F03: {slug} index.html expected <16 KiB")
        check(info["code_bytes"] > 100_000, f"SP-F03: {slug} external JS expected >100 KB")
    _, fns = _multifile_profiler_scope(ctx)
    check(
        len(fns) > 0,
        "SP-F03: multi-file profiler required to raise first-light & whopper-ad-recreation scores >= 65",
    )


def t1_f03_05_single_file_light_app_non_regression(ctx: RunContext) -> None:
    prof_src = ctx.read_repo_file("crates/fabushi_harness/src/scenes/scene_profiler.rs")
    check_in("pub fn profile_scene_html", prof_src, "SP-F03: preserve profile_scene_html API")
    check_in("pub fn compute_aot_governor_config", prof_src, "SP-F03: preserve compute_aot_governor_config API")
    check_regex(
        r"if\s+has_webgl\s*\{\s*14\s*\}\s*else\s*\{\s*4\s*\}",
        prof_src,
        "SP-F03: preserve light 2D base score=4 non-regression",
    )


# ---------------------------------------------------------------------------
# SP-F04: Real Background AOT Pre-Prepare & Bidirectional Window Wiring
# ---------------------------------------------------------------------------


def t1_f04_01_runtime_server_retains_tokio_handle(ctx: RunContext) -> None:
    src = _harness_joined(ctx)
    check_regex(
        r"tokio_handle\s*:\s*(?:Option<\s*)?tokio::runtime::Handle",
        src,
        "SP-F04: RuntimeServerState must retain cloned `tokio::runtime::Handle`",
    )


def t1_f04_02_no_silent_try_current_noop(ctx: RunContext) -> None:
    tree = ctx.read_scenes_harness_tree()
    ram_chunks: list[str] = []
    for rel, text in tree.items():
        name = Path(rel).name
        if name.startswith("ram_stream") and not name.endswith("_tests.rs"):
            ram_chunks.append(strip_rust_comments(strip_rust_cfg_tests(text)))
    check(bool(ram_chunks), "SP-F04: no ram_stream*.rs files found in fabushi_harness::scenes")
    combined = "\n".join(ram_chunks)
    check_not_in(
        "Handle::try_current()",
        combined,
        "SP-F04: schedule_aot_batch / schedule_fapp_aot_preprepare must NOT rely on failing `Handle::try_current()`",
    )


def t1_f04_03_set_feed_sequence_wired_in_desktop(ctx: RunContext) -> None:
    desktop = _desktop_scenes_joined(ctx) + "\n" + ctx.read_repo_file(
        "crates/gpui_telegram_desktop/src/views/app_shell/shell_scenes.rs"
    )
    check_in(
        ".set_feed_sequence(",
        desktop,
        "SP-F04: desktop ScenesWorkspace/shell_scenes must wire `runtime_server.set_feed_sequence(...)`",
    )


def t1_f04_04_bidirectional_window_prewarm_wired(ctx: RunContext) -> None:
    harness = _harness_joined(ctx)
    check_regex(
        r"prewarm_bidirectional_window|resolve_and_prewarm_bidirectional_window",
        harness,
        "SP-F04: bidirectional window prewarm must exist in harness",
    )
    desktop = _desktop_scenes_joined(ctx)
    check_regex(
        r"set_feed_sequence|prewarm_bidirectional_window",
        desktop,
        "SP-F04: desktop must invoke feed sequence / bidirectional prewarm",
    )


def t1_f04_05_aot_non_tokio_thread_test_present(ctx: RunContext) -> None:
    parts = [_harness_joined(ctx)]
    tests_dir = ctx.repo_root / "crates" / "fabushi_harness" / "tests"
    if tests_dir.is_dir():
        for p in sorted(tests_dir.glob("*.rs")):
            parts.append(p.read_text(encoding="utf-8"))
    src = "\n".join(parts)
    check_regex(
        r"std::thread::spawn[\s\S]{0,1200}(?:set_ram_pinned_apps|prewarm_fapp_aot|prewarm_bidirectional_window|set_feed_sequence)|non_tokio[\s\S]{0,600}aot",
        src,
        "SP-F04: harness must have a non-Tokio OS thread test proving set_ram_pinned_apps executes AOT pre-prepare",
    )


# ---------------------------------------------------------------------------
# SP-F05: Fast FirstFrameReady, Mid-Prewarm Promotion & Safe Context Lifecycle
# ---------------------------------------------------------------------------


def t1_f05_01_fast_mutation_observer_first_frame_ready(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "bridge_fast_ready_and_lifecycle")
    check(res["hasMutationObserver"], "SP-F05: bridge must use MutationObserver instead of polling")
    check(
        res["styleCallsWhileLoading"] <= 6,
        f"SP-F05: 30ms getComputedStyle reflow polling still active ({res['styleCallsWhileLoading']} calls in 300ms)",
    )
    check(
        res["firstFrameReadyWithoutOnload"],
        "SP-F05: first_frame_ready must fire on Frame 1 + loader dismiss without blocking on window.onload",
    )


def t1_f05_02_clear_preload_flag_mid_prewarm_promotion(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "bridge_fast_ready_and_lifecycle")
    check(res["hasClearPreload"], "SP-F05: bridge must expose clearPreloadFlag()")
    check(
        res["notSelfSuspendedAfterPromote"],
        "SP-F05: promoting a mid-prewarm slot before Frame 1 must NOT self-suspend at Frame 1",
    )


def t1_f05_03_set_evicting_suppresses_false_context_lost(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "bridge_fast_ready_and_lifecycle")
    check(res["hasSetEvicting"], "SP-F05: bridge must expose `setEvicting(bool)`")
    check(
        res["evictSuppressedContextLost"],
        "SP-F05: `setEvicting(true)` must suppress false `webglcontextlost` error emissions",
    )


def t1_f05_04_set_host_scroll_ownership_disables_js_wheel(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "bridge_fast_ready_and_lifecycle")
    check(res["hasHostScroll"], "SP-F05: bridge must expose `setHostScrollOwnership(bool)`")
    check(
        res["hostScrollBlockedJsWheel"],
        "SP-F05: `setHostScrollOwnership(true)` must suppress JS wheel swipe emission",
    )


def t1_f05_05_set_swipe_lock_until_blocks_momentum_double_jump(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "bridge_fast_ready_and_lifecycle")
    check(res["hasSwipeLock"], "SP-F05: bridge must expose `setSwipeLockUntil(ms)`")
    check(
        res["swipeLockBlockedMomentum"],
        "SP-F05: `setSwipeLockUntil(ms)` must block momentum double-jump wheel swipes during lock window",
    )


# ---------------------------------------------------------------------------
# SP-F06: Single-Hash Cloud Hydration, Fetcher Race Fix & Active-First Bandwidth
# ---------------------------------------------------------------------------


def t1_f06_01_single_hash_verified_proof_propagation(ctx: RunContext) -> None:
    src = _harness_joined(ctx) + "\n" + _apps_harness_joined(ctx)
    check_regex(
        r"PreHashedFappBytes|Verified(?:Fapp|Archive|Blob)Bytes|verified_sha256",
        src,
        "SP-F06: missing pre-verified `(Bytes, verified_sha256)` proof propagation in harness",
    )


def t1_f06_02_per_app_expected_sha_fetcher_race_fix(ctx: RunContext) -> None:
    shell_scenes = ctx.read_repo_file(
        "crates/gpui_telegram_desktop/src/views/app_shell/shell_scenes.rs"
    )
    enclosing_fns = extract_rust_enclosing_fns(shell_scenes, "set_remote_fapp_archive_fetcher")
    check(
        bool(enclosing_fns),
        "SP-F06: enclosing fn calling set_remote_fapp_archive_fetcher not found in shell_scenes.rs",
    )
    fetcher_scopes: list[str] = []
    for fn_body in enclosing_fns:
        stmt = extract_rust_let_stmt(
            fn_body,
            r"let\s+[A-Za-z0-9_]+\s*:\s*(?:fabushi_harness::scenes::)?RemoteFappArchiveFetcher\b",
        )
        fetcher_scopes.append(stmt if stmt is not None else fn_body)
    # Also include any helper function in shell_scenes.rs that builds the fetcher or resolves per-app SHA
    for _hname, hbody in extract_rust_fns_matching(
        shell_scenes,
        r"(?:build|make|create)_remote_fapp_archive_fetcher|lookup_expected_sha[A-Za-z0-9_]*|resolve_expected_sha[A-Za-z0-9_]*",
    ):
        fetcher_scopes.append(hbody)
    fetcher_scope = strip_rust_comments("\n".join(fetcher_scopes))
    check_not_in(
        "archive_expected_sha",
        fetcher_scope,
        "SP-F06: archive_fetcher must NOT capture single outer `archive_expected_sha` (global fetcher race)",
    )
    check(
        not re.search(r"let\s+expected_sha\s*=\s*expected_sha256\.clone\s*\(\s*\)", fetcher_scope),
        "SP-F06: archive_fetcher must NOT capture single outer `expected_sha256.clone()`",
    )
    check_regex(
        r"(?:expected_sha|sha256?|catalog)[^\n]{0,100}(?:get|find|lookup|by_app|map)|\.get\s*\(\s*&?(?:aid|app_id|key)\b|lookup_expected_sha",
        fetcher_scope,
        "SP-F06: shell_scenes.rs archive_fetcher must resolve per-app expected_sha inside fetcher closure",
    )


def t1_f06_03_stage_slug_normalized_with_sanitize(ctx: RunContext) -> None:
    state_rs = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/scenes/state.rs")
    body = extract_fn_body(state_rs, "stage_slug")
    check(body is not None, "SP-F06: stage_slug method not found in state.rs")
    check_in(
        "sanitize_scene_slug",
        body,
        "SP-F06: `ImmersiveFeedItem::stage_slug()` must normalize via `sanitize_scene_slug`",
    )


def t1_f06_04_active_first_bandwidth_gating(ctx: RunContext) -> None:
    ws_joined = _desktop_scenes_joined(ctx)
    body = extract_fn_body(ws_joined, "schedule_background_cloud_prefetches")
    check(body is not None, "SP-F06: schedule_background_cloud_prefetches not found in desktop scenes")
    check_regex(
        r"downloading_plugin_ids\.contains\s*\(|is_fapp_ready_for_loopback\s*\(|active_slide_downloading|active_needs_download|active_is_downloading|active_hydrating",
        body,
        "SP-F06: schedule_background_cloud_prefetches must pause background ZIPs while active slide N is downloading",
    )


def t1_f06_05_bounded_single_entry_cover_extraction(ctx: RunContext) -> None:
    src = _apps_harness_joined(ctx) + "\n" + _harness_joined(ctx) + "\n" + _desktop_scenes_joined(ctx)
    check_regex(
        r"extract_fapp_cover_fast|extract_verified_fapp_cover_fast|extract_fapp_cover_only|extract_single_entry_cover|extract_fapp_cover_bytes",
        src,
        "SP-F06: missing fast bounded single-entry cover extractor avoiding full SAST unpack",
    )


# ---------------------------------------------------------------------------
# SP-F07: Native Hardware Scroll Physics & Zero-Double-Jump Gestures
# ---------------------------------------------------------------------------


def t1_f07_01_macos_native_scroll_wheel_override(ctx: RunContext) -> None:
    wk = ctx.read_repo_file("crates/gpui_telegram_desktop/src/components/bots/macos_wkwebview.rs")
    check_in("scrollWheel:", wk, "SP-F07: GPUIWKWebView must override `scrollWheel:`")
    check_regex(
        r"momentumPhase",
        wk,
        "SP-F07: GPUIWKWebView::scrollWheel: must inspect hardware `NSEvent.momentumPhase`",
    )


def t1_f07_02_browse_vs_explore_game_scroll_gating(ctx: RunContext) -> None:
    wk = ctx.read_repo_file("crates/gpui_telegram_desktop/src/components/bots/macos_wkwebview.rs")
    m = re.search(r"sel!\s*\(\s*scrollWheel:\s*\)\s*,\s*([A-Za-z0-9_]+)", wk)
    check(m is not None, "SP-F07: GPUIWKWebView must register a `scrollWheel:` selector handler")
    handler_body = extract_fn_body(wk, m.group(1))
    check(
        handler_body is not None,
        f"SP-F07: registered scrollWheel: handler `{m.group(1)}` body not found",
    )
    check_regex(
        r"browse|explore|game|intercept|passthrough|interactive|scroll_owner|swipe_scroll",
        handler_body,
        "SP-F07: GPUIWKWebView::scrollWheel: must gate interception on Browse vs Explore/Game mode",
        flags=re.I,
    )
    check_regex(
        r"\bsuper\b|msg_send!.*scrollWheel",
        handler_body,
        "SP-F07: GPUIWKWebView::scrollWheel: must forward to super WKWebView when not intercepting",
    )


def t1_f07_03_finger_drag_and_velocity_spring_handoff(ctx: RunContext) -> None:
    deck_m = ctx.read_repo_file("crates/gpui_telegram_desktop/native/macos_scene_deck.m")
    body = extract_fn_body(deck_m, "fabushi_make_swipe_spring", lang="objc")
    check(body is not None, "SP-F07: fabushi_make_swipe_spring not found in macos_scene_deck.m")
    code = strip_c_comments(body)
    check(
        not re.search(r"\binitialVelocity\s*=\s*0(?:\.0+)?f?\s*;", code),
        "SP-F07: fabushi_make_swipe_spring still hardcodes `initialVelocity = 0.0;`",
    )
    check_regex(
        r"\binitialVelocity\s*=[ \t]*(?!0(?:\.0+)?f?\s*;)[^\s;]+",
        code,
        "SP-F07: macos_scene_deck.m CASpringAnimation must seed initialVelocity from gesture velocity",
    )


def t1_f07_04_cef_swipe_browse_passthrough(ctx: RunContext) -> None:
    surf = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/browser/engine_surface.rs")
    check_in(
        "swipe_browse_passthrough",
        surf,
        "SP-F07: CefEngineSurface must expose `swipe_browse_passthrough` removing 5-hop wheel->CEF->HTTP stall",
    )


def t1_f07_05_momentum_tail_double_jump_blocked(ctx: RunContext) -> None:
    wk = ctx.read_repo_file("crates/gpui_telegram_desktop/src/components/bots/macos_wkwebview.rs")
    ws = _desktop_scenes_joined(ctx)
    check_regex(
        r"momentumPhase",
        wk,
        "SP-F07: macOS native scroll must filter momentumPhase tails",
    )
    check_regex(
        r"setSwipeLockUntil|setHostScrollOwnership",
        ws + "\n" + _harness_joined(ctx),
        "SP-F07: swipe lock / host scroll ownership must prevent momentum-tail double-jumps",
    )


# ---------------------------------------------------------------------------
# SP-F08: Zero-Main-Thread-Stall, Dirty-Checked MacSceneDeck & Animation-Only Swipe Window
# ---------------------------------------------------------------------------


def t1_f08_01_off_thread_cached_cgimage_in_deck(ctx: RunContext) -> None:
    deck_m = ctx.read_repo_file("crates/gpui_telegram_desktop/native/macos_scene_deck.m")
    check_regex(
        r"NSCache|posterImageCache|cgimage_cache|dispatch_async\s*\(\s*dispatch_get_global_queue",
        deck_m,
        "SP-F08: macos_scene_deck.m must cache/pre-decode CGImageRef off main thread",
    )


def t1_f08_02_dirty_check_in_set_slot_presentation(ctx: RunContext) -> None:
    wk = ctx.read_repo_file("crates/gpui_telegram_desktop/src/components/bots/macos_wkwebview.rs")
    body = extract_fn_body(wk, "set_slot_presentation")
    check(body is not None, "SP-F08: MacSceneDeck::set_slot_presentation not found")
    check_regex(
        r"last_scene_presentation|last_deck_role",
        body,
        "SP-F08: MacSceneDeck::set_slot_presentation must perform O(1) dirty check before FFI/CATransaction",
    )


def t1_f08_03_cached_media_suspended_replaces_force_storm(ctx: RunContext) -> None:
    wk = ctx.read_repo_file("crates/gpui_telegram_desktop/src/components/bots/macos_wkwebview.rs")
    body = extract_fn_body(wk, "sync_rust_state_for_deck_role")
    check(body is not None, "SP-F08: sync_rust_state_for_deck_role not found")
    code = strip_rust_comments(body)
    check_not_in(
        "force_set_media_suspended",
        code,
        "SP-F08: sync_rust_state_for_deck_role must use cached set_media_suspended instead of unconditional force_set_media_suspended",
    )
    check_in(
        "set_media_suspended",
        code,
        "SP-F08: sync_rust_state_for_deck_role must call cached set_media_suspended",
    )


def t1_f08_04_true_caspring_settling_duration(ctx: RunContext) -> None:
    deck_m = ctx.read_repo_file("crates/gpui_telegram_desktop/native/macos_scene_deck.m")
    check_in(
        "settlingDuration",
        deck_m,
        "SP-F08: macos_scene_deck.m CASpringAnimation must use true `settlingDuration` instead of 195ms clip",
    )


def t1_f08_05_animation_only_window_and_rapid_debounce(ctx: RunContext) -> None:
    ws = _desktop_scenes_joined(ctx)
    check_regex(
        r"pending_settle_resume|deferred_(?:swipe_)?resume|swipe_settle_resume|animation_only|resume_after_settle|on_swipe_settle|settle_resume",
        ws,
        "SP-F08: workspace must defer resumeView()/#play/cold nav until swipe spring settles (animation-only window)",
    )
    check_regex(
        r"rapid_swipe_debounce|cold_nav_debounce|swipe_debounce|swipe_nav_debounce|pending_cold_nav|debounce_cold_nav",
        ws,
        "SP-F08: workspace must debounce cold navigation during rapid TikTok-style swiping",
    )


# ---------------------------------------------------------------------------
# SP-F09: Shared Loopback WKWebsiteDataStore & Contention-Free 1-Deep Prewarm
# ---------------------------------------------------------------------------


def t1_f09_01_shared_persistent_loopback_datastore(ctx: RunContext) -> None:
    wk = ctx.read_repo_file("crates/gpui_telegram_desktop/src/components/bots/macos_wkwebview.rs")
    ws = _desktop_scenes_joined(ctx)
    check_in("hosted_web_isolated", wk, "SP-F09: third-party hosted_web_isolated isolation MUST remain intact")
    check_regex(
        r"scene_loopback_pooled|scene_loopback_shared|shared_loopback_(?:data_)?store",
        ws,
        "SP-F09: desktop scenes workspace must wire loopback .fapp slots onto ONE shared persistent WKWebsiteDataStore",
    )
    check(
        re.search(r"^[ \t]*(?!//)[^\n]*scene_slot_isolated\s*\(", ws, re.M) is None,
        "SP-F09: workspace must stop fragmenting loopback slots across 4 scene_slot_isolated data stores",
    )


def t1_f09_02_one_deep_stable_fps_gated_prewarm(ctx: RunContext) -> None:
    pool_rs = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/scenes/pool.rs")
    m_delay = re.search(
        r"pub\s+const\s+(?:PREWARM_STABILIZE(?:_DELAY)?_MS|PREWARM_STABLE_DELAY_MS)\s*:\s*u(?:64|32|size)\s*=\s*([0-9_]+)\s*;",
        pool_rs,
    )
    check(
        m_delay is not None and int(m_delay.group(1).replace("_", "")) >= 1200,
        f"SP-F09: live WebGL prewarm stabilization constant in pool.rs must be >= 1200ms (got {m_delay.group(1) if m_delay else None})",
    )
    m_fps = re.search(
        r"pub\s+const\s+PREWARM_(?:FPS_HEALTH_THRESHOLD|MIN_ACTIVE_FPS)\s*:\s*(?:u32|u64|f32|f64|usize)\s*=\s*([0-9_]+(?:\.[0-9]+)?)\s*;",
        pool_rs,
    )
    check(
        m_fps is not None and float(m_fps.group(1).replace("_", "")) >= 30.0,
        f"SP-F09: live WebGL prewarm FPS health threshold in pool.rs must be >= 30 FPS (got {m_fps.group(1) if m_fps else None})",
    )
    elig_body = extract_fn_body(pool_rs, "is_fps_gated_prewarm_eligible")
    check(elig_body is not None, "SP-F09: is_fps_gated_prewarm_eligible not found in pool.rs")
    elig_code = strip_rust_comments(elig_body)
    check_not_in(
        "let _ = live_fps;",
        elig_code,
        "SP-F09: is_fps_gated_prewarm_eligible must enforce live_fps health gate instead of discarding `live_fps`",
    )
    check_regex(
        r"\bPREWARM_(?:FPS_HEALTH_THRESHOLD|MIN_ACTIVE_FPS)\b|>=\s*(?:3[0-9]|[4-9]\d|\d{3,})(?:\.\d+)?",
        elig_code,
        "SP-F09: is_fps_gated_prewarm_eligible must compare live_fps against PREWARM_FPS_HEALTH_THRESHOLD (>= 30 FPS)",
    )


def t1_f09_03_warm_iosurface_resident_behind_active(ctx: RunContext) -> None:
    deck_m = ctx.read_repo_file("crates/gpui_telegram_desktop/native/macos_scene_deck.m")
    check_regex(
        r"kFabushiSlot(?:Warm|Occluded|Standby|Ready|Resident)\w*",
        deck_m,
        "SP-F09: macos_scene_deck.m must define a resident warm/standby slot role (`hidden = NO` behind active)",
    )
    ws = _desktop_scenes_joined(ctx)
    check_regex(
        r"(?:Warm(?:Standby|Resident|Ready|Behind)|Occluded(?:Ready|Warm)|Standby|ReadyBehind|keep_warm_resident)\b",
        ws,
        "SP-F09: workspace must keep warm N+dir slot resident behind active rather than evicting IOSurface to Parked",
    )


def t1_f09_04_background_prewarm_error_and_6s_timeout_recovery(ctx: RunContext) -> None:
    ws = _desktop_scenes_joined(ctx)
    check_regex(
        r"PREWARM_TIMEOUT|prewarm_timeout|from_millis\s*\(\s*6_?000\s*\)|from_secs\s*\(\s*6\s*\)|6_000\b",
        ws,
        "SP-F09: missing 6s background prewarm deadlock watchdog timeout",
    )
    check_regex(
        r"background[\w_]*prewarm[\w_]*(?:error|fail|timeout)|prewarm_(?:failed|error|timeout|watchdog)|mark_prewarm_failed|clear_background_prewarm|abort_background_prewarm|recover_prewarm",
        ws,
        "SP-F09: background prewarm Error events must recover & release prewarm lock",
    )


def t1_f09_05_no_release_webgl_on_recycle_and_deferred_poster_capture(ctx: RunContext) -> None:
    ws = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/scenes/workspace.rs")
    park_body = extract_fn_body(ws, "park_and_release_recycled_slot")
    check(park_body is not None, "SP-F09: park_and_release_recycled_slot not found")
    check_not_in(
        "SCENE_RELEASE_WEBGL_JS",
        strip_rust_comments(park_body),
        "SP-F09: park_and_release_recycled_slot must NOT evaluate SCENE_RELEASE_WEBGL_JS on recycle",
    )
    poster_body = extract_fn_body(ws, "schedule_first_frame_poster_capture")
    check(poster_body is not None, "SP-F09: schedule_first_frame_poster_capture not found")
    check_not_in(
        "from_millis(400)",
        strip_rust_comments(poster_body),
        "SP-F09: poster capture must be deferred off the 400ms prewarm window (>= 1500ms)",
    )


# ---------------------------------------------------------------------------
# SP-F10: Linux/Windows CEF Tab Recycler Pool & Vsync Swipe Compositor
# ---------------------------------------------------------------------------


def t1_f10_01_cef_pool_recycles_tabs_no_close_churn(ctx: RunContext) -> None:
    ws = _desktop_scenes_joined(ctx)
    check_regex(
        r"cef_pool\.recycle_outside|cef_pool\.take_recycled_handle",
        ws,
        "SP-F10: CEF pool must use `recycle_outside` + `take_recycled_handle` + `navigate` (0 tab close/reopen churn)",
    )


def t1_f10_02_set_tab_id_equality_guard_before_resize(ctx: RunContext) -> None:
    surf = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/browser/engine_surface.rs")
    body = extract_fn_body(surf, "set_tab_id")
    check(body is not None, "SP-F10: CefEngineSurface::set_tab_id not found")
    check_regex(
        r"last_sent_viewport\s*[!=]=|last_sent_resize|last_resize_size|tab_viewport|viewport_matches|skip_proactive_resize|needs_resize|prev_viewport|known_viewport",
        body,
        "SP-F10: set_tab_id must guard against redundant `resize_from_ui` IPCs when viewport already matches",
    )


def t1_f10_03_set_palette_equality_guard_before_color_scheme(ctx: RunContext) -> None:
    surf = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/browser/engine_surface.rs")
    body = extract_fn_body(surf, "set_palette")
    check(body is not None, "SP-F10: CefEngineSurface::set_palette not found")
    check_regex(
        r"if\s+[\s\S]{0,120}(?:palette|is_dark|color_scheme|dark|language_id)[\s\S]{0,80}(?:==|!=)|last_color_scheme|last_is_dark|color_scheme_changed",
        body,
        "SP-F10: set_palette must guard against redundant `set_color_scheme` IPCs & extra cx.notify()",
    )


def t1_f10_04_vsync_raf_replaces_8ms_gpui_spring_timer(ctx: RunContext) -> None:
    ws = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/scenes/workspace.rs")
    body = extract_fn_body(ws, "begin_swipe_spring_transition")
    check(body is not None, "SP-F10: begin_swipe_spring_transition not found")
    check_in(
        "request_animation_frame",
        body + "\n" + _desktop_scenes_joined(ctx),
        "SP-F10: non-macOS swipe transition must use display-vsync `request_animation_frame`",
    )
    check_not_in(
        "SWIPE_TRANSITION_FRAME_MS",
        strip_rust_comments(body),
        "SP-F10: begin_swipe_spring_transition must NOT run an 8ms SWIPE_TRANSITION_FRAME_MS timer loop",
    )


def t1_f10_05_fworld_vsync_frame_pacing(ctx: RunContext) -> None:
    ws_joined = _desktop_scenes_joined(ctx)
    check_regex(
        r"request_animation_frame",
        ws_joined,
        "SP-F10: `.fworld` / swipe compositor must replace fixed 8ms timer with display-vsync `request_animation_frame`",
    )
    body = extract_fn_body(ws_joined, "ensure_fworld_loop_running")
    if body is not None:
        code = strip_rust_comments(body)
        check_not_in(
            ".timer(",
            code,
            "SP-F10: ensure_fworld_loop_running must NOT run a fixed software `.timer(...)` loop",
        )
        check(
            not re.search(
                r'target_frame_ms\s*:\s*u64\s*=\s*if\s+cfg!\(target_os\s*=\s*"macos"\)\s*\{\s*8\s*\}',
                code,
            ),
            "SP-F10: ensure_fworld_loop_running must NOT hardcode 8ms software frame interval",
        )


# ---------------------------------------------------------------------------
# SP-F11: ETag Catalog Sync, Coalesced Startup, Cover Deduplication & CodeScene Prefetch
# ---------------------------------------------------------------------------


def t1_f11_01_etag_catalog_sync_wired(ctx: RunContext) -> None:
    ss = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/app_shell/shell_scenes.rs")
    check_in(
        "list_fapp_catalog_if_modified",
        ss,
        "SP-F11: shell_scenes.rs must call `list_fapp_catalog_if_modified(..., Some(etag))` for 304 Not Modified",
    )


def t1_f11_02_coalesced_startup_feed_rebuilds(ctx: RunContext) -> None:
    ss = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/app_shell/shell_scenes.rs")
    check_regex(
        r"catalog_etag|last_feed_fingerprint|coalesce|snapshot_hash|feed_revision",
        ss,
        "SP-F11: shell_scenes.rs must coalesce redundant startup feed snapshot rebuilds",
    )


def t1_f11_03_macos_skips_cpu_rgba_cover_decode(ctx: RunContext) -> None:
    ss = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/app_shell/shell_scenes.rs")
    body = extract_fn_body(ss, "fetch_plugin_cover_from_server")
    check(body is not None, "SP-F11: fetch_plugin_cover_from_server not found")
    check_in(
        'not(target_os = "macos")',
        body,
        "SP-F11: fetch_plugin_cover_from_server must gate CPU RGBA cover decoding behind `#[cfg(not(target_os = \"macos\"))]`",
    )
    check_regex(
        r'not\s*\(\s*target_os\s*=\s*"macos"\s*\)[\s\S]{0,500}decode_image_bytes_to_render_image',
        body,
        "SP-F11: decode_image_bytes_to_render_image must be gated under `not(target_os = \"macos\")`",
    )


def t1_f11_04_unified_cover_cache_deduplication(ctx: RunContext) -> None:
    ws = _desktop_scenes_joined(ctx)
    # Check duplicate raw cover caches were unified / deduplicated via ScenePosterCache
    dup_caches = [
        name
        for name in ("cover_raw_bytes_cache", "plugin_cover_bytes")
        if re.search(rf"\b{name}\s*:", ws)
    ]
    check(
        len(dup_caches) <= 1,
        f"SP-F11: duplicate in-memory raw cover caches still present ({dup_caches}); unify into ScenePosterCache",
    )


def t1_f11_05_codescene_prefetch_and_reduced_telemetry_notify(ctx: RunContext) -> None:
    ss = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/app_shell/shell_scenes.rs")
    ws = _desktop_scenes_joined(ctx)
    check_regex(
        r"prefetch_(?:next_)?code_scene|code_scene_(?:etag|prefetch)|scenes_bundle_etag|code_scene_cache_etag|prefetch_code_bundle|next_code_scene_prefetch",
        ss + "\n" + ws,
        "SP-F11: missing CodeScene N+1 prefetch + ETag caching",
    )


# ---------------------------------------------------------------------------
# SP-F12: Fleet-Wide .fapp Bundle Performance Overhaul & Re-Signing
# ---------------------------------------------------------------------------


def t1_f12_01_dpr_bypassing_bundles_remediated(ctx: RunContext) -> None:
    fleet = get_fleet_summary(ctx, verify_node=False)
    check_eq(fleet["package_count"], 106, "SP-F12: expected 106 catalog .fapp packages")
    bypass = [slug for slug, info in fleet["by_slug"].items() if not info["has_dpr_ref"]]
    check(
        len(bypass) <= 10,
        f"SP-F12: {len(bypass)}/106 .fapp bundles still bypass window.devicePixelRatio (target <= 10, was 48); sample={bypass[:8]}",
    )


def t1_f12_02_top_heavy_worlds_balanced_feed_defaults(ctx: RunContext) -> None:
    fleet = get_fleet_summary(ctx, verify_node=False)
    # Empirically verified balanced feed default checks across top 4 heavy worlds (zero Canvas2D/mediump false hits)
    issues: list[str] = []
    dfc = "\n".join(fleet["by_slug"]["dark-fantasy-castle"]["code_texts"].values())
    if re.search(
        r"QUALITY\[[^\]]+\]\s*\|\|\s*QUALITY\.(?:high|ultra)\b|currentQuality\s*=\s*['\"](?:high|ultra)['\"]",
        dfc,
    ):
        issues.append("dark-fantasy-castle still defaults to QUALITY.high")
    pr = "\n".join(fleet["by_slug"]["prismhold-realms"]["code_texts"].values())
    if re.search(
        r"DEFAULT_SETTINGS\s*=\s*\{[^}]*\bquality\s*:\s*['\"](?:high|ultra)['\"]|PRESETS\[[^\]]+\]\s*\|\|\s*PRESETS\.(?:high|ultra)\b",
        pr,
    ):
        issues.append("prismhold-realms still defaults to quality='high'/PRESETS.high")
    ps = "\n".join(fleet["by_slug"]["photoreal-ship"]["code_texts"].values())
    if re.search(
        r"this\.quality\s*=[^;\n]*:\s*['\"](?:high|ultra)['\"]|new\s+SkySystem\s*\(\s*QUALITY\.(?:high|ultra)\s*\)",
        ps,
    ):
        issues.append("photoreal-ship still defaults to high quality/SkySystem(QUALITY.high)")
    gs = "\n".join(fleet["by_slug"]["galaxy-space-shooter-swarm"]["code_texts"].values())
    if re.search(
        r"this\.quality\s*=\s*['\"](?:high|ultra)['\"]|setQuality\s*\(\s*t\.quality\s*\|\|\s*['\"](?:high|ultra)['\"]\s*\)",
        gs,
    ):
        issues.append("galaxy-space-shooter-swarm still defaults to quality='high'")
    check(not issues, f"SP-F12: top heavy worlds lack balanced feed defaults: {issues}")


def t1_f12_03_inline_threejs_externalized_to_vendor(ctx: RunContext) -> None:
    fleet = get_fleet_summary(ctx, verify_node=False)
    for slug in ("galaxy-space-shooter-swarm", "light-park-minimax"):
        info = fleet["by_slug"][slug]
        check(
            info["uses_vendor_three"] and info["inline_three_bytes"] == 0,
            f"SP-F12: {slug} must externalize inline Three.js to /vendor/three@0.180.0/ "
            f"(uses_vendor={info['uses_vendor_three']}, inline_bytes={info['inline_three_bytes']})",
        )


def t1_f12_04_world_slices_gemini_and_sync_compile_remediation(ctx: RunContext) -> None:
    fleet = get_fleet_summary(ctx, verify_node=False)
    for slug in ("prismhold-realms", "galaxy-space-shooter-swarm", "time-slices-xl"):
        info = fleet["by_slug"][slug]
        check(
            info["sync_compiles"] <= 1,
            f"SP-F12: {slug} still has {info['sync_compiles']} synchronous `.compile()` calls (target <= 1)",
        )
    gem = "\n".join(fleet["by_slug"]["world-slices-xl-gemini"]["code_texts"].values())
    cast_shadow_count = len(re.findall(r"\.castShadow\s*=\s*true\b", gem))
    has_shadow_throttle = bool(re.search(r"shadowMap\.autoUpdate\s*=\s*false|shadowMap\.needsUpdate", gem))
    check(
        has_shadow_throttle or cast_shadow_count <= 40,
        f"SP-F12: world-slices-xl-gemini still has {cast_shadow_count} `.castShadow = true` objects without shadowMap.autoUpdate throttling (target <= 40 or throttled)",
    )


def t1_f12_05_fleet_106_ed25519_sha256_sast_pass(ctx: RunContext) -> None:
    fleet = get_fleet_summary(ctx, verify_node=False)
    check_eq(fleet["package_count"], 106, "SP-F12: expected 106 packages in catalog.json")
    check(
        len(fleet["errors"]) == 0,
        f"SP-F12: .fapp cryptographic/SAST verification failed on {len(fleet['errors'])} bundle(s): {fleet['errors'][:5]}",
    )


# ---------------------------------------------------------------------------
# SP-F13: Untouched BEFORE Baseline + 5-Layer Benchmark & 4-Tier E2E Suite
# ---------------------------------------------------------------------------


def t1_f13_01_before_baseline_schema_and_20_slugs(ctx: RunContext) -> None:
    before = ctx.load_before_json()
    errs = validate_baseline_json(before, "baseline_before_v2685")
    check(not errs, f"SP-F13: BEFORE baseline schema errors: {errs}")
    check_eq(before.get("version"), "2.68.5", "SP-F13: BEFORE baseline must come from untouched v2.68.5")
    check_eq(before.get("device_scale_factor"), 2, "SP-F13: BEFORE baseline must use Retina DPR=2")


def t1_f13_02_before_baseline_sha256_immutable_match(ctx: RunContext) -> None:
    p_sha = sha256_file(BASELINE_BEFORE_PATH)
    b_sha = sha256_file(BASELINE_BACKUP_PATH)
    check_eq(p_sha, EXPECTED_BEFORE_SHA256, "SP-F13: primary baseline_before_v2685.json sha256 mismatch")
    check_eq(b_sha, EXPECTED_BEFORE_SHA256, "SP-F13: backup baseline_before.json sha256 mismatch")


def t1_f13_03_bench_script_oom_hang_hardening(ctx: RunContext) -> None:
    src = ctx.read_repo_file("scripts/bench_swipe_scenes_e2e.py")
    for marker in (
        "--disable-dev-shm-usage",
        "--max-old-space-size=768",
        "--num-raster-threads=1",
        "start_new_session=True",
        "killpg",
        "os.replace",
        "server.stderr.log",
        "lingering_chrome",
    ):
        check_in(marker, src, f"SP-F13: bench_swipe_scenes_e2e.py missing OOM/hang marker `{marker}`")


def t1_f13_04_bench_server_aot_idle_and_workers(ctx: RunContext) -> None:
    src = ctx.read_repo_file("tests/e2e_swipe_perf/scene_bench_server.rs")
    check_in("wait_for_aot_idle", src, "SP-F13: scene_bench_server.rs must await wait_for_aot_idle()")
    check_in("worker_threads(2)", src, "SP-F13: scene_bench_server.rs must cap Tokio worker_threads(2)")


def t1_f13_05_append_only_docs_published(ctx: RunContext) -> None:
    ok, detail = check_git_append_only(("TEST_INFRA.md", "TEST_READY.md"), ctx.repo_root)
    check(ok, f"SP-F13: {detail}")
    infra = ctx.read_repo_file("TEST_INFRA.md")
    ready = ctx.read_repo_file("TEST_READY.md")
    check_in("b0eb3db6d0a84cb3559145a767c6a1c0f6f8568e29bc4be64b05b912f7e17e46", infra, "SP-F13: TEST_INFRA.md missing BEFORE sha256")
    check_in("SWIPE_PERF_E2E: READY", ready, "SP-F13: TEST_READY.md missing SWIPE_PERF_E2E: READY banner")


# ---------------------------------------------------------------------------
# SP-F14: 100% E2E Tiers 1-4 Pass & Before-vs-After Empirical Speedup Proof
# ---------------------------------------------------------------------------


def t1_f14_01_harness_scenes_cargo_suite_green(ctx: RunContext) -> None:
    rc, out, err = run_cargo_serialized(
        ctx, ["test", "--offline", "-p", "fabushi_harness", "--lib", "--", "scenes::", "--test-threads=2"]
    )
    check_eq(rc, 0, f"SP-F14: fabushi_harness scenes:: failed:\n{out[-800:]}\n{err[-800:]}")


def t1_f14_02_desktop_scenes_tests_green(ctx: RunContext) -> None:
    rc, out, err = run_cargo_serialized(
        ctx,
        ["test", "--offline", "-p", "gpui_telegram_desktop", "--test", "fabushi_scenes_desktop_tests", "--", "--test-threads=1"],
    )
    check_eq(rc, 0, f"SP-F14: fabushi_scenes_desktop_tests failed:\n{out[-800:]}\n{err[-800:]}")


def t1_f14_03_desktop_scenes_perf_tests_green(ctx: RunContext) -> None:
    perf_test = ctx.repo_root / "crates" / "gpui_telegram_desktop" / "tests" / "fabushi_scenes_perf_tests.rs"
    check(perf_test.exists(), "SP-F14: missing crates/gpui_telegram_desktop/tests/fabushi_scenes_perf_tests.rs")
    rc, out, err = run_cargo_serialized(
        ctx,
        ["test", "--offline", "-p", "gpui_telegram_desktop", "--test", "fabushi_scenes_perf_tests", "--", "--test-threads=1"],
    )
    check_eq(rc, 0, f"SP-F14: fabushi_scenes_perf_tests failed:\n{out[-800:]}\n{err[-800:]}")


def t1_f14_04_server_scenes_routes_tests_green(ctx: RunContext) -> None:
    rc, out, err = run_cargo_serialized(
        ctx,
        ["test", "--offline", "-p", "gpui_telegram_server", "--test", "fabushi_scenes_routes_tests", "--", "--test-threads=2"],
    )
    check_eq(rc, 0, f"SP-F14: fabushi_scenes_routes_tests failed:\n{out[-800:]}\n{err[-800:]}")


def t1_f14_05_before_vs_after_speedup_gate_pass(ctx: RunContext) -> None:
    before = ctx.load_before_json()
    after = ctx.load_after_json()
    rep = compare_before_after(before, after)
    check(rep["ok"], f"SP-F14: Before-vs-After empirical gate failed: {rep['failures']}")


# ---------------------------------------------------------------------------
# SP-F15: Tier 5 Adversarial Hardening, Guardrails & Whole-Project Audit
# ---------------------------------------------------------------------------


def t1_f15_01_opencode_guardrails_pass(ctx: RunContext) -> None:
    rc, out, err = run_python_script(ctx, "scripts/check_opencode_guardrails.py")
    check_eq(rc, 0, f"SP-F15: check_opencode_guardrails.py failed:\n{out}\n{err}")


def t1_f15_02_fabushi_harness_guardrails_pass(ctx: RunContext) -> None:
    rc, out, err = run_python_script(ctx, "scripts/check_fabushi_harness_guardrails.py")
    check_eq(rc, 0, f"SP-F15: check_fabushi_harness_guardrails.py failed:\n{out}\n{err}")


def t1_f15_03_ledger_closure_gates_1_to_6_6_and_cap_pass(ctx: RunContext) -> None:
    rc, out, err = run_python_script(
        ctx, "scripts/verify_ledger_closure.py", ["--ci-without-upstream", "--skip-cargo"], timeout=360
    )
    ok, detail = parse_ledger_closure_output(
        rc,
        out,
        err,
        expected_linux_dist_violations=expected_linux_dist_ledger_violations(ctx.repo_root),
    )
    check(ok, f"SP-F15: {detail}")


def t1_f15_04_zero_allow_dead_code_or_prod_simulate(ctx: RunContext) -> None:
    v_harness = check_h1_r1_dir(ctx.repo_root / "crates" / "fabushi_harness" / "src", max_lines=800, check_simulate=True)
    check(not v_harness, f"SP-F15: H1/H2/R1 violations in fabushi_harness: {v_harness[:5]}")
    v_desk = check_h1_r1_dir(
        ctx.repo_root / "crates" / "gpui_telegram_desktop" / "src" / "views" / "scenes",
        max_lines=100_000,
        check_simulate=True,
    )
    check(not v_desk, f"SP-F15: R1/H2 violations in desktop views/scenes: {v_desk[:5]}")


def t1_f15_05_macos_objc_arc_and_rustfmt_ast_valid(ctx: RunContext) -> None:
    deck_m = ctx.read_repo_file("crates/gpui_telegram_desktop/native/macos_scene_deck.m")
    arc_issues = check_objc_arc_selectors(deck_m)
    check(not arc_issues, f"SP-F15: macos_scene_deck.m ARC/MetalFX issues: {arc_issues}")
    for rel in (
        "crates/gpui_telegram_desktop/src/components/bots/macos_wkwebview.rs",
        "crates/gpui_telegram_desktop/src/views/scenes/workspace.rs",
    ):
        proc = subprocess.run(
            ["rustfmt", "--edition", "2024", "--emit", "stdout", str(ctx.repo_root / rel)],
            capture_output=True,
            text=True,
            timeout=30,
        )
        check_eq(proc.returncode, 0, f"SP-F15: rustfmt AST parse failed for {rel}: {proc.stderr[:400]}")


# ---------------------------------------------------------------------------
# SP-F16: Lockstep Version Bump (v2.69.0) & Untouched CEF_PATHS
# ---------------------------------------------------------------------------


def t1_f16_01_cargo_toml_version_2_69_0(ctx: RunContext) -> None:
    cargo = ctx.read_repo_file("Cargo.toml")
    check_eq(read_workspace_version(cargo), "2.69.0", "SP-F16: Cargo.toml workspace version must be 2.69.0")


def t1_f16_02_cargo_lock_lockstep_2_69_0(ctx: RunContext) -> None:
    lock = ctx.read_repo_file("Cargo.lock")
    for pkg in ("fabushi_harness", "gpui_telegram_desktop", "gpui_telegram_server"):
        m = re.search(rf'name\s*=\s*"{pkg}"\s*\nversion\s*=\s*"([^"]+)"', lock)
        check(m is not None, f"SP-F16: package `{pkg}` missing from Cargo.lock")
        check_eq(m.group(1), "2.69.0", f"SP-F16: Cargo.lock version for `{pkg}` must be 2.69.0")


def t1_f16_03_installers_lockstep_2_69_0(ctx: RunContext) -> None:
    swift = ctx.read_repo_file("scripts/macos/FabushiInstaller.swift")
    dmg = ctx.read_repo_file("scripts/macos/generate_dmg_background.py")
    iss = ctx.read_repo_file("scripts/windows/FabushiSetup.iss")
    check_in('"2.69.0"', swift, "SP-F16: FabushiInstaller.swift must carry 2.69.0")
    check_in('version: str = "2.69.0"', dmg, "SP-F16: generate_dmg_background.py must carry 2.69.0")
    check_in('#define AppVersion "2.69.0"', iss, "SP-F16: FabushiSetup.iss must carry 2.69.0")


def t1_f16_04_whats_new_bilingual_brand_clean_2_69_0(ctx: RunContext) -> None:
    entries = json.loads(
        ctx.read_repo_file("crates/gpui_telegram_desktop/assets/whats_new_releases.json")
    )
    check(isinstance(entries, list) and len(entries) > 0, "SP-F16: whats_new_releases.json empty")
    top = entries[0]
    check_eq(top.get("version"), "2.69.0", "SP-F16: whats_new top entry version must be 2.69.0")
    check_eq(
        top.get("url"),
        "https://github.com/bhrumom/gpui-fabushi/releases/tag/v2.69.0",
        "SP-F16: whats_new top entry release URL mismatch",
    )
    for lang in ("zh", "en"):
        sec = top.get(lang)
        check(isinstance(sec, dict) and sec.get("groups"), f"SP-F16: missing `{lang}` groups in whats_new")
        for g in sec["groups"]:
            check(
                g.get("type") in ("added", "changed", "fixed"),
                f"SP-F16: invalid whats_new group type `{g.get('type')}` (only added/changed/fixed allowed)",
            )
            check(bool(g.get("items")), f"SP-F16: empty items in `{lang}` group")
    serialized = json.dumps(top, ensure_ascii=False)
    for legacy in LEGACY_BRAND_STRINGS:
        check_not_in(legacy, serialized, f"SP-F16: legacy brand `{legacy}` forbidden in whats_new top entry")


def t1_f16_05_cef_paths_untouched_and_browser_policy_standalone(ctx: RunContext) -> None:
    proc = subprocess.run(
        ["git", "diff", "--name-only", "origin/main", "--", *CEF_PATHS],
        cwd=ctx.repo_root,
        capture_output=True,
        text=True,
        timeout=30,
    )
    check_eq(proc.returncode, 0, f"SP-F16: git diff CEF_PATHS failed: {proc.stderr}")
    check_eq(
        proc.stdout.strip(),
        "",
        f"SP-F16: CEF_PATHS must remain untouched to preserve CEF 156 reuse, changed: {proc.stdout.strip()}",
    )
    bp = ctx.read_repo_file("crates/browser-policy/Cargo.toml")
    check_not_in(
        "workspace = true",
        bp,
        "SP-F16: Red Line #6 violated — crates/browser-policy/Cargo.toml must NOT use `{ workspace = true }`",
    )


def build_tier1_tests() -> list[TestCase]:
    return [
        # SP-F01
        TestCase("T1-F01-01", 1, "SP-F01", "DPR bypass closed under Auto heavy profile in Node vm", t1_f01_01_dpr_bypass_closed_auto),
        TestCase("T1-F01-02", 1, "SP-F01", "Canvas/RT resolution budget monotonic across Auto/Turbo/Extreme", t1_f01_02_dpr_budget_tiers_monotonic),
        TestCase("T1-F01-03", 1, "SP-F01", "Pre-draw hysteresis adaptive DRS step-down & >=3s cooldown", t1_f01_03_adaptive_drs_hysteresis_stepdown),
        TestCase("T1-F01-04", 1, "SP-F01", "Zero mid-draw canvas mutation & Governor v4 cache epoch", t1_f01_04_zero_mid_draw_black_flash_mutation),
        TestCase("T1-F01-05", 1, "SP-F01", "Crisp mode zero-overhead GL prototype passthrough", t1_f01_05_crisp_zero_gl_wrapper_passthrough),
        # SP-F02
        TestCase("T1-F02-01", 1, "SP-F02", "optimizeFragmentGlsl caps anti-unroll 0+uZero/uZero/uN0 loops", t1_f02_01_glsl_anti_unroll_uniforms),
        TestCase("T1-F02-02", 1, "SP-F02", "optimizeFragmentGlsl caps symmetric -16..16 & -24..24 convolutions", t1_f02_02_glsl_symmetric_convolution_loops),
        TestCase("T1-F02-03", 1, "SP-F02", "optimizeFragmentGlsl caps 1..<48, spaced syntax & SAMPLES+24", t1_f02_03_glsl_one_based_spaced_and_expr_bounds),
        TestCase("T1-F02-04", 1, "SP-F02", "optimizeFragmentGlsl caps BVH fetch(uNodes) while preserving uLights[]", t1_f02_04_glsl_bvh_traversal_capped_lights_preserved),
        TestCase("T1-F02-05", 1, "SP-F02", "planRtSize clamps 4096x2048 RT & adaptive shadow-pass cadence present", t1_f02_05_oversized_rt_and_shadow_cadence),
        # SP-F03
        TestCase("T1-F03-01", 1, "SP-F03", "Multi-file scene profiler function & <16 KiB trigger threshold", t1_f03_01_multifile_profiler_exists),
        TestCase("T1-F03-02", 1, "SP-F03", "Multi-file .js/.mjs aggregation & package_sha256 caching", t1_f03_02_multifile_js_mjs_aggregation),
        TestCase("T1-F03-03", 1, "SP-F03", "lanternfall multi-file bundle profiled beyond 2KB index.html", t1_f03_03_lanternfall_bundle_profile_target),
        TestCase("T1-F03-04", 1, "SP-F03", "first-light & whopper-ad-recreation multi-file profiling targets", t1_f03_04_first_light_and_whopper_multifile_targets),
        TestCase("T1-F03-05", 1, "SP-F03", "Single-file light 2D scene profiler API & base score non-regression", t1_f03_05_single_file_light_app_non_regression),
        # SP-F04
        TestCase("T1-F04-01", 1, "SP-F04", "RuntimeServerState retains cloned tokio::runtime::Handle", t1_f04_01_runtime_server_retains_tokio_handle),
        TestCase("T1-F04-02", 1, "SP-F04", "Eliminate silent Handle::try_current() no-op in AOT schedulers", t1_f04_02_no_silent_try_current_noop),
        TestCase("T1-F04-03", 1, "SP-F04", "Desktop ScenesWorkspace/shell_scenes wires set_feed_sequence()", t1_f04_03_set_feed_sequence_wired_in_desktop),
        TestCase("T1-F04-04", 1, "SP-F04", "Bidirectional [N-1,N,N+1,N+2] window prewarm wired end-to-end", t1_f04_04_bidirectional_window_prewarm_wired),
        TestCase("T1-F04-05", 1, "SP-F04", "Non-Tokio OS thread AOT pre-prepare regression test present", t1_f04_05_aot_non_tokio_thread_test_present),
        # SP-F05
        TestCase("T1-F05-01", 1, "SP-F05", "MutationObserver + Frame-1 FirstFrameReady without 30ms reflow poll", t1_f05_01_fast_mutation_observer_first_frame_ready),
        TestCase("T1-F05-02", 1, "SP-F05", "clearPreloadFlag() mid-prewarm promotion avoids Frame-1 self-suspend", t1_f05_02_clear_preload_flag_mid_prewarm_promotion),
        TestCase("T1-F05-03", 1, "SP-F05", "setEvicting(true) suppresses false webglcontextlost error", t1_f05_03_set_evicting_suppresses_false_context_lost),
        TestCase("T1-F05-04", 1, "SP-F05", "setHostScrollOwnership(true) disables JS wheel swipe", t1_f05_04_set_host_scroll_ownership_disables_js_wheel),
        TestCase("T1-F05-05", 1, "SP-F05", "setSwipeLockUntil(ms) blocks post-promotion momentum double-jump", t1_f05_05_set_swipe_lock_until_blocks_momentum_double_jump),
        # SP-F06
        TestCase("T1-F06-01", 1, "SP-F06", "Pre-verified (Bytes, verified_sha256) proof propagation in harness", t1_f06_01_single_hash_verified_proof_propagation),
        TestCase("T1-F06-02", 1, "SP-F06", "Per-app expected_sha resolution fixes global archive_fetcher race", t1_f06_02_per_app_expected_sha_fetcher_race_fix),
        TestCase("T1-F06-03", 1, "SP-F06", "ImmersiveFeedItem::stage_slug() normalized via sanitize_scene_slug", t1_f06_03_stage_slug_normalized_with_sanitize),
        TestCase("T1-F06-04", 1, "SP-F06", "Active-first bandwidth gating pauses background ZIPs during active load", t1_f06_04_active_first_bandwidth_gating),
        TestCase("T1-F06-05", 1, "SP-F06", "Bounded single-entry cover extraction avoids full SAST unpack", t1_f06_05_bounded_single_entry_cover_extraction),
        # SP-F07
        TestCase("T1-F07-01", 1, "SP-F07", "macOS GPUIWKWebView::scrollWheel: reads NSEvent.momentumPhase", t1_f07_01_macos_native_scroll_wheel_override),
        TestCase("T1-F07-02", 1, "SP-F07", "Native scrollWheel: gates Browse vs Explore/Game passthrough", t1_f07_02_browse_vs_explore_game_scroll_gating),
        TestCase("T1-F07-03", 1, "SP-F07", "MacSceneDeck velocity-seeded CASpringAnimation handoff", t1_f07_03_finger_drag_and_velocity_spring_handoff),
        TestCase("T1-F07-04", 1, "SP-F07", "CefEngineSurface exposes swipe_browse_passthrough flag", t1_f07_04_cef_swipe_browse_passthrough),
        TestCase("T1-F07-05", 1, "SP-F07", "Momentum-tail double-jump guard wired across host & bridge", t1_f07_05_momentum_tail_double_jump_blocked),
        # SP-F08
        TestCase("T1-F08-01", 1, "SP-F08", "Off-thread pre-decoded CGImageRef cache in macos_scene_deck.m", t1_f08_01_off_thread_cached_cgimage_in_deck),
        TestCase("T1-F08-02", 1, "SP-F08", "O(1) dirty check in MacSceneDeck::set_slot_presentation", t1_f08_02_dirty_check_in_set_slot_presentation),
        TestCase("T1-F08-03", 1, "SP-F08", "Cached set_media_suspended replaces force_set_media_suspended storm", t1_f08_03_cached_media_suspended_replaces_force_storm),
        TestCase("T1-F08-04", 1, "SP-F08", "True CASpringAnimation settlingDuration (no 195ms clip)", t1_f08_04_true_caspring_settling_duration),
        TestCase("T1-F08-05", 1, "SP-F08", "Animation-only swipe window & rapid-swipe cold-nav debounce", t1_f08_05_animation_only_window_and_rapid_debounce),
        # SP-F09
        TestCase("T1-F09-01", 1, "SP-F09", "Shared persistent loopback WKWebsiteDataStore (hosted_web isolated)", t1_f09_01_shared_persistent_loopback_datastore),
        TestCase("T1-F09-02", 1, "SP-F09", "1-deep live prewarm gated by >=1200ms stability & healthy FPS", t1_f09_02_one_deep_stable_fps_gated_prewarm),
        TestCase("T1-F09-03", 1, "SP-F09", "Warm N+dir IOSurface kept resident behind active slide", t1_f09_03_warm_iosurface_resident_behind_active),
        TestCase("T1-F09-04", 1, "SP-F09", "Background prewarm Error & 6s watchdog timeout recovery", t1_f09_04_background_prewarm_error_and_6s_timeout_recovery),
        TestCase("T1-F09-05", 1, "SP-F09", "No SCENE_RELEASE_WEBGL_JS on recycle & deferred poster capture", t1_f09_05_no_release_webgl_on_recycle_and_deferred_poster_capture),
        # SP-F10
        TestCase("T1-F10-01", 1, "SP-F10", "CEF pool uses recycle_outside + take_recycled_handle + navigate", t1_f10_01_cef_pool_recycles_tabs_no_close_churn),
        TestCase("T1-F10-02", 1, "SP-F10", "CefEngineSurface::set_tab_id guards redundant resize_from_ui", t1_f10_02_set_tab_id_equality_guard_before_resize),
        TestCase("T1-F10-03", 1, "SP-F10", "CefEngineSurface::set_palette guards redundant set_color_scheme", t1_f10_03_set_palette_equality_guard_before_color_scheme),
        TestCase("T1-F10-04", 1, "SP-F10", "Display-vsync request_animation_frame replaces 8ms GPUI spring loop", t1_f10_04_vsync_raf_replaces_8ms_gpui_spring_timer),
        TestCase("T1-F10-05", 1, "SP-F10", "Display-vsync request_animation_frame for .fworld loop", t1_f10_05_fworld_vsync_frame_pacing),
        # SP-F11
        TestCase("T1-F11-01", 1, "SP-F11", "list_fapp_catalog_if_modified ETag 304 wired in shell_scenes.rs", t1_f11_01_etag_catalog_sync_wired),
        TestCase("T1-F11-02", 1, "SP-F11", "Coalesced startup feed snapshot rebuilds in shell_scenes.rs", t1_f11_02_coalesced_startup_feed_rebuilds),
        TestCase("T1-F11-03", 1, "SP-F11", "macOS skips CPU RGBA cover decode in fetch_plugin_cover_from_server", t1_f11_03_macos_skips_cpu_rgba_cover_decode),
        TestCase("T1-F11-04", 1, "SP-F11", "Unified ScenePosterCache removes duplicate in-memory cover caches", t1_f11_04_unified_cover_cache_deduplication),
        TestCase("T1-F11-05", 1, "SP-F11", "CodeScene N+1 prefetch + ETag & reduced telemetry cx.notify()", t1_f11_05_codescene_prefetch_and_reduced_telemetry_notify),
        # SP-F12
        TestCase("T1-F12-01", 1, "SP-F12", "48 DPR-bypassing .fapp bundles remediated fleet-wide", t1_f12_01_dpr_bypassing_bundles_remediated),
        TestCase("T1-F12-02", 1, "SP-F12", "Top heavy worlds use balanced feed default quality presets", t1_f12_02_top_heavy_worlds_balanced_feed_defaults),
        TestCase("T1-F12-03", 1, "SP-F12", "galaxy-space-shooter-swarm & light-park-minimax externalize Three.js", t1_f12_03_inline_threejs_externalized_to_vendor),
        TestCase("T1-F12-04", 1, "SP-F12", "world-slices-xl-gemini & top worlds fix sync .compile()/shadows", t1_f12_04_world_slices_gemini_and_sync_compile_remediation),
        TestCase("T1-F12-05", 1, "SP-F12", "106/106 .fapp Ed25519 signature, SHA-256, catalog & SAST pass", t1_f12_05_fleet_106_ed25519_sha256_sast_pass),
        # SP-F13
        TestCase("T1-F13-01", 1, "SP-F13", "BEFORE baseline JSON schema, 20 canonical slugs & DPR=2", t1_f13_01_before_baseline_schema_and_20_slugs),
        TestCase("T1-F13-02", 1, "SP-F13", "BEFORE baseline primary & backup sha256sum immutable identity", t1_f13_02_before_baseline_sha256_immutable_match),
        TestCase("T1-F13-03", 1, "SP-F13", "bench_swipe_scenes_e2e.py OOM/hang subprocess & killpg hardening", t1_f13_03_bench_script_oom_hang_hardening),
        TestCase("T1-F13-04", 1, "SP-F13", "scene_bench_server.rs wait_for_aot_idle() & worker_threads(2)", t1_f13_04_bench_server_aot_idle_and_workers),
        TestCase("T1-F13-05", 1, "SP-F13", "TEST_INFRA.md & TEST_READY.md append-only publication verified", t1_f13_05_append_only_docs_published),
        # SP-F14
        TestCase("T1-F14-01", 1, "SP-F14", "fabushi_harness --lib scenes:: Cargo test suite green", t1_f14_01_harness_scenes_cargo_suite_green, requires_cargo=True),
        TestCase("T1-F14-02", 1, "SP-F14", "gpui_telegram_desktop fabushi_scenes_desktop_tests green", t1_f14_02_desktop_scenes_tests_green, requires_cargo=True),
        TestCase("T1-F14-03", 1, "SP-F14", "gpui_telegram_desktop fabushi_scenes_perf_tests green", t1_f14_03_desktop_scenes_perf_tests_green, requires_cargo=True),
        TestCase("T1-F14-04", 1, "SP-F14", "gpui_telegram_server fabushi_scenes_routes_tests green", t1_f14_04_server_scenes_routes_tests_green, requires_cargo=True),
        TestCase("T1-F14-05", 1, "SP-F14", "Empirical Before-vs-After speedup gate passes on --after-json", t1_f14_05_before_vs_after_speedup_gate_pass, requires_after_json=True),
        # SP-F15
        TestCase("T1-F15-01", 1, "SP-F15", "check_opencode_guardrails.py (R1-R6) passes 6/6", t1_f15_01_opencode_guardrails_pass),
        TestCase("T1-F15-02", 1, "SP-F15", "check_fabushi_harness_guardrails.py (H1-H7) strict PASS", t1_f15_02_fabushi_harness_guardrails_pass),
        TestCase("T1-F15-03", 1, "SP-F15", "verify_ledger_closure.py Gates 1-6.6 & 0 non-dist Gate 6.7", t1_f15_03_ledger_closure_gates_1_to_6_6_and_cap_pass),
        TestCase("T1-F15-04", 1, "SP-F15", "Zero #![allow(dead_code|unused)] & zero prod simulate_*", t1_f15_04_zero_allow_dead_code_or_prod_simulate),
        TestCase("T1-F15-05", 1, "SP-F15", "macOS ObjC ARC selector safety & rustfmt 2024 AST parse", t1_f15_05_macos_objc_arc_and_rustfmt_ast_valid),
        # SP-F16
        TestCase("T1-F16-01", 1, "SP-F16", "Root Cargo.toml [workspace.package].version == 2.69.0", t1_f16_01_cargo_toml_version_2_69_0),
        TestCase("T1-F16-02", 1, "SP-F16", "Cargo.lock workspace crates lockstep at 2.69.0", t1_f16_02_cargo_lock_lockstep_2_69_0),
        TestCase("T1-F16-03", 1, "SP-F16", "macOS/Windows installers lockstep at 2.69.0", t1_f16_03_installers_lockstep_2_69_0),
        TestCase("T1-F16-04", 1, "SP-F16", "whats_new_releases.json top entry 2.69.0 bilingual & brand-clean", t1_f16_04_whats_new_bilingual_brand_clean_2_69_0),
        TestCase("T1-F16-05", 1, "SP-F16", "CEF_PATHS untouched & browser-policy zero workspace inheritance", t1_f16_05_cef_paths_untouched_and_browser_policy_standalone),
    ]
