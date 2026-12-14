# Fabushi v2.66.0 — Zero-WebView Native Metal 3 / Dynamic MetalFX / Memoryless TBDR 120Hz 3D Engine, `.fbscene` v1 Zero-Copy Scene Bundles, Hardware VideoToolbox Pose-Synced Twin & 4-Slot 120Hz ProMotion Swipe Feed

- **Date**: 2026-12-14
- **Release**: `v2.66.0` (cleanly based atop `v2.65.4` [`a10c9507`]; `apps/browser-engine` retained at `2.65.4` / CEF `156.0.26.18` to reuse cached 3-OS browser engine artifacts)
- **Scope**: `assets/market_plugins/*.fapp`, `scripts/{optimize_3d_games_v266.py,bake_native_3d_scenes.py}`, `crates/fabushi_harness/src/{scenes/*,native_scene/*}`, `crates/gpui_telegram_desktop/{build.rs,native/{macos_native_3d_engine.m,macos_scene_deck.m},src/components/bots/macos_wkwebview.rs,src/views/{scenes/*,scenes_native/*},tests/{fabushi_scenes_desktop_tests.rs,native_3d_engine_tests.rs}}`

---

## 1. Motivation & Root Bottlenecks Addressed in `v2.66.0`

Even after the `v2.65.0` static-at-boot WebGL2 governor and CoreAnimation slide deck, ultra-heavy procedural 3D worlds such as `world-slices-xxl.fapp` ("世界切片 XXL · 大翻转十六国") could still drop to ~20 FPS near exterior bullet-train viaduct shots and incur WebView/ANGLE translation overhead during rapid 120Hz swipe sessions:

1. **Per-Frame CPU Canvas2D Uploads, Unculled Full-World Planar Mirrors & `RGBA32F` Bandwidth**:
   - `world-slices-xxl.fapp` redrew a `1536x1152` 2D canvas and uploaded `7.08 MB` via `texImage2D` (`ws(no)`) on every frame (`e < 44`), rendered a second full-world planar mirror pass (`Sf`, `896x576`) even on exterior train shots (`16 <= e < 44`) where the cabin mirror is invisible, re-rendered the entire 16-country shadow map (`dr`) every frame, and upgraded HDR render targets (`io`, `Pi`) to `RGBA32F` (`FloatType`) instead of `RGBA16F` (`HalfFloatType`).
   - Meanwhile, the v2 WebGL2 governor missed `2x2` boot-stub `RGBA32F` render targets, allowed unthrottled `HTMLCanvasElement` uploads, and lacked `1..<=N` loop support in `optimizeFragmentGlsl`.
2. **WebView / JS / WebGL2 / ANGLE Translation Ceiling on Flagship 3D Worlds**:
   - Running flagship procedural worlds inside `WKWebView` / Chromium WebGL2 prevents direct use of Apple Silicon `MTLStorageModeMemoryless` Tile-SRAM depth buffers, GPU Compute frustum/LOD indirect culling, `MTLBinaryArchive` precompiled Metal pipelines, and `MTLFXTemporalScaler` hardware temporal upscaling, while holding separate per-WebView FBO allocations.
3. **3-Slot Swipe Pool Eviction & Concurrent Background Prewarm Contention**:
   - A 3-slot live pool evicted `N-1` when prewarming `N+2` (causing `WKWebView` destruction/recreation on reverse swipes), waited `250 ms` even after warm promotions, and allowed outgoing slots to compete for GPU cycles during the swipe spring transition.
4. **3D GPU Spin During Rapid `< 55 ms` Swipe Flicks**:
   - Spinning up full 3D rasterization on cards the user flicks past in under `55 ms` wastes GPU thermal and memory bandwidth compared to hardware media decode (`AVFoundation` / `VideoToolbox`) paired with exact VSync pose handoff.

---

## 2. Four Architectural Transformations & Five Engineering Tracks

