# Principal Engineering & Architecture Audit — `gpui-telegram` (Fabushi)

- **Date**: 2026-12-05
- **Scope**: Directives **#4** (Greenfield Rewrite & Fatal Debt Ranking), **#7** ("Delete It — Dumbest 90% Alternative" per Subsystem), and **Wave 2 Execution Action Map** (Directives **#1, #2, #3, #8, #9, #10** strictly outside Wave 1 active files)
- **Methodology**: Static forensic audit of Cargo manifests, dependency DAGs, LOC distributions, tdesktop ledger shards (`docs/specs/ledger/`), guardrail scripts (`check_opencode_guardrails.py`, `check_fabushi_harness_guardrails.py`, `verify_ledger_closure.py`), and direct line-by-line source inspection across all 30 workspace crates (`crates/`: **1,250,575 LOC across 3,259 `.rs` files**) plus `inherited/` (**2,101,734 LOC across 5,542 code files**), `apps/` (**36,491 LOC**), `tests/` (**12,001 LOC**), and `scripts/` (**11,734 LOC**) — **3,412,535 total code LOC**.

---

## Executive Snapshot: Codebase Reality vs. Intended Architecture

| Metric | Current Reality (Measured) | Structural Signal |
|---|---|---|
| Total Rust LOC in `crates/` | **1,250,575 LOC** (3,259 `.rs` files) | 7 distinct products welded into 1 workspace & 1 desktop/server binary |
| `inherited/` untouched tree | **2,101,734 LOC** (5,542 files) | 4 workspace members compiled; `gpui_telegram_core` unnecessarily pulls `mahayana-host-runtime` into 11 downstream crates |
| Ledger-locked vs. unlocked `crates/` | **196,693 LOC locked** (1,776 existing files; 1,897 ledger paths) vs. **1,053,882 LOC unlocked (84.3%)** | 84.3% of `crates/` is free to refactor/delete without touching the 3,441 tdesktop ledger entries |
| Monolith files ≥ 1,500 LOC | **166 files** (max: `shell_bot_fusion.rs` **15,197 LOC**) | Severe god-file concentration in Desktop, Server, Agent, and Browser |
| `fabushi_harness` flagship adoption | **0 external callers** for `FabushiAgentEngine`, `DagExecutionPlan`, `AgentMailbox`, `HarnessTurnFence`, `FabushiScheduler`, `FabushiSkillsManager`, `DurableWorkflowEngine` | The "Sole Unified Kernel" is bypassed by both `hermes/` (65,355 LOC) and Desktop's `bot_fusion_runtime.rs` (1,308 LOC fake executor) |
| Phantom 3P/internal deps (`0` src, `0` test hits) | **42 dead `[dependencies]` edges** + **2 test-only deps in `[dependencies]`** + **3 unused 3P `[workspace.dependencies]`** | Massive compile-time and supply-chain bloat removable in Wave 2 |
| Distinct SQLite database schemas | **150+ tables** across ~15 separate SQLite files (plus flat JSON state files) | Severe persistence fragmentation; many tables have 0–3 indexes and `LIKE '%...%'` full scans |

---

## Part 1 — Directive #4: Greenfield Rewrite Architecture & Ranked Fatal Technical Debt

### 1.1 If Rewriting From Scratch Today: Optimal Architecture

Forget every historical migration (`tdesktop` C++ port, `mahayana`, `OpenBot`, `Orca`, `OpenCode`, `Magpie`, `Hermes`, embedded Bluesky PDS/Relay/AppView/Ozone). What is Fabushi actually trying to be?
**An encrypted, local-first messaging & AI-agent workstation with optional remote computer control and browser automation.**

If built from scratch today in Rust, the entire product requires **6 crisp crates (~60K–90K LOC total, >13× smaller than today)** and **2 binaries** (`fabushi-server` and `fabushi` unified desktop+CLI via thin IPC):

```text
┌──────────────────────────────────────────────────────────────────────────────┐
│  1. fabushi-proto (~4K LOC, zero IO, #![forbid(unsafe_code)])                │
│     • Canonical wire DTOs, event envelopes, auth tokens, error codes         │
│     • Single source of truth for REST, WS, Local IPC, CLI JSON envelopes     │
└───────────────────────────────────────┬──────────────────────────────────────┘
                                        │
        ┌───────────────────────────────┼───────────────────────────────┐
        ▼                               ▼                               ▼
┌───────────────────────┐  ┌─────────────────────────┐  ┌──────────────────────┐
│ 2. fabushi-core       │  │ 3. fabushi-agent        │  │ 4. fabushi-browser   │
│ (~12K LOC)            │  │ (~18K LOC)              │  │ (~8K LOC)            │
│ • 1 SQLite WAL DB     │  │ • 1 Event-driven Loop   │  │ • Thin CDP client    │
│   (FTS5, user_version)│  │ • 1 Provider trait      │  │   + browser-policy   │
│ • E2EE / OS Keyring   │  │   (OpenAI/Anthropic/    │  │ • Host-verified      │
│ • Chat + PTS sync     │  │    Gemini SSE adapters) │  │   origin facts       │
│ • Media CAS + chunks  │  │ • 1 Tool Registry (MCP  │  │ • Isolated-world     │
│                       │  │   + builtin ~15 tools)  │  │   DOM snapshot       │
│                       │  │ • 1 Approval & Sandbox  │  │ • Zero custom JS     │
│                       │  │ • 1 Cron/Workflow queue │  │   script engine or   │
│                       │  │   (SQLite state table)  │  │   design mode        │
└──────────┬────────────┘  └────────────┬────────────┘  └──────────┬───────────┘
           │                            │                          │
           └────────────────────────────┼──────────────────────────┘
                                        ▼
        ┌───────────────────────────────┴───────────────────────────────┐
        ▼                                                               ▼
┌────────────────────────────────────┐   ┌─────────────────────────────────────┐
│ 5. fabushi-server (~15K LOC)       │   │ 6. fabushi-app (~25K LOC)           │
│ • Axum REST + WS + WebRTC signal   │   │ • Thin GPUI state-reducer views     │
│ • Single typed Router per domain   │   │   (Store/Event bus, NO 75-field     │
│ • Optional federation via external │   │    AppShell god-struct)             │
│   ATProto sidecar (NOT in-process) │   │ • Local daemon / PTY / IPC adapter  │
│ • Zero legacy /orca|/hermes|/magpie│   │ • Thin `clap` CLI over IPC/HTTP     │
└────────────────────────────────────┘   └─────────────────────────────────────┘
```

**Core Greenfield Principles Violated Today**:
1. **One runtime, one truth**: Never ship a "new unified kernel" while leaving the old 65K LOC runtime alive beside it and adding a 3rd JSON-backed runtime in the desktop UI.
2. **State-machine / Reducer UI**: Desktop views subscribe to immutable domain snapshots via channels; zero direct SQLite/HTTP/PTY/workflow execution inside view files.
3. **Process boundaries for unrelated products**: Federated social network (ATProto PDS/Relay/AppView/FeedGen/Ozone) and full browser engine belong in separate repos/processes communicating over HTTP/CDP, never compiled into every desktop and server rebuild.
4. **Hard compile-time dependency hygiene**: Layer 0 (`proto`/`core`) has zero upward or legacy dependencies.

---

### 1.2 Ranked Fatal Technical Debt (Evidence-Backed)

#### Rank #1 (CRITICAL): Split-Brain Triple Agent Runtime & "Potemkin Unified Kernel"
- **Evidence**:
  - `AGENTS.md` §1 declares `crates/fabushi_harness` (**49,161 LOC**, 114 files) the *Sole Unified Kernel* and `crates/gpui_telegram_agent` a *thin compatibility adapter*.
  - **Actual code**:
    1. **Runtime #1 (Production Workhorse)**: `crates/gpui_telegram_agent/src/hermes/` is **65,355 LOC across 21 files** (33% larger than all of `fabushi_harness`!) — `providers.rs` (11,607 LOC), `mod.rs` (10,438 LOC), `tools_web_media.rs` (8,242 LOC), `toolsets.rs` (4,691 LOC), `tools_agentic.rs` (3,557 LOC), `state_db.rs` (3,233 LOC), `browser_session.rs` (2,733 LOC), `tools_terminal.rs` (2,484 LOC), `watch_runtime.rs` (2,266 LOC), `security.rs` (2,126 LOC), `context.rs` (1,983 LOC), `memory.rs` (1,620 LOC), `skills.rs` (1,203 LOC). Even `crates/gpui_telegram_agent/src/lib.rs:37` aliases `HermesEngine as FabushiAgentEngine` instead of using `fabushi_harness::FabushiAgentEngine`!
    2. **Runtime #2 (Partially Unused Kernel + Internal Clone)**: `crates/fabushi_harness/src/` (**49,161 LOC**) has **0 external production callers** for `FabushiAgentEngine`, `DagExecutionPlan`, `AgentMailbox`, `HarnessTurnFence`, `FabushiScheduler`, `FabushiSkillsManager`, and `DurableWorkflowEngine`! Worse, **38.4%** of `fabushi_harness` is `gateway/` (18,879 LOC, mechanically chainsaw-split into `part_2.rs`/`part_3.rs`/`part_4.rs` to dodge the 800-line H1 ratchet), and **14.6%** is `opencode_ops/` (**7,189 LOC**, 15 files) — a *nested duplicate* of `workflows`, `worktrees`, `permissions`, `mcp_bridge`, and `browser_policy` inside `fabushi_harness` itself, called by only 5 lines across 2 files (`gpui_telegram_agent/src/opencode/mod.rs` and `gpui_telegram_desktop/src/views/app_shell/local_coding_runtime.rs`).
    3. **Runtime #3 (Fake Desktop JSON Runtime — Active P0 Red-Line Violation!)**: When `openbot_runtime` was deleted in `8a03940`, `crates/gpui_telegram_desktop/src/views/app_shell/bot_fusion_runtime.rs` (**1,308 LOC**) was created directly inside the UI shell, re-implementing `agents()`, `skills()`, `mcp()`, `routines()`, `workflows()`, and `AgentMemoryStore` over a flat JSON file. Worse: `run_routine` (`L557-562`) ignores `_req` and unconditionally returns `"completed"`; `run_workflow` (`L1030-1095`) evaluates `Condition` via `condition_mocks.unwrap_or(true)` and marks `Agent`/`Llm`/`Image`/`Run`/`Prompt` nodes `"done"` by echoing their prompt label without executing anything!
