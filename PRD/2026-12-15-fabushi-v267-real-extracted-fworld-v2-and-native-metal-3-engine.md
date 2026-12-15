# Fabushi v2.67.0 — Real Extracted `.fworld` v2 (`FBWLD002`) Scene-Graph Compiler & Zero-WebView Native Metal 3 120Hz Engine

- **Date**: 2026-12-15
- **Release**: `v2.67.0` (superseding `v2.66.2` [`bf311959`]; `apps/browser-engine/Cargo.toml` intentionally preserved at `2.65.4` / CEF `156.0.26.18` to reuse published 3-OS browser engine artifacts)
- **Scope**:
  - Offline Scene-Graph Compiler & Compiled 14-World Fleet: `scripts/compile_fworld.mjs`, `scripts/compile_fworld_fleet.py`, `assets/market_worlds/{*.fworld,manifest.json}`
  - Layer-1 Canonical Runtime (`#![forbid(unsafe_code)]`): `crates/fabushi_harness/{Cargo.toml,src/lib.rs,src/fworld/{mod,format,pod,codec,encoder,camera_spline,rig,light_grid,store,tests}.rs}`
  - Layer-3 Native Metal 3 + Cross-Platform Stage Engine: `crates/gpui_telegram_desktop/{build.rs,native/macos_fworld_engine.m,src/views/{mod.rs,fworld_stage/{mod,ffi,camera,cpu_raster,stage_engine}.rs},tests/fworld_engine_tests.rs}`
  - Layer-3 Swipe Feed Routing, Streaming & Cache Hardening: `crates/gpui_telegram_desktop/src/views/{scenes/{state,workspace,render_stage}.rs,app_shell/shell_scenes.rs}`, `crates/gpui_telegram_desktop/tests/fabushi_scenes_desktop_tests.rs`
  - Layer-3 Cloud Delivery & Deployment: `crates/gpui_telegram_server/src/{routes/fabushi_scenes.rs,server.rs}`, `.github/workflows/deploy-backend.yml`
  - Release Packaging & Metadata: `Cargo.toml`, `Cargo.lock`, `scripts/macos/{FabushiInstaller.swift,generate_dmg_background.py}`, `scripts/windows/FabushiSetup.iss`, `crates/gpui_telegram_desktop/assets/whats_new_releases.json`

---

## 1. Architectural Motivation & Core Guarantees

`v2.66.2` restored authentic Three.js / WebGL2 visuals by eliminating the `v2.66.1` synthetic procedural wedge renderer. However, rendering multi-million-triangle 3D worlds inside `WKWebView` / Chromium WebGL2 still incurs browser compositor overhead, ANGLE translation, JavaScript GC pauses, and per-slot WebView memory duplication.

**Fabushi `v2.67.0`** delivers both **100% authentic scene geometry/landmarks/animations** AND **zero-WebView native 120Hz Metal 3 execution** without a single synthetic wedge:

1. **Offline Real Three.js Scene-Graph Compiler -> `.fworld` v2 (`FBWLD002`)** (`scripts/compile_fworld.mjs`, `scripts/compile_fworld_fleet.py`):
   - Executes each authentic `.fapp` Three.js scene offline in Node.js v22 with headless DOM/Canvas2D/WebGL2 shims, native `node:worker_threads` Blob workers, offline `/vendor/three@0.180.0/*` ESM hooks, and an inline `WebGLRenderer.render` spy.
   - Extracts real deduplicated triangle meshes, oct-encoded normals, linear vertex colors (baking authentic geological rock/canyon/river/whale/ocean-aquarium shaders cleanly with zero neon artifacts), 64-byte `3x4` instance transforms, dynamic hierarchy rig keyframes (continent Great-Turn blades, Shinkansen bullet train cars, whales, moving vehicles/boats), Catmull-Rom + shortest-arc quaternion camera tour splines, practical point lights, and country bookmarks.
   - Serializes into 64-byte aligned, zstd-compressed `FBWLD002` binary containers with dual outer + inner (`128..EOF`) SHA-256 digests (`<= 64 MiB` compressed / `<= 192 MiB` raw caps).
   - **14 Real Compiled Worlds (`assets/market_worlds/`, `59.86 MiB` / `62,770,391` bytes total)**:

