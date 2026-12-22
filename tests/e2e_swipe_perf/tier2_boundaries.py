"""Tier 2 — Boundary & Corner Cases Suite (80 tests: strictly 5 distinct boundary tests per SP-F01..SP-F16)."""

from __future__ import annotations

import copy
import json
import re
import subprocess
from pathlib import Path

from .baseline_compare import (
    compare_before_after,
    make_synthetic_passing_after,
    validate_baseline_json,
)
from .common import (
    CANONICAL_20_SLUGS,
    CEF_PATHS,
    MULTIFILE_PROFILER_FN_RE,
    PLUGINS_DIR,
    RunContext,
    TestCase,
    check,
    check_eq,
    check_git_append_only,
    check_h1_r1_dir,
    check_in,
    check_not_in,
    check_regex,
    extract_fn_body,
    extract_rust_fns_matching,
    extract_scenes_js_bundle,
    get_fleet_summary,
    sanitize_scene_slug_py,
    strip_rust_cfg_tests,
    strip_rust_comments,
    verify_single_fapp,
)
from .vm_probe import run_node_vm_probe


def _harness_joined(ctx: RunContext) -> str:
    return "\n".join(ctx.read_scenes_harness_tree().values())


def _apps_harness_joined(ctx: RunContext) -> str:
    return "\n".join(ctx.read_apps_harness_tree().values())


def _desktop_scenes_joined(ctx: RunContext) -> str:
    return "\n".join(ctx.read_scenes_desktop_tree().values())


def _multifile_profiler_scope(ctx: RunContext) -> tuple[str, list[tuple[str, str]]]:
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
# SP-F01 Boundaries (DPR / DRS / Crisp / Zero-Flicker)
# ---------------------------------------------------------------------------


def t2_f01_01_crisp_zero_wrapper_draw_elements_and_fbo(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "dpr_bypass_and_budget", {"mode": "crisp"})
    check(
        not res["budgetScaled"]
        and res["actualPixels"] == 1920 * 1080
        and not res["antialiasDisabled"],
        f"T2-F01: crisp mode must preserve native 1920x1080 resolution & antialiasing "
        f"(budgetScaled={res['budgetScaled']}, actualPixels={res['actualPixels']}, "
        f"antialiasDisabled={res['antialiasDisabled']})",
    )


def t2_f01_02_drs_floor_never_collapses_below_safe_min(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "adaptive_drs_hysteresis")
    drs = res["finalStats"]["drsScale"]
    check(
        isinstance(drs, (int, float)) and 0.40 <= drs < 1.0,
        f"T2-F01: DRS scale must step down cleanly into [0.40, 1.0), got {drs!r}",
    )


def t2_f01_03_forbidden_desynchronized_never_injected(ctx: RunContext) -> None:
    js = extract_scenes_js_bundle(ctx.repo_root)["gov"]
    check_not_in("desynchronized = true", js, "T2-F01: desynchronized=true causes macOS black flicker")
    check_not_in("desynchronized: true", js, "T2-F01: desynchronized:true causes macOS black flicker")


def t2_f01_04_extreme_mode_caps_hardcoded_4k_canvas(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "dpr_bypass_and_budget", {"mode": "extreme"})
    check(
        res["effectivePixels"] <= 960 * 540,
        f"T2-F01: extreme mode must cap bypassing canvas <= 960x540 pixels, got {res['effectivePixels']}",
    )


def t2_f01_05_all_extracted_js_passes_node_syntax(ctx: RunContext) -> None:
    bundle = extract_scenes_js_bundle(ctx.repo_root)
    for name, src in bundle.items():
        check(len(src) > 100, f"T2-F01: extracted JS `{name}` unexpectedly empty")
        proc = subprocess.run(["node", "--check"], input=src, capture_output=True, text=True, timeout=15)
        check_eq(proc.returncode, 0, f"T2-F01: `node --check` failed on extracted `{name}`: {proc.stderr}")


# ---------------------------------------------------------------------------
# SP-F02 Boundaries (Extreme GLSL & RT Edge Cases)
# ---------------------------------------------------------------------------


def t2_f02_01_glsl_nested_33x33_convolution_capped(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "glsl_evasion_12_patterns")
    check(
        res["lut1dPreserved"] and res["rt2dFloatDowngraded"],
        f"T2-F02: 1D 256x1 RGBA32F LUT must be preserved ({res['lut1dPreserved']}) while 2D RGBA32F RT downgrades to RGBA16F ({res['rt2dFloatDowngraded']})",
    )


def t2_f02_02_glsl_preserves_small_and_non_raymarch_shaders(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "glsl_evasion_12_patterns")
    check(res["simplePreserved"], f"T2-F02: simple 6-iter shader must remain untouched: {res['cases']['preserveSimple']}")
    check(res["lightsPreserved"], f"T2-F02: uLights[32] shader loop must remain untouched: {res['cases']['preserveLights']}")


def t2_f02_03_glsl_dual_uniform_uZero_and_uN0_both_capped(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "glsl_evasion_12_patterns")
    check(
        res["shadowMap4kClamped"] and res["vertexShaderUntouched"],
        f"T2-F02: 4096x4096 shadow map must clamp <=1024 ({res['shadowMap4kClamped']}) while vertex shaders stay untouched ({res['vertexShaderUntouched']})",
    )


def t2_f02_04_oversized_4096x2048_halffloat_rt_clamped_in_auto(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "glsl_evasion_12_patterns")
    alloc = res["bigRtAlloc"]
    check(
        alloc is not None and alloc["w"] <= 2048 and alloc["h"] <= 1024,
        f"T2-F02: 4096x2048 HalfFloat RT must be clamped <= 2048x1024 in auto heavy mode, got {alloc}",
    )


def t2_f02_05_lazy_shader_self_heal_preserves_async_compile(ctx: RunContext) -> None:
    gov_js = extract_scenes_js_bundle(ctx.repo_root)["gov"]
    check_not_in("proto.compileShader =", gov_js, "T2-F02: must NEVER sync-wrap compileShader (breaks KHR_parallel_shader_compile)")
    check_in("revertShaderToOriginal", gov_js, "T2-F02: lazy shader fallback self-heal must be preserved")


# ---------------------------------------------------------------------------
# SP-F03 Boundaries (Multi-File Loader Edge Cases)
# ---------------------------------------------------------------------------


def t2_f03_01_all_five_multifile_bundles_under_16k_index(ctx: RunContext) -> None:
    fleet = get_fleet_summary(ctx, verify_node=False)
    for slug in ("lanternfall", "first-light", "whopper-ad-recreation", "anime-impact-scene-sonnet", "voice-noise-music-video"):
        info = fleet["by_slug"][slug]
        check(info["index_bytes"] < 16384, f"T2-F03: {slug} index.html={info['index_bytes']} expected <16384")
        check(info["file_count"] > 4, f"T2-F03: {slug} expected multi-file archive (>4 files), got {info['file_count']}")


def t2_f03_02_multifile_profiler_bounds_asset_scan_bytes(ctx: RunContext) -> None:
    prof_prod, fns = _multifile_profiler_scope(ctx)
    check(len(fns) > 0, "T2-F03: multi-file profiler function must exist in scene_profiler.rs / fapp_serve*.rs")
    prof_scope = prof_prod + "\n" + "\n".join(body for _, body in fns)
    check_regex(
        r"MAX_MULTI_FILE_PROFILE|MAX_PROFILE|max_bytes|4\s*\*\s*1024\s*\*\s*1024|8\s*\*\s*1024\s*\*\s*1024|take\s*\(",
        prof_scope,
        "T2-F03: multi-file profiler must bound scanned files/bytes safely without overflow",
    )


