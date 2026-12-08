# PRD: Fabushi Browser v2 Architecture — Desktop (`v2.20.0`), Android (`v2.9.0`), CLI, Chrome MV3 & Cross-Host Skills

- **Date**: 2026-12-08
- **Target Releases**:
  - Desktop & Server Workspace (`bhrumom/gpui-fabushi`): **`v2.20.0`**
  - Android Workspace (`fabushiandroid/fabushi-android`): **`v2.9.0`** (`versionCode = 20900`)
- **Governance Baseline**: Root `AGENTS.md` (Single `Fabushi Harness` kernel, pure **`Fabushi`** external branding, `/api/v1/fabushi/*` canonical API prefix, `~/.fabushi/` config root, `FABUSHI_*` env vars, 6 non-negotiable engineering red lines).
- **Status**: Authoritative Architecture Specification

---

## 1. Executive Summary & Architectural Goals

Fabushi Browser v2 unifies **high-reliability autonomous web execution** with **frictionless human-agent co-browsing** and **fail-closed security boundaries** across both Desktop (CEF 156 + Chrome MV3 Bridge) and Android (`mika-core` + `mika-agent`).

Key architectural upgrades in v2:
1. **Unified Fail-Closed Policy & Stealth Engine**: Eliminates CDP allowlist drift between `crates/browser-policy` and `crates/fabushi_harness`, aligns upload ceiling to `25 MiB` (`browser_policy::MAX_UPLOAD_TOTAL_BYTES`), enables agent control of page-authored JS dialogs while protecting `beforeunload` & OS permission prompts, and defers `Runtime.enable` to eliminate anti-bot `console`/`Error.stack` fingerprinting.
2. **Snapshot v2 + `PageRefRegistry` + 1:1 HiDPI Vision Alignment**: Combines CDP Accessibility Trees (`AXTree` including OOPIFs & closed Shadow DOM) with redacted DOM metadata, monotonic `snapshot_rev` stale-ref guards (`BotBrowserError::StaleRef`), uniqueness-validated `stable_locator` hints, viewport fold hints, and `1.0 / dpr` CSS-pixel screenshot scaling.
3. **Action Reliability Five-Pack & Sandboxed Multi-Step `browser_run`**: Reduces LLM chatter by 3–5× by composing multi-step workflows with `BrowserRunGuard` pre/post enforcement, host network in-flight idle fast-fail, composed Shadow DOM hit-testing with obstruction attribution, 5-state `FillOutcome` verification, zero-clipboard synthetic `paste_rich_text`, immutable versioned `PageLedgerStore`, and `HardStopQuarantine`.
4. **Apple-Clean Desktop Co-Browsing UX**: Separates the user's personal space (**我的空间**) from parallel **Agent TaskSpaces** in GPUI, adds live agent cursor + 3–6 word action pill, actionable Human Takeover/Dialog banners, and 1-click local browser login import (`bot_browser::session_import`).
5. **CLI, Production Chrome MV3 Client & Two-Layer Cross-Host Skills**: Introduces `fabushi browser` CLI (with embedded version-locked `skill`, single-source `help`, safe `install-skill`, and live IPC/`/api/v1/fabushi/*` control), zero-dependency MV3 Chrome bridge (`sdk/fabushi-browser-extension/`), and ready-to-package Claude Code / Codex / Cursor plugins (`sdk/fabushi-browser-skill/`).
6. **Android Browser v2 Parity (`v2.9.0`)**: Hardens `WebUrlPolicy` + authenticated downloads against SSRF/redirects, fixes `devtools:<backendId>` typing in cross-origin iframes/closed Shadow DOM, supports hidden `<input type="file">` uploads with TOCTOU staging intact, wires OOPIF auto-attach, and ships fold hints, `HardStop` quarantine, and 5-state fill verification.

---

## 2. Four-Layer Unified System Topology

