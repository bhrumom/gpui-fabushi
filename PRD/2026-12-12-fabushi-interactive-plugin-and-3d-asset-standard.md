# Fabushi Interactive Plugin, Game & 3D Asset Package Standard (`fabushi.app/v1`)

> **Date**: 2026-12-12  
> **Status**: Active Normative Specification (Layer 1 `fabushi_harness` & Wire Protocol `gpui_telegram_proto`)  
> **Scope**: Unified packaging, security, offline 3D vendor runtime, camera-tour takeover bridge, Plugin Market distribution, and direct "刷一刷" live playback across Desktop (macOS / Linux / Windows), Server, CLI, and Bot Co-Creation.

---

## 1. Architectural Vision & Unified Plugin Taxonomy

Fabushi treats **every renderable interactive experience**—UI MiniApps (such as `全球法布施` `com.fabushi.global-dharma`), real-time 3D scenes & worlds (`World Slices XL`, voxel dioramas, WebGPU shaders), playable 3D/2D games (both offline `.fapp` bundles and online `HostedUrl` Web Games), and 2D interactive animations—under **one canonical package standard (`fabushi.app/v1`)** served by **one Layer-1 kernel (`crates/fabushi_harness`)**.

There are **zero** parallel plugin runtimes, separate game-only stores, or static click-to-play gate walls. Every UI-capable plugin in the Plugin Market or installed locally is directly mountable and live-playable inside the left-rail **"刷一刷" (Swipe Feed)** workspace.

| `assetKind` (`snake_case`) | Chinese Label | Distribution Track | Typical `renderEngine` | Default Swipe-Feed Entry Mode | Representative Examples |
|---|---|---|---|---|---|
| `ui_plugin` | UI 插件 | `fappBundle` / `hostedUrl` | `wasm_ui`, `dom` | Direct interactive (`explore`) | `全球法布施` (`com.fabushi.global-dharma`), interactive utilities |
| `scene3d` | 3D 场景 | `fappBundle` | `three_js`, `web_gl2`, `web_gpu` | Auto-tour (`browse`) with seamless canvas-drag takeover | `World Slices XL`, `World Slices XXL`, `Time Slices XL`, `Dark-Fantasy Castle`, voxel dioramas |
| `game3d` | 3D 游戏 | `fappBundle` | `three_js`, `web_gl2`, `web_gpu` | Direct interactive (`explore`) unless explicit tour exists | `Ascendant`, `Prismhold: Realms`, `Pinball City`, `Titan Mech` |
| `game2d` | 2D 游戏 | `fappBundle` | `canvas2d`, `dom` | Direct interactive (`explore`) | `霓虹贪吃蛇` (`community.fabushi-studio.neon-snake`), arcade Canvas2D games |
| `animation2d` | 2D 动画 | `fappBundle` | `canvas2d` | Auto-loop (`browse`) with pause/resume | Interactive 2D animated shorts & particle toys |
| `web_game` | 在线 Web 游戏 | `hostedUrl` | `dom`, `three_js`, `canvas2d` | Direct interactive in origin-isolated WebView | Online HTTPS WebGL/HTML5 Web Games & verified Web Apps |

**Headless plugins** (pure MCP connectors, Skills, or background Automations with no UI entrypoint and `hasUi: false`) remain first-class citizens of the Plugin Market and Agent Tool Catalog, and are deterministically filtered out of the "刷一刷" swipe feed via `FabushiAppManifestV1::is_swipe_feed_eligible()`.

---

## 2. `fabushi.app/v1` Interactive & Camera Tour Manifest Schema

All fields below are **strictly additive** on `FabushiAppManifestV1` (zero `#[serde(deny_unknown_fields)]`) and mirrored identically between:
- Layer 1 Kernel: `crates/fabushi_harness/src/apps/interactive_spec.rs` (re-exported via `fabushi_harness::apps::*` and `fabushi_harness::apps::manifest::*`)
- Wire Protocol: `crates/gpui_telegram_proto/src/miniapp_package_contracts.rs` (re-exported via `gpui_telegram_proto::*`)

