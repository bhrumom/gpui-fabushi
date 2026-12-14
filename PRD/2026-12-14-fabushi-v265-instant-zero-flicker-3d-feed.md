# Fabushi v2.65.0 — First-Principles Zero-Flicker 3D Scene Engine & TikTok-Instant Swipe Feed

- **Date**: 2026-12-14
- **Release**: `v2.65.0` (cleanly based atop `v2.64.1` [`15e38f07`])
- **Scope**: `vendor/gpui-0.2.2`, `crates/bot-browser`, `crates/fabushi_harness`, `crates/gpui_telegram_server`, `crates/gpui_telegram_desktop`

---

## 1. First-Principles Root Causes Found in `v2.64.0`

Deep auditing across GPUI, macOS AppKit/WebKit, WebGL2 runtime injection, and the local `.fapp` loopback pipeline exposed six concrete causes of flicker, sluggish swipe transitions, and runaway memory growth in `v2.64.0`:

1. **Dynamic Canvas Resizing & Unsynchronized Presentation Flicker**:
   - Injecting `desynchronized: true`, mutating `canvas.width/height` mid-session via a post-draw PID loop (which implicitly clears the default WebGL drawing buffer), skipping shadow passes temporally, and calling synchronous `getShaderParameter(COMPILE_STATUS)` inside `compileShader` caused visible black frames, torn buffers, and serial main-thread shader compilation stalls on complex Three.js `.fapp` scenes (e.g., `world-slices-xxl.fapp` with 183 shaders).
2. **GPUI-Driven Overlay Swipes Fighting Native `WKWebView` Layers**:
   - Animating swipes in GPUI (`180ms` `SwipeSpringTransition` + `show_cover_card`) while toggling native AppKit `WKWebView` visibility/frame caused main-thread paint contention, cold/warm black flashes, and ephemeral `non_persistent_data_store: true` slots that discarded HTTP, JSC bytecode, and ANGLE Metal shader caches on every launch.
3. **1,200ms + 42-FPS Prewarm Deadlock & Sync `AppShell` Re-Layout Storms**:
   - Gating neighbor prewarm on a 1.2s settle window plus `FPS >= 42` starved prewarming on heavy scenes; uncoalesced feed updates, 2ms `frameMs` telemetry jitter, and synchronous AppKit occlusion updates during `AppShell::render()` triggered repeated re-layout storms.
4. **Synchronous `fsync` & Duplicate HTML Preparation on the Local Hot Path**:
   - `PreparedDiskCache` performed synchronous index rewrites/`fsync` on cache reads and HTTP GET writes; concurrent AOT pre-prepare and live HTTP requests could duplicate HTML rewriting; server `/scenes/{id}/bundle` executed blocking SQLite I/O directly on Tokio workers without `ETag`/`304`.
5. **Main-Window GPUI Atlas VRAM Leak & CPU Copy Overhead in CEF OSR**:
   - Passing `None` to `cx.drop_image` inside `window.on_next_frame` leaked 100% of main-window `RenderImage`s because GPUI removes the active window from `cx.windows` during update; `MetalAtlas`, `BladeAtlas`, and `DirectXAtlas` `remove()` dropped map entries without returning tile space to `texture.allocator`; macOS CEF frames locked and `memcpy`d `IOSurface` buffers on CPU every frame.
6. **Synthetic `world_engine` Stage**:
   - `fabushi_harness::world_engine` and desktop `NativeWorldStage` (`⚡ 原生引擎`) could not faithfully render arbitrary Three.js `.fapp` worlds and added dead code, routes, and startup overhead.

---

## 2. `v2.65.0` Architecture & Implementation

### Track A — GPUI Zero-Copy `32BGRA` `Surface` & Atlas VRAM Leak Fix (`vendor/gpui-0.2.2`, `crates/bot-browser`, `crates/gpui_telegram_desktop`)
- **Main-Window VRAM Leak & Atlas Reclaim**: `defer_drop_exclusive_images` (`ui/mod.rs`) passes `Some(win)` to `cx.drop_image`; `MetalAtlas`, `BladeAtlas`, and `DirectXAtlas` `remove()` call `texture.allocator.deallocate(tile.tile_id.into())` prior to ref-count decrement.
- **Zero-Copy macOS `32BGRA` Metal Surface**: Added `bgra_surface_fragment` (`shaders.metal`), premultiplied `bgra_surfaces_pipeline_state` + per-frame `core_video_texture_cache.flush(0)` (`metal_renderer.rs`), and `SurfaceSource::from_iosurface_ptr` (`elements/surface.rs`).
- **Zero-Copy CEF `IOSurface` Transport**: Added RAII `RetainedIoSurface` + lazy `readback_bgra_pixels()` (`bot-browser/src/engine/frame.rs`); wired `engine_surface.rs` to `gpui::surface(...)` with `RenderImage` fallback, retained previous-tab frames across warm switches, and added `has_rendered_frame()` for `browser/workspace.rs`.