```mermaid
flowchart TD
    subgraph Access["Layer 3: Unified Access Surfaces"]
        Desktop["gpui_telegram_desktop (GPUI TaskSpaces, Agent Cursor Overlay, Login Import)"]
        CLI["gpui_telegram_cli (fabushi browser skill|help|install-skill|status|spaces|tabs|snapshot|run)"]
        Server["gpui_telegram_server (/api/v1/fabushi/rpc & /api/v1/fabushi/browser/*)"]
        MV3["sdk/fabushi-browser-extension (Chrome MV3, fabushi-client-browser-v1, HMAC-SHA256)"]
        Skills["sdk/fabushi-browser-skill (Two-Layer SKILL.md + Claude/Codex/Cursor Plugins)"]
    end

    subgraph Agent["Layer 2: Agent Toolsets & Subagent Orchestration"]
        Toolsets["gpui_telegram_agent (PROGRESSIVE_BROWSER_SCENE_TOOLS, LockedToolPolicy)"]
        Subagent["Tier-1 Browser Subagent (browser_run, browser_batch guard, ActionStatusUpdated)"]
    end

    subgraph Kernel["Layer 1: Single Authoritative Kernel"]
        Harness["crates/fabushi_harness (Policy Sync, ApprovalLedger, Workflows, Marketplace)"]
        BotBrowser["crates/bot-browser (Snapshot v2, PageRefRegistry, PageLedgerStore, BrowserRunEngine, HardStopQuarantine, ExtensionHub, ScriptCompiler)"]
        CEF["apps/browser-engine (CEF 156 Sidecar, Stealth EngineCdpLedger, TabPrompts, InputGuard)"]
    end

    subgraph Base["Layer 0: Pure Policy & Primitives"]
        Policy["crates/browser-policy (SSRF/DNS, Unified CDP Allowlist, 25 MiB Upload Limit, No workspace=true)"]
        Core["crates/opencode_core & crates/fabushi_ui_specs (#![forbid(unsafe_code)])"]
    end

    subgraph Android["Android Native Runtime (fabushi-android v2.9.0)"]
        MikaCore["mika-core (WebUrlPolicy, PageTree, PageScriptRunner Quarantine, NetworkLedger, UploadStaging)"]
        MikaAgent["mika-agent (WebScreen devtools: typing, WebDevtools OOPIF Auto-Attach, BrowserDownloadHttp)"]
    end

    Desktop --> Harness
    Desktop --> BotBrowser
    CLI -->|"Local IPC / /api/v1/fabushi/*"| Server
    CLI -.->|"Embedded Layer-2 Guide"| Skills
    MV3 -->|"ws://127.0.0.1:port/v1/fabushi/ext (Native Host HMAC)"| BotBrowser
    MV3 -.->|"wss://server/api/v1/fabushi/browser/bridge (Bearer)"| Server
    Server --> Harness
    Server --> BotBrowser
    Toolsets --> Subagent
    Subagent --> BotBrowser
    BotBrowser --> CEF
    BotBrowser --> Policy
    Harness --> Policy
    CEF --> Policy
    Harness --> Core
    MikaAgent --> MikaCore
```

---

## 3. Desktop Subsystems (`bhrumom/gpui-fabushi` — `v2.20.0`)

### 3.1 Policy & CEF 156 Engine (`crates/browser-policy`, `crates/fabushi_harness`, `apps/browser-engine`)