### 2.1 Canonical JSON Schema (`manifest.interactive` & `manifest.interactive.tour`)

```json
{
  "schema": "fabushi.app/v1",
  "id": "io.fabushi.showcase.world-slices-xl",
  "slug": "world-slices-xl",
  "name": "World Slices XL",
  "version": "1.0.0",
  "category": "entertainment",
  "trustTier": "verified",
  "distributionKind": "fappBundle",
  "entry": {
    "webDir": "ui/web",
    "webIndex": "ui/web/index.html"
  },
  "network": {
    "allowHosts": [],
    "allowSubdomains": false,
    "allowLocalhost": false
  },
  "interactive": {
    "hasUi": true,
    "swipeFeedEligible": true,
    "assetKind": "scene3d",
    "renderEngine": "three_js",
    "recommendedAspect": "16:9",
    "offlineReady": true,
    "requiresPointerLock": false,
    "hasAudio": true,
    "coverAsset": "assets/cover.jpg",
    "controlsHint": "自动游览中 · 拖动/滚轮随时接管视角 · T 重播游览",
    "sourceAttribution": "RezAIT00/agent-demos (prompts/world-slices-xl)",
    "tour": {
      "supported": true,
      "autoPlayOnFeed": true,
      "durationSecs": 100.0,
      "loops": true,
      "mode": "director_api",
      "hotkey": "KeyT",
      "triggerSelector": null,
      "pauseSelector": null,
      "stopsOnUserInput": true
    }
  }
}
```

### 2.2 Enum Wire Values & Compatibility Aliases

| Rust Type | Canonical Serde Wire Strings (`snake_case`) | Accepted Deserialization Aliases |
|---|---|---|
| `InteractiveAssetKind` | `ui_plugin`, `scene3d`, `game3d`, `game2d`, `animation2d`, `web_game` | `scene_3d`, `game_3d`, `game_2d`, `animation_2d` |
| `InteractiveRenderEngine` | `dom`, `three_js`, `web_gl2`, `web_gpu`, `canvas2d`, `wasm_ui` | `threejs`, `webgl2`, `web_gl_2`, `webgpu`, `canvas_2d` |
| `CameraTourMode` | `none`, `auto_detect`, `director_api`, `hotkey`, `play_button`, `auto_loop`, `custom_hook` | — |

### 2.3 Backwards-Compatible UI & Swipe-Feed Predicates

Both `fabushi_harness::apps::FabushiAppManifestV1` and `gpui_telegram_proto::FabushiAppManifestV1` implement:

- **`has_ui(&self) -> bool`**:
  - When `manifest.interactive` is `Some(spec)`: returns `spec.has_ui` (allows explicit opt-out for headless packages).
  - When `manifest.interactive` is `None` (legacy manifests such as `com.fabushi.global-dharma`): returns `true` iff any of `entry.web_index`, `entry.web_dir`, `entry.fallback_web_url` is non-empty, or `distribution_kind == AppDistributionKind::HostedUrl`.
- **`is_swipe_feed_eligible(&self) -> bool`**:
  - When `manifest.interactive` is `Some(spec)`: returns `spec.has_ui && spec.swipe_feed_eligible`.
  - When `manifest.interactive` is `None`: delegates to `self.has_ui()`.
- **`AppCatalogItemDto`**:
  - Exposes `#[serde(default)] pub has_ui: bool` and `#[serde(default, skip_serializing_if = "Option::is_none")] pub interactive: Option<InteractivePluginSpec>` populated server-side from each package's stored `manifest_json` on `GET /api/v1/fabushi/apps/catalog` (supporting optional `?has_ui=true&swipe_feed=true` filtering).

### 2.4 Manifest Validation Invariants (`validate_interactive_spec`)