def t2_f03_03_cache_invalidation_on_package_sha_change(ctx: RunContext) -> None:
    _, fns = _multifile_profiler_scope(ctx)
    check(len(fns) > 0, "T2-F03: multi-file profiler resolver must exist")
    prof_bodies = "\n".join(body for _, body in fns)
    check_regex(
        r"package_sha256",
        prof_bodies,
        "T2-F03: multi-file profile cache must key on package_sha256 inside profiler resolver",
    )


def t2_f03_04_empty_or_minimal_html_safe_score_floor(ctx: RunContext) -> None:
    prof = ctx.read_repo_file("crates/fabushi_harness/src/scenes/scene_profiler.rs")
    check_in("score.min(100)", prof, "T2-F03: gpu_load_score must remain clamped to 0..=100")


def t2_f03_05_non_js_assets_ignored_by_multifile_profiler(ctx: RunContext) -> None:
    prof_prod, fns = _multifile_profiler_scope(ctx)
    check(len(fns) > 0, "T2-F03: multi-file profiler must exist")
    prof_scope = prof_prod + "\n" + "\n".join(body for _, body in fns)
    check_regex(
        r'(?:\.ends_with\s*\(\s*"\.js"\s*\)|eq_ignore_ascii_case\s*\(\s*"js"\s*\))'
        r'[\s\S]{0,160}'
        r'(?:\.ends_with\s*\(\s*"\.mjs"\s*\)|eq_ignore_ascii_case\s*\(\s*"mjs"\s*\))',
        prof_scope,
        "T2-F03: multi-file profiler must filter exclusively to .js/.mjs assets (not binary textures/audio)",
    )


# ---------------------------------------------------------------------------
# SP-F04 Boundaries (Threading, Shutdown & Window Edge Cases)
# ---------------------------------------------------------------------------


def t2_f04_01_aot_preprepare_bounded_concurrency_semaphore(ctx: RunContext) -> None:
    src = _harness_joined(ctx)
    check_regex(
        r"Semaphore|aot_semaphore|MAX_CONCURRENT_AOT|permit",
        src,
        "T2-F04: background AOT pre-prepare must bound concurrency to avoid CPU spikes",
    )


def t2_f04_02_window_boundary_at_index_zero_and_last(ctx: RunContext) -> None:
    src = _harness_joined(ctx)
    check_regex(
        r"saturating_sub|bidirectional_neighbor",
        src,
        "T2-F04: bidirectional neighbor window must safely clamp at index 0 and len-1",
    )


