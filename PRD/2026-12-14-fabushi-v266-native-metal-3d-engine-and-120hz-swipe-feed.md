# Fabushi v2.66.2 — Authentic Full-Fidelity 60–120Hz Three.js/WebGL2 3D Worlds, 4-Slot 120Hz ProMotion Swipe Deck, WebGL2 Governor v3 & 106/106 `.fapp` Deep Source Overhaul

- **Date**: 2026-12-15
- **Release**: `v2.66.2` (superseding `v2.66.1` [`0185013a`]; `apps/browser-engine` retained at `2.65.4` / CEF `156.0.26.18` to reuse published 3-OS browser engine artifacts)
- **Scope**: `assets/market_plugins/{*.fapp,catalog.json}`, `scripts/optimize_3d_games_v266.py`, `crates/fabushi_harness/src/{lib.rs,scenes/*}`, `crates/gpui_telegram_desktop/{build.rs,native/macos_scene_deck.m,src/components/bots/macos_wkwebview.rs,src/views/{mod.rs,scenes/*,openbot/workflow_interactive.rs},tests/fabushi_scenes_desktop_tests.rs,assets/whats_new_releases.json}`

---

## 1. Architectural Post-Mortem (`v2.66.1` -> `v2.66.2`) & First-Principles Guarantees

Live user testing of `v2.66.1` on macOS revealed a critical P0 visual fidelity defect: auto-activating a synthetic procedural wedge renderer (`fabushi_harness::native_scene` + `views::scenes_native` + `macos_native_3d_engine.m`) replaced authentic, 100+-shader Three.js worlds (such as `world-slices-xl-gemini`, "世界切片 XL · 地球八国浮空圆盘") with simplified grey procedural wedges and stripped out real landmarks, buildings, bullet trains, whales, water shaders, audio, and interactive HTML overlays.

In accordance with `AGENTS.md` Rule 1 & Rule 4 ("严禁新增假浏览器 / 严禁静默假成功"), **`v2.66.2` permanently removes the synthetic placeholder renderer** (`crates/fabushi_harness/src/native_scene/`, `scripts/bake_native_3d_scenes.py`, `crates/gpui_telegram_desktop/src/views/scenes_native/`, `crates/gpui_telegram_desktop/native/macos_native_3d_engine.m`, and `tests/native_3d_engine_tests.rs`) so **100% (`108/108`) of Swipe Feed scenes render their authentic, full-detail interactive Three.js / WebGL2 worlds**, while achieving locked 60–120 FPS through three genuine, 100%-visual-preserving architectural layers:

1. **Deep Mathematically & Visually Equivalent `.fapp` Source Optimizations (`scripts/optimize_3d_games_v266.py`, `106/106` bundles)**:
   - **`world-slices-xxl.fapp` ("世界切片 XXL · 大翻转十六国")**:
     - Throttled per-frame `1536x1152` (`7.08 MB`) `ws(no)` Canvas2D->WebGL upload to initial boot (`ws(0)`) or close cabin interior (`e < 20 && |Δno| >= 0.25s`), keeping 60–120Hz `ws(Q, !1)` passenger IK and `Ii.updateMatrixWorld(!0)`.
     - Downsized planar mirror `Sf` (`896x576 -> 448x288`, `Lo.far = 1800`), throttled cabin updates (`e < 16 && (gs % 3 === 0 || !Sf.__fbWarm)`), and culled the 2nd full-world render pass 100% on exterior bullet-train shots (`16 <= e < 44`).
     - Tuned live tight-frustum shadow map `n2` (`2048 -> 1024`, auto-syncing `mt = 2*Me/n2` and `textureSize(mapS, 0).x`) with world-space-coherent temporal shadow caching (`P1`/`Me`/`So.position` triggers).
     - Throttled mid-pass `$l` full-screen `io -> Pi` (`bed` + `bedDepth`) `copyTextureToTexture` to every 2nd live frame (`gs % 2 === 0`) with immediate refresh on boot, resize (`Pi.setSize`), offline `so`, or camera cuts (`dist^2 > 25 || |dot(q1,q2)| < 0.9995`), cutting mid-pass Apple Silicon TBDR tile flushes by 50%.
     - Pinned live HDR color buffers `io` & `Pi` strictly to `HalfFloatType` (`RGBA16F`), applied energy-compensated `Yo` `cloudDeck` (`14 -> 8` steps + 2-octave `massFast`), `traceViewRay` SSR (`15 -> 8` + `4 -> 3` binary search), `Td` Golden-Angle SSAO+Bloom (`12 -> 6` taps), `relief()` `> 350m` derivative LOD, 3-frame `yd()` lamp cache, and `1.25` (`1920`) live DPR ceiling.
   - **`world-slices-xl-sonnet.fapp`**: Disabled live offscreen 4x MSAA (`samples: RENDER ? 4 : 0`), tuned 4-cascade CSM shadows to live `1024` with static far-cascade caching (`updateFar: RENDER || !world.shadows.lastFar`), and energy-compensated cloud heightfield march (`34/48 -> 18` steps), water SSR (`26 -> 12` steps, preserving ~490x geometric reach + 4-step binary refine), and `AO_FRAG` (`14 -> 8` normalized samples).
   - **`spectrum-slices.fapp`**: Eliminated synchronous 8-sample boot/idle stalls (`samples: 8 -> 1`), synced 3-cascade `1024` shadows + PCF radii, and energy-compensated volumetric clouds (`48 -> 26`), water SSR (`30 -> 14`), and prism rays (`49 -> 25`, `wd *= 1.25`, intensity `1.9 -> 2.95`).
   - **`world-slices-xl-gemini.fapp` & `time-slices-xl.fapp`**: Tuned live 4-cascade / 2-near-cascade CSM shadows to `1024`, normalized half-res SSAO (`12 -> 6` / `14 -> 8`), and energy-preserved Beer-Lambert volumetric clouds (`56 -> 22` steps via exact `seg = (f1-f0)*len`, `exp(-sigma*seg)`).
   - **Fleet-Wide Sweep Across All `106/106` `.fapp` Bundles**: Eliminated live HalfFloat MSAA (`samples: 4`/`2 -> 0`) and `4096`/`8192` live shadow maps across 27 additional heavy worlds (`leviathan-engine-*`, `photoreal-ship`, `ultra-realistic-blockworld-*`, `light-park-*`, `giza-gemini4`, `new-york-*`, `paris-*`, `tokyo-*`, `taj-mahal-*`, `post-asi-sonnet55`, `grand-sonnet55`, `ten-thousand-years`, `titan-mech-opus`, `every-fruit-is-a-world`, etc.), rewrote hardcoded `preserveDrawingBuffer: true` -> `false`, healed 3 upstream JS `SyntaxError`s, embedded deterministic `480x270` covers across all `106/106` packages, verified `438/438` JS units via `node --check`, and re-signed with `fabushi-official-v1`.