### Track 1 — Surgical 60–120 FPS Overhaul of `world-slices-xxl.fapp` & All 106 `.fapp` Games (`scripts/optimize_3d_games_v266.py`, `assets/market_plugins/*`)
- **`world-slices-xxl.fapp` 6-Point Bottleneck Elimination**:
  - Throttled `ws(no)` `1536x1152` Canvas2D redraw & `7.08 MB` WebGL upload inside `Ni()` to initial boot (`ws(0)`) or close interior (`e < 20 && |Δno| >= 0.25s`), preserving per-frame `ws(Q, !1)` passenger IK and `Ii.updateMatrixWorld(!0)`.
  - Downsized planar mirror `Sf` (`896x576 -> 448x288`), clamped `Lo.far = 1800`, throttled cabin mirror updates (`e < 16 && (gs % 3 === 0 || !Sf.__fbWarm)`), and culled the 2nd full-world pass 100% on exterior shots (`16 <= e < 44`).
  - Added world-space-coherent temporal shadow caching on `dr` (`u1.render(k1, So)` every 3rd frame or immediately on `|ΔP1| > 0.002`, `ΔMe > 15%`, or `So.position` shift `> Me * 0.15`).
  - Pinned live HDR color buffers `io` & `Pi` strictly to `HalfFloatType` (`Ci = 1016`, `RGBA16F`) at 50% memory bandwidth.
  - Applied 100% visually equivalent energy-compensated shaders (`Yo` `cloudDeck` `14 -> 8` steps + 2-octave `massFast`; `traceViewRay` SSR `15 -> 8` steps + `4 -> 3` binary search; `Td` Golden-Angle SSAO+Bloom `12 -> 6` taps with 2x weights; `relief()` `> 350m` derivative LOD), 3-frame `< 0.5m` `yd()` nearest-4-lamp cache, and `1.25` (`1920`) live DPR ceiling.
- **Fleet-Wide 106/106 `.fapp` Hardening & Covers**: Rewrote hardcoded `preserveDrawingBuffer: true`/`!0 -> false`, capped `4096`/`8192` live shadow maps to `2048`, healed 3 upstream JS `SyntaxError`s (`lanternfall.fapp`, `tokyo-qwen4-l.fapp`, `taj-mahal-ergo-v1.fapp`), generated deterministic `480x270` covers for all 66 previously coverless packages (`106/106` valid `coverAsset`), verified `438/438` JS units via `node --check`, and deterministically repacked (non-ZIP64) and re-signed all bundles with `fabushi-official-v1`.

### Track 2 — Layer-1 WebGL2 Governor v3 & Bidirectional `[N-1, N, N+1, N+2]` AOT Pre-Hydration (`crates/fabushi_harness/src/scenes/*`)
- **WebGL2 Governor v3 (`webgl-gov-v3-tbdr-120hz`)**:
  - Fixed `RGBA32F`/`RGB32F -> RGBA16F`/`RGB16F` downgrade blind spots on `2x2` boot stubs and square empty FBOs (`w >= 2 && h >= 2`) while exempting `1D` LUTs (`w === 1 || h === 1`) and CPU `Float32Array` data uploads.
  - Added a dynamic Canvas2D -> WebGL texture upload & mipmap coalescer (`>= 512x384`, `>= 160 ms` interval after first 2 uploads).
  - Added `extreme`-mode `0.5x` auxiliary reflection/mirror offscreen FBO scaling (`384..=1024 x 256..=1024`, clamped `>= 256`) with synced depth attachments and `viewport`/`scissor` remapping.
  - Upgraded `optimizeFragmentGlsl` v3 to handle both `0..<N` and `1..<=N` raymarch/AO loops (`threshold 12`) while skipping uniform/light array indexing and exact `/N` bound divisions.