| Slug | Size (zstd) | Raw (MB) | Meshes | Vertices | Instances | World Tris | Colors | Dyn Tracks | Cam Keys (Dur) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `world-slices-xxl` | 12.26 MiB | 49.83 | 3,600 | 719,971 | 214,157 | 13,150,231 | 1,415 | 32 | 385 (192s) |
| `world-slices-xl-gemini` | 3.97 MiB | 19.10 | 6,786 | 479,927 | 30,663 | 1,950,214 | 365 | 48 | 201 (100s) |
| `world-slices-xl-sonnet` | 17.82 MiB | 77.92 | 1,175 | 1,859,019 | 1,229 | 3,094,149 | 373 | 48 | 201 (100s) |
| `time-slices-xl` | 4.28 MiB | 11.66 | 133 | 325,849 | 133 | 365,365 | 76 | 0 | 65 (100s) |
| `spectrum-slices` | 9.35 MiB | 24.61 | 864 | 500,664 | 42,118 | 3,518,499 | 322 | 48 | 65 (40s) |
| `snow-globe` | 3.49 MiB | 9.99 | 250 | 219,997 | 4,383 | 1,562,929 | 262 | 48 | 81 (40s) |
| `music-box-city` | 2.82 MiB | 7.10 | 356 | 219,522 | 732 | 207,885 | 322 | 0 | 65 (45s) |
| `taj-mahal-opus` | 1.82 MiB | 9.19 | 23 | 270,986 | 10,159 | 338,288 | 59 | 44 | 65 (14s) |
| `giza-opus` | 1.96 MiB | 10.14 | 12 | 112,146 | 113,872 | 5,062,746 | 155 | 0 | 81 (40s) |
| `giza-gemini4` | 0.41 MiB | 1.99 | 13 | 8,485 | 25,612 | 3,062,900 | 235 | 48 | 65 (14s) |
| `tokyo-qwen4-h` | 0.43 MiB | 2.38 | 794 | 62,825 | 3,315 | 111,814 | 119 | 48 | 65 (12s) |
| `tokyo-qwen4-l` | 0.86 MiB | 3.72 | 1,767 | 88,959 | 7,498 | 202,490 | 115 | 48 | 65 (12s) |
| `paris-qwen4-h` | 0.12 MiB | 0.57 | 106 | 5,635 | 4,650 | 1,361,254 | 66 | 31 | 81 (40s) |
| `paris-tinsel` | 0.27 MiB | 1.26 | 112 | 9,291 | 13,228 | 2,713,804 | 156 | 48 | 81 (40s) |

2. **Layer-1 Canonical `.fworld` v2 Runtime (`crates/fabushi_harness/src/fworld/*`, `#![forbid(unsafe_code)]`)**:
   - Strict zero-copy 64-byte aligned container (`AlignedWorldBytes`, `OwnedFWorld`), POD layouts (`FWorldHeader` 128B, `FWorldMeshDesc` 48B, `FWorldVertex24` 24B, `FWorldInstance64` 64B, `FWorldLight` 32B, `FWorldNodeKeyframe` 44B, `FWorldCameraKey` 40B), `CameraPose` spline evaluator, dynamic rig matrix evaluator (`evaluate_node_matrices_into`), `O(1)` `SpatialLightGrid::query_nearest_4`, and `FWorldStore` bounded local/cloud cache (`~/.fabushi/cache/fworlds/`).
   - Embeds `BUILTIN_FWORLD_MANIFEST_JSON` (`assets/market_worlds/manifest.json`) so fresh DMG installs recognize all 14 compiled `.fworld` slugs and SHA-256 digests at millisecond 0 without waiting for a cold network manifest fetch.

3. **Zero-WebView Native Metal 3 GPU-Driven 120Hz Engine (`macos_fworld_engine.m` + `views/fworld_stage/*`)**:
   - **Single Shared Viewport FBO Pool**: Triple-buffered 256B-aligned `32BGRA` `IOSurfaceRef` pool presented zero-copy through `gpui::surface` (`ObjectFit::Cover`), keeping inactive Swipe Feed cards at `0` GPU FBO bytes, with a 3-slot race-free dynamic node-matrix ring.
   - **Apple Silicon TBDR & GPU-Driven Indirect Pipeline**: `MTLStorageModeMemoryless` depth when MetalFX is inactive, universal `dispatchThreadgroups:` GPU Compute Gribb-Hartmann frustum + screen-size (`> 0.65px`) culling into `MTLDrawIndexedPrimitivesIndirectArguments`, `1024x1024` texel-snapped hardware PCF shadow map (always deterministically cleared to `1.0` on `updateShadow`), `MTLBinaryArchive` (`macOS 11+`), atmospheric sky + scale-adaptive 8-step volumetric cumulus cloud deck, 24 authentic procedural PBR/water/rock/town/leaf/whale/train shaders, read-only depth translucent ocean aquarium pass (`_depthReadOnlyLess`), half-res Dual-Kawase bloom, ACES tonemapping, and dynamic `dlopen` Apple `MTLFXTemporalScaler` (`0.72x -> 1.0x`, `CFBridgingRelease` ARC-safe, zero `MetalFX` hard-link).
   - **Cross-Platform Parity**: Linux and Windows automatically execute the tile-binned CPU native rasterizer (`cpu_raster.rs`) presented via pooled `RenderImage` with `enqueue_evicted_render_image`, sharing the identical camera rig, dynamic tracks, and 24-material palette.