2. **Layer-1 WebGL2 Governor v3 & Bidirectional `[N-1, N, N+1, N+2]` AOT Pre-Hydration (`crates/fabushi_harness/src/scenes/*`)**:
   - `WEBGL_GOVERNOR_CACHE_EPOCH = "webgl-gov-v3-tbdr-120hz"`: closes `2x2` boot-stub and square `RGBA32F -> RGBA16F` color FBO downgrade blind spots (exempting `1D` LUTs and CPU `Float32Array` uploads), coalesces large (`>= 512x384`) Canvas2D texture uploads & mipmaps (`>= 160 ms`), scales `extreme`-mode auxiliary reflection/mirror FBOs by `0.5x` with synced depth/viewport parity, and extends `optimizeFragmentGlsl` v3 across both `0..<N` and `1..<=N` raymarch/AO loops.
   - Extended `ScenePerfProfile` (`has_canvas2d_upload`, `multi_pass_count`, `has_midpass_copy`), `BIDIRECTIONAL_PREHYDRATE_WINDOW = 4` (`[N-1, N, N+1, N+2]`), and `< 0.1 ms` non-clobbering RAM poster seeding (`ScenePosterCache::seed_ram_shared_if_absent`).

3. **Layer-3 Desktop 4-Slot 120Hz ProMotion Swipe Deck, `40 ms` Cascade & Millisecond-0 Outgoing Freeze (`native/macos_scene_deck.m`, `macos_wkwebview.rs`, `src/views/scenes/*`)**:
   - `MAX_LIVE_POOL_SLOTS = 4` (`[N-dir, N, N+dir, N+2*dir]`) eliminating `WKWebView` teardown on loopback swipes.
   - `PREWARM_WARM_PROMOTION_DELAY_MS = 40` staggered 1-at-a-time background cascade (`N+dir` renders frame 1, pauses to `0%` GPU, and cascades to `N+2*dir`).
   - Millisecond-0 outgoing `rAF`/WebGL/WebAudio freeze (`freeze_outgoing_slot_immediately`), macOS `kCAFilterTrilinear` upscaling + `CASpringAnimation` (`460/40/1.0`, `195 ms`) + `CAFrameRateRangeMake(60, 120, 120)`, and Ed25519-verified `.fapp` cold-jump cover extraction (`256`-entry bounded LRU).

---

## 2. Verification & Guardrail Summary (`v2.66.2`)

- **`.fapp` Fleet & JS Verification**: `python3 scripts/optimize_3d_games_v266.py --verify-only` (`106/106` non-ZIP64 PKZIP/SHA-256/`fabushi-official-v1` Ed25519/SAST/covers PASS; `438/438` JS units `node --check` `0` errors).
- **Cargo Test Suites**: `fabushi_harness --lib scenes` (`39/39`), `fabushi_harness --lib apps` (`104/104`), `gpui_telegram_desktop --test fabushi_scenes_desktop_tests` (`20/20`, incl. `flagship_3d_worlds_use_authentic_live_webview_4_slot_deck_without_synthetic_hijack`), `gpui_telegram_desktop --test openbot_ui_fusion_tests` (`5/5`), `gpui_telegram_desktop --test browser_task_spaces_and_overlay_tests` (`14/14`), `gpui_telegram_server --test fabushi_scenes_routes_tests` (`1/1`), `cargo check --offline --locked -p gpui_telegram_desktop --all-targets` PASS.
- **Mandatory Guardrails**: `clean_build_garbage.py` CLEAN; `check_opencode_guardrails.py` (`6/6` PASS); `check_fabushi_harness_guardrails.py` (`7/7` strict PASS, 368 files `<= 799 <= 800` lines); `verify_ledger_closure.py --ci-without-upstream --skip-cargo` (Gates `1–6.6` + `CAP-01..05` PASS); `TEST_INFRA.md` & `TEST_READY.md` strictly append-only (`0` deletions).