Enforced automatically inside `fabushi_harness::apps::validate_manifest`:
1. `interactive.coverAsset` (when `Some`) MUST pass `validate_safe_archive_rel_path` (POSIX relative path, no `..`, no leading `/`, no Windows device names, no NUL/control characters).
2. `interactive.tour.durationSecs` (when `Some`) MUST be strictly positive and finite (`dur.is_finite() && dur > 0.0`).
3. `recommendedAspect` (≤ 32 chars), `controlsHint` (≤ 240 chars), `sourceAttribution` (≤ 240 chars), `tour.hotkey` (≤ 32 chars), `tour.triggerSelector` (≤ 256 chars), and `tour.pauseSelector` (≤ 256 chars) MUST contain zero Unicode BiDi overrides or invisible/control smuggling characters.

### 2.5 `.fapp` Archive Layout & Hard Limits

`logic/plugin.wasm` and `ui/schema.json` are **100% optional**; pure web/3D/game `.fapp` bundles require only `manifest.json`, `integrity.sha256`, `ui/web/index.html`, and optional sibling assets:

```text
<slug>-<version>.fapp  (deterministic Deflate ZIP, no ZIP64, no symlinks)
├── manifest.json            # fabushi.app/v1 with `interactive` & `tour`
├── integrity.sha256         # Sorted `<sha256>  <rel_path>\n` covering every payload file
├── signature.ed25519        # Ed25519 signature over exact bytes of `integrity.sha256`
├── ui/
│   └── web/
│       ├── index.html       # Entrypoint with offline `/vendor/three@0.180.0/...` imports
│       └── ...              # Optional split JS/CSS/WGSL/GLSL/WASM modules
└── assets/
    ├── cover.png            # Optional market card cover (`interactive.coverAsset`)
    └── ...                  # Optional `.glb`, `.gltf`, `.webp`, `.mp3`, `.ogg`, `.woff2`
```

- Hard archive bounds (`fabushi_harness::apps::package`): `MAX_FAPP_FILES = 1024`, `MAX_FAPP_COMPRESSED_BYTES = 64 MiB`, `MAX_FAPP_UNCOMPRESSED_BYTES = 128 MiB`, `MAX_FAPP_SINGLE_FILE_BYTES = 32 MiB`, zip-bomb ratio cap `100:1` above `1 MiB`, strict raw PKZIP Central Directory vs Local File Header equality (Trojan-Zip defense).
- Programmatic packaging entrypoint: `fabushi_harness::apps::build_interactive_fapp_package(&InteractivePackageInput) -> Result<BuiltInteractiveFapp, String>` automatically runs `normalize_threejs_vendor_urls_for_fapp`, `detect_interactive_spec_from_html`, attaches optional `cover_png` (`assets/cover.png`) and multi-file `extra_files` (normalizing `.js`/`.mjs`/`.html`), validates the manifest, generates `integrity.sha256`, and Ed25519-signs the archive.

---

## 3. Offline Three.js r180 Vendor Contract & Security Boundary

### 3.1 Canonical Offline Vendor Paths

To guarantee 100% offline execution across restricted networks and pass `.fapp` SAST with `network.allowHosts: []`, packaged `.fapp` HTML and ES modules MUST NOT depend on live external CDNs (`cdn.jsdelivr.net`, `unpkg.com`, `esm.sh`).

`normalize_threejs_vendor_urls_for_fapp(html)` rewrites any version (`three@0.160.0` through `three@0.187.0+`) from `cdn.jsdelivr.net/npm/three@<ver>`, `unpkg.com/three@<ver>`, and `esm.sh/three@<ver>` to canonical offline paths:

| Upstream CDN Pattern | Canonical Offline `.fapp` Path | Loopback Served Path |
|---|---|---|
| `.../three@<ver>/build/three.module.js` | `/vendor/three@0.180.0/three.module.js` | `/s/{token}/vendor/three@0.180.0/three.module.js` |
| `.../three@<ver>/build/three.module.min.js` | `/vendor/three@0.180.0/three.module.min.js` | `/s/{token}/vendor/three@0.180.0/three.module.min.js` |
| `.../three@<ver>/build/three.core(.min)?.js` | `/vendor/three@0.180.0/three.core(.min)?.js` | `/s/{token}/vendor/three@0.180.0/three.core(.min)?.js` |
| `.../three@<ver>/examples/jsm/<path>` (or `/addons/<path>`) | `/vendor/three@0.180.0/examples/jsm/<path>` | `/s/{token}/vendor/three@0.180.0/examples/jsm/<path>` |

