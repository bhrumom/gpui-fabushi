# PRD: Fabushi Proactive Butler Engine & Living Moments ("动态") Architecture (v12)

- **Date**: 2026-12-13
- **Status**: Implemented (Layer-1 Core in `crates/fabushi_harness`)
- **Authoritative Core**: `crates/fabushi_harness/src/proactive/` + `crates/fabushi_harness/src/feed/service_ops.rs` + SQLite Schema v12
- **Governance Alignment**: Strict adherence to `AGENTS.md` (single Layer-1 kernel, brand `Fabushi`, H1 ≤ 800L/file, R1/H2 zero dead-code/unused/simulate_* switches, fail-closed trust boundaries).

---

## 1. Problem Statement & Root-Cause Synthesis

Prior to Schema v12, Fabushi possessed strong foundational pieces—`FabushiScheduler` (reactive `Notify + sleep_until` wheel), `FabushiWorkflowService` (0-token durable workflows), `FabushiFeedService` (v4–v10 Moments + `UserInterestProfile`), and `FabushiMemoryService` (3-tier L1/L2/L3)—yet proactivity and the Moments ("动态") surface felt disconnected and silent:

1. **No durable prospective memory**: Background watches lived only in-memory inside Layer 2 (`WatchRuntime`), losing state across restarts and lacking backoff, quiet hours, or token budgets.
2. **Disconnected delivery silos**: `WorkflowEventSink`, `WatchRuntime`, and `FabushiFeedService` operated independently with no shared expected-utility gate, no `surfaced_log` deduplication, and no safe human handoff on auth/CAPTCHA blocks.
3. **Starved & over-filtered Moments pipeline**:
   - Real-time operational signals (`ingest_operational_signals`) had zero production callers; workflow completions and milestones never surfaced into Moments.
   - Evolving multi-step tasks (e.g., 4s preview render → 20s final video) lacked living-card coalescing by `dedup_key`.
   - Server never started autonomous editorial/proactive scheduling, and Desktop→Server Moment sync lost local candidate hints.
4. **No sleep-time consolidation ("Dreaming")**: Stale commitments and logs were never pruned during off-peak hours, nor distilled into quiet desk-journal reflections.

---

## 2. Industry & Academic Design Foundations