- **Extended AOT Scene Profiler & Bidirectional Hydration**: Added `has_canvas2d_upload`, `multi_pass_count`, and `has_midpass_copy` scoring (`Ultra-heavy >= 88`, `Heavy 55..=87`, `Medium 30..=54`, `Light < 30`), `BIDIRECTIONAL_PREHYDRATE_WINDOW = 4` (`[N-1, N, N+1, N+2]`), and `< 0.1 ms` non-clobbering RAM poster seeding (`ScenePosterCache::seed_ram_shared_if_absent`).

### Track 3 — Zero-Copy `.fbscene` v1 Binary Scene Format, `O(1)` Spatial Light Grid & Atomic Pose Handoff (`crates/fabushi_harness/src/native_scene/*`, `scripts/bake_native_3d_scenes.py`)
- **`#![forbid(unsafe_code)]` `.fbscene` v1 Codec (`FBSCN001`)**: 128-byte header + 64-byte-aligned sections (`AlignedSceneBytes` supporting `64`, `4096`, and `16384` UMA page alignment for Metal `newBufferWithBytesNoCopy`), `PackedVertex32` (`32B` octahedral `snorm16` normal + `f16` UV), `InstanceBatchRecord` (`64B` `3x4` transform + scale/radius/mesh/material/LOD mask), mipmapped 2D/3D procedural textures, and SHA-256 integrity verification.
- **`O(1)` `SpatialLightGrid` & `CameraTourSpline`**: Zero-heap-allocation spatial hash returning the nearest 4 point lights (`PointLightSample`, `32B`) with orbital macro-cell fallback; `C^1` Catmull-Rom Hermite position + shortest-arc quaternion slerp tour spline emitting column-major Metal view/projection matrices.
- **`VideoTwinHandoffController`**: Holds `PlaybackTrack::HardwareVideoTwin` during `< 55 ms` rapid swipe flicks and transitions atomically on VSync to `PlaybackTrack::LiveNative3D { synced_pose, interactive }` (`Δpos = 0`, `Δquat = 0`, `Δfov = 0`) on settle or immediate user input (`PointerDown`, `Wheel`, `KeyDown`).
- **Flagship World Bakers & Atomic Cache**: Built-in AOT bakers (`world-slices-xxl`, `world-slices-xl*`, `time-slices-xl`, `spectrum-slices`) persisted atomically under `~/.fabushi/cache/native_scenes/` via `BrandConfigPaths`.

### Track 4 — Zero-WebView Native Metal 3 / Dynamic MetalFX / VideoToolbox 120Hz 3D Engine (`crates/gpui_telegram_desktop/{build.rs,native/macos_native_3d_engine.m,src/views/scenes_native/*}`)
- **macOS Native Metal 3 & Dynamic MetalFX (`FabushiNative3DEngine`)**:
  - Single shared viewport (`0 bytes` of FBO VRAM held by inactive cards) backed by a semaphore-bounded triple-buffered 256B-row-aligned `32BGRA` `IOSurface` pool handed zero-copy (`+1` `CFRetain`) to `gpui::surface(SurfaceSource::from_iosurface_ptr(...))`.
  - Apple Silicon `MTLStorageModeMemoryless` `Depth32Float` Tile-SRAM depth (`[device hasUnifiedMemory]`), persistent `MTLBinaryArchive` (`~/.fabushi/cache/fabushi_native_3d.metallib.bin`), and runtime `dlopen` + `NSClassFromString(@"MTLFXTemporalScalerDescriptor")` temporal upscaling (`0.67x -> 1.0x`) without hard-linking `MetalFX.framework`.
  - GPU Compute Gribb-Hartmann frustum culler & 3-tier distance LOD indirect drawer (`fabushi_compute_cull_instances`), `RGBA16Float` HDR color + post-pass half-res mipmapped `prevFrameHdrMipTexture` water SSR (zero mid-pass TBDR flushes), quarter-res ping-pong temporal 8-step volumetric cumulus clouds, Dual-Kawase bloom pyramid, and Narkowicz ACES filmic tonemapping.