The Layer-1 runtime (`fabushi_harness::scenes::vendor`) bundles gzip-compressed Three.js r180 core (`three.module.min.js`, `three.core.min.js`) plus the complete transitive closure of required `examples/jsm/*` addons (`EffectComposer`, `UnrealBloomPass`, `OutputPass`, `RenderPass`, `ShaderPass`, `Pass`, `GTAOPass`, `SSAOPass`, `SMAAPass`, `RoundedBoxGeometry`, `BufferGeometryUtils`, `Reflector`, `OrbitControls`, `CSM`, `FXAAShader`, `CopyShader`, `GammaCorrectionShader`, and their internal shader/pass dependencies).

### 3.2 Expanded Verified Asset MIME Table (`installer_assets::infer_mime_type`)

`FabushiAppInstaller` and the loopback `.fapp` server serve verified assets with explicit safe MIME types covering modern 3D/audio/shader/font workloads:
- Shaders: `.glsl`, `.wgsl` → `text/plain; charset=utf-8`
- 3D Models: `.glb` → `model/gltf-binary`, `.gltf` → `model/gltf+json`
- Audio & Video: `.mp3` (`audio/mpeg`), `.ogg` (`audio/ogg`), `.wav` (`audio/wav`), `.mp4` (`video/mp4`), `.webm` (`video/webm`)
- Fonts & Binaries: `.woff2` (`font/woff2`), `.wasm` (`application/wasm`)
- Web & Images: `.html`/`.htm`, `.js`/`.mjs`, `.css`, `.json`, `.svg`, `.png`, `.jpg`/`.jpeg`, `.webp`

### 3.3 CSP, Origin Isolation & SAST Boundaries

1. **`fabushi-app://` Strict CSP (`installer_assets::build_strict_csp`)**:
   - Enforces `script-src 'self' fabushi-app: fabushi-app://<id> 'wasm-unsafe-eval'`, `worker-src 'self' fabushi-app: blob: data:`, `media-src 'self' fabushi-app: blob: data:`, `object-src 'none'`, `base-uri 'none'`, `frame-ancestors 'none'`.
   - Blob Web Workers (`new Worker(URL.createObjectURL(new Blob(...)))`) and procedural WebAudio / media playback work natively while preventing arbitrary script exfiltration.
2. **Capability-Scoped Loopback `.fapp` Runtime (`LocalSceneRuntimeServer`)**:
   - Serves unpacked `.fapp` bundles cross-platform (macOS `WKWebView` and Linux/Windows `CefEngineSurface`) under `http://127.0.0.1:<port>/s/<128-bit-token>/fapp/<app_id>/` via `FabushiAppInstaller::resolve_verified_asset` (constant-time SHA-256 verification against signed `integrity.sha256`).
   - Injects `window.__FABUSHI_ASSET_URL__` and `window.__FABUSHI_HOST_BRIDGE__` (`POST /s/{token}/fapp-rpc/{app_id}` → capability-checked `HostBridgeDispatcher`), enabling complex hybrid WASM+Web plugins like `全球法布施` to run unmodified on all desktop OSes.
3. **Strict Isolation for `HostedUrl` Online Web Games**:
   - Third-party `HostedUrl` apps are validated through `browser_policy` SSRF/public-HTTPS guards and mounted in a **separate origin-isolated WebView** (`WkWebViewConfig::hosted_web_isolated`, partitioned data store, explicit `allowed_nav_origins`, **zero** `fabushiHost` / loopback bridge injection).
