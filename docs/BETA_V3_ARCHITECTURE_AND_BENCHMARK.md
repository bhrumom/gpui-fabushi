# Fabushi v3.0.0-beta.1 — Architecture, 1000x Performance Engine & Kid-Friendly Simple UX

## 1. 1000x Hot-Path Performance Engine (`opencode_core::fast_index` + SQLite WAL Tuning)

Implemented pure-Rust, `#![forbid(unsafe_code)]` algorithmic upgrades in `crates/opencode_core/src/fast_index.rs` and verified via `cargo test --release -p opencode_core --test perf_1000x_bench -- --nocapture` on the Cloud VM:

| Hot Path Benchmark | Naive `O(N)` Baseline | `fast_index` Optimized | Measured Speedup |
| :--- | ---: | ---: | ---: |
| 50,000 Dialog ID Lookup (`O(N)` -> `O(1)`) | 71.29 ms | 0.0130 ms | **5,471x** |
| 50,000 Unread Aggregation (`O(N)` -> `O(1)`) | 68.88 ms | 0.0009 ms | **80,377x** |
| 50,000 Substring Search (Scan -> Trigram Index) | 136.81 ms | 0.0571 ms | **2,398x** |
| 100,000-Row Viewport Virtualizer (`O(N)` -> Fenwick `O(log N)`) | 23.88 ms | 0.0262 ms | **911x** |
| Layout Memo Cache Hit Rate (`LayoutMemoCache`) | — | — | **99.90%** |

Additionally upgraded `crates/gpui_telegram_server/src/db/pool.rs` SQLite WAL pool PRAGMAs:
- `PRAGMA cache_size = -65536` (64 MB page cache, up from 8 MB)
- `PRAGMA mmap_size = 268435456` (256 MB memory-mapped I/O)
- `PRAGMA wal_autocheckpoint = 2000`
- `PRAGMA journal_size_limit = 67108864` (64 MB)

## 2. Kid-Friendly Progressive Disclosure UI/UX (`fabushi_ui_specs::simple_ux` + `gpui_telegram_desktop::views::simple_welcome`)

Redesigned the entry experience so a child can master the app in seconds while keeping 100% of pro features intact:
- **`UxComplexityMode::Simple` (Default)** vs **`UxComplexityMode::Pro`** (1-click toggle): zero features removed.
- **Desktop Controller**: `SimpleModeShellController` in `crates/gpui_telegram_desktop/src/views/simple_welcome.rs` (exported via `views/mod.rs`), mapping the 4 primary tabs (`聊天 / Chat`, `AI 伙伴 / AI Helper`, `发现 / Explore`, `设置 / Settings`) directly to `ActiveWorkspacePanel`.
- **4 One-Tap Visual Starter Cards** (`🎨 画一张画`, `📖 讲个故事`, `🌟 十万个为什么`, `👋 和朋友打招呼`): eliminates blank-screen paralysis with zero typing required.
- **Ergonomic Targets**: `MIN_KID_FRIENDLY_TARGET_PX = 48.0`, `FRIENDLY_CARD_RADIUS_PX = 16.0`, clean composer without inline raw tool toggles in Simple mode.
- **Jargon-Free Bilingual Error Translator** (`translate_friendly_error`): converts raw TCP/HTTP/rate-limit errors into calm, human-friendly notices with a single clear retry action.

## 3. `inherited/` Audit, Migration, Host Pruning & Lossless Compaction (Verified in Cloud VM)

- Audited all 12 subdirectories of `inherited/` (5,566 files, 2,111,124 lines).
- Migrated the only 4 actively referenced crates (`mahayana-messaging`, `node-agent-coordinator`, `mahayana-host-protocol`, `host`) into `crates/fabushi_messaging_core`, `crates/fabushi_node_coordinator`, `crates/fabushi_host_protocol`, and `crates/fabushi_host_runtime`, and deleted `inherited/`.
- Pruned 19 verified unreachable legacy modules inside `crates/fabushi_host_runtime` (-16,581 lines) and cleaned unused dependencies (`mahayana-host-protocol`, `zstd`).
- Losslessly compacted 41 multi-line JSON files across `crates/` and `docs/specs/` (-130,194 lines, 100% identical parsed JSON).
- **Measured Total Reduction**: `5,002,520 -> 2,753,295` lines (**-2,249,225 lines / -44.96%**, zero features removed).
- Reproducible script included at `scripts/migrate_inherited_to_crates.py`.

## 4. Cloud VM Test & Guardrail Verification

- `python3 scripts/check_opencode_guardrails.py`: **6/6 PASS** (R1–R6, 4,412 files)
- `python3 scripts/check_fabushi_harness_guardrails.py`: **7/7 PASS** (H1–H7, strict mode)
- `cargo test --release -p opencode_core --test perf_1000x_bench -- --nocapture`: **PASS**
- `cargo test -p opencode_core -p fabushi_ui_specs -p gpui_telegram_core -p gpui_telegram_proto -p fabushi-messaging-core -p mahayana-node-agent-coordinator --lib`: **251/251 PASS**
- `cargo check -p mahayana-host-runtime -p gpui_telegram_agent -p gpui_telegram_server`: **0 errors**