### Track B — macOS 120Hz CoreAnimation Slide Deck & Persistent `WKWebView` Cache (`native/macos_scene_deck.m`, `build.rs`, `macos_wkwebview.rs`)
- **`FabushiSceneDeckView` / `MacSceneDeck`**: Single native host `NSView` managing hardware `coverLayer` (`z = 10`, opaque `#05060B`, `CGImageSource` poster decode + GPU shimmer fallback), atomic `CATransaction` slot roles (`Active z=0`, `Prewarming z=-10`, `Parked hidden z=-20` + `WKInactiveSchedulingPolicySuspend`), 90ms `CABasicAnimation` cover crossfade, and 120Hz WindowServer `CASpringAnimation` (`stiffness=420, damping=38, mass=1`) vertical swipes.
- **Persistent Per-Slot `WKWebsiteDataStore` & Sub-ms XPC**: Switched `WkWebViewConfig::scene_slot_isolated(slot_idx)` to persistent per-slot UUID stores (`fabushi:scenes-slot-v2-{slot_idx}`), preserving HTTP, JSC bytecode, and ANGLE Metal shader caches; added hardened main-frame loopback-only `WKScriptMessageHandler` (`fabushiScene`) emitting `WkWebViewEvent::SceneBridgeJson`.

### Track C — Static-at-Boot AOT WebGL2 Governor, Poster Cache & Zero-Stall Pipeline (`crates/fabushi_harness`, `crates/gpui_telegram_server`)
- **Removed Synthetic `world_engine`**: Deleted `crates/fabushi_harness/src/world_engine/` and `/world-meta` / `/fbworld` loopback routes.
- **AOT Scene Profiler & Zero-Flicker Governor (`scene_profiler.rs`, `webgl_governor_js.rs`, `tour_bridge*.rs`)**: Zero-alloc byte profiler classifies `.fapp` HTML once (`heavy >= 55 -> 1.0x DPR / 1024 shadow`, `medium -> 1.25x`, `light -> 1.5x`) and locks `window.devicePixelRatio` before Three.js boots (`WEBGL_GOVERNOR_CACHE_EPOCH = "webgl-gov-v2-static-aot"`). Removed `desynchronized: true`, PID canvas resize, shadow-pass skipping, and synchronous `COMPILE_STATUS` flushes; mapped `gl.finish() -> gl.flush()`.
- **Auto First-Frame Poster Cache (`poster_cache.rs`)**: Lazy-opened `ScenePosterCache` (64 MiB RAM LRU + 256 MiB atomic disk LRU under `~/.fabushi/cache/scene_posters`).
- **Zero-`fsync` Read Path & Singleflight AOT (`disk_cache.rs`, `fapp_cache.rs`, `fapp_serve.rs`, `ram_stream*.rs`, `runtime_server.rs`, `routes/fabushi_scenes.rs`)**: In-memory `RwLock` index eliminates read-path `fsync`; `put_writeback` + fire-and-forget L2 `.fprep` writes keep HTTP GET free of disk stalls; `tokio::sync::watch` singleflight prevents duplicate AOT HTML work; server `/scenes/{id}/bundle` uses `spawn_blocking` + strong `ETag`/`304` + immutable `/vendor/*` caching.

### Track D — Desktop Feed Integration, Animation Guards & Re-Layout Elimination (`views/scenes/*`, `views/shell.rs`, `views/app_shell/shell_{community,scenes}.rs`)
- Deleted `native_world_stage.rs` and `⚡ 原生引擎` toggle; updated quality tier labels to honest WebGL2 tiers.
- Wired `MacSceneDeck` with `swipe_anim_until` (260ms + 265ms settle timer) and `cover_fade_until` (110ms) guards so deferred `sync_native_wkwebview` never cancels active 240ms swipes or 90ms crossfades and cold slots boot at `Prewarming` (`z = -10`) during swipes.
- Tightened neighbor prewarm to 250ms directional lookahead (`last_swipe_dir`), added one-shot 400ms first-frame JPEG poster capture for coverless scenes, quantized telemetry HUD to coarse 5-FPS buckets (`>= 2500ms` redraw throttle), deferred `AppShell::render()` occlusion updates via `window.defer`, coalesced feed batch snapshots, and wired GPU eviction on freeze snapshots.

---

## 3. Verification & Guardrail Summary

- **Automated Tests**: `fabushi_harness --lib scenes` (36/36), `bot-browser --lib engine::frame` (5/5), `gpui_telegram_server --test fabushi_scenes_routes_tests` (1/1), `gpui_telegram_desktop --test fabushi_scenes_desktop_tests` (18/18), `gpui_telegram_desktop --lib views::browser::engine_surface + components::bots` (89/89), `gpui_telegram_desktop --test browser_task_spaces_and_overlay_tests` (12/12), `cargo check -p gpui --lib` & `cargo check -p gpui_telegram_desktop --all-targets` PASS.
- **Adversarial macOS Arm64 Review**: Line-by-line Rust Edition 2024, ObjC ARC/CoreAnimation, and Metal shader sign-off verified with all 3 Critical & 5 Moderate findings fixed before tagging.
- **Repo Guardrails**: `check_opencode_guardrails.py` (6/6), `check_fabushi_harness_guardrails.py` (7/7 strict), `verify_ledger_closure.py --ci-without-upstream --skip-cargo` (Gates 1–6.6 PASS, 0 non-`dist/` Gate 6.7 violations), `clean_build_garbage.py` PASS.