4. **SAST & Namespace Trust**:
   - Static inspection blocks forbidden local schemes (`file://`, `chrome://`, `tauri://`, `electron://`, `smb://`), SSRF targets, and unlisted external `<script src>` hosts.
   - `com.fabushi.*` is strictly reserved for `trustTier: "official"`. Curated showcase packages use `io.fabushi.showcase.<slug>` (`trustTier: "verified"`), Ed25519-signed with explicit `sourceAttribution`.

---

## 4. Runtime Auto-Tour Detection & Seamless Interactive Takeover Contract

### 4.1 Static Detection & Runtime Resolution Order

`detect_interactive_spec_from_html(html, category_hint)` classifies engine, asset kind, pointer-lock, WebAudio, offline readiness, aspect ratio, duration constants (`FLIGHT_SECONDS`, `TOUR_DURATION`, `LOOP`, etc.), and tour control mechanism in deterministic priority order:

1. **`custom_hook` (`window.__FABUSHI_TOUR__`)** — Canonical first-party & Bot-authored contract:
   ```js
   window.__FABUSHI_TOUR__ = {
     duration: 60,           // Optional positive finite seconds
     start()   { /* start or restart guided camera flight */ },
     pause()   { /* pause flight cleanly and hand off camera pose */ },
     resume()  { /* resume guided flight from current or smooth blend pose */ },
     stop()    { /* terminate tour and enter free orbit/explore */ },
     isPlaying() { return boolean; }
   };
   ```
2. **`director_api` (`window.director?.startTour`)** — Drives scenes exposing a `Director` API (e.g., `World Slices XL` Sonnet 5.6, `Time Slices XL`), monitors `director.mode`, calls `director.takeOver()` on user takeover, and auto-loops on completion while in feed `Browse` mode.
3. **`play_button` (`#launch`, `#play`, `#m-film`, `[data-tour-start]`)** — Auto-triggers film/tour launch buttons (e.g., `World Slices XXL`, `Spectrum Slices`, `Dark-Fantasy Castle`) and binds pause controls (`#bPause`, `#toggle`, `#pause`).
4. **`hotkey` (`KeyT` / `'t'`)** — Dispatches `KeyboardEvent('keydown', { key: 't', code: 'KeyT', bubbles: true })` after `await window.ready` for scenes whose tour controller is module-private (e.g., `World Slices XL` Gemini Neon), tracking duration for smooth looping.
5. **`auto_loop` (`window.renderAt(t)` / continuous RAF)** — Wraps `requestAnimationFrame` time progression so `pause` freezes cleanly and `resume` continues without temporal discontinuity.

### 4.2 Host Bridge Events & Commands (`window.__FABUSHI_SCENE_HOST__`)

- **Host → Scene commands** (dispatched via `window.__FABUSHI_SCENE_HOST__.command(cmd)` and mirrored as `CustomEvent('fabushi:scene-command', { detail })` + `window.postMessage({ type: 'fabushi:scene-command', ... })`):
  - Tour & Playback: `tour_start`, `tour_pause`, `tour_resume`, `tour_toggle`, `tour_restart`, `pause`, `resume`, `toggle_pause`, `restart`
  - Interaction Mode: `interact` (`explore`), `browse`, `gesture`
  - Resource & Audio Hygiene: `mute`, `unmute`, `suspend` (pauses RAF/tour and suspends tracked `AudioContext`s before card swipe-out), `resume_view`
- **Scene → Host telemetry** (`fabushi:tour-state` → `POST /s/{token}/events` → `SceneBridgeEvent`):
  - `TourStateChanged { slug, supported, state, elapsed_secs, duration_secs }` (`state` ∈ `"playing" | "paused" | "interactive" | "none"`)
  - `InteractionAutoTakeover { slug, reason }` (emitted immediately when the user clicks or drags on the live 3D canvas)
  - Existing `SwipeNext`, `SwipePrev`, `Ready`, `ModeChanged`, `Error`

### 4.3 Seamless Interactive Takeover UX