- **Why Fatal**: Security fixes, memory indexing, workflow durability, and tool-approval hardening applied to `fabushi_harness` do **not** take effect in the code paths users actually hit in `hermes/` and `shell_bot_fusion.rs`. Every new feature gets implemented 2–3 times.

#### Rank #2 (CRITICAL): Desktop UI God-Shell Monolith (`gpui_telegram_desktop` = 587,111 LOC, 47% of `crates/`)
- **Evidence**:
  - `crates/gpui_telegram_desktop/src/views/` alone is **495,249 LOC across 1,050 files**, of which **457,627 LOC (78%)** is *unlocked* by the tdesktop ledger.
  - `AppShell` (`crates/gpui_telegram_desktop/src/views/shell.rs:172-267`) is a **75-field god struct** whose `impl AppShell` methods are scattered across **116 files / 115,765 LOC** under `views/app_shell/`:
    - `shell_bot_fusion.rs`: **15,197 LOC** (single file!)
    - `shell_bot_browser.rs`: **11,079 LOC**
    - `shell.rs`: **8,216 LOC**
    - `shell_stage_actions.rs`: **6,520 LOC**
    - `shell_overlays_render.rs`: **6,089 LOC**
    - `shell_observers.rs`: **4,140 LOC**, `shell_modals.rs`: **4,050 LOC**, `shell_magpie_sync.rs`: **4,018 LOC**, `shell_pts_updates.rs`: **3,900 LOC**, `shell_input_ime.rs`: **3,885 LOC**, `shell_content_hub.rs`: **3,730 LOC**, `shell_group_orchestrator.rs`: **3,261 LOC**.
  - `gpui_telegram_desktop` directly depends on **15 workspace crates + 3 inherited crates** (every layer from `atproto_core` and `browser-policy` to `fabushi_remote_engine` and `bot-browser`).
  - `views/app_shell/` alone contains **743 `let _ =`** error drops and **211 `.unwrap_or_default()`** silent fallbacks in production code.
  - Legacy `views/openbot/` (**19,981 LOC, 20 files**, 0 ledger-locked) still exists in parallel with unified views.
- **Why Fatal**: Any UI change triggers massive recompiles, impossible-to-reason mutable borrow entanglement across 75 fields, UI-thread blocking on disk/SQLite I/O, and silent state desynchronization between local optimistic UI state and server PTS state.

#### Rank #3 (CRITICAL): Seven Products Bolted Into One Monorepo & Transitive `inherited/` Gravity Well
- **Evidence**:
  - **Dependency Poisoning from `gpui_telegram_core`**: `crates/gpui_telegram_core/Cargo.toml` (in-degree **11**!) declares `mahayana-host-runtime` (1,310 files!) and `mahayana-node-agent-coordinator` with **0 `use` statements in `src/`**, even though Gate 6.4 (`scripts/verify_ledger_closure.py:1100-1107`) ONLY requires `fabushi-messaging-core` in `gpui_telegram_core`! Similarly `gpui_telegram_proto` and `gpui_telegram_client` declare unused `mahayana-host-runtime`, and `gpui_telegram_media`/`gpui_telegram_webrtc` declare unused inherited deps not even listed in Gate 6.4. Result: even lightweight binaries (`gpui_telegram_cli`, `fabushi_remote_daemon`) transitively pay for the 2.1M LOC `inherited/` dependency tree.
  - **Embedded Bluesky / ATProto Federated Social Stack**: 6 crates (`atproto_core` 17.4K, `atproto_pds` 11.1K, `atproto_relay` 6.9K, `bsky_appview` 16.4K, `bsky_feedgen` 4.3K, `bsky_ozone` 6.1K = **62,199 LOC**) + `gpui_telegram_community` (**17,253 LOC**) + `server/src/atproto_bridge/` (**7,116 LOC**) + `client/src/net/api_atproto.rs` (**3,820 LOC**) + `desktop/src/views/community/` (**51,718 LOC**) = **142,106 LOC (0 ledger-locked)** directly compiled into `gpui_telegram_server` and `gpui_telegram_desktop`!
  - **Server God-Router**: `crates/gpui_telegram_server` (**173,181 LOC**) has a **10,624 LOC `server.rs`** with a **60-field `AppState`** (`server.rs:244-308`), **91,608 LOC across 63 route files** (`routes/hermes.rs` 9,051 LOC, `routes/bots_miniapps.rs` 9,004 LOC, `routes/magpie_api.rs` 5,043 LOC, `routes/telegram_bot_api.rs` 5,041 LOC), and **28,258 LOC across 26 DB files**, depending on **15 workspace crates + 3 inherited crates**.
- **Why Fatal**: Build times, memory pressure (`target/` ballooning to 7+ GiB), and blast radius scale super-linearly. A schema tweak in `gpui_telegram_proto` (in-degree 10) or `gpui_telegram_core` (in-degree 11) forces recompiling nearly 1M LOC.

#### Rank #4 (HIGH): Browser Stack Feature Creep (`bot-browser` = 51,504 LOC + `apps/browser-engine` = 36,491 LOC + Desktop Browser UI = 36,033 LOC)
- **Evidence**:
  - `crates/bot-browser/src/` combines low-level CEF/CDP engine lifecycle (`engine/host.rs` 5,924 LOC, `backend.rs` 4,400 LOC, `cdp.rs` 3,900 LOC, `orchestrator.rs` 3,178 LOC) with **five unrelated application layers** inside the same crate:
    - Custom sandboxed JS script app runner (`script_app.rs` 3,159 LOC)
    - Visual DOM design-mode editor (`design_mode.rs` 2,258 LOC)
    - Full E2EE cross-device password/cookie sync engine (`e2ee_sync.rs` 1,669 LOC)
    - Chrome/Firefox/Safari local profile/cookie decryption importer (`session_import.rs` 1,202 LOC)
    - Password manager vault + TOTP authenticator (`vault.rs` 1,198 LOC, `totp.rs` 221 LOC).
  - Pulls 6+ crypto crates (`aes`, `cbc`, `pbkdf2`, `sha1`, `chacha20poly1305`, `x25519-dalek`, `hkdf`, `argon2`, `keyring`, `data-encoding`) into every crate depending on `bot-browser` (which via H7 includes `fabushi_harness`, `gpui_telegram_agent`, `gpui_telegram_desktop`, `gpui_telegram_server`).
- **Why Fatal**: Conflates browser transport security boundaries with credential storage, desktop UI editing, and sync cryptography; turns a headless automation primitive into a 51.5K LOC monolith.

#### Rank #5 (HIGH): Persistence Fragmentation & O(N²) In-Memory/SQLite Anti-Patterns
- **Evidence**:
  - **150+ SQLite tables** scattered across `atproto_pds` (15), `atproto_relay` (5), `bsky_appview` (28), `bsky_feedgen` (9), `bsky_ozone` (7), `fabushi_miniapp` (5), `hermes/state_db.rs` (10), `client/cache/sqlite_cache.rs` (28 tables / only 9 indexes), `client/community_runtime/bsky_local_store.rs` (12 tables / 3 indexes / 7 `LIKE` scans), `client/storage/storage_account.rs` (5 tables / 0 indexes), `gpui_telegram_community` (24 tables / 37 `LIKE` queries), `gpui_telegram_server/src/db/` (26 files / 28.3K LOC), `fabushi_harness/src/storage.rs`, plus flat JSON files in `bot_fusion_runtime.rs` and `file_transfer.rs`.
  - No unified transaction boundary between chat messages, agent runs, memories, workflows, and billing; widespread unindexed `LIKE` scans and full-table loads into Rust `Vec`s (`hermes/memory.rs:1503`).
- **Why Fatal**: Partial crashes leave cross-store state permanently inconsistent, and latency degrades quadratically as user history grows.