4. **Millisecond-0 Fresh-DMG Streaming, Zero-WebView Focus Safety & `.fapp` RAM SHA-256 Cache Fix**:
   - Compiled `.fworld` slides route directly to `FWorldStageEngine` (`is_fworld_active() == true`, `should_display_native_webview() == false`, `should_native_webview_own_keyboard() == false`, `is_live_cef_stage_focused() == false`) with 100% download bandwidth prioritized to active slide `N` via `GET /api/v1/fabushi/worlds/{slug}` (strong `ETag`/`304`, `x-fabushi-fworld-sha256`, path-traversal rejection, `spawn_blocking`).
   - Background `[N+1, N+2, N-1]` neighbor preloading populates `~/.fabushi/cache/fworlds/` and RAM LRU with `0` GPU FBO bytes; explicit offline/network failures cleanly fall back to `.fapp` WebView only on error.
   - Full interactive controls: Orbit drag, Scroll zoom, 6DoF `WASD`/`Arrows`/`QE`/`Shift`, `C` Ride Shinkansen Train, `B` Great-Turn, `T`/`Space`/`R` Auto-Tour controls, `1..9` bookmarks, and top HUD badge `⚡ .fworld 原生引擎 · {FPS} FPS` (`· MetalFX`).
   - Non-`.fworld` slides (`全球法布施`, 2D Canvas games, `HostedUrl`) remain untouched on the 4-slot 120Hz WebView deck; `.fapp` RAM mount cache now validates both `version` AND `expected_sha256` so updated UI miniapps refresh cleanly without stale assets.
   - Cloud backend deployment (`.github/workflows/deploy-backend.yml`) atomically publishes `assets/market_worlds/` to `/opt/fabushi/market_worlds` on GCP/SSH hosts.

---

## 2. Verification & Guardrail Summary (`v2.67.0`)

- **`.fworld` v2 Fleet Verification**: `python3 scripts/compile_fworld_fleet.py --verify-only` (`14/14` real compiled bundles PASS zstd + `FBWLD002` header + outer/inner SHA-256 + 64B alignment + visual richness checks; `59.86 MiB` total).
- **Visual Render Verification**: `960x540` real-world PNG snapshots verified across `world-slices-xxl.fworld` (`t=0s` Shinkansen + viaduct + marine whale, train-ride chase cam, `t=12s` 8-continent vista with zero neon stripes) and `world-slices-xl-gemini.fworld` (`t=0s` crisp sunlit sky over Mt. Fuji, Giza pyramids, Red Rock Canyon, Uluru, Sydney Harbour Bridge, Alps).
- **macOS arm64 ObjC ARC / Metal 3 / C-ABI Audit**: `clang -x c -DFABUSHI_FWORLD_C_ABI_ONLY -fsyntax-only -std=c11 -Wall -Wextra -Werror` PASS (`0` warnings, `0` ARC `alloc*`/`new*`/`copy*`/`mutableCopy*` collisions across all `native/*.m`, `0` `MetalFX` hard-links, `4/4` universal `dispatchThreadgroups:`).
- **Cargo Test Suites**: `fabushi_harness --lib fworld` (`8/8` PASS), `gpui_telegram_desktop --test fabushi_scenes_desktop_tests` (`24/24` PASS), `--test fworld_engine_tests` (`5/5` PASS), `--test openbot_ui_fusion_tests` (`5/5` PASS), `gpui_telegram_server --test fabushi_scenes_routes_tests` (`1/1` PASS), `cargo check --offline --locked -p gpui_telegram_desktop --all-targets` PASS.
- **Mandatory Guardrails**: `clean_build_garbage.py` CLEAN; `check_opencode_guardrails.py` (`6/6` PASS); `check_fabushi_harness_guardrails.py` (`7/7` PASS); `verify_ledger_closure.py --ci-without-upstream --skip-cargo` (Gates `1–6.6` + `CAP-01..05` PASS); `TEST_INFRA.md` & `TEST_READY.md` strictly append-only (`0` deletions).