- **Unified CDP Allowlist**: Reconciles `browser_policy::check_cdp` / `check_typed_cdp` with `fabushi_harness::opencode_ops::browser_policy::ALLOWED_CDP_METHODS`. Safely admits `Accessibility.getPartialAXTree`, `Page.setInterceptFileChooserDialog` (strictly `{ enabled: bool }`), `Page.stopLoading`, `Network.enable` / `Network.disable` (host-side in-flight request counting), and `Network.getResponseBody`, while strictly blocking `Network.getCookies`, `Network.setCookies`, `Network.setExtraHTTPHeaders`, `Storage.getCookies`, `DOM.setFileInputFiles`, `Browser.*`, `Extensions.*`, `pierce: true`, `userGesture: true`, clipboard shortcuts, and extension origins.
- **Upload Limit Alignment**: `apps/browser-engine/src/agent.rs` imports `browser_policy::MAX_UPLOAD_TOTAL_BYTES` (`25 MiB`) rather than a hardcoded `5 MiB` cap. Note: `crates/browser-policy/Cargo.toml` MUST NEVER use `{ workspace = true }` because `apps/browser-engine` builds as an independent excluded Cargo workspace (Red Line #6).
- **Page-Authored JS Dialog Control**: `TabDialogHandler::on_jsdialog` (`apps/browser-engine/src/prompts.rs`) tracks page-authored `alert`/`confirm`/`prompt` on `agent_driven` tabs in `TabPrompts` so `Page.handleJavaScriptDialog` (validated by `cdp_ledger.rs`) can accept/dismiss/respond without flipping control ownership. `on_before_unload_dialog` leave prompts and OS/browser permission prompts (`is_covered()`) remain strictly user-owned.
- **CEF Anti-Detection Stealth**: `EngineCdpLedger` (`frame_authority.rs`, `cdp_ledger.rs`) stops eagerly sending `Runtime.enable` on clean web page arming, preserving `Page.enable`, `Target.setAutoAttach`, OOPIF frame authority, `clipboard_gate`, `media_gate`, `passkeys`, and `InputGuard`.

### 3.2 Snapshot v2, `PageRefRegistry` & 1:1 HiDPI Vision (`crates/bot-browser`)

- **Backward-Compatible Schema Extensions**: All new fields on `BrowserSnapshot` (`snapshot_rev`, `scope: SnapshotScope`, `viewport_overflow_hint`, `compact_tree`) and `DomNodeSnapshot` (`backend_node_id`, `frame_id`, `stable_locator`) use `#[serde(default)]`.
- **Stable Monotonic Refs (`ref_registry.rs`)**: `PageRefRegistry` maps `(frame_id, backend_node_id, document_id)` to monotonic `el_1`, `el_2`, ... IDs across snapshots, supports `replace`, `merge`, and `invalidate_changed_documents`, and returns `BotBrowserError::StaleRef { ref_id, expected_rev, current_rev }` instead of silently acting on drifted DOM nodes.
- **Hybrid AXTree + DOM Fusion (`snapshot_v2.rs`)**: Combines CDP `Accessibility.getFullAXTree` (covering cross-origin iframes and closed Shadow DOM) with DOM visibility, overlay ranking, and strict sensitive-field redaction. Compacts blank/NBSP/zero-width nodes (`compact_snapshot_tree`), validates `stable_locator` uniqueness (`loc=role:...`, `loc=css:...`, `loc=href:...`), and emits `[more content below/above the viewport: scrollY=..., viewport ... / page ... px; scroll or use scope="full_page"]`.
- **1:1 CSS-Pixel Screenshots**: When `devicePixelRatio` differs from `1.0`, `capture_screenshot_png` supplies `clip: { x, y, width, height, scale: 1.0 / dpr }` so Vision LLM coordinates map 1:1 to CSS pointer coordinates.

### 3.3 Action Reliability Five-Pack (`crates/bot-browser`)

1. **Host Network In-Flight Tracking & Idle Fast-Fail**: `HostCdpObserverBuffer` tracks `Network.requestWillBeSent`/`loadingFinished`/`loadingFailed` (ignoring WebSocket/EventSource/Media/Ping/Prefetch and stale >10s requests), exposing `inflight_network_count()` and `last_network_activity_ms()` to `adaptive_post_action_probe` and `is_page_idle_without_target`.
2. **Composed Shadow DOM Hit-Testing & Trusted-Click Probe**: Walks `assignedSlot` / `parentElement` / `shadowRoot.host` to attribute blocking overlays (`dialog "..."` or `<tag id=...>`) and installs a TTL-expiring `isTrusted` probe to prevent background-tab double clicks.
3. **Scrollable Ancestor Eased Wheel Motion**: `scroll_target_into_view_or_container` dispatches multi-step eased `mouseWheel` events on the nearest scrollable composed ancestor, falling back cleanly to programmatic scroll.
4. **5-State Verified Fill + Zero-Clipboard Synthetic Rich-Text Paste**: `classify_fill_outcome` classifies post-fill state into `Exact | Equivalent | Transformed | Appended | Unchanged` (secrets retain zero readback), retrying once after a real pointer click on `Unchanged`/`Appended`. `paste_rich_text(locator, text, html)` dispatches an in-page synthetic `ClipboardEvent("paste")` with `DataTransfer` — **zero OS clipboard access**.
5. **Expanded Controls**: `handle_js_dialog`, `drag_locator`/`drag_coords`, `stop_loading_and_probe` (`NavigationRecoveryReport`), `intercept_unexpected_file_chooser`, and policy-guarded `page_fetch` (enforcing URL canonicalization, DNS IP checks, `OriginPolicyConfig`, and secret redaction).

### 3.4 Multi-Step `browser_run`, `PageLedgerStore`, `HardStopQuarantine` & Distillation

- **`PageLedgerStore` (`page_ledger.rs`)**: Persists immutable versioned JSON ledgers (`space-<id>@<instance>.<seq>.json`, `create_new(true)`, Unix `0600`) tracking permanent page labels (`p1`, `p2`, ...), `PageOrigin::{Agent, Unknown}`, `retained_targets`, `user_control_pending`, and persisted `PageRefRegistry` state. `plan_finish(keep_agent_tabs)` guarantees user-opened tabs (`PageOrigin::Unknown`) are never closed.
- **`BrowserRunEngine` & `HardStopQuarantine` (`browser_run.rs`)**: Executes `BrowserRunRequest` (`Navigate`, `Fill`, `Click`, `Hover`, `Drag`, `SelectOption`, `PressKey`, `Scroll`, `PasteRich`, `HandleDialog`, `WaitFor*`, `ExtractText`, `PageFetch`, `Assert*`, `Snapshot`, `Screenshot` with `if_visible`, `on_error`, `save_as`) through `BrowserRunGuard` (`before_step`, `after_step`, `on_action_status`). If any step hits `HardStopKind` (`Takeover`, `UserControl`, `PermissionPrompt`, `DialogBlocked`), `HardStopQuarantine` discards buffered partial logs and emits ONE canonical `HardStopReceipt`.
- **Isolated-World Read-Only Eval (`readonly_eval.rs`)**: `evaluate_readonly_isolated` runs expressions inside a read-only DOM Proxy in an isolated world (no `new Function`, blocks `cookie`/`localStorage`/`sessionStorage`/`indexedDB`/`credentials`/`fetch`/`XHR`, masks sensitive inputs, caps size, redacts secrets).
- **0-Token Distillation**: Successful `browser_run` traces feed `ScriptCompiler` to emit deterministic `AutomationScriptApp` workflows executable via `fabushi workflow run` with 0 LLM tokens.

### 3.5 Agent Toolsets, Subagent Parity & GPUI Co-Browsing UX

- **Tool Exposure (`crates/gpui_telegram_agent`)**: Promotes `browser_run`, `browser_batch`, `browser_wait_for`, `browser_select_option`, `browser_hover`, `browser_health`, `browser_request_takeover`, `browser_dialog`, `browser_drag`, `browser_tabs`, `browser_paste_rich` into `PROGRESSIVE_BROWSER_SCENE_TOOLS`. Expands `BROWSER_SUBAGENT_ALLOWED_TOOLS` while keeping `browser_evaluate`, `vault_*`, and `human_assist_*` strictly **DENIED** for subagents. Closes `browser_batch` audit gap with per-step `pre_action_block_payment_or_captcha` and `post_action_host_enforce_and_record` + `HardStopQuarantine`.
- **Realtime UX Events**: `BrowserAutomationEvent::ActionStatusUpdated { session_id, label, x, y }` and `TaskSpaceUpdated { space_id, name, status, active_session_id, tab_session_ids, action_label }` drive live Desktop views.
- **GPUI TaskSpaces & Overlays (`crates/gpui_telegram_desktop`)**:
  - `views/browser/task_spaces.rs`: Header/sidebar Space strip separating **我的空间（用户浏览）** from parallel Agent TaskSpaces with live status dot, 3–6 word action pill, tab count, and 1-click **接管 / 交回 Agent / 结束空间** controls respecting `PageLedger`.
  - `views/browser/agent_overlay.rs`: Non-intrusive visual agent cursor ring + action pill (auto-hidden on user takeover) and top **Human Takeover / JS Dialog / Permission Banner** with 1-click **我已完成，交回 Agent** / **同意/取消** actions.
  - **Local Browser Login Import**: Invokes `bot_browser::session_import` (`probe_local_chrome_cookies` / `import_cookies_from_chrome_sqlite`) with transparent Chrome/Edge/Brave/Arc profile discovery, macOS Keychain TCC guidance, and zero cloud upload.

### 3.6 CLI, Chrome MV3 Extension & Cross-Host Skills

- **CLI (`crates/gpui_telegram_cli/src/browser_cmd.rs`)**: Zero `gpui_telegram_desktop` dependency (Red Line H5). Exposes `fabushi browser skill [--platform macos|windows|linux]`, `fabushi browser help [topic]` (generated from `PUBLIC_BROWSER_API_SCHEMA`), transactional non-clobbering `fabushi browser install-skill [--dir <path>] [--force]`, and IPC-first / `/api/v1/fabushi/*` HTTP-fallback `status | spaces | tabs | snapshot | run | emergency-stop`.
- **Chrome MV3 Client (`sdk/fabushi-browser-extension/`)**: Zero-dependency MV3 extension (`manifest.json`, `background.js`, `content.js`, `popup.{html,css,js}`) matching `fabushi-client-browser-v1` byte-for-byte: Native Messaging discovery (`com.fabushi.extension_host`) + manual loopback pairing, zero query tokens, WebCrypto `HMAC-SHA256`, 12 atomic ops only, redacted snapshots with composed Shadow DOM hit-testing, closed-Shadow-DOM indicator bar, 5+1 approvals, and red **Emergency Stop**.
- **Cross-Host Agent Skill (`sdk/fabushi-browser-skill/`)**: Thin Layer-1 `SKILL.md` delegating to `fabushi browser skill` (zero doc drift), `references/{install,security}.md`, plugin manifests for Claude Code (`.claude-plugin/plugin.json`), Codex (`.codex-plugin/plugin.json`), and Cursor (`.cursor-plugin/plugin.json`), plus zero-dep `scripts/package-plugins.mjs`.

---

## 4. Android Browser v2 Parity (`fabushiandroid/fabushi-android` — `v2.9.0`)

Spec-first tracked in `docs/specs/v2-9-0-fabushi-browser-v2-parity.md` (`versionName "2.9.0"`, `versionCode 20900`):

| Requirement | Scope | Design Summary |
|---|---|---|
| **R1 — SSRF & Redirect Hardening** | `mika-core/WebUrlPolicy.kt`, `DownloadAddressPolicy.kt`, `mika-agent/BrowserDownloadHttp.kt` | Block private/loopback/link-local/CGNAT/NAT64/IMDS/short-form IPv4 literals and re-validate every redirect hop in `checkNavigable` (`web_navigate`, `web_read_page`) and `AuthenticatedBrowserDownloads` (with explicit test-only allowlist seam). |
| **R2 — Cross-Origin Iframe & Closed Shadow DOM Typing** | `mika-agent/WebScreen.kt`, `ElementProbe.kt`, `CdpInput.kt` | Support `devtools:<backendId>` targets via CDP `DOM.focus(backendNodeId)` (or `DOM.resolveNode` + center click), trusted select-all + Backspace clear, `CdpInput` typing, and graceful `Verification.UNKNOWN` when cross-origin readback is unreachable. |
| **R3 — Hidden File Input Upload** | `mika-core/Upload.kt`, `UploadStaging.kt`, `WebScreen.kt` | Allow `web_upload` on visible trigger buttons by staging through `WorkspaceFileGate` + `UploadStaging` (preserving TOCTOU defenses), clicking the trigger for single-use `WebChromeClient.onShowFileChooser`, plus CDP `DOM.setFileInputFiles` fallback. |
| **R4 — OOPIF Auto-Attach** | `mika-agent/WebDevtools.kt`, `CdpSession.kt` | Send `Target.setAutoAttach(autoAttach=true, waitForDebuggerOnStart=false, flatten=true)` tracking child iframe sessions for `NetworkTracker` and `ElementProbe` while keeping `Runtime.enable` disabled for stealth. |
| **R5 — Ergonomics & Quarantine** | `PageTree.kt`, `PageScriptRunner.kt`, `PageReads.kt`, `WebScreen.kt`, `WebLogin.kt` | Add `[more content below/above the viewport: ...]` fold hint; discard buffered `mika.log` on `PageLoans.touched` / `WebBarrier` via Hard-Stop Output Quarantine; 5-state fill classification (`Exact`/`Equivalent`/`Transformed`/`Appended`/`Unchanged`); `selector`/`role` + `NetworkLedger` idle fast-fail in `web_wait_for`; CDP `Page.captureScreenshot`; CDP cookie/storage clear on `WebLogin.logout(host)`. |

---

## 5. Non-Negotiable Security Invariants

1. **Zero LLM Privilege Escalation**: Never accept permission sets, allowed roots, approval decisions, balances, or control ownership flags from LLM tool parameters.
2. **Host-Authoritative Facts**: Origin, URL, dialogs, downloads, and prompt-injection flags are recorded by `HostFactsCollector` (`[BROWSER_HOST_FACTS]`), never self-reported by page JS.
3. **Zero Ephemeral Memory Secrets**: Production vaults and bridges strictly use OS Keyring or isolated `0600` keyfiles (fail-closed; zero `InMemoryKeyringProvider::generate_available()`).
4. **Zero OS Clipboard Exfiltration**: Rich-text paste uses synthetic in-page `ClipboardEvent`; CDP clipboard shortcuts and middle-click paste remain blocked.
5. **Chrome Extension Hard Boundary**: Zero `<all_urls>`, zero `cookies`, zero `eval_js`, zero password/OTP autofill, zero query-string WebSocket tokens, constant-time `HMAC-SHA256`, `only_requester` multi-user isolation, and sensitive approvals forbidding `"always"`.
6. **Repository Engineering Red Lines**: `inherited/` untouched, 3,441 tdesktop ledger items intact, Gate 6.7 wrappers preserved, `check_opencode_guardrails.py` 6/6 PASS (including all 9 R5 layout constants), `check_fabushi_harness_guardrails.py` 7/7 PASS (including H5 CLI isolation and `<= 800` LOC ratchet), `TEST_INFRA.md`/`TEST_READY.md` strictly append-only.

---

## 6. Performance & Reliability Targets

| Metric | Target SLO | Mechanism |
|---|---|---|
| Snapshot v2 capture (viewport, typical SPA) | `<= 180 ms` p95 | Single-pass AXTree + DOM fusion + `compact_snapshot_tree` |
| Multi-step workflow LLM round-trips | `>= 60%` reduction vs single-op loop | Composable `browser_run` with inline waits & trailing snapshot |
| Idle wait false-wait penalty | `<= 1.2 s` fast-fail after network/DOM settle | Host `Network.requestWillBeSent` in-flight ledger + `is_page_idle_without_target` |
| HiDPI Vision coordinate alignment | `<= 1.0 CSS px` error on 2×/3× displays | `Page.captureScreenshot` `scale: 1.0 / dpr` |
| Distilled replay token cost | `0` LLM tokens | `BrowserActionTrace` → `ScriptCompiler` → `AutomationScriptApp` |
| MV3 Emergency Stop abort latency | `<= 200 ms` local loopback | Immediate in-flight abort, approval denial, indicator removal & `presence(false)` |
| Local verification memory hygiene (Android) | `0` resident Gradle/Kotlin daemons post-test | Mandatory `./gradlew --stop`, `jps -l` kill check, `free -h` verification |

---

## 7. Acceptance Criteria

### Desktop Core (`AC-D1..AC-D10`)
- **AC-D1**: `crates/browser-policy` and `crates/fabushi_harness::opencode_ops::browser_policy` agree on CDP allowlist & `25 MiB` upload cap; `crates/browser-policy/Cargo.toml` contains zero `{ workspace = true }`.
- **AC-D2**: `apps/browser-engine` allows agent handling of page-authored `alert`/`confirm`/`prompt`, protects `beforeunload`/permission prompts, and omits eager `Runtime.enable` on clean tabs.
- **AC-D3**: `bot-browser` Snapshot v2 returns `snapshot_rev`, `compact_tree`, validated `stable_locator`, and `viewport_overflow_hint`; stale refs fail with `BotBrowserError::StaleRef`.
- **AC-D4**: `capture_screenshot_png` scales HiDPI captures to 1:1 CSS pixels; `fill_locator` enforces 5-state `FillOutcome` with single auto-click retry and zero secret readback; `paste_rich_text` touches zero OS clipboard APIs.
- **AC-D5**: `PageLedgerStore` writes `0600` immutable versioned files and never closes `PageOrigin::Unknown` user tabs on `finish`.
- **AC-D6**: `BrowserRunEngine` + `HardStopQuarantine` discards partial logs and returns one `HardStopReceipt` whenever `BrowserRunGuard` triggers takeover mid-run.
- **AC-D7**: `evaluate_readonly_isolated` runs in an isolated-world DOM Proxy blocking storage/cookies/network without `new Function`.
- **AC-D8**: `gpui_telegram_agent` exposes v2 tools in `PROGRESSIVE_BROWSER_SCENE_TOOLS` & `BROWSER_SUBAGENT_ALLOWED_TOOLS` (keeping `browser_evaluate`/`vault_*`/`human_assist_*` denied) and enforces `pre_action_block_payment_or_captcha` + `post_action_host_enforce_and_record` in `browser_batch`.
- **AC-D9**: `gpui_telegram_desktop` renders TaskSpaces strip, live agent cursor + pill, Takeover/Dialog banner, local browser login import, and `v2.20.0` What's New entry while preserving all 9 R5 constants.
- **AC-D10**: `check_opencode_guardrails.py`, `check_fabushi_harness_guardrails.py`, and `verify_ledger_closure.py --ci-without-upstream --skip-cargo` all PASS; `TEST_INFRA.md` & `TEST_READY.md` updated append-only.

### CLI, Chrome MV3 Extension & Cross-Host Skills (`AC-E1..AC-E6`)
- **AC-E1**: `fabushi browser skill [--platform macos|windows|linux]` outputs the version-locked guide framed by `[fabushi-browser:skill] Fabushi Browser usage guide v2.20.0 (<platform>)` and `[fabushi-browser:skill] end of guide`.
- **AC-E2**: `fabushi browser help [topic]` covers all 10 `PUBLIC_BROWSER_API_SCHEMA` topics in both text and `--json` envelope modes.
- **AC-E3**: `fabushi browser install-skill` installs Layer-1 Skill cleanly, is idempotent on unmodified files, refuses to overwrite customized files without `--force`, and overwrites cleanly with `--force`.
- **AC-E4**: `fabushi browser status | spaces | tabs | snapshot | run | emergency-stop` dispatch via local IPC or canonical `/api/v1/fabushi/*` HTTP endpoints with standard JSON envelopes and zero `gpui_telegram_desktop` dependency.
- **AC-E5**: `sdk/fabushi-browser-extension/` passes `node --check`, contains zero `<all_urls>`/`cookies`/query tokens, implements WebCrypto HMAC-SHA256 `fabushi-client-browser-v1` + 12 atomic ops + composed Shadow DOM hit-testing + 5+1 approvals + Emergency Stop.
- **AC-E6**: `sdk/fabushi-browser-skill/scripts/package-plugins.mjs --check` validates `SKILL.md`, references, and Claude Code / Codex / Cursor manifests (`2.20.0`) and packages all 3 bundles cleanly.

### Android Parity (`AC-A1..AC-A6`)
- **AC-A1**: `docs/specs/v2-9-0-fabushi-browser-v2-parity.md` exists prior to code edits and records formal Spec Compliance Review.
- **AC-A2**: `WebUrlPolicy.checkNavigable` and `BrowserDownloadHttp` reject private/loopback/CGNAT/NAT64/IMDS/short-form IPv4 and unsafe redirects.
- **AC-A3**: `devtools:<backendId>` typing succeeds in cross-origin iframes and closed Shadow DOM without false `NOT_EDITABLE`/`NO_FOCUS` failures.
- **AC-A4**: Hidden `<input type="file">` uploads work via visible trigger buttons with `WorkspaceFileGate` + `UploadStaging` TOCTOU defense intact and `DOM.setFileInputFiles` fallback.
- **AC-A5**: `WebDevtools`/`CdpSession` auto-attaches OOPIFs (`flatten=true`, no `Runtime.enable`); `PageTree`, `PageScriptRunner`, `WebScreen`, `PageReads`, and `WebLogin` pass all R5 unit tests.
- **AC-A6**: `versionName "2.9.0"` / `versionCode 20900` updated across Android modules, all Gradle unit tests pass, and post-test daemon cleanup leaves zero `GradleDaemon`/`KotlinCompileDaemon` processes.