#### Rank #6 (MEDIUM-HIGH): Guardrail Metric Gaming & Hand-Rolled Infrastructure Duplication
- **Evidence**:
  - **Chainsaw Splitting for H1 (`<= 800 LOC`)**: `fabushi_harness/src/gateway/` and `runtime_downloads/` contain mechanical `part_2.rs`, `part_3.rs`, `part_4.rs` files (`gateway/subscriptions/part_{3,4}.rs`, `gateway/protocol/part_{2,3}.rs`, `gateway/http_proxy/part_{2,3}.rs`, `gateway/oauth/drivers/part_2.rs`, `runtime_downloads/part_{2,3}.rs`) — bypassing the intent of file-size caps without reducing complexity.
  - **Dual Hand-Rolled CLI Parsers**: `gpui_telegram_cli` maintains **6,609 LOC** of manual arg parsing (`unified_parser.rs` 2,879 LOC + `unified_commands.rs` 2,459 LOC + `cli_parser.rs` 1,271 LOC) plus a separate `fabushi_cli_shim` (105 LOC) and `fabushi_app` (228 LOC).
  - **Guardrail Tombstone Coupling**: `crates/orca_ide` (43 LOC, 0 Cargo dependents) cannot be deleted because `check_fabushi_harness_guardrails.py` H3/H4 assert file existence (`L589`, `L641`).

---

## Part 2 — Directive #7: "If We Deleted This Entire Module, What Is the Dumbest, Simplest Alternative That Solves 90% of the Problem?"

| Subsystem (Current LOC) | Dumbest, Simplest 90% Alternative | Target LOC | What 10% Is Sacrificed | Actionable Takeaway |
|---|---|---|---|---|
| **`fabushi_harness`** (49,161 LOC, 114 files) | A single ~2,500 LOC library crate with: (1) `reqwest` SSE LLM client (`500 LOC`), (2) 15 built-in tools + JSON-RPC stdio MCP client (`600 LOC`), (3) 1 SQLite WAL DB with 4 tables (`sessions`, `messages`, `kv_memory` w/ FTS5, `jobs`) (`500 LOC`), (4) `browser_policy` SSRF + exact-hash `HashSet` approval gate (`400 LOC`), (5) `std::process::Command` w/ timeout + `killpg` (`300 LOC`), (6) `brand` env/path resolver (`200 LOC`). | **~2,500 LOC** (-95%) | Multi-channel `gateway/` OAuth/proxy/subscriptions (18.9K LOC), `opencode_ops/` duplicate layer (7.2K LOC), unused `DagExecutionPlan`/`AgentMailbox` DAG engine, `runtime_downloads` auto-updater. | Stop treating `fabushi_harness` as a dumping ground (`gateway` + `opencode_ops` = 53% of the crate!). Wire `hermes/` and Desktop to actually call it, or delete its dead islands. |
| **`bot-browser`** (51,504 LOC, 40 files) | Spawn system Chrome/Chromium (`--remote-debugging-port=0 --user-data-dir=<temp>`) + a single WebSocket JSON-RPC CDP client (`tokio-tungstenite`) wrapped by `browser-policy` URL/CDP checks, exposing 6 verbs (`goto`, `click`, `type`, `eval_isolated`, `accessibility_snapshot`, `screenshot`). | **~1,500 LOC** (-97%) | Bundled custom CEF binary (`apps/browser-engine` 36.5K LOC), visual `design_mode.rs`, `script_app.rs` custom JS runtime, `e2ee_sync.rs` password sync, Chrome profile cookie decryption (`session_import.rs`). | Split `bot-browser` conceptually: keep CDP + `HostFacts` + `browser-policy` tiny; quarantine `design_mode`, `script_app`, `e2ee_sync`, `session_import`, and `vault` out of the core agent dependency tree. |
| **`gpui_telegram_server`** (173,181 LOC, 193 files) | Standard Axum server (~6K LOC) with 1 SQLite WAL (or Postgres) DB using `FTS5` (dropping Tantivy!), 5 route modules (`auth`, `chats/messages`, `media`, `ws_sync`, `agent_proxy`), and 1 `Arc<AppState>` with 5 fields (`db`, `hub`, `media_dir`, `agent`, `config`). | **~6,000 LOC** (-96%) | Embedded ATProto PDS/Relay/AppView/FeedGen/Ozone (62K+7K LOC), 4 legacy API prefixes (`/hermes`, `/orca`, `/magpie`, `/telegram_bot_api`), custom marketplace/creator-bot/miniapp ecosystems, Tantivy search index. | Replace `server.rs` (10.6K LOC) router monolith with per-domain router builders; isolate ATProto behind a Cargo feature flag or separate binary; collapse duplicate bot API routes. |
| **`gpui_telegram_desktop`** (587,111 LOC, 1,589 files) | Thin 3-pane GPUI client (`Sidebar` + `MessageList` + `Composer/AgentPanel`) talking exclusively to one local daemon/server over WebSocket + REST, holding a single `Store` state struct with immutable view models and 0 embedded databases, 0 embedded agent runtimes, and 0 embedded browsers. | **~15,000 LOC** (-97%) | 1:1 tdesktop legacy settings/boxes parity (1,090 ledger files), embedded Community/Bluesky views (51.7K LOC), Content Hub marketplace (26.5K LOC), parallel `views/openbot/` (20K LOC), WKWebView/CEF chrome (36K LOC), fake `bot_fusion_runtime.rs`. | Never execute business logic, fake workflows, or flat-JSON DBs inside GPUI views. Delete `bot_fusion_runtime.rs`'s fake executor and converge `shell_bot_fusion.rs` (15.2K LOC) + `views/openbot/` (20K LOC). |
| **`gpui_telegram_agent`** (85,818 LOC, 128 files) | Delete `hermes/` (65.4K LOC) entirely once its real tool loop + SSE provider adapters live in `fabushi_harness`. Keep only a ~500 LOC adapter for Gate 6.7 (`CAP-01..05`) + locked `wallet/` ledger files (7.3K LOC). For a pure greenfield agent: a 400-line `while turn < max { call_llm(); run_tools(); }` loop! | **~8,000 LOC** (w/ locked ledger) / **~800 LOC** greenfield (-91% / -99%) | 25+ hand-coded provider quirks in `providers.rs` (11.6K LOC), bespoke `MiniRegex` engine, custom `watch_runtime.rs` polling daemon, duplicate `hermes/{memory,skills,security,state_db}.rs`. | Stop maintaining two agent runtimes! Collapse `hermes/{memory,skills,security,state_db}` into `fabushi_harness` and replace `providers.rs` with 3 normalized protocol drivers (OpenAI-compat, Anthropic, Gemini). |
| **`fabushi_remote_*`** (`engine` 7,493 + `daemon` 431 = 7,924 LOC) | Shell out to `tmux` (persistent PTY multiplexing), `sftp`/`rsync` over SSH (chunked resumable file transfer), and OS-native screen/input tools (`screencapture`/`grim` + `xdotool`/`CGEvent`) behind a 300-line Unix-socket JSON-RPC daemon with 1 `AtomicU64` preemption check on every handler. | **~800 LOC** (-90%) | Built-in custom `PtyMuxServer` OSC52 parser (2.4K LOC), custom chunked `FileTransferManager` (545 LOC), custom `DisplayPrivacyManager` & `AudioPipeline`. | Fix the 5 critical bugs in `control_lease.rs`, `file_transfer.rs`, `terminal/mod.rs`, `ipc/mod.rs`, and `daemon/main.rs` immediately; avoid growing custom re-implementations of `tmux`/`rsync`. |
| **`atproto_*` + `bsky_*` crates** (6 crates, 62,199 LOC + 79.9K bridge/community/UI = **142.1K LOC**) | A **5-table SQLite forum** (`communities`, `posts`, `comments`, `votes`, `follows`) with 10 REST endpoints (~1,200 LOC total) — or, if real Bluesky federation is required, an HTTP client talking to official `bluesky-social/atproto` PDS/AppView containers via Docker Compose! | **~1,200 LOC** (-99%) | Self-hosted in-process MST/CAR repo signing, Firehose CBOR relay, Ozone labeler federation, custom feedgen ranker. | **0 ledger-locked files!** Gate behind an optional workspace Cargo feature / standalone `fabushi-social` binary so desktop & core server builds stop compiling 62K LOC of Bluesky infrastructure. |
| **`workflows` + `scheduler` + `mcp` + `memory` + `skills`** (`harness` 7.1K + `hermes` 8.7K + `opencode_ops` 2.3K + `desktop` 1.3K = **~19,400 LOC across 4 copies!**) | **Workflows**: Sequential JSON list of steps stored in 1 SQLite `runs(id, step_idx, state_json)` row (~250 LOC). **Scheduler**: 1 `tokio::time::sleep_until` loop reading `SELECT MIN(next_run) FROM jobs` (~150 LOC). **MCP**: 1 newline-delimited JSON-RPC over child `stdin`/`stdout` pipe (~250 LOC). **Memory**: 1 SQLite `FTS5` table `notes(id, scope, text, updated_at)` (~150 LOC). **Skills**: Load `~/.fabushi/skills/*.md` into system prompt up to 8 KiB budget (~100 LOC). | **~900 LOC total** (-95%) | Multi-branch visual DAG graphs with self-heal patch proposals, 3-tier L1/L2/L3 memory with 14-day re-add guard, loopback HTTP MCP relay, static-analysis skill transaction proposals, OS file-watcher event bus. | Unify all 4 copies onto **one** implementation per primitive; delete `bot_fusion_runtime.rs`'s fake workflows/routines and `opencode_ops/{workflows,mcp_bridge}` duplicates. |