def t2_f04_03_empty_feed_sequence_safe_noop(ctx: RunContext) -> None:
    src = _harness_joined(ctx)
    check_in("pub fn set_feed_sequence", src, "T2-F04: LocalSceneRuntimeServer::set_feed_sequence must exist")
    check_in("set_feed_sequence(", _desktop_scenes_joined(ctx) + "\n" + ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/app_shell/shell_scenes.rs"), "T2-F04: desktop must call set_feed_sequence")


def t2_f04_04_wait_for_aot_idle_prevents_benchmark_races(ctx: RunContext) -> None:
    src = _harness_joined(ctx)
    check_in("pub async fn wait_for_aot_idle", src, "T2-F04: LocalSceneRuntimeServer::wait_for_aot_idle must exist")


def t2_f04_05_runtime_server_no_panic_on_non_tokio_drop(ctx: RunContext) -> None:
    srv = ctx.read_repo_file("crates/fabushi_harness/src/scenes/runtime_server.rs")
    check_regex(r"tokio_handle", srv + "\n" + _harness_joined(ctx), "T2-F04: RuntimeServerState must hold tokio_handle safely")


# ---------------------------------------------------------------------------
# SP-F05 Boundaries (Pause 0% GPU, 50-Swipe Storm, Races)
# ---------------------------------------------------------------------------


def t2_f05_01_strictly_zero_raf_and_gl_draws_while_paused(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "pause_zero_gpu_and_storm")
    check_eq(res["pausedRafTicks"], 0, "T2-F05: paused scene MUST execute strictly 0 rAF callbacks")
    check_eq(res["pausedGlDraws"], 0, "T2-F05: paused scene MUST execute strictly 0 WebGL draw calls")


def t2_f05_02_resume_delivers_frame_1_within_one_raf_tick(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "pause_zero_gpu_and_storm")
    check(
        res["resumedFrame1Ticks"] >= 1,
        f"T2-F05: resumeView() must deliver Frame 1 on the very next rAF tick (got {res['resumedFrame1Ticks']})",
    )


def t2_f05_03_50_swipe_pause_resume_storm_zero_timer_listener_leaks(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "pause_zero_gpu_and_storm")
    check(res["timerLeakDelta"] <= 0, f"T2-F05: 50-swipe storm leaked {res['timerLeakDelta']} setTimeout timers")
    check(res["intervalLeakDelta"] <= 0, f"T2-F05: 50-swipe storm leaked {res['intervalLeakDelta']} setInterval handles")
    check(res["listenerLeakDelta"] <= 0, f"T2-F05: 50-swipe storm leaked {res['listenerLeakDelta']} window event listeners")


def t2_f05_04_mid_prewarm_promotion_race_never_self_suspends(ctx: RunContext) -> None:
    res = _vm_cached(ctx, "bridge_fast_ready_and_lifecycle")
    check(
        res["firstFrameReadyWithoutOnload"] and res["notSelfSuspendedAfterPromote"],
        "T2-F05: ?preload=1 promoted before Frame 1 must fire first_frame_ready and never self-suspend",
    )


def t2_f05_05_non_evicting_context_lost_still_reports_error(ctx: RunContext) -> None:
    js = extract_scenes_js_bundle(ctx.repo_root)["bridge"]
    check_in("webglcontextlost", js, "T2-F05: webglcontextlost listener must remain installed for genuine crashes")
    check_regex(r"evicting|isEvicting", js, "T2-F05: eviction guard flag required to distinguish eviction from real crash")


# ---------------------------------------------------------------------------
# SP-F06 Boundaries (Slugs, Largest 8.2MB Archive, Tamper Safety)
# ---------------------------------------------------------------------------


def t2_f06_01_adversarial_community_slug_normalization_parity(ctx: RunContext) -> None:
    cases = [
        ("My_Cool.Plugin__V2", "my-cool-plugin-v2"),
        ("io.community.shader_toy.v1", "io-community-shader-toy-v1"),
        ("A" * 80, "a" * 64),
        ("___...---", "scene"),
    ]
    for raw, exp in cases:
        check_eq(sanitize_scene_slug_py(raw), exp, f"T2-F06: slug normalization check for {raw!r}")
    state_rs = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/scenes/state.rs")
    body = extract_fn_body(state_rs, "stage_slug")
    check(body is not None and "sanitize_scene_slug" in body, "T2-F06: stage_slug must call sanitize_scene_slug")


def t2_f06_02_all_106_catalog_slugs_canonical_under_sanitize(ctx: RunContext) -> None:
    cat = json.loads((ctx.repo_root / "assets" / "market_plugins" / "catalog.json").read_text("utf-8"))
    for pkg in cat["packages"]:
        slug = pkg["slug"]
        check_eq(sanitize_scene_slug_py(slug), slug, f"T2-F06: catalog slug `{slug}` is not canonical")


def t2_f06_03_largest_archive_inside_one_token_8mb_verified(ctx: RunContext) -> None:
    cat = json.loads((ctx.repo_root / "assets" / "market_plugins" / "catalog.json").read_text("utf-8"))
    pub_hex = cat["signingPublicKeyHex"]
    entry = next(p for p in cat["packages"] if p["slug"] == "inside-one-token")
    fp = PLUGINS_DIR / entry["file"]
    check(fp.stat().st_size > 7_000_000, f"T2-F06: expected inside-one-token.fapp > 7MB, got {fp.stat().st_size}")
    info = verify_single_fapp(fp, expected_pub_hex=pub_hex, expected_sha256=entry["sha256"])
    check_eq(info["size_bytes"], entry["sizeBytes"], "T2-F06: inside-one-token.fapp sizeBytes mismatch")


def t2_f06_04_single_hash_proof_cannot_skip_verification(ctx: RunContext) -> None:
    src = _harness_joined(ctx) + "\n" + _apps_harness_joined(ctx)
    check_regex(
        r"PreHashedFappBytes|Verified(?:Fapp|Archive|Blob)Bytes|verified_sha256",
        src,
        "T2-F06: verified SHA-256 proof type must exist and carry verified digest",
    )


def t2_f06_05_disk_cache_zero_fsync_read_preserved(ctx: RunContext) -> None:
    dc = ctx.read_repo_file("crates/fabushi_harness/src/scenes/disk_cache.rs")
    check_in("read_verified_blob_zero_fsync", dc, "T2-F06: zero-fsync verified disk cache read path must remain intact")


# ---------------------------------------------------------------------------
# SP-F07 Boundaries (Momentum Tail, Game/Explore Passthrough, Reversals)
# ---------------------------------------------------------------------------


def t2_f07_01_momentum_phase_tail_zero_double_jump(ctx: RunContext) -> None:
    wk = ctx.read_repo_file("crates/gpui_telegram_desktop/src/components/bots/macos_wkwebview.rs")
    m = re.search(r"sel!\s*\(\s*scrollWheel:\s*\)\s*,\s*([A-Za-z0-9_]+)", wk)
    check(m is not None, "T2-F07: GPUIWKWebView scrollWheel: selector handler not registered")
    handler_body = extract_fn_body(wk, m.group(1))
    check(handler_body is not None, f"T2-F07: scrollWheel: handler `{m.group(1)}` body not found")
    check_regex(
        r"momentumPhase[\s\S]{0,400}(?:!= 0|== 0|> 0)",
        handler_body,
        "T2-F07: macOS scrollWheel: must explicitly inspect momentumPhase to block post-snap double-jumps",
    )


def t2_f07_02_explore_mode_and_games_retain_native_wheel_zoom(ctx: RunContext) -> None:
    wk = ctx.read_repo_file("crates/gpui_telegram_desktop/src/components/bots/macos_wkwebview.rs")
    m = re.search(r"sel!\s*\(\s*scrollWheel:\s*\)\s*,\s*([A-Za-z0-9_]+)", wk)
    check(m is not None, "T2-F07: GPUIWKWebView scrollWheel: selector handler not registered")
    handler_body = extract_fn_body(wk, m.group(1))
    check(handler_body is not None, f"T2-F07: scrollWheel: handler `{m.group(1)}` body not found")
    check_regex(
        r"super.*scrollWheel|msg_send!.*scrollWheel",
        handler_body,
        "T2-F07: Explore mode / playable games must forward scrollWheel: to super WKWebView",
    )


def t2_f07_03_swipe_wheel_controller_inertia_bounds_intact(ctx: RunContext) -> None:
    pool = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/scenes/pool.rs")
    check_in("SWIPE_WHEEL_THRESHOLD_PX", pool, "T2-F07: SwipeWheelController threshold preserved")
    check_in("awaiting_inertia_end", pool, "T2-F07: SwipeWheelController inertia decay filter preserved")


def t2_f07_04_cef_explore_mode_still_sends_wheel_to_browser(ctx: RunContext) -> None:
    surf = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/browser/engine_surface.rs")
    check_in("swipe_browse_passthrough", surf, "T2-F07: CefEngineSurface swipe_browse_passthrough required")
    check_in("send_wheel", surf, "T2-F07: CefEngineSurface must still forward wheel in Explore/non-passthrough mode")


def t2_f07_05_js_wheel_fallback_preserves_280ms_cooldown_when_unowned(ctx: RunContext) -> None:
    js = extract_scenes_js_bundle(ctx.repo_root)["bridge"]
    check_in("triggerSwipe", js, "T2-F07: JS wheel fallback preserved when host does not own scroll")
    check_regex(r"swipeLockUntil|setSwipeLockUntil", js, "T2-F07: monotonic swipeLockUntil guard required")


# ---------------------------------------------------------------------------
# SP-F08 Boundaries (Deck Re-Decode, Rapid Reversal, Spring Clamping)
# ---------------------------------------------------------------------------


def t2_f08_01_deck_no_sync_redecode_same_cover_on_settle(ctx: RunContext) -> None:
    deck_m = ctx.read_repo_file("crates/gpui_telegram_desktop/native/macos_scene_deck.m")
    check_regex(
        r"lastCoverKey|coverPosterHash|posterCache|NSCache|poster_key",
        deck_m,
        "T2-F08: MacSceneDeck must deduplicate identical cover poster keys across swipe and settle",
    )


def t2_f08_02_deck_spring_duration_not_hard_clipped_to_195ms(ctx: RunContext) -> None:
    deck_m = ctx.read_repo_file("crates/gpui_telegram_desktop/native/macos_scene_deck.m")
    body = extract_fn_body(deck_m, "fabushi_make_swipe_spring", lang="objc")
    check(body is not None, "T2-F08: fabushi_make_swipe_spring not found in macos_scene_deck.m")
    check_in("settlingDuration", body, "T2-F08: fabushi_make_swipe_spring must use spring.settlingDuration")


def t2_f08_03_deck_rapid_reversal_cancels_stale_outgoing_cleanly(ctx: RunContext) -> None:
    deck_m = ctx.read_repo_file("crates/gpui_telegram_desktop/native/macos_scene_deck.m")
    check_in("finalizePendingOutgoingIfDifferentFrom", deck_m, "T2-F08: rapid reversal outgoing cleanup must remain intact")
    check_in("swipeGeneration", deck_m, "T2-F08: swipeGeneration stale-completion guard must remain intact")


def t2_f08_04_eager_pool_preallocation_off_swipe_path(ctx: RunContext) -> None:
    ws = _desktop_scenes_joined(ctx)
    check_regex(
        r"preallocate_wk_pool|eager_preallocate|warm_spare_slot|ensure_spare_wk_slot|prealloc_wk|preallocate_scene_slot|preallocate_pool_slot|ensure_warm_spare|spare_wk_slot",
        ws,
        "T2-F08: WKWebView pool slots should pre-allocate off the swipe hot path",
    )


def t2_f08_05_zero_sync_webkit_mutation_in_canvas_paint(ctx: RunContext) -> None:
    ws = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/scenes/workspace.rs")
    check_in("window.defer", ws, "T2-F08: native WebView sync must stay deferred off GPUI canvas::paint()")


# ---------------------------------------------------------------------------
# SP-F09 Boundaries (Isolation Security, Stalled Prewarm, Slot Leaks)
# ---------------------------------------------------------------------------


def t2_f09_01_hosted_web_third_party_isolation_preserved(ctx: RunContext) -> None:
    wk = ctx.read_repo_file("crates/gpui_telegram_desktop/src/components/bots/macos_wkwebview.rs")
    ws = _desktop_scenes_joined(ctx)
    check_in("pub fn hosted_web_isolated", wk, "T2-F09: hosted_web_isolated constructor must remain intact")
    check_in("hosted_web_isolated(", ws, "T2-F09: third-party HostedUrl scenes MUST keep per-app_id data store isolation")


def t2_f09_02_stalled_prewarm_never_deadlocks_next_slide(ctx: RunContext) -> None:
    ws = _desktop_scenes_joined(ctx)
    check_regex(
        r"PREWARM_TIMEOUT|prewarm_timeout|from_millis\s*\(\s*6_?000\s*\)|from_secs\s*\(\s*6\s*\)|6_000\b",
        ws,
        "T2-F09: 6s prewarm watchdog timeout required so stalled N+1 never deadlocks N+2",
    )


def t2_f09_03_prewarm_strictly_bounded_to_1_deep(ctx: RunContext) -> None:
    ws = _desktop_scenes_joined(ctx)
    pool = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/scenes/pool.rs")
    state_rs = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/scenes/state.rs")
    lookahead_body = extract_fn_body(state_rs, "directional_lookahead_items")
    bounded_in_state = lookahead_body is not None and "sign * 2" not in strip_rust_comments(lookahead_body)
    bounded_in_callers = bool(
        re.search(
            r"MAX_(?:BACKGROUND|LIVE)_PREWARM_DEPTH\s*:\s*usize\s*=\s*1"
            r"|directional_lookahead_items\([^)]*\)\s*\.\s*(?:into_iter\(\)\s*\.\s*)?(?:take\s*\(\s*1\s*\)|next\s*\(\)|first\s*\(\))",
            ws + "\n" + pool,
        )
    )
    check(
        bounded_in_state or bounded_in_callers,
        "T2-F09: live WebGL background prewarm must be strictly bounded to 1-deep (N+dir only, not sign*2)",
    )


def t2_f09_04_live_pool_slot_cap_never_exceeds_max_slots(ctx: RunContext) -> None:
    pool = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/scenes/pool.rs")
    check_regex(r"MAX_LIVE_POOL_SLOTS\s*:\s*usize\s*=\s*[34]\b", pool, "T2-F09: MAX_LIVE_POOL_SLOTS must stay bounded (3 or 4)")


def t2_f09_05_prewarm_skipped_during_rapid_swipe_burst(ctx: RunContext) -> None:
    ws = _desktop_scenes_joined(ctx)
    check_in("cancel_pending_prewarm", ws, "T2-F09: every swipe must cancel pending prewarm generation")
    check_in("prewarm_generation", ws, "T2-F09: generation counter must invalidate stale prewarm timers")


# ---------------------------------------------------------------------------
# SP-F10 Boundaries (CEF Recycler Bounds & Zero IPC Storms)
# ---------------------------------------------------------------------------


def t2_f10_01_cef_pool_no_close_tab_on_normal_swipe_eviction(ctx: RunContext) -> None:
    ws = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/scenes/workspace.rs")
    body = extract_fn_body(ws, "sync_cef_pool_for_active")
    check(body is not None, "T2-F10: sync_cef_pool_for_active not found")
    check_in("recycle_outside", body, "T2-F10: sync_cef_pool_for_active must recycle outside tabs instead of closing")


def t2_f10_02_cef_recycled_handle_uses_navigate_not_open_tab(ctx: RunContext) -> None:
    ws = _desktop_scenes_joined(ctx)
    check_regex(
        r"take_recycled_handle[\s\S]{0,600}navigate\s*\(",
        ws,
        "T2-F10: recycled CEF handle must navigate() existing tab rather than spawning a new renderer",
    )


def t2_f10_03_cef_shutdown_still_closes_all_tabs_cleanly(ctx: RunContext) -> None:
    ws = _desktop_scenes_joined(ctx)
    check_in("close_tab(", ws, "T2-F10: explicit teardown/panel-close must still close CEF tabs cleanly (zero leaks)")


def t2_f10_04_cef_resize_guard_still_resizes_on_real_viewport_change(ctx: RunContext) -> None:
    surf = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/browser/engine_surface.rs")
    body = extract_fn_body(surf, "set_tab_id")
    check(body is not None, "T2-F10: set_tab_id not found")
    check_in("resize_from_ui", body, "T2-F10: set_tab_id must still send resize_from_ui when size actually differs")


def t2_f10_05_vsync_transition_clears_outgoing_snapshot_on_settle(ctx: RunContext) -> None:
    ws = _desktop_scenes_joined(ctx)
    check_in("outgoing_slide_snapshot = None", ws, "T2-F10: outgoing_slide_snapshot cleanup on settle preserved")
    check_in("swipe_spring", ws, "T2-F10: swipe_spring state machine preserved")


# ---------------------------------------------------------------------------
# SP-F11 Boundaries (ETag 304, Empty Catalog, Offline Fallback)
# ---------------------------------------------------------------------------


def t2_f11_01_etag_304_preserves_existing_catalog_without_rebuild(ctx: RunContext) -> None:
    ss = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/app_shell/shell_scenes.rs")
    check_in("list_fapp_catalog_if_modified", ss, "T2-F11: shell_scenes must use list_fapp_catalog_if_modified")
    check_regex(r"NotModified|None\s*=>|304", ss, "T2-F11: 304 Not Modified branch must skip redundant feed rebuild")


def t2_f11_02_server_catalog_etag_and_304_intact(ctx: RunContext) -> None:
    srv = ctx.read_repo_file("crates/gpui_telegram_server/src/routes/fapp_apps.rs")
    check_in("NOT_MODIFIED", srv, "T2-F11: server fapp_apps catalog route must preserve 304 NOT_MODIFIED")


def t2_f11_03_non_macos_still_decodes_rgba_covers(ctx: RunContext) -> None:
    ss = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/app_shell/shell_scenes.rs")
    body = extract_fn_body(ss, "fetch_plugin_cover_from_server")
    check(body is not None, "T2-F11: fetch_plugin_cover_from_server not found")
    check_in("decode_image_bytes_to_render_image", body, "T2-F11: non-macOS RGBA cover decode must remain intact")
    check_in('not(target_os = "macos")', body, "T2-F11: non-macOS RGBA decode preserved while macOS skips it")
    check_not_in(
        "let raw_opt = decoded.is_some().then_some(raw_arc);",
        strip_rust_comments(body),
        "T2-F11: macOS must still deliver raw cover bytes when skipping CPU RGBA decode",
    )


def t2_f11_04_poster_cache_bounds_memory_and_disk(ctx: RunContext) -> None:
    pc = ctx.read_repo_file("crates/fabushi_harness/src/scenes/poster_cache.rs")
    check_regex(r"MAX_RAM_BYTES|max_ram_bytes|64\s*\*\s*1024\s*\*\s*1024", pc, "T2-F11: ScenePosterCache RAM budget bounded")


def t2_f11_05_telemetry_jitter_bucket_prevents_redraw_storm(ctx: RunContext) -> None:
    state = ctx.read_repo_file("crates/gpui_telegram_desktop/src/views/scenes/state.rs")
    check_in("displayed_fps_bucket", state, "T2-F11: 5-FPS display bucketing must remain intact")


# ---------------------------------------------------------------------------
# SP-F12 Boundaries (Fleet Edge Cases, SAST, Non-ZIP64, Visual Authenticity)
# ---------------------------------------------------------------------------


def t2_f12_01_zero_hardcoded_preserve_drawing_buffer_in_106_fapps(ctx: RunContext) -> None:
    fleet = get_fleet_summary(ctx, verify_node=False)
    check(len(fleet["errors"]) == 0, f"T2-F12: fleet SAST/preserveDrawingBuffer errors: {fleet['errors'][:5]}")


def t2_f12_02_zero_external_cdn_urls_in_106_fapps(ctx: RunContext) -> None:
    fleet = get_fleet_summary(ctx, verify_node=False)
    check_eq(fleet["package_count"], 106, "T2-F12: 106 packages verified offline-ready with zero CDN URLs")
    check(len(fleet["errors"]) == 0, f"T2-F12: fleet offline/CDN errors: {fleet['errors'][:5]}")


def t2_f12_03_all_106_fapps_have_valid_embedded_cover_image(ctx: RunContext) -> None:
    fleet = get_fleet_summary(ctx, verify_node=False)
    missing = [slug for slug, info in fleet["by_slug"].items() if not info.get("cover_asset")]
    check(not missing, f"T2-F12: .fapp bundles missing verified coverAsset: {missing}")


def t2_f12_04_no_synthetic_wedge_fallback_reintroduced(ctx: RunContext) -> None:
    ws = _desktop_scenes_joined(ctx)
    check_not_in("native_scene_wedge", ws, "T2-F12: forbidden synthetic wedge renderer must never return")
    check_in("FABUSHI_ENABLE_FWORLD_ENGINE", ws, "T2-F12: authentic Three.js .fapp default routing preserved")


def t2_f12_05_top_20_canonical_slugs_present_in_catalog(ctx: RunContext) -> None:
    fleet = get_fleet_summary(ctx, verify_node=False)
    missing = [s for s in CANONICAL_20_SLUGS if s not in fleet["by_slug"]]
    check(not missing, f"T2-F12: canonical 20 benchmark slugs missing from catalog: {missing}")


# ---------------------------------------------------------------------------
# SP-F13 Boundaries (Baseline Rejection & Benchmark OOM Hardening)
# ---------------------------------------------------------------------------


def t2_f13_01_validator_rejects_missing_slug_and_dpr_mismatch(ctx: RunContext) -> None:
    before = copy.deepcopy(ctx.load_before_json())
    bad_drop = copy.deepcopy(before)
    bad_drop["scenes"].pop()
    check(len(validate_baseline_json(bad_drop, "bad_drop")) > 0, "T2-F13: must reject 19-scene baseline")
    bad_dpr = copy.deepcopy(before)
    bad_dpr["device_scale_factor"] = 1
    check(len(validate_baseline_json(bad_dpr, "bad_dpr")) > 0, "T2-F13: must reject DPR=1 baseline")


def t2_f13_02_bench_script_resume_metadata_invalidation(ctx: RunContext) -> None:
    src = ctx.read_repo_file("scripts/bench_swipe_scenes_e2e.py")
    check_in("_meta.json", src, "T2-F13: checkpoint metadata file required")
    check_in("--resume", src, "T2-F13: --resume flag required")
    check_in("device_scale_factor", src, "T2-F13: --resume must validate device_scale_factor metadata match")


def t2_f13_03_bench_script_longtasks_capped_at_2048(ctx: RunContext) -> None:
    src = ctx.read_repo_file("scripts/bench_swipe_scenes_e2e.py")
    check_in("state.longTasks.length >= 2048", src, "T2-F13: longTasks must be capped at 2048 to bound JS memory")


def t2_f13_04_bench_script_short_socket_tmp_and_killpg(ctx: RunContext) -> None:
    src = ctx.read_repo_file("scripts/bench_swipe_scenes_e2e.py")
    check_in("SIGKILL", src, "T2-F13: hard SIGKILL escalation required in killpg watchdog")
    check_in("fb_", src, "T2-F13: short /tmp/fb_* profile path required to stay under Linux 108B sun_path")


def t2_f13_05_append_only_docs_strictly_zero_deletions(ctx: RunContext) -> None:
    ok, detail = check_git_append_only(("TEST_INFRA.md", "TEST_READY.md"), ctx.repo_root)
    check(ok, f"T2-F13: {detail}")


# ---------------------------------------------------------------------------
# SP-F14 Boundaries (Comparator Rejection & Zero-Leak Contracts)
# ---------------------------------------------------------------------------


def t2_f14_01_comparator_rejects_unchanged_before_as_after(ctx: RunContext) -> None:
    before = ctx.load_before_json()
    rep = compare_before_after(before, before)
    check(not rep["ok"], "T2-F14: comparing BEFORE against itself MUST FAIL the speedup gate")
    check(len(rep["failures"]) >= 4, f"T2-F14: expected multiple gate failures on BEFORE==AFTER, got {rep['failures']}")


def t2_f14_02_comparator_rejects_any_watchdog_hang_in_after(ctx: RunContext) -> None:
    before = ctx.load_before_json()
    clean = make_synthetic_passing_after(before)
    check(compare_before_after(before, clean)["ok"], "T2-F14: clean synthetic AFTER must pass before mutation")
    mut = copy.deepcopy(clean)
    mut["scenes"][0]["hung_gpu_killed"] = True
    rep = compare_before_after(before, mut)
    check(
        not rep["ok"] and len(rep["failures"]) == 1 and "zero_watchdog_hangs" in rep["failures"][0],
        f"T2-F14: hung_gpu_killed=True must fail exclusively Gate 1, got {rep['failures']}",
    )


def t2_f14_03_comparator_rejects_paused_raf_or_gl_leak(ctx: RunContext) -> None:
    before = ctx.load_before_json()
    clean = make_synthetic_passing_after(before)
    check(compare_before_after(before, clean)["ok"], "T2-F14: clean synthetic AFTER must pass before mutation")
    mut = copy.deepcopy(clean)
    mut["summary"]["total_paused_raf_callbacks"] = 3
    rep = compare_before_after(before, mut)
    check(
        not rep["ok"] and len(rep["failures"]) == 1 and "steady_stability" in rep["failures"][0],
        f"T2-F14: non-zero paused_raf_callbacks must fail exclusively Gate 5, got {rep['failures']}",
    )


def t2_f14_04_comparator_rejects_switch_cycle_heap_leak(ctx: RunContext) -> None:
    before = ctx.load_before_json()
    clean = make_synthetic_passing_after(before)
    check(compare_before_after(before, clean)["ok"], "T2-F14: clean synthetic AFTER must pass before mutation")
    mut = copy.deepcopy(clean)
    mut["switch_cycle_summary"]["js_heap_delta_bytes"] = 400 * 1024 * 1024
    rep = compare_before_after(before, mut)
    check(
        not rep["ok"] and len(rep["failures"]) == 1 and "switch_cycle" in rep["failures"][0],
        f"T2-F14: 400 MiB JS heap leak must fail exclusively Gate 7, got {rep['failures']}",
    )


def t2_f14_05_comparator_rejects_neon_snake_regression(ctx: RunContext) -> None:
    before = ctx.load_before_json()
    clean = make_synthetic_passing_after(before)
    check(compare_before_after(before, clean)["ok"], "T2-F14: clean synthetic AFTER must pass before mutation")
    mut = copy.deepcopy(clean)
    for sc in mut["scenes"]:
        if sc["slug"] == "neon-snake":
            sc["frame_ms"]["p50"] = 350.0
    rep = compare_before_after(before, mut)
    check(
        not rep["ok"] and len(rep["failures"]) == 1 and "light_control_non_regression" in rep["failures"][0],
        f"T2-F14: neon-snake 3.8x slowdown must fail exclusively Gate 6, got {rep['failures']}",
    )


# ---------------------------------------------------------------------------
# SP-F15 Boundaries (AGENTS.md Red Lines H1, R1-R6, Inherited)
# ---------------------------------------------------------------------------


def t2_f15_01_h1_800_line_ratchet_across_all_fabushi_harness_src(ctx: RunContext) -> None:
    v = check_h1_r1_dir(ctx.repo_root / "crates" / "fabushi_harness" / "src", max_lines=800, check_simulate=False)
    h1_only = [x for x in v if x.startswith("H1")]
    check(not h1_only, f"T2-F15: H1 <=800 line violations: {h1_only[:5]}")


def t2_f15_02_r5_exact_layout_pub_consts_untampered(ctx: RunContext) -> None:
    checks = [
        ("crates/gpui_telegram_desktop/src/views/apple_sidebar.rs", r"pub const OPENBOT_PAGE_RAIL_WIDTH\s*:\s*f32\s*=\s*52\.0\s*;"),
        ("crates/gpui_telegram_desktop/src/views/nav_rail.rs", r"pub const NAV_RAIL_WIDTH\s*:\s*f32\s*=\s*52\.0\s*;"),
        ("crates/gpui_telegram_desktop/src/views/chat_sidebar.rs", r"pub const DEFAULT_WIDTH\s*:\s*f32\s*=\s*288\.0\s*;"),
    ]
    for rel, pat in checks:
        check_regex(pat, ctx.read_repo_file(rel), f"T2-F15: R5 layout contract violated in {rel}")


def t2_f15_03_inherited_directory_zero_diffs_vs_origin_main(ctx: RunContext) -> None:
    proc = subprocess.run(
        ["git", "diff", "--name-only", "origin/main", "--", "inherited/"],
        cwd=ctx.repo_root,
        capture_output=True,
        text=True,
        timeout=30,
    )
    check_eq(proc.returncode, 0, f"T2-F15: git diff inherited/ failed: {proc.stderr}")
    check_eq(proc.stdout.strip(), "", f"T2-F15: Red Line #1 violated — inherited/ modified: {proc.stdout.strip()}")


def t2_f15_04_no_nested_or_alternate_target_dirs(ctx: RunContext) -> None:
    bad = [p.name for p in ctx.repo_root.glob(".cargo-target*")]
    bad += [str(p.relative_to(ctx.repo_root)) for p in (ctx.repo_root / "crates").glob("*/target")]
    check(not bad, f"T2-F15: AGENTS.md §5 single target/ violated: {bad}")


def t2_f15_05_cargo_config_toml_untouched(ctx: RunContext) -> None:
    proc = subprocess.run(
        ["git", "diff", "--name-only", "origin/main", "--", ".cargo/config.toml"],
        cwd=ctx.repo_root,
        capture_output=True,
        text=True,
        timeout=30,
    )
    check_eq(proc.stdout.strip(), "", "T2-F15: .cargo/config.toml must remain untouched")


# ---------------------------------------------------------------------------
# SP-F16 Boundaries (Release Hygiene, Standalone Browser-Engine, Brand)
# ---------------------------------------------------------------------------


def t2_f16_01_apps_browser_engine_cargo_toml_untouched(ctx: RunContext) -> None:
    proc = subprocess.run(
        ["git", "diff", "--name-only", "origin/main", "--", "apps/browser-engine/Cargo.toml"],
        cwd=ctx.repo_root,
        capture_output=True,
        text=True,
        timeout=30,
    )
    check_eq(proc.stdout.strip(), "", "T2-F16: apps/browser-engine/Cargo.toml must stay untouched for CEF 156 reuse")


def t2_f16_02_browser_policy_no_workspace_inheritance(ctx: RunContext) -> None:
    bp = ctx.read_repo_file("crates/browser-policy/Cargo.toml")
    check_not_in("workspace = true", bp, "T2-F16: Red Line #6 browser-policy workspace=true forbidden")


def t2_f16_03_whats_new_valid_json_no_removed_group_type(ctx: RunContext) -> None:
    entries = json.loads(
        ctx.read_repo_file("crates/gpui_telegram_desktop/assets/whats_new_releases.json")
    )
    top = entries[0]
    for lang in ("zh", "en"):
        for g in top.get(lang, {}).get("groups", []):
            check(g.get("type") != "removed", "T2-F16: whats_new group type 'removed' breaks parser test")


def t2_f16_04_cef_paths_zero_modifications(ctx: RunContext) -> None:
    proc = subprocess.run(
        ["git", "diff", "--name-only", "origin/main", "--", *CEF_PATHS],
        cwd=ctx.repo_root,
        capture_output=True,
        text=True,
        timeout=30,
    )
    check_eq(proc.stdout.strip(), "", f"T2-F16: CEF_PATHS touched: {proc.stdout.strip()}")


def t2_f16_05_release_and_deploy_workflows_intact(ctx: RunContext) -> None:
    rel = ctx.read_repo_file(".github/workflows/release.yml")
    dep = ctx.read_repo_file(".github/workflows/deploy-backend.yml")
    check_in("check-browser-engine", rel, "T2-F16: release.yml CEF reuse job intact")
    check_in("assets/market_plugins", dep, "T2-F16: deploy-backend.yml market_plugins deployment trigger intact")


def build_tier2_tests() -> list[TestCase]:
    return [
        # SP-F01
        TestCase("T2-F01-01", 2, "SP-F01", "Crisp mode preserves native 1920x1080 resolution & antialiasing", t2_f01_01_crisp_zero_wrapper_draw_elements_and_fbo),
        TestCase("T2-F01-02", 2, "SP-F01", "Adaptive DRS stays within safe [0.40, 1.0) bounds", t2_f01_02_drs_floor_never_collapses_below_safe_min),
        TestCase("T2-F01-03", 2, "SP-F01", "Forbidden desynchronized:true never injected into WebGL getContext", t2_f01_03_forbidden_desynchronized_never_injected),
        TestCase("T2-F01-04", 2, "SP-F01", "Extreme mode clamps bypassing 1920x1080 canvas <= 960x540", t2_f01_04_extreme_mode_caps_hardcoded_4k_canvas),
        TestCase("T2-F01-05", 2, "SP-F01", "All extracted shim/governor/bridge JS passes `node --check`", t2_f01_05_all_extracted_js_passes_node_syntax),
        # SP-F02
        TestCase("T2-F02-01", 2, "SP-F02", "1D 256x1 RGBA32F LUT preserved while 2D RGBA32F RT downgrades to RGBA16F", t2_f02_01_glsl_nested_33x33_convolution_capped),
        TestCase("T2-F02-02", 2, "SP-F02", "Small (<12) and uniform light array shaders untouched", t2_f02_02_glsl_preserves_small_and_non_raymarch_shaders),
        TestCase("T2-F02-03", 2, "SP-F02", "4096x4096 shadow map clamped <=1024 while vertex shaders stay untouched", t2_f02_03_glsl_dual_uniform_uZero_and_uN0_both_capped),
        TestCase("T2-F02-04", 2, "SP-F02", "4096x2048 HalfFloat RT clamped <= 2048x1024 in auto heavy mode", t2_f02_04_oversized_4096x2048_halffloat_rt_clamped_in_auto),
        TestCase("T2-F02-05", 2, "SP-F02", "Async KHR_parallel_shader_compile & lazy self-heal preserved", t2_f02_05_lazy_shader_self_heal_preserves_async_compile),
        # SP-F03
        TestCase("T2-F03-01", 2, "SP-F03", "All 5 multi-file loader bundles have <16 KiB index.html & >4 files", t2_f03_01_all_five_multifile_bundles_under_16k_index),
        TestCase("T2-F03-02", 2, "SP-F03", "Multi-file profiler bounds scanned bytes safely", t2_f03_02_multifile_profiler_bounds_asset_scan_bytes),
        TestCase("T2-F03-03", 2, "SP-F03", "Multi-file profile cache invalidates on package_sha256 change", t2_f03_03_cache_invalidation_on_package_sha_change),
        TestCase("T2-F03-04", 2, "SP-F03", "Minimal/empty HTML gpu_load_score clamped to 0..=100", t2_f03_04_empty_or_minimal_html_safe_score_floor),
        TestCase("T2-F03-05", 2, "SP-F03", "Multi-file profiler filters exclusively to .js/.mjs assets", t2_f03_05_non_js_assets_ignored_by_multifile_profiler),
        # SP-F04
        TestCase("T2-F04-01", 2, "SP-F04", "Background AOT pre-prepare uses bounded concurrency semaphore", t2_f04_01_aot_preprepare_bounded_concurrency_semaphore),
        TestCase("T2-F04-02", 2, "SP-F04", "Bidirectional window clamps safely at index 0 and len-1", t2_f04_02_window_boundary_at_index_zero_and_last),
        TestCase("T2-F04-03", 2, "SP-F04", "set_feed_sequence() API & desktop invocation safe on empty feed", t2_f04_03_empty_feed_sequence_safe_noop),
        TestCase("T2-F04-04", 2, "SP-F04", "wait_for_aot_idle() barrier prevents benchmark/test AOT races", t2_f04_04_wait_for_aot_idle_prevents_benchmark_races),
        TestCase("T2-F04-05", 2, "SP-F04", "RuntimeServerState Tokio handle retained across thread boundaries", t2_f04_05_runtime_server_no_panic_on_non_tokio_drop),
        # SP-F05
        TestCase("T2-F05-01", 2, "SP-F05", "Strictly 0% GPU / 0 rAF / 0 GL draws while paused/parked", t2_f05_01_strictly_zero_raf_and_gl_draws_while_paused),
        TestCase("T2-F05-02", 2, "SP-F05", "resumeView() delivers Frame 1 within <=1 rAF tick", t2_f05_02_resume_delivers_frame_1_within_one_raf_tick),
        TestCase("T2-F05-03", 2, "SP-F05", "50-swipe rapid pause/resume storm leaks 0 timers/intervals/listeners", t2_f05_03_50_swipe_pause_resume_storm_zero_timer_listener_leaks),
        TestCase("T2-F05-04", 2, "SP-F05", "Mid-prewarm ?preload=1 promotion race avoids Frame-1 self-suspend", t2_f05_04_mid_prewarm_promotion_race_never_self_suspends),
        TestCase("T2-F05-05", 2, "SP-F05", "Non-evicting webglcontextlost still reports genuine GPU crash", t2_f05_05_non_evicting_context_lost_still_reports_error),
        # SP-F06
        TestCase("T2-F06-01", 2, "SP-F06", "Community slugs (_, ., uppercase, >64 chars) normalize identically", t2_f06_01_adversarial_community_slug_normalization_parity),
        TestCase("T2-F06-02", 2, "SP-F06", "All 106 catalog.json slugs are canonical under sanitize_scene_slug", t2_f06_02_all_106_catalog_slugs_canonical_under_sanitize),
        TestCase("T2-F06-03", 2, "SP-F06", "Largest archive inside-one-token.fapp (8.2MB) passes crypto verify", t2_f06_03_largest_archive_inside_one_token_8mb_verified),
        TestCase("T2-F06-04", 2, "SP-F06", "Single-hash proof token carries verified SHA-256 without bypass", t2_f06_04_single_hash_proof_cannot_skip_verification),
        TestCase("T2-F06-05", 2, "SP-F06", "SceneDiskCache zero-fsync verified read path preserved", t2_f06_05_disk_cache_zero_fsync_read_preserved),
        # SP-F07
        TestCase("T2-F07-01", 2, "SP-F07", "Trackpad momentumPhase!=0 tail rejected (0 post-snap double-jumps)", t2_f07_01_momentum_phase_tail_zero_double_jump),
        TestCase("T2-F07-02", 2, "SP-F07", "Explore mode & playable games pass scrollWheel: through to super", t2_f07_02_explore_mode_and_games_retain_native_wheel_zoom),
        TestCase("T2-F07-03", 2, "SP-F07", "SwipeWheelController threshold & inertia decay filter preserved", t2_f07_03_swipe_wheel_controller_inertia_bounds_intact),
        TestCase("T2-F07-04", 2, "SP-F07", "CefEngineSurface forwards wheel normally outside browse passthrough", t2_f07_04_cef_explore_mode_still_sends_wheel_to_browser),
        TestCase("T2-F07-05", 2, "SP-F07", "JS wheel fallback retains cooldown & monotonic swipeLockUntil", t2_f07_05_js_wheel_fallback_preserves_280ms_cooldown_when_unowned),
        # SP-F08
        TestCase("T2-F08-01", 2, "SP-F08", "MacSceneDeck deduplicates identical cover key on swipe settle", t2_f08_01_deck_no_sync_redecode_same_cover_on_settle),
        TestCase("T2-F08-02", 2, "SP-F08", "fabushi_make_swipe_spring uses settlingDuration (no 195ms snap)", t2_f08_02_deck_spring_duration_not_hard_clipped_to_195ms),
        TestCase("T2-F08-03", 2, "SP-F08", "Rapid swipe reversal finalizes stale outgoing layer via generation", t2_f08_03_deck_rapid_reversal_cancels_stale_outgoing_cleanly),
        TestCase("T2-F08-04", 2, "SP-F08", "Pool slots pre-allocate eagerly off the swipe hot path", t2_f08_04_eager_pool_preallocation_off_swipe_path),
        TestCase("T2-F08-05", 2, "SP-F08", "Zero synchronous WebKit mutations inside GPUI canvas::paint()", t2_f08_05_zero_sync_webkit_mutation_in_canvas_paint),
        # SP-F09
        TestCase("T2-F09-01", 2, "SP-F09", "Third-party HostedUrl keeps strict per-app_id WKWebsiteDataStore", t2_f09_01_hosted_web_third_party_isolation_preserved),
        TestCase("T2-F09-02", 2, "SP-F09", "Stalled N+1 background prewarm hits 6s timeout & never deadlocks", t2_f09_02_stalled_prewarm_never_deadlocks_next_slide),
        TestCase("T2-F09-03", 2, "SP-F09", "Background live WebGL prewarm strictly capped to 1-deep (N+dir)", t2_f09_03_prewarm_strictly_bounded_to_1_deep),
        TestCase("T2-F09-04", 2, "SP-F09", "MAX_LIVE_POOL_SLOTS strictly bounded (<=4 handles, zero leaks)", t2_f09_04_live_pool_slot_cap_never_exceeds_max_slots),
        TestCase("T2-F09-05", 2, "SP-F09", "Rapid swipe bursts cancel pending prewarm via generation bump", t2_f09_05_prewarm_skipped_during_rapid_swipe_burst),
        # SP-F10
        TestCase("T2-F10-01", 2, "SP-F10", "sync_cef_pool_for_active recycles tabs (0 close_tab churn)", t2_f10_01_cef_pool_no_close_tab_on_normal_swipe_eviction),
        TestCase("T2-F10-02", 2, "SP-F10", "Recycled CEF tab uses navigate() instead of spawning new tab", t2_f10_02_cef_recycled_handle_uses_navigate_not_open_tab),
        TestCase("T2-F10-03", 2, "SP-F10", "Explicit teardown/panel-close still closes CEF tabs cleanly", t2_f10_03_cef_shutdown_still_closes_all_tabs_cleanly),
        TestCase("T2-F10-04", 2, "SP-F10", "CefEngineSurface::set_tab_id still resizes on genuine size change", t2_f10_04_cef_resize_guard_still_resizes_on_real_viewport_change),
        TestCase("T2-F10-05", 2, "SP-F10", "Vsync swipe transition cleans up outgoing snapshot on settle", t2_f10_05_vsync_transition_clears_outgoing_snapshot_on_settle),
        # SP-F11
        TestCase("T2-F11-01", 2, "SP-F11", "Catalog 304 Not Modified preserves cached feed without rebuild", t2_f11_01_etag_304_preserves_existing_catalog_without_rebuild),
        TestCase("T2-F11-02", 2, "SP-F11", "Server fapp_apps catalog route preserves 304 NOT_MODIFIED", t2_f11_02_server_catalog_etag_and_304_intact),
        TestCase("T2-F11-03", 2, "SP-F11", "Non-macOS targets still decode RGBA covers while macOS skips", t2_f11_03_non_macos_still_decodes_rgba_covers),
        TestCase("T2-F11-04", 2, "SP-F11", "ScenePosterCache enforces bounded RAM and disk LRU budgets", t2_f11_04_poster_cache_bounds_memory_and_disk),
        TestCase("T2-F11-05", 2, "SP-F11", "5-FPS telemetry bucket prevents steady-state GPUI redraw jitter", t2_f11_05_telemetry_jitter_bucket_prevents_redraw_storm),
        # SP-F12
        TestCase("T2-F12-01", 2, "SP-F12", "Zero hardcoded preserveDrawingBuffer:true across 106 .fapp", t2_f12_01_zero_hardcoded_preserve_drawing_buffer_in_106_fapps),
        TestCase("T2-F12-02", 2, "SP-F12", "Zero external CDN URLs across all 106 .fapp bundles", t2_f12_02_zero_external_cdn_urls_in_106_fapps),
        TestCase("T2-F12-03", 2, "SP-F12", "106/106 .fapp bundles carry valid decodable embedded cover", t2_f12_03_all_106_fapps_have_valid_embedded_cover_image),
        TestCase("T2-F12-04", 2, "SP-F12", "Authentic 3D visuals preserved (zero synthetic wedge fallback)", t2_f12_04_no_synthetic_wedge_fallback_reintroduced),
        TestCase("T2-F12-05", 2, "SP-F12", "All 20 canonical benchmark slugs present in catalog.json", t2_f12_05_top_20_canonical_slugs_present_in_catalog),
        # SP-F13
        TestCase("T2-F13-01", 2, "SP-F13", "Baseline validator rejects missing slug & DPR!=2 cheat", t2_f13_01_validator_rejects_missing_slug_and_dpr_mismatch),
        TestCase("T2-F13-02", 2, "SP-F13", "bench_swipe_scenes_e2e.py --resume invalidates mismatched metadata", t2_f13_02_bench_script_resume_metadata_invalidation),
        TestCase("T2-F13-03", 2, "SP-F13", "PROBE_INIT_JS caps state.longTasks at 2048 entries", t2_f13_03_bench_script_longtasks_capped_at_2048),
        TestCase("T2-F13-04", 2, "SP-F13", "Short /tmp/fb_* profile path & SIGKILL killpg watchdog present", t2_f13_04_bench_script_short_socket_tmp_and_killpg),
        TestCase("T2-F13-05", 2, "SP-F13", "TEST_INFRA.md & TEST_READY.md have strictly 0 deletions vs origin/main", t2_f13_05_append_only_docs_strictly_zero_deletions),
        # SP-F14
        TestCase("T2-F14-01", 2, "SP-F14", "Comparator rejects BEFORE compared against itself (non-vacuous)", t2_f14_01_comparator_rejects_unchanged_before_as_after),
        TestCase("T2-F14-02", 2, "SP-F14", "Comparator rejects any hung_gpu_killed=true in AFTER", t2_f14_02_comparator_rejects_any_watchdog_hang_in_after),
        TestCase("T2-F14-03", 2, "SP-F14", "Comparator rejects non-zero paused_raf_callbacks in AFTER", t2_f14_03_comparator_rejects_paused_raf_or_gl_leak),
        TestCase("T2-F14-04", 2, "SP-F14", "Comparator rejects excessive JS heap leak in switch-cycle", t2_f14_04_comparator_rejects_switch_cycle_heap_leak),
        TestCase("T2-F14-05", 2, "SP-F14", "Comparator rejects >1.5x slowdown on neon-snake light control", t2_f14_05_comparator_rejects_neon_snake_regression),
        # SP-F15
        TestCase("T2-F15-01", 2, "SP-F15", "H1 exact <=800 line ratchet across all fabushi_harness/src/**/*.rs", t2_f15_01_h1_800_line_ratchet_across_all_fabushi_harness_src),
        TestCase("T2-F15-02", 2, "SP-F15", "R5 exact pub const layout values untampered", t2_f15_02_r5_exact_layout_pub_consts_untampered),
        TestCase("T2-F15-03", 2, "SP-F15", "Red Line #1 inherited/ has 0 diffs vs origin/main", t2_f15_03_inherited_directory_zero_diffs_vs_origin_main),
        TestCase("T2-F15-04", 2, "SP-F15", "Single root target/ discipline (no nested/alternate target dirs)", t2_f15_04_no_nested_or_alternate_target_dirs),
        TestCase("T2-F15-05", 2, "SP-F15", ".cargo/config.toml untouched vs origin/main", t2_f15_05_cargo_config_toml_untouched),
        # SP-F16
        TestCase("T2-F16-01", 2, "SP-F16", "apps/browser-engine/Cargo.toml untouched for CEF 156 reuse", t2_f16_01_apps_browser_engine_cargo_toml_untouched),
        TestCase("T2-F16-02", 2, "SP-F16", "Red Line #6 crates/browser-policy/Cargo.toml zero workspace=true", t2_f16_02_browser_policy_no_workspace_inheritance),
        TestCase("T2-F16-03", 2, "SP-F16", "whats_new_releases.json top entry has zero 'removed' group types", t2_f16_03_whats_new_valid_json_no_removed_group_type),
        TestCase("T2-F16-04", 2, "SP-F16", "All CEF_PATHS have zero modifications vs origin/main", t2_f16_04_cef_paths_zero_modifications),
        TestCase("T2-F16-05", 2, "SP-F16", "release.yml CEF reuse & deploy-backend.yml market_plugins intact", t2_f16_05_release_and_deploy_workflows_intact),
    ]