- **While in Auto-Tour (`Browse`)**:
  - Capture-phase `wheel`, vertical touch swipe, and `ArrowUp`/`ArrowDown`/`PageUp`/`PageDown` switch cards in "刷一刷" **without** interrupting the 3D scene camera.
  - The bottom control bar shows **`自动游览中 · 拖动即可交互`** with explicit **`暂停并交互`** and **`重播`** controls.
- **On Canvas Pointer/Mouse Input (Auto-Takeover)**:
  - A direct click or drag on `<canvas>` immediately pauses/hands off the guided camera (`__FABUSHI_TOUR__.pause()`, `director.takeOver()`, or `#bPause`), emits `InteractionAutoTakeover`, switches the host stage to `Explore` (`自由交互中`), and allows the initial `pointerdown`/`mousedown` and subsequent drags/wheel zooms to pass directly into the 3D scene (compatible with both Pointer Events and Mouse Events).
  - The bottom bar updates to **`自由交互中`** with **`▶ 恢复游览`**, while the right rail (`↑` / `↓`) and `PageUp`/`PageDown` always remain available to swipe to the next plugin.
- **Games & UI Plugins Without a Tour**:
  - Mount directly into `Explore` (interactive) mode with zero click-gate card, allowing instant gameplay or UI interaction on swipe-in.

---

## 5. End-to-End Lifecycle: Bot Co-Creation → Packaging → Plugin Market → Direct Swipe Feed

```mermaid
flowchart LR
    A["Bot Co-Creation / CLI / Studio\n(fabushi-3d-plugin-creator skill)"] --> B["detect_interactive_spec_from_html\n+ normalize_threejs_vendor_urls_for_fapp"]
    B --> C["build_interactive_fapp_package\n(manifest.json + integrity.sha256 + Ed25519)"]
    C --> D["Local A/B Install\n(~/.fabushi/apps/<app_id>/)"]
    C --> E["Plugin Market Publish / Seed\n(/api/v1/fabushi/apps/packages & /catalog)"]
    D --> F["刷一刷 Swipe Feed (Left Rail)\nZero-Click Live Stage + Auto-Tour Takeover"]
    E -->|"On-Demand Download & Prefetch"| D
    E -->|"HostedUrl Web Games (Origin-Isolated)"| F
```

1. **Create**: A user collaborates with a Fabushi Bot (guided by bundled skill `fabushi-3d-plugin-creator`, `miniapp_scaffold_project` with `asset_kind`, or custom Three.js/WebGL2/WebGPU/Canvas2D code), uses the Desktop `+ 发布` composer, or runs `fabushi app pack-interactive <html-or-dir> --id ... --name ...`.
2. **Package**: `miniapp_package_interactive_asset` / CLI / Desktop invokes `build_interactive_fapp_package`, rewriting Three.js CDN imports to offline `/vendor/three@0.180.0/...`, inferring `interactive` & `tour` metadata, embedding `assets/cover.png`, and signing the `.fapp` archive.
3. **Preview & Publish**: Local installation updates `DesktopFappHost` and immediately pushes the new UI plugin into **"刷一刷"**. Publishing uploads to `POST /api/v1/fabushi/apps/packages` (or `submissions`), while official showcase bundles under `assets/market_plugins/` are synced during backend deployment (`/opt/fabushi/market_plugins`) and idempotently seeded into `fapp_packages` on boot.
4. **Discover & Play Directly**:
   - **Plugin Market** displays interactive badges (`3D 场景`, `3D 游戏`, `在线 Web 游戏`, `含自动游览`), real cover thumbnails (`GET /api/v1/fabushi/apps/packages/{app_id}/cover`), and a **"刷一刷体验"** launch button.
   - **Left-Rail "刷一刷"** (pinned directly below `消息`, zero top category clutter) streams all UI plugins (`全球法布施`, installed/market `.fapp` 3D scenes & games, and `HostedUrl` web games) with automatic background `.fapp` download/verification, next-card prefetch, auto-tour playback, and instant click/drag takeover.