- **Hardware VideoToolbox Twin (`FabushiVideoTwinPlayer`) & Cross-OS Fallback**: Zero-copy `AVPlayerItemVideoOutput` (`kCVPixelFormatType_32BGRA` `IOSurface`) + `CMTimeGetSeconds` pose sync on macOS, paired with a pooled `16x16` tile-binned BGRA8 `RenderImage` rasterizer (`enqueue_evicted_render_image` lifecycle) on Linux and Windows.

### Track 5 — Desktop 4-Slot 120Hz ProMotion Deck, `40 ms` Cascade & Native 3D Stage Integration (`native/macos_scene_deck.m`, `macos_wkwebview.rs`, `src/views/scenes/*`)
- **4-Slot Live Pool & `40 ms` Staggered Cascade**: Expanded `MAX_LIVE_POOL_SLOTS` from `3 -> 4` (`[N-dir, N, N+dir, N+2*dir]`), triggered lookahead prewarming `40 ms` after warm promotions (`250 ms` on cold boots), cascaded 1-at-a-time from `N+dir` (`FirstFrameReady` -> `0%` GPU pause) to `N+2*dir`, and froze outgoing `rAF`/WebGL/WebAudio at millisecond 0 (`freeze_outgoing_slot_immediately`).
- **macOS 120Hz ProMotion & Verified Cold-Jump Covers**: Enabled `kCAFilterTrilinear` hardware upscaling, `CASpringAnimation` (`stiffness=460, damping=40, mass=1, 195ms`), and `CAFrameRateRangeMake(60, 120, 120)` on macOS 12+, plus non-blocking Ed25519-verified `.fapp` cover extraction (`256`-entry bounded LRU) pushed mid-glide without cancelling active swipe animations.
- **Seamless `ScenesWorkspace` Integration**: Auto-activates `Native3DStageEngine` at millisecond 0 for flagship 3D worlds while parking `MacSceneDeck` / `CefEngineSurface` and preserving clean GPUI keyboard focus ownership across macOS, Linux, and Windows.

---

## 3. Verification & Guardrail Summary

- **Fleet & AOT Bakers**: `python3 scripts/optimize_3d_games_v266.py --verify-only` (`106/106` PKZIP/SHA-256/Ed25519/SAST/covers PASS, `438/438` `node --check` PASS); `python3 scripts/bake_native_3d_scenes.py --self-test` PASS.
- **Native ABI & Cargo Suites**: `clang -fsyntax-only -std=c11 -Wall -Wextra -Werror` on `macos_native_3d_engine.m` (`18/18` FFI, `11/11` MSL kernels, `5/5` `_Static_assert`s) & `macos_scene_deck.m` (`9/9` FFI) PASS; `fabushi_harness --lib scenes` (`39/39`), `fabushi_harness --lib native_scene` (`7/7`), `fabushi_harness --lib apps` (`104/104`), `gpui_telegram_desktop --test fabushi_scenes_desktop_tests` (`20/20`), `gpui_telegram_desktop --test native_3d_engine_tests` (`5/5`), `gpui_telegram_desktop --test browser_task_spaces_and_overlay_tests` (`14/14`), `gpui_telegram_server --test fabushi_scenes_routes_tests` (`1/1`), `cargo check --offline --locked -p gpui_telegram_desktop --all-targets` PASS.
- **Mandatory Guardrails**: `clean_build_garbage.py` CLEAN; `check_opencode_guardrails.py` (`6/6` PASS); `check_fabushi_harness_guardrails.py` (`7/7` strict PASS, all 381 files `<= 799 <= 800` lines); `verify_ledger_closure.py --ci-without-upstream --skip-cargo` (Gates `1–6.6` + `CAP-01..05` PASS); `TEST_INFRA.md` & `TEST_READY.md` strictly append-only (`0` deletions).