---

## Part 3 — Red-Line & Wave 1 Exclusion Guardrails (Mandatory Pre-Flight for Wave 2)

### 3.1 Wave 1 Active Ownership (DO NOT TOUCH in Wave 2 Planning Overlap)
Wave 1 workers currently own and edit:
- `perf-algo`: `crates/fabushi_harness/src/{memory,skills,tools}/`, `storage.rs`, `storage_pool.rs`, `perf_proof_tests.rs`, `crates/opencode_core/src/`
- `debloat-deps`: `crates/browser-policy/`, `crates/fabushi_ui_specs/`, `crates/fabushi_subscription/`, `crates/fabushi_miniapp/`, `crates/orca_ide/`
- `chaos-silent`: `crates/fabushi_harness/src/{workflows,scheduler,security}/`, `vault.rs`, `atomic_io.rs`, `workspace.rs`
- `browser-hardening`: `crates/bot-browser/src/`
- `api-p0-logs`: `crates/fabushi_harness/src/{engine,gateway,mcp,drivers,server_ops}/`, `brand.rs`, `crates/gpui_telegram_server/src/`

**All Wave 2 hits below are strictly outside Wave 1's active Rust files** (plus Cargo manifests not owned by Wave 1).

### 3.2 Six Inviolable Red Lines (Verified Directly From Guardrail Scripts)

| Red Line | Exact Enforcement Location | What Wave 2 MUST Keep Untouched |
|---|---|---|
| **RL-1: `inherited/` & Gate 6.4/6.5** | `scripts/verify_ledger_closure.py:1100-1169` | Never edit `inherited/`. Keep exact Gate 6.4 Cargo deps: `core`→`fabushi-messaging-core`; `proto` & `client`→`fabushi-messaging-core`+`mahayana-node-agent-coordinator`; `server`, `agent`, `desktop`→all 3 (`fabushi-messaging-core`, `mahayana-node-agent-coordinator`, `mahayana-host-runtime`). Keep Gate 6.5 `use` statements in `core`, `proto`, `agent`, `server`, `desktop`. *(Everything else — e.g. `mahayana-host-runtime` in `core`/`proto`/`client` and all inherited deps in `media`/`webrtc` — IS SAFE TO REMOVE!)* |
| **RL-2: 3,441 tdesktop Ledger Entries** | `docs/specs/ledger/**/*.json` (1,897 unique `.rs` paths) | Never delete/rename locked `.rs` files or their exported `pub` symbols (`desktop` 1,084f, `core` 169f, `client` 165f, `media` 126f, `proto` 88f, `agent` 78f, `webrtc` 44f, `server` 22f). |
| **RL-3: Gate 6.7 (`CAP-01..05`)** | `scripts/verify_ledger_closure.py:141-159, 390-450` | Keep real `pub struct`/`pub fn` bodies (no `bare_pub_use_shim`) in `gpui_telegram_agent/src/{acp/runner.rs,tasks/fsm.rs,mcp/registry.rs,computer/cua_executor.rs,talk/coordinator.rs}` & `gpui_telegram_server/src/routes/acp.rs`. |
| **RL-4: OpenCode Guardrails R1–R6 & Harness H1–H7** | `scripts/check_opencode_guardrails.py` & `scripts/check_fabushi_harness_guardrails.py` | **R1**: zero `#![allow(dead_code|unused)]`. **R2**: `#![forbid(unsafe_code)]` on `opencode_core` & `fabushi_subscription`. **R3**: keep `shell_observers.rs` (no `dto.is_premium = true`), `shell_orca.rs` (no `.expect("open OrcaDesktopRuntime")`), `server.rs` `alipay_{create,query}_order` with `AuthBearer`. **R4**: zero outbound `https://t.me/` or Telegram DC endpoints. **R5**: keep all 9 exact `pub const` values in `nav_rail.rs`, `chat_sidebar.rs`, `context_inspector.rs`, `history_element.rs`, `text_card.rs`, `apple_sidebar.rs`. **H1/R6**: `<= 800` LOC per `.rs` file in `fabushi_harness`, `opencode_core`, `fabushi_subscription`, `fabushi_ui_specs`. **H3/H4**: **DO NOT DELETE** `crates/orca_ide/src/{facade.rs,system_services.rs}` (H3/H4 assert file existence!). **H5**: `gpui_telegram_cli` must never depend on `gpui_telegram_desktop`. **H7**: `fabushi_harness/Cargo.toml` must keep `opencode_core`, `browser-policy`, `bot-browser`. |
| **RL-5: Append-Only E2E Docs** | `TEST_INFRA.md`, `TEST_READY.md` | Append-only at EOF; never edit/truncate existing sections. |
| **RL-6: Standalone `browser-policy`** | `crates/browser-policy/Cargo.toml` | Never use `{ workspace = true }` (breaks `apps/browser-engine`). |

---

## Part 4 — Wave 2 File-Level Action Map (Strictly Outside Wave 1 Active Files)

### (a) Remaining O(N²) & Algorithmic Bottlenecks — Directive #1

| # | File & Lines | Current Bottleneck & Complexity | Concrete Data-Structure / Algorithm Fix (Zero Caching Cheats) | Expected Speedup |
|---|---|---|---|---|
| **A1** | `crates/fabushi_remote_engine/src/file_transfer.rs:315-333, 413-452` | On **every 256 KiB chunk**, rescans full `chunk_bitmap` twice (`sum` + `all`), calls `file.set_len(total_bytes)`, and pretty-serializes the entire bitmap + `fsync` + `rename` -> **O(C²)** CPU + **O(C²)** disk metadata bytes (for 4 GB / 16K chunks: ~1.5 GB JSON rewrite + 16K fsyncs!). | Track incremental `completed_chunks: usize` & `completed_bytes: u64` in O(1) on bit flip (`!was_done`); call `set_len` once on file creation; persist compact bitset (`Vec<u64>` / RLE) or append-only WAL journal flushed on checkpoint/completion -> **O(1)** per chunk, **O(C)** total. | **100×–1,000×** at ≥1K chunks |
| **A2** | `crates/gpui_telegram_desktop/src/views/app_shell/shell_truth.rs:2012-2040, 2098-2105` | `reconcile_remote_and_local_messages` loops `for s_msg in server_models { for anchor in anchored { ... } }` (**O(M × A)**) and `for sending in dedup_sending { for anchor in anchored { ... } }` (**O(S × A)**); `apply_authoritative_chat_history_with_locals` checks `!sending_messages.iter().any(|m| m.id == prev.id)` inside loop (**O(M × S)**). | Pre-sort `anchored` by `anchor_id` once (**O(A log A)**) and merge in a single two-pointer sweep alongside `server_models` (**O(M + A)**); group `sending`-anchored items into `HashMap<u64, Vec<MessageItemModel>>`; deduplicate `sending_messages` with a `HashSet<u64>` -> **O(M + A log A)**. | **100×+** on chats with 5K+ messages & 500+ local cards |
| **A3** | `crates/gpui_telegram_client/src/dialogs/list.rs:148-261` | `DialogsList::add` & `adjust_by_date` do linear scan `0..index`, `rotate`, recompute `index`/`top` for all trailing rows, then linear `iter().position()` -> **O(N²)** for N inserts; `unfreeze()` calls `iter().position` + `adjust_by_date` per pending key -> **O(P × N)**. | Replace linear search with `partition_point` binary search (**O(log N)**); maintain `key_to_idx: HashMap<DialogKey, usize>` (updated only over the rotated range `[first..last]`) and batch `unfreeze()` into a single `sort_by` + single linear `top` pass (**O(N log N)**). | **100×+** at N ≥ 2,000 dialogs |
| **A4** | `crates/gpui_telegram_client/src/cache/local_store.rs:259-270, 337-350, 1155` | `find_chat_for_message` scans ALL messages in ALL chats + ALL reaction keys (**O(TotalMsgs + TotalReactions)**); `insert_message` calls `list.retain(...)` across entire chat on every insert (**O(M²)** on backfill); `cached_dialog_summaries.insert(0, item)` shifts entire Vec (**O(D²)**). | Maintain `msg_to_chat: HashMap<MessageId, ChatId>` (**O(1)** lookup), `BTreeMap<MessageId, MessageItem>` (or `Vec` + `HashMap<MessageId, usize>` + `nonce_index: HashMap<String, MessageId>`) per chat (**O(log M)** upsert), and `VecDeque` or `HashMap` + sorted index for dialog summaries. | **100×–500×** on 10K-message syncs |
| **A5** | `crates/gpui_telegram_agent/src/hermes/tools_file.rs:767-781` | `apply_fuzzy_search_replace` allocates normalized `Vec<String>` for all N file lines per pass (3 passes) and runs naive **O(N × M)** sliding-window slice equality `norm_content[i..i+window] == norm_search[..]`. | Compute 64-bit FNV/rolling line hashes (`Vec<u64>`) + KMP prefix table (or Rabin-Karp rolling hash over line hashes) over lazily normalized lines -> **O(N + M)** worst-case, eliminating redundant per-pass `String` allocations. | **50×–200×** on large files / multi-hundred-line patches |
| **A6** | `crates/gpui_telegram_agent/src/hermes/memory.rs:1442-1510` & `state_db.rs:887-1348` | `SqliteMemoryProvider::search` calls `kv_list(&ns)` loading EVERY row into RAM and running `.to_lowercase().contains(&q)` in a linear Rust loop (**O(N × L)**); `state_db.rs` runs 5 unindexed `LIKE` scans across `sessions`/`messages`. | Add SQLite `FTS5` virtual table + triggers (or composite B-tree indexes) on `hermes_kv` and `messages`/`sessions` so queries run in **O(log N + K)** indexed postings intersection instead of full-table scan + full RAM materialization. | **100×+** at N ≥ 5,000 entries |
| **A7** | `crates/gpui_telegram_desktop/src/views/conversation_stage.rs:377-386` & `shell_pts_updates.rs:755` | `RowHeightCache::rebuild_prefix_sums` rebuilds the full **O(M)** prefix-sum vector on every single measured height update; `shell_pts_updates.rs:755` scans every message in every `chat_histories` map (**O(TotalMsgs)**) to locate a message's chat. | Replace `prefix_sums: Vec<f32>` with a Fenwick tree (Binary Indexed Tree) supporting **O(log M)** height updates, **O(log M)** offset queries, and **O(log M)** binary-lifting index-by-scroll-offset lookup; add `msg_id -> chat_id` `HashMap` index in `ConversationStage`. | **100×+** during live streaming / smooth scroll at 10K msgs |
| **A8** | `crates/gpui_telegram_community/src/store/posts.rs:1950-1980` & `store/schema.rs` + `client/src/community_runtime/bsky_local_store.rs` | `posts.rs:1953,1974` runs `items.iter().any(|m| m.media_id == trimmed)` inside row loop (**O(R²)** dedup); `gpui_telegram_community` issues 37 `LIKE` queries; `bsky_local_store.rs` has 12 tables with only 3 indexes and 7 `LIKE` scans. | Deduplicate media IDs with `HashSet<String>` (**O(R)**); add missing composite SQLite indexes & FTS5 search index in `bsky_local_store.rs` and `gpui_telegram_community/src/store/schema.rs`. | **50×–200×** at ≥2K community posts |
| **A9** | `crates/bsky_feedgen/src/math.rs:69-83` | `embed_text` heap-allocates a fresh `String` via `format!("tri:{tri}")`, `format!("cjk1:{c}")`, `format!("cjk2:{}{}", ...)` for every single trigram/CJK bigram of every post ranked. | Stream prefix bytes + UTF-8 bytes directly into a stack FNV-1a hasher (`fnv1a_chain(&[b"tri:", win])`) — **0 heap allocations** per feature. | **15×–40×** feed-ranking inner loop |
| **A10** | `crates/gpui_telegram_desktop/src/views/app_shell/shell_bot_fusion.rs:1973, 2069-2085` & `shell_stage_actions.rs:1365` | `recent_steps.insert(0, ...)` and `sb.dialogs.insert(0, ...)` (also in `shell_composer_actions.rs:290,484`, `shell_miniapp_catalog.rs:1041`, `shell_overlays_render.rs:3518`, `shell_pts_updates.rs:1665`) do **O(N)** `Vec` shifts; `shell_bot_fusion.rs:2069` does N+1 `get_workflow()` + linear `pending_ask_cards.iter().find()` (**O(W × C)**). | Use `VecDeque` for front-inserted ring buffers (`recent_steps`, `active_stories`, `background_watch_tasks`); index `pending_ask_cards` by `workflow_id` `HashMap` and return workflow summaries+labels in a single pass. | **20×–100×** under heavy workflow/dialog churn |