Our design synthesizes the 2025–2026 industry convergence (OpenAI Dots, Anthropic Claude Duet / Async Tools / Dreaming, OpenClaw's retirement of monolithic `HEARTBEAT.md` in favor of typed per-job automations, LangGraph Durable Execution) with empirical HCI/proactive-agent literature:

- **Mixed-Initiative Expected Utility (Horvitz, CHI/UAI 1999, CACM 2003)** + **Interruption Resumption Cost (Iqbal & Horvitz, CHI 2007; Iqbal & Bailey, TOCHI 2010)**: Focal chat alerts carry high disruption cost (`C_disrupt`), especially during quiet hours or active foreground work (`proactive_idle_only`). Peripheral ambient surfaces (Moments / 动态) offer near-zero disruption.
- **Token-Bucket Rate Limiting (Stanford GUM, `arxiv:2505.10831`)**: Minimum spacing (`min_chat_cooldown_secs`, default 1800s) prevents clustered nudges even when individual utilities appear positive.
- **Prospective Memory & Atomic One-Shot Retirement (Pro-Memory, UIUC, `arxiv:2611.05731`)**: Explicit commitments with immutable standing `goal`, separate mutable `scratch_json`, activation probes, and transactional `atomic_retire_once` prevent both premature RAG spam and duplicate commission errors.
- **Decoupled Zero-Token Gating & Uncertainty Escalation (PRISM, ICLR 2026 `2602.01532`; TGL, `2605.30152`)**: Tier-0 deterministic Rust watchers drop ~90–95% of no-op ticks at **0 LLM tokens**; Tier-1 Horvitz/PRISM scoring routes clear `Silent`, `InterventionCard`, and deterministic `Completed` milestones at **0 LLM tokens**; Tier-2 LLM turns execute strictly inside real deltas/uncertainty bands under hard daily token ceilings (`daily_proactive_token_cap`, default `30_000`).
- **Trust Asymmetry & Safe Re-Auth Handoff (Proactivity-Gym 2026; Claude Duet GA)**: One reckless proactive action destroys user trust asymmetrically. Auth expirations (HTTP 401/403, Colab GPU disconnect, `PausedForTakeover`) NEVER trigger blind retries—they immediately park in `WaitingUser` at 0 compute and emit a structured `InterventionCard` reporting exact last verified state + actionable buttons.

---

## 3. Layer-1 Architecture (`crates/fabushi_harness`)

### 3.1 Per-Bot Proactive Policy (`security/bot_policy.rs`)
Extended `BotRuntimePolicy` with backwards-compatible `#[serde(default)]` butler settings (restoring clean defaults for all legacy persisted policies):
- `proactive_enabled` (`true`), `proactive_idle_only` (`true`), `dreaming_enabled` (`true`)
- `quiet_hours_enabled` (`true`), `quiet_hours_start_hour` (`23`), `quiet_hours_end_hour` (`8`), `quiet_hours_tz` (`"UTC"`, IANA-validated via `scheduler::parse_timezone`)
- `daily_proactive_token_cap` (`30_000`), `daily_chat_nudge_cap` (`4`), `daily_moment_cap` (`3`), `min_chat_cooldown_secs` (`1_800`)
- Added `BotPolicyStore::{get_by_key, save_by_key, update_by_key}` unifying numeric bot IDs (`"777000"`) with Desktop Profile Card's cached `u64` store.

### 3.2 SQLite Schema v12 (`proactive/schema.rs`, `proactive/store.rs`, `storage.rs`, `storage_pool.rs`)
Bumped `CURRENT_SCHEMA_VERSION = 12` with four transactional tables inside `FabushiStateDb`:
1. `proactive_commitments`: Durable prospective agenda (`id`, `bot_id`, `chat_id`, `title`, immutable `goal`, `kind`, `occurrence`, `status`, `priority`, `probe_*`, `next_check_at_ms`, `expires_at_ms`, `last_seen_fingerprint`, `scratch_json`, `evidence_refs_json`, `coalesce_key`, `check_count`/`max_checks`, `backoff_step`, `consecutive_failures`). Indexed on `(status, next_check_at_ms)` and `(bot_id, status)`.
2. `proactive_surfaced_log`: Deduplication hash history + explicit user feedback (`accepted|dismissed|snoozed|muted_topic`) with **expiring** category suppression (`suppression_expires_at_ms`, default 7 days, broken on urgency `5`).
3. `proactive_budget_ledger`: Per-`(bot_id, day_key)` daily accounting for `tokens_used`, `chat_nudges_used`, `moments_used`, `tier0_checks`, `tier2_llm_wakes`, and `last_chat_nudge_at_ms`.
4. `proactive_check_runs`: Bounded per-bot telemetry (latest 300 rows) recording `tier_reached` (`0|1|2`), `outcome_kind`, `delivery_channel`, `tokens_used`, and `duration_ms`.
- **Startup Crash Recovery**: `storage_pool::run_migrations` invokes `recover_stale_evaluating_on_conn` on every boot, resetting any commitment stranded in `evaluating` back to `scheduled`.

### 3.3 Tiered Wakeup & 4-Way Delivery (`proactive/{watchers.rs, gate.rs, mod.rs}`)
| Tier | Component | Token Cost | Behavior |
|---|---|---|---|
| **Tier 0** | `watchers::run_tier0_probe` | **0** | Deterministic SHA-256 diffing for `None` (time-due), `FilePath` (bounded prefix/tail + dir hash, rejects `..`), `HttpEndpoint` (`SafeHttpClient` SSRF-safe + 401/403 → `NeedsUserIntervention`), `WorkflowRun` (`WorkflowStateStore`), `ActivityTopic` (`BotActivityStore`), plus `ProactiveProbeBackend` host trait for terminal/browser/custom probes (returns honest `Unavailable` when unconfigured). |
| **Tier 1** | `gate::evaluate_delivery_gate` | **0** | Horvitz EU (`chat_eu` vs `moment_eu`) + quiet hours + `proactive_idle_only` + GUM cooldown + daily caps + expiring suppression + PRISM uncertainty margin + exponential backoff (`base * 2^min(step, 4)`, capped at 3600s). |
| **Tier 2** | `ProactiveTurnExecutor` trait | Real reported tokens | Invoked ONLY on `MaterialDelta` when daily token budget remains and a real Layer-2 executor is wired; updates `scratch_json` without modifying immutable `goal`; never fabricates fake LLM prose when unavailable. |

**4-Way Delivery Channels** (`ProactiveEvent` broadcast bus):
1. `Silent`: Updates internal fingerprint/state only (0 disruption).
2. `Moments`: Publishes or coalesces a curated butler Moment (`MilestoneArtifact | QuietObservation | SleepReflection | SoftProposal | InterventionNotice`) via `FabushiFeedService::upsert_butler_moment`.
3. `ProactiveChat`: Concise focal push with optional recommendation; respects quiet hours, foreground idle yield, GUM cooldown, and daily cap.
4. `InterventionCard`: High-priority actionable handoff (`last_verified_state`, `reason`, `recommendation`, `actions`) parking commitment in `WaitingUser` at 0 compute.

### 3.4 Living Moments Coalescing & Workflow Unification (`feed/service_ops.rs`, `proactive/moments_bridge.rs`)
- `FabushiFeedService::upsert_butler_moment(ButlerMomentDraft)`:
  - Rejects internal cron/tool/heartbeat plumbing via `assess_internal_plumbing`.
  - Coalesces updates sharing `dedup_key` within 24h in-place onto one evolving living card (preserving all user likes & comments and never burning an extra daily Moment slot).
  - Never resurrects user-dismissed cards; logs every accept/reject into `autonomous_publish_audit` and broadcasts `FeedEvent::PostsChanged`.
- `FabushiProactiveService::ingest_workflow_event(&WorkflowRuntimeEvent)`: Routes real-time workflow completions, failures, and human checkpoints through the 4-way gate into Chat, Intervention Cards, and Living Moments.

### 3.5 Shared Reactive Scheduler & Offline Dreaming (`scheduler/runtime.rs`, `proactive/{scheduler_bridge.rs, dreaming.rs}`)
- Extended `FabushiScheduler` with `register_job_executor_prefix(&str, Arc<dyn JobExecutor>)` (longest-prefix fallback behind exact `job_id`, ahead of default executor).
- `proactive/scheduler_bridge.rs` registers prefix `"proactive:"` using `Weak<FabushiProactiveService>` (zero Arc cycles) and maintains:
  - `proactive:tick`: `OnceAt` armed strictly to `MIN(next_check_at_ms)` across active commitments (paused when agenda is empty → **zero idle wakeups**).
  - `proactive:dreaming`: Nightly `30 3 * * * UTC` (`MisfirePolicy::Skip`) running `dreaming::run_dreaming_consolidation` (expires TTL commitments, purges >30d surfaced logs, checks L1 memory health, publishes at most ONE `SleepReflection` Moment iff real milestones occurred).

### 3.6 Trust-Boundary-Enforced Progressive Tools (`proactive/tools.rs`)
Registered 5 tools under scene `"proactive_butler"` in `FabushiToolCatalog`:
- `fabushi_proactive_schedule`, `fabushi_proactive_list`, `fabushi_proactive_update`, `fabushi_proactive_snooze`, `fabushi_proactive_cancel`.
- Fail-closed rejection of LLM-injected authority fields (`bot_id`, `user_id`, `bypass_quiet_hours`, `budget_override`, `auto_approve`, `allowed_roots`) + `sanitize_tool_arguments`.
- Host-bound ownership (`ProactiveToolContext`), cross-bot mutation denial, `interval_secs >= 60`, `max_checks <= 100`, and hard per-bot cap of `32` active commitments.

---

## 4. Verification & Integration Contract

- **Downstream Integration Points**:
  - **Layer 2 (`gpui_telegram_agent`)**: Implement `ProactiveProbeBackend` & `ProactiveTurnExecutor` over `HermesEngine`/`WatchRuntime`/`ProviderRouter`; inject `build_butler_system_prompt_hint(bot_id)` into system prompt; forward `WorkflowEventSink` → `ingest_workflow_event`.
  - **Layer 3 (`gpui_telegram_server` & `gpui_telegram_desktop` & `gpui_telegram_cli`)**: Mount one `FabushiProactiveService` on `FabushiLocalHarness` and per-user `FabushiHarnessService`; expose `/api/v1/fabushi/proactive/*`; subscribe at login to `ProactiveEvent` + `FeedEvent`.
- **Guardrails**: All new/edited files verified strictly `<= 800` lines (H1), zero `#![allow(dead_code)]`/`#![allow(unused)]`/`simulate_*` in production code (R1/H2), and full unit/integration test coverage in `proactive/tests.rs`.