---

### (b) Biggest Over-Abstracted / Deletable Code Blocks SAFE Under All 6 Red Lines — Directive #2

All targets below have **0 ledger-locked files**, **0 Gate 6.7 conflicts**, **0 R3/R5/H3/H4 violations**, and are **outside Wave 1's active Rust files**:

| # | Target Path(s) | Exact LOC | Red-Line Safety | What to Delete / Collapse (Zero Feature Loss) |
|---|---|---|---|---|
| **B1** | `crates/gpui_telegram_desktop/src/views/app_shell/bot_fusion_runtime.rs` + duplicate callers in `shell_bot_fusion.rs` | **1,308 LOC** (+ ~2,000 LOC glue in `shell_bot_fusion.rs`) | Unlocked (0 ledger, not in R3/R5) | **Delete fake JSON-file runtime** (`run_routine` no-op L557, `run_workflow` fake echo executor L1030-1095, 7 fake `self.clone()` facade accessors L334-358) and delegate directly to `fabushi_harness::{FabushiMemoryService, FabushiSkillsManager, FabushiMcpHub, DurableWorkflowEngine, FabushiStateDb}`! |
| **B2** | `crates/fabushi_harness/src/opencode_ops/` (15 files — untouched by Wave 1!) | **7,189 LOC** | Unlocked (0 ledger; only 5 external lines in `agent/src/opencode/mod.rs` & `desktop/local_coding_runtime.rs`) | **Collapse duplicated kernel sub-engines**: `opencode_ops/workflows/worktrees.rs` (337 LOC -> delegate to `fabushi_harness::workspace::WorkspaceManager`), `opencode_ops/permissions/` (1,005 LOC -> merge into `security::approval`), `opencode_ops/browser_policy.rs` (388 LOC -> delegate to `crates/browser-policy`), `opencode_ops/mcp_bridge.rs` (514 LOC -> merge into `fabushi_harness::mcp`). Est. **-3,500 to -4,500 LOC** with zero feature loss. |
| **B3** | `crates/gpui_telegram_agent/src/hermes/{memory.rs, skills.rs, security.rs}` (unlocked duplicates of `fabushi_harness`) | **4,949 LOC** (1,620 + 1,203 + 2,126) | Unlocked (`hermes/` has **0** ledger files & **0** Gate 6.7 files!) | Replace duplicate storage/scoring/approval/skill-index internals in `hermes/{memory,skills,security}.rs` with thin delegation to `fabushi_harness::{memory,skills,security}` (keeping `hermes`'s public structs as thin wrappers so downstream callers compile unchanged). Est. **-3,000+ LOC** + unifies security boundary! |
| **B4** | `crates/gpui_telegram_desktop/src/views/openbot/` (20 files) | **19,981 LOC** | Unlocked (**0** ledger files; note R5's `OPENBOT_PAGE_RAIL_WIDTH` is in `views/apple_sidebar.rs`, NOT in `views/openbot/`!) | Audit all 20 files against the 153 call sites (`views/shell.rs`, `usage_dialog.rs`): delete dead legacy OpenBot workspace pages (`workspace_shell.rs`, `page_rail.rs`, `agent_studio.rs`, duplicate `secondary_pages.rs` 2,744 LOC & `steps_and_trace.rs` 2,831 LOC) superseded by unified Fabushi views. Est. **-6,000 to -12,000 LOC**. |
| **B5** | `crates/gpui_telegram_cli/src/{unified_parser.rs, cli_parser.rs, unified_commands.rs}` | **6,609 LOC** (2,879 + 1,271 + 2,459) | Unlocked (0 ledger, H5 clean) | Consolidate the two overlapping hand-rolled arg parsers (`cli_parser.rs` + `unified_parser.rs`) into one declarative command-table parser + shared option extractor; eliminate duplicated flag/env fallback loops across 30+ subcommand arms. Est. **-2,000 to -3,000 LOC**. |
| **B6** | `crates/gpui_telegram_agent/src/hermes/providers.rs` | **11,607 LOC** (1 file!) | Unlocked (0 ledger) | Collapse 20+ copy-pasted OpenAI-compatible provider branches (identical SSE chunk parsing, header injection, retry/backoff, and usage extraction) into a single table-driven `OpenAiCompatProfile` descriptor array + 3 protocol codecs (OpenAI-compat, Anthropic Messages, Gemini GenerateContent). Est. **-4,500 to -6,500 LOC**. |
| **B7** | `crates/gpui_telegram_desktop/src/views/app_shell/shell_bot_fusion.rs` | **15,197 LOC** (largest file in repo!) | Unlocked (0 ledger, not in R3/R5) | Strip dead OpenBot-to-Fabushi synchronization shims, repeated `unwrap_or_default()` DTO mapping boilerplate, and stale fallback paths left over after `openbot_runtime` retirement. Est. **-4,000+ LOC** and split by cohesive sub-domain. |
| **B8** | Feature-gate / isolate `atproto_*` + `bsky_*` (6 crates = **62,199 LOC**) | **62,199 LOC** | Unlocked (**0** ledger files!) | Keep crates in workspace if product still wants Bluesky mode, but make `atproto_pds`/`atproto_relay`/`bsky_appview`/`bsky_feedgen`/`bsky_ozone` **optional Cargo features** on `gpui_telegram_server` (and isolate `views/community/` 51.7K LOC behind a feature flag on `desktop`) so core builds drop >110K LOC from default compile graphs. |

> **Explicit Do-Not-Delete Traps Verified**:
> - `crates/orca_ide/src/{facade.rs, system_services.rs}` (43 LOC total): **KEEP** — H3 & H4 in `check_fabushi_harness_guardrails.py` assert file existence!
> - `crates/gpui_telegram_desktop/src/views/app_shell/{shell_observers.rs, shell_orca.rs}`: **KEEP** — R3 asserts file existence!
> - `crates/gpui_telegram_desktop/src/views/apple_sidebar.rs` (`OPENBOT_PAGE_RAIL_WIDTH = 52.0`) and the other 5 R5 files: **KEEP** exact `pub const` declarations!
> - `crates/gpui_telegram_agent/src/{acp/runner.rs, tasks/fsm.rs, mcp/registry.rs, computer/cua_executor.rs, talk/coordinator.rs}`: **KEEP** real `pub struct`/`pub fn` definitions (Gate 6.7 forbids bare `pub use` shims).

---

### (c) Unnecessary 3P & Phantom Crates Replaceable With `std` or Directly Removable — Directive #8

#### Tier 1: Zero-Effort Pure Deletions — 42 Completely Unused `[dependencies]` (0 `src/`, 0 `tests/` hits!) + 2 Misplaced Test-Only Deps + 3 Unused Root Workspace 3P Deps

1. **Sever Transitive `mahayana-host-runtime` Poisoning (Gate-6.4-Verified Safe!)**:
   - `crates/gpui_telegram_core/Cargo.toml`: remove `mahayana-host-runtime`, `mahayana-node-agent-coordinator` *(keep `fabushi-messaging-core` per Gate 6.4!)*. **Impact**: Removes the 1,310-file `mahayana-host-runtime` from the transitive build closure of `gpui_telegram_cli`, `fabushi_remote_engine`, `fabushi_remote_daemon`, `gpui_telegram_media`, `gpui_telegram_webrtc`, `gpui_telegram_community`, and `fabushi_subscription`!
   - `crates/gpui_telegram_proto/Cargo.toml`: remove `mahayana-host-runtime` *(keep `fabushi-messaging-core` + `mahayana-node-agent-coordinator` per Gate 6.4)*.
   - `crates/gpui_telegram_client/Cargo.toml`: remove `mahayana-host-runtime` *(keep `fabushi-messaging-core` + `mahayana-node-agent-coordinator` per Gate 6.4)*.
   - `crates/gpui_telegram_media/Cargo.toml`: remove `fabushi-messaging-core`, `mahayana-node-agent-coordinator` *(not in Gate 6.4)*.
   - `crates/gpui_telegram_webrtc/Cargo.toml`: remove `fabushi-messaging-core`, `mahayana-node-agent-coordinator`, `gpui_telegram_proto` *(not in Gate 6.4)*.
   *(DO NOT remove inherited deps from `gpui_telegram_server`, `gpui_telegram_agent`, or `gpui_telegram_desktop` — Gate 6.4 asserts all 3 there!)*

2. **Delete 29 Completely Unused 3P `[dependencies]` Across Non-Wave-1 Crates**:
   - `crates/gpui_telegram_webrtc/Cargo.toml`: remove **`hound`** (sole user in workspace!), **`rubato`** (sole user in workspace!), **`image`**, **`anyhow`**, **`async-trait`**, **`tracing`**, **`uuid`** (7 dead 3P deps!).
   - `crates/gpui_telegram_agent/Cargo.toml`: remove **`chrono-tz`** (sole user in workspace — drops entire IANA tz DB crate!), **`ed25519-dalek`**.
   - `crates/gpui_telegram_server/Cargo.toml`: remove **`ring`** (0 hits!), **`x25519-dalek`** (0 hits!); move **`spki`** (3 test hits, 0 prod) to `[dev-dependencies]`.
   - `crates/fabushi_remote_daemon/Cargo.toml`: remove **`chrono`**, **`gpui_telegram_core`**, **`serde`**, **`tracing`**, **`tracing-subscriber`** (5 dead deps!).
   - `crates/fabushi_remote_engine/Cargo.toml`: remove **`anyhow`**, **`async-trait`**.
   - `crates/gpui_telegram_cli/Cargo.toml`: remove **`anyhow`**, **`tracing`**.
   - `crates/gpui_telegram_proto/Cargo.toml`: remove **`base64`** (0 `base64::` hits in `src/`!).
   - `crates/gpui_telegram_client/Cargo.toml`: move **`tempfile`** (17 test hits, 0 prod) to `[dev-dependencies]`.
   - `crates/atproto_relay/Cargo.toml`: remove **`hex`**, **`sha2`**, **`uuid`**.
   - `crates/bsky_appview/Cargo.toml`: remove **`tower-http`**.
   - `crates/bsky_feedgen/Cargo.toml`: remove **`tower-http`**, **`uuid`**.
   - `crates/bsky_ozone/Cargo.toml`: remove **`tower-http`**, **`uuid`**.

3. **Prune Dead `[workspace.dependencies]` in Root `Cargo.toml`**:
   - Verified `inherited/*/Cargo.toml` has **0** `{ workspace = true }` refs.
   - Completely unused 3P entries in root `Cargo.toml`: **`prost`**, **`prost-types`**, **`webauthn-rs`** (plus **`hound`** & **`rubato`** once removed from `gpui_telegram_webrtc`!).

#### Tier 2: Low-Usage 3P Crates Easily Replaced With Concise Rust `std` (Wave 2 Strip List)

| 3P Crate | Non-Wave-1 Crates Using It (Exact Prod Call Sites) | Concise `std` Replacement | LOC of `std` Impl |
|---|---|---|---|
| **`hex`** | `atproto_pds` (1 hit `crypto_store.rs:186`), `bot-browser` (27), `fabushi_harness` (25) | `hex_encode`/`hex_decode` nibble loop (no `format!` alloc) | ~25 LOC |
| **`subtle`** | `gpui_telegram_core` (1), `atproto_{pds,relay}` (1 ea), `bsky_{appview,feedgen,ozone}` (1 ea), `fabushi_harness` (3), `gpui_telegram_server` (7) | `ct_eq(a: &[u8], b: &[u8]) -> bool` using `std::hint::black_box` XOR fold (1 shared helper in `gpui_telegram_core` / `atproto_core`) | ~12 LOC |
| **`data-encoding`** | `atproto_core` (1 `cid.rs:7`), `atproto_pds` (1 `crypto_store.rs:11`), `bot-browser` (2 `e2ee_sync.rs:11`, `totp.rs:3`) | RFC 4648 Base32 `NOPAD` encode/decode bit-accumulator in `std` | ~45 LOC |
| **`bs58`** | `atproto_core` (3 hits in 1 file `crypto/multikey.rs:29,109`) | Base58 Bitcoin alphabet big-int base conversion loop in `std` | ~40 LOC |
| **`crossbeam-queue`** | `gpui_telegram_server` (1 hit `src/db/pool.rs:1`: `ArrayQueue`) | `std::sync::Mutex<VecDeque<Conn>>` (SQLite pool contention is microseconds vs ms query I/O) | ~10 LOC |
| **`fs2`** | `fabushi_harness` (8 hits in `src/workspace.rs:14`) | `std::fs::File::lock_exclusive` (Rust 1.89+) or direct `libc::flock` (`fabushi_harness` already depends on `libc`!) | ~20 LOC |
| **`async-trait`** | `gpui_telegram_agent` (1 file `browser_subagent.rs`), `bsky_appview` (1 file `media_proxy.rs`), `bot-browser` (5f), `fabushi_harness` (11f), `gpui_telegram_server` (9f) | Rust 1.85+ native `async fn` in traits (or explicit `Pin<Box<dyn Future + Send + '_>>` for `dyn Trait`) — eliminates proc-macro compile overhead! | ~0–5 LOC/trait |
| **`thiserror`** (1-file crates) | `atproto_{core,pds,relay}`, `bsky_{appview,feedgen,ozone}`, `bot-browser`, `fabushi_remote_engine`, `gpui_telegram_cli` (each uses it in **1 file**!) | Manual `impl Display + std::error::Error` (eliminates `syn`/`quote`/`proc-macro2` expansion per crate!) | ~25–40 LOC/file |
| **`base64`** (1–2 hit crates) | `bsky_appview` (2), `bsky_feedgen` (2), `bsky_ozone` (2), `atproto_relay` (4) | Reuse one shared RFC 4648 `std` base64 helper in `atproto_core` (removes `base64` from 5 crates!) | ~60 LOC once |
| **`chrono`** (1–2 hit crates) | `gpui_telegram_community` (1 hit `moderation.rs:149`: `timestamp_millis()`), `gpui_telegram_cli` (2 hits `envelope.rs:27`, `unified_commands.rs:691`: `to_rfc3339()`) | `SystemTime::now().duration_since(UNIX_EPOCH)` + Howard Hinnant `civil_from_days` RFC3339 formatter (~25 LOC `std`) | ~25 LOC |
| **`uuid`** (1-hit crates) | `gpui_telegram_cli` (1 hit `ui_eval.rs:17`), `bsky_appview` (1 hit), `gpui_telegram_test_harness` (1 hit) | 16-byte random/counter RFC 4122 v4 hex formatter | ~15 LOC |
| **`tokio-util`** | `gpui_telegram_server` (1 hit `media/streaming.rs:9`: `ReaderStream`), `fabushi_harness` (3 hits: `CancellationToken`) | Tiny `watch::channel(false)` cancel token + 20-line chunked `AsyncRead` stream adapter | ~30 LOC |
| **`parking_lot`** (low-hit crates) | `gpui_telegram_community` (3), `gpui_telegram_media` (4), `atproto_pds` (4), `bsky_feedgen` (4), `bsky_ozone` (5), `gpui_telegram_agent` (6) | `std::sync::{Mutex, RwLock}` (note: on Linux `std::sync::Mutex` is already futex-based!) | 0 LOC |

---

### (d) Top Silent-Failure & Miscalculation Corners — Directives #3 & #9 (Outside Wave 1)

Every corner below was verified line-by-line in production code and represents a high-probability outage, data-corruption, or security-bypass incident:

#### 1. `fabushi_remote_engine` & `fabushi_remote_daemon` (5 Critical Corners)
1. **Random-Order Lease Bypass (`crates/fabushi_remote_engine/src/control_lease.rs:163-188`) — P0 Security/Control Split-Brain**:
   - `acquire_exclusive_lease` calls `guard.values().find(|s| s.session_id != session.session_id)` on a **`HashMap`** (randomized iteration order!). If a `Terminal` or `AiMcp` session AND a human `Desktop` session both exist, `.find()` can inspect the non-Desktop session first, skip the `Desktop` conflict check entirely, and **grant two concurrent exclusive Desktop controllers**!
   - **Fix + Test**: Check `guard.values().any(|s| s.session_id != session.session_id && s.mode == RemoteControlMode::Desktop && !(allow_preempt_ai && s.controller_kind == RemoteControllerKind::AiMcp && session.controller_kind != RemoteControllerKind::AiMcp))` across *all* sessions before evicting/inserting. Add a multi-session deterministic test asserting human Desktop lease is NEVER bypassed when co-existing with Terminal/AiMcp sessions.
2. **Unbounded Chunk Write Corruption, OOM Allocation & Crash-Zeroing (`crates/fabushi_remote_engine/src/file_transfer.rs:70-75, 118-129, 215, 394-452`) — P0 Data Corruption**:
   - `write_chunk` validates `offset % chunk_size == 0` but **NEVER validates `chunk.data.len() == expected_chunk_len`** (a malformed/oversized chunk silently overwrites adjacent chunks or extends past `total_bytes`, and if `expected_full` SHA-256 is `None`, marks the corrupted file `Completed`!).
   - `write_chunk` calls `file.flush()` (`L416`, a no-op on `std::fs::File`) instead of `sync_data()` before `persist_state` (`sync_all` on JSON bitmap) -> power loss leaves bitmap claiming chunk written while file bytes are zeroes.
   - `chunk_count_for` (`L74`) panics on `chunk_size == 0` and `create_download` (`L215`) allocates `vec![false; chunks]` for untrusted `total_bytes` -> instant OOM abort on huge `total_bytes`.
   - `write_chunk` holds `self.tasks.write()` across blocking disk I/O and full-file SHA-256 (`L374-452`), stalling all transfers; `FileTransferManager::new` (`L118-129`) silently drops corrupted state `.json` files.
   - **Fix + Test**: Enforce `chunk.data.len() == expected_len`, max `total_bytes`/chunk cap, `sync_data()` before bitmap update, release lock during disk I/O + final SHA-256, quarantine/report corrupt `.json` files instead of `.flatten()` swallowing.
3. **TOCTOU Race & Orphan PTY Shell Leak (`crates/fabushi_remote_engine/src/terminal/mod.rs:272-345, 570`) — P1 Resource Leak & Panic Risk**:
   - `new_session` checks `self.has_session(&session_name)` under a read lock (`L273`), drops the lock, spawns a real OS PTY shell (`L319`), and later inserts under write lock — concurrent duplicate `new_session("build")` spawns 2 real shells and overwrites/orphans one! Also audit `&session_id[..6]` (`L272`) and `&full_token[..16]` (`L570`) to use `.get(..N)` safe slicing.
   - **Fix + Test**: Reserve slot in `sessions` under write lock (or check-and-insert atomically and kill spawned PTY on collision); add `Barrier`-synchronized concurrent `new_session` stress test.
4. **Daemon Ignores Kill-Switch Preemption & Silently Swallows Errors / Mistyped Booleans (`crates/fabushi_remote_daemon/src/main.rs:148-275`) — P0 Security & Silent Failure**:
   - `input.mouse`, `input.keyboard`, `power.action`, `ax.action`, and `display.privacy` NEVER check `self.control_hub.override_epoch()` or an active lease — remote/IPC input continues even after local user hits `sessions.disconnect_all`!
   - `audio.mic_passthrough` (`L273`) runs `let _ = self.audio.set_mic_passthrough(enabled);` and unconditionally returns `ok` even on OS failure!
   - `display.privacy` (`L229`) and `input.relative_mouse` (`L163`) default missing/mistyped `enabled` to `false` (a typo `{"enable": true}` silently **turns OFF** privacy screen and returns `ok`!); `display_index as u32` (`L127, 219`) silently truncates `u64` wraparound to display `0`.
   - **Fix + Test**: Require strict parameter validation (`bool` required, `u32::try_from` bounds check), propagate `set_mic_passthrough` errors, enforce active lease/preemption epoch on privileged actions.
5. **Unix Socket `0755 -> 0600` Permission Race (`crates/fabushi_remote_engine/src/ipc/mod.rs:214, 232-233`)**:
   - Parent directory `set_permissions(0o700)` failure is swallowed (`let _ = ...` at `L214`), and `UnixListener::bind` creates socket before `set_permissions(0o600)`.
   - **Fix + Test**: Fail closed if parent dir `0o700` fails (and verify owner UID + `0o700` permissions before `bind`).

#### 2. `gpui_telegram_cli` (3 Critical Corners)
6. **Non-Atomic Plaintext Token Write & Silent Corruption Masking (`crates/gpui_telegram_cli/src/session_store.rs:52-59, 78, 89-108`) — P0 Auth Loss & Token Exposure**:
   - `save_cli_session_to` opens `cli_session.json` with `.truncate(true)` in-place (no temp file + `sync_all` + atomic `rename`) and swallows `set_permissions(0o600)` errors with `let _ =` (`L78, L107`). Concurrent CLI calls or crash mid-write truncate the session file to 0 bytes.
   - `load_cli_session_from` (`L53-54`) uses `.ok()?` on both `read_to_string` and `serde_json::from_str`, silently treating permission errors and corrupted JSON as "not logged in".
   - **Fix + Test**: Write temp file with `0o600` mode + `sync_all` + atomic `rename`; fail closed on `set_permissions` error; distinguish `NotFound` (`Ok(None)`) from `PermissionDenied`/`InvalidJson` (`Err`).
7. **Silent Split-Brain Fallback on Non-Idempotent IPC Calls (`crates/gpui_telegram_cli/src/ipc_client.rs:102-157`) — P0 Duplicate Side-Effect Execution**:
   - `try_ipc` (`L121`) maps **ALL** `Err(_)` (timeout after server already executed the mutation, broken pipe, malformed JSON, permission denied) to `Ok(None)`, causing `call_ipc_or_http` (`L149-156`) to silently execute the command a **second time** against the remote HTTP server — EVEN when the user explicitly passed `--socket-path` (`self.ipc_explicit == true`)!
   - **Fix + Test**: Only fall back to HTTP on `ConnectionRefused`/`NotFound` when `!self.ipc_explicit` and caller marks the op safe for fallback; fail fast on timeouts, protocol errors, permission errors, or explicit `--socket-path`.
8. **HTTP 200 HTML/Proxy Garbage Silently Treated as JSON Success (`crates/gpui_telegram_cli/src/http_client.rs:76-84, 202-209`)**:
   - `serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }))` (and `resp.json().await.unwrap_or_else(...)` in `post_action` L202) returns `Ok(Executed({"error": "invalid_response_body"}))` when a reverse proxy returns HTTP 200 with truncated body or HTML login page!
   - **Fix + Test**: Return `Err(CliError::Http("invalid JSON response..."))` on non-empty unparseable JSON bodies.

#### 3. `gpui_telegram_agent` (3 Critical Corners)
9. **Approval Scope Over-Broadening Bypass (`crates/gpui_telegram_agent/src/hermes/security.rs:1706-1728`) — P0 Security**:
   - `build_approval_pattern` still falls back to prefix-word allowlisting (`L1717`: `allow {tool_name} {first_words}`) for non-shell binaries that execute arbitrary code (`git -c core.sshCommand=...`, `find -exec`, `awk`, `tar --checkpoint-action=exec`, `env`, `xargs`, `cargo`, `npm`, `ssh`, `docker`), AND falls back to tool-wide unconditional `allow {tool_name}` (`L1728`) for any tool without keys `["path", "file_path", "target", "table", "url"]`!
   - **Fix + Test**: Bind ALL session/once approvals via `fabushi_harness::security::approval::canonical_args_sha256` (exact argument hash) or strictly validated read-only allowlist; add regression tests blocking `git -c`, `find -exec`, `env sh`, and unknown-key tool approval widening.
10. **Context Token Accounting Rounding Distortion (`crates/gpui_telegram_agent/src/hermes/context.rs:1046-1060`) — P1 Silent Miscalculation**:
    - When `authoritative_total < estimated_sum`, rounding 5 categories individually with `.round()` can produce `partial > actual`, causing `msgs = actual.saturating_sub(partial)` to silently collapse `Messages` to `0` while reported category sum exceeds `actual`! Also check `estimate_tokens` overflow on multi-MB strings (`cjk_chars * 3` on 32-bit or huge payloads).
    - **Fix + Test**: Use Largest Remainder Method (Hamilton apportionment) with `u128` arithmetic so `sum(categories) == actual` is an exact mathematical invariant for every input.
11. **Silent `let _ =` Drop of Terminal/Watch/Persistence Failures (`crates/gpui_telegram_agent/src/hermes/watch_runtime.rs:645`, `mod.rs`, `state_db.rs`)**:
    - `gpui_telegram_agent/src` has **262 `let _ =`** and **222 `.unwrap_or_default()`** in production paths — including `watch_runtime.rs` dropping event notifications and `state_db.rs` deserialization fallbacks that silently return empty session/tool state on corrupt rows.
    - **Fix + Test**: Audit top persistence/channel-send `let _ =` sites in `hermes/{state_db,watch_runtime,mod}.rs`; log structured warnings or propagate errors on DB/JSON corruption.

#### 4. `gpui_telegram_desktop` (3 Critical Corners)
12. **Silent Fake Routine/Workflow Execution & Corrupt-DB Data Wipe (`crates/gpui_telegram_desktop/src/views/app_shell/bot_fusion_runtime.rs:317, 329, 557-562, 1030-1095`) — P0 Red-Line Violation & Data Loss**:
    - `open()` (`L317`) silently swallows corrupt JSON via `.unwrap_or_default()`, and the next `persist()` overwrites the user's entire local agents/skills/memories/workflows file with an empty DB while swallowing `fs::rename` errors (`L329`) and skipping `sync_all()`!
    - `run_routine()` (`L557`) ignores `_req` and returns fake `"completed"`; `run_workflow()` (`L1030-1095`) evaluates `Condition` via `condition_mocks.unwrap_or(true)` and echoes prompt text as `"done"` for `Agent`/`Llm`/`Image`/`Run`!
    - **Fix + Test**: Delete fake execution; wire directly to `fabushi_harness::DurableWorkflowEngine` + `FabushiStateDb` (or return explicit structured `Err("unavailable")` if unconfigured — fail closed!); never overwrite corrupt state files (quarantine to `.corrupt.<ts>` and return error).
13. **Silent `unwrap_or_default()` UI State Erasure in `shell_bot_fusion.rs:1892, 1905, 2017-2080`**:
    - Listing skills/memories/MCP/routines/workflows silently turns DB/runtime errors into empty `Vec` (`unwrap_or_default()`), and `save_skill` (`L1905`) drops write errors with `let _ =`, making users believe their skills/memories vanished or were saved when I/O failed!
    - **Fix + Test**: Surface structured error banners/state in `BotFusionState` instead of blank lists; propagate `save_skill` failures.
14. **Silent Permission Failure on Multi-Account Credential Directories (`crates/gpui_telegram_desktop/src/views/app_shell/local_subscription_bridge.rs:291-302`)**:
    - `std::fs::set_permissions(&slot_dir, 0o700)` is discarded with `let _ =` (`L291, L292, L301`) before storing OAuth/API credentials inside `slot_dir` — if `chmod 0700` fails, credentials are written into a world-readable directory!
    - **Fix + Test**: Return `Err` if setting `0o700` fails (fail-closed) and use `DirBuilderExt::mode(0o700)` at creation time to eliminate the race window.

---

## Part 5 — Ranked Wave 2 Execution Tickets (Ready for Swarm Dispatch)

Each ticket has **strictly disjoint file ownership** (zero overlap with Wave 1 or peer Wave 2 tickets) and respects all 6 `AGENTS.md` red lines:

| Ticket | Suggested Worker | Priority | Exact Owned Files (Strict Boundary) | Deliverables & Done Gate |
|---|---|---|---|---|
| **W2-1** | `remote-hardening` | **P0** | `crates/fabushi_remote_engine/`, `crates/fabushi_remote_daemon/` | Fix `control_lease.rs` HashMap lease bypass (#1), `file_transfer.rs` O(C²) bitmap+fsync + chunk-length corruption + OOM + lock-across-IO (#2, A1), `terminal/mod.rs` TOCTOU PTY race + safe slicing (#3), `daemon/main.rs` preemption check + strict param validation + mic error propagation (#4), `ipc/mod.rs` 0700 fail-closed (#5). Strip 7 dead deps (`anyhow`, `async-trait`, `chrono`, `gpui_telegram_core`, `serde`, `tracing`, `tracing-subscriber`). Proof test ≥100× chunk speedup + concurrency/corruption regression tests. |
| **W2-2** | `cli-hardening-debloat` | **P0** | `crates/gpui_telegram_cli/` | Fix `session_store.rs` atomic 0600 write & corrupt-JSON reporting (#6), `ipc_client.rs` non-idempotent silent HTTP fallback & `--socket-path` fail-fast (#7), `http_client.rs` reject HTTP 200 non-JSON garbage (#8). Strip dead `anyhow`/`tracing` + `std`-replace `uuid`/`chrono` (1-2 hits). Consolidate duplicate `cli_parser.rs` + `unified_parser.rs` (-2K+ LOC). Verify H5 (`cargo tree -p gpui_telegram_cli` zero `gpui`). |
| **W2-3** | `dep-strip-workspace` | **P0** | Root `Cargo.toml` + `Cargo.toml` ONLY of `gpui_telegram_{core,proto,client,media,webrtc,agent,server}`, `atproto_{core,pds,relay}`, `bsky_{appview,feedgen,ozone}` (+ minimal `std` helper files in `atproto_core`, `gpui_telegram_core`, `gpui_telegram_community`) | Sever unused `mahayana-host-runtime` from `core`/`proto`/`client` and unused inherited deps from `media`/`webrtc` (strictly keeping Gate 6.4 required edges!). Delete all 29 dead 3P `[dependencies]` + move `tempfile`/`spki` to `[dev-dependencies]` + remove unused `prost`/`prost-types`/`webauthn-rs`/`hound`/`rubato` from root `Cargo.toml`. Replace `hex`/`subtle`/`bs58`/`data-encoding`/`crossbeam-queue` with `std`. Run all 3 guardrail scripts! |
| **W2-4** | `agent-hermes-unify` | **P1** | `crates/gpui_telegram_agent/src/hermes/` | Fix `security.rs:1706-1728` approval scope widening (#9), `context.rs:1046-1060` Hamilton token apportionment (#10), `tools_file.rs:767-781` O(N×M)->O(N+M) rolling-hash fuzzy patch (A5), `memory.rs` + `state_db.rs` FTS5/indexed search replacing full-table scans (A6). Delegate `hermes/{memory,skills,security}` internals to `fabushi_harness` and collapse duplicate OpenAI-compat branches in `providers.rs` (-4K–7K LOC). |
| **W2-5** | `desktop-fusion-truth` | **P1** | `crates/gpui_telegram_desktop/src/views/app_shell/{bot_fusion_runtime.rs, shell_bot_fusion.rs, shell_truth.rs, shell_pts_updates.rs, local_subscription_bridge.rs}`, `crates/gpui_telegram_desktop/src/views/conversation_stage.rs` | Eradicate fake `run_routine`/`run_workflow` & corrupt-JSON data wipe in `bot_fusion_runtime.rs` (#12), fail-closed `0o700` in `local_subscription_bridge.rs` (#14), surface UI errors instead of `unwrap_or_default()` (#13). Fix O(M×A) merge in `shell_truth.rs` (A2) and Fenwick-tree `RowHeightCache` + `msg_to_chat` index in `conversation_stage.rs` (A7). Strictly preserve R3 & R5! |
| **W2-6** | `client-community-perf` | **P1** | `crates/gpui_telegram_client/src/{dialogs/, cache/, community_runtime/}`, `crates/gpui_telegram_community/src/`, `crates/bsky_feedgen/src/math.rs` | Fix `DialogsList` O(N²) insert/unfreeze (A3), `local_store.rs` O(TotalMsgs) `find_chat_for_message` + O(M²) `insert_message` (A4), `posts.rs` O(R²) media dedup + missing SQLite indexes in `bsky_local_store.rs` & `community/store/schema.rs` (A8), and zero-alloc stack FNV-1a in `bsky_feedgen/src/math.rs` (A9). Preserve all 165 locked `client` ledger files/pub symbols! |
| **W2-7** | `harness-opencode-debloat` | **P2** | `crates/fabushi_harness/src/opencode_ops/`, `crates/gpui_telegram_desktop/src/views/openbot/` | Collapse `opencode_ops/` (7,189 LOC) duplicates (`worktrees`, `permissions`, `browser_policy`, `mcp_bridge`) into canonical `fabushi_harness` modules (B2, maintaining ≤800 LOC/file H1!). Prune dead legacy pages in `desktop/src/views/openbot/` (B4, preserving `apple_sidebar.rs` R5 constant untouched). |
