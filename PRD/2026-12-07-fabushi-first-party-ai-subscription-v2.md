# PRD: Fabushi First-Party AI Subscription v2 (`v2.26.0`)

> **Date**: 2026-12-07  
> **Target Release**: `v2.26.0`  
> **Scope**: `fabushi_subscription` (Layer 0/1 pure-Rust core), `gpui_telegram_proto` (billing wire contracts), `fabushi_harness` (first-party driver metadata), `gpui_telegram_server` (metered gateway, multi-rail checkout/webhooks, `BillingSweeper`, Admin ops), `gpui_telegram_client`, `gpui_telegram_desktop`, `deploy/*`  
> **Governance**: Strictly complies with root [`AGENTS.md`](../AGENTS.md) — single harness kernel, `#![forbid(unsafe_code)]` in `fabushi_subscription`, `<= 800` lines/file, fail-closed cryptography, zero fake LLM stubs, and 100% backward compatibility with existing V51 ledgers and E2E suites.

---

## 1. Problem Statement & v2.26.0 Goals

Prior to `v2.26.0`, Fabushi had solid V51 billing storage and payment verification primitives, but four production blockers prevented a seamless first-party AI subscription experience:

1. **Broken First-Party Auth & Defaults**: `fabushi` advertised an RFC 8628 device flow pointing at nonexistent `https://connect.ombhrum.com/auth/device/{code,token}` and defaulted to nonexistent `https://api.fabushi.ai/v1` / `"fabushi-go"`, breaking signed-in users who already possess a valid Fabushi session.
2. **Single-Upstream Fragility**: Hosted inference relied on a single `FABUSHI_HOSTED_UPSTREAM_BASE_URL`, with no multi-vendor routing, model-ID translation, key rotation, or failover when an upstream hit `429`/`5xx`.
3. **Payment & Settlement Gaps**: Stripe subscription checkouts passed non-recurring payment methods (`alipay`, `wechat_pay`); China Alipay/WeChat credit top-ups lacked locked `CNY <-> USD` FX quotes and 30/90/365-day non-auto-renewing time passes; mid-stream SSE disconnects released 100% of reservations free; stale reservations and due credit renewals lacked an active background sweeper.
4. **Disconnected Desktop UX**: Desktop required manual provider setup, lacked QR checkout rendering + order polling, had static/mismatched model defaults, and did not close the loop between `429`/`402` gateway errors and the composer `LimitTray`.

**v2.26.0 delivers a zero-setup, production-grade First-Party AI Subscription platform**: every signed-in Fabushi account immediately gets hosted Free / Go / Credits AI across Desktop, CLI, and server-hosted bots with transparent global (Stripe) and China (Alipay/WeChat) billing.

---

## 2. First-Party Zero-Config Session Authentication

| Integration Method | `ConnectMethodKind` | Auth Flow | Credential / Header |
| :--- | :--- | :--- | :--- |
| **`session`** (Primary) | `External` | Zero-setup: binds the user's active Fabushi session directly to `{public_base_url}/api/v1/inference/openai/v1` (or `/go/v1`) | `Authorization: Bearer <session_token>` + `x-fabushi-client: desktop/<ver>` |
| **`key`** | `Key` | Workspace scoped personal or service-account key (`fb_sk_*`), or `"public"` for client-attested anonymous free tier | `Authorization: Bearer fb_sk_*` |
| **`env`** | `Env` | Headless / CLI / CI environment binding | `FABUSHI_API_KEY` |

- `fabushi_harness::gateway::oauth::drivers::mod.rs` replaces the broken `"device"` method on `"fabushi"` with `"session"` (`"Use Current Fabushi Account (Zero-Setup)"`) and clears `default_token_url` / `default_device_code_url` (while leaving `"opencode"` / `"opencode-go"` untouched).
- Server `integrations_api/{oauth_connect.rs, oauth_device.rs, connect.rs}` short-circuit `"fabushi"` session activation (and legacy `"device"` fallback from older clients) to immediately bind the caller's personal workspace without making any external device-code HTTP call.
- `magpie_api.rs` resolves `"fabushi"` defaults dynamically from `state.config.normalized_public_base_url()` and a real curated catalog model (`deepseek-v3.2` / `fabushi-free-coder`), never `https://api.fabushi.ai/v1`.

---

## 3. Plan Architecture, Credits Wallet & 30/90/365-Day Time Passes

All 5 `BillingPlanId` variants remain strictly preserved:

| Plan ID | Tier | Monthly USD | Monthly CNY | Included Pool & Key Mechanics |
| :--- | :--- | ---: | ---: | :--- |
| `free` | Free | `$0` | `¥0` | Curated free coding models (`fabushi-free-coder`, `fabushi/free-fast`, `deepseek-v4.1-flash-free`, `mimo-v2.6-flash-free`, `big-pickle`), client-attested daily fair-use cap |
| `go` | Go | `$10` | `¥68.00` | Shared normalized allowance across curated Go models; 5h rolling (`20%`), weekly (`50%`), monthly (`100%`) PPM windows; optional Extra Usage credit overflow |
| `go_plus` | Go Plus | `$40` | `¥268.00` | `4x` per-model monthly dollar caps over `go`, priority routing, pay-with-credit grace renewals (`+1d / +3d / +7d`) |
| `go_team` | Go Teams | `$20/seat` (min 2) | `¥138.00/seat` | `Go + $5/mo` cap per model per member, Extra Usage default ON, workspace budgets, service-account keys, shared BYOK |
| `credits` | Pay-As-You-Go | Prepaid wallet | Locked FX CNY | Full Free + Go + Frontier catalog billed per 1M tokens (6 token buckets + long-context tiers), zero-negative-balance clamping, optional auto-recharge |

### Non-Auto-Renewing Duration Time Passes (`TimePassPricing`)

Designed for Alipay, WeChat Pay, Stripe one-time checkout, and Credit balance purchases (no recurring mandate required):

| Duration (`duration_days`) | Months Equivalent | Discount | `go` (USD / CNY) | `go_plus` (USD / CNY) | `go_team` 2-seat (USD / CNY) |
| ---: | ---: | ---: | ---: | ---: | ---: |
| `30` | 1 | `0%` | `$10.00` / `¥68.00` | `$40.00` / `¥268.00` | `$40.00` / `¥276.00` |
| `90` | 3 | `5%` (`500 bps`) | `$28.50` / `¥193.80` | `$114.00` / `¥763.80` | `$114.00` / `¥786.60` |
| `365` | 12 | `15%` (`1500 bps`) | `$102.00` / `¥693.60` | `$408.00` / `¥2,733.60` | `$408.00` / `¥2,815.20` |

Fulfilling a time pass extends `current_period_end_ms` if the workspace already holds an active subscription on the same plan, or activates a fresh period starting at `paid_at_ms`.

---

## 4. Dynamic Model Catalog & Multi-Upstream Routing Pool

### 4.1 Harmonized Catalog (`fabushi_subscription::catalog`)
- Single source of truth shared by Server, Client, and Desktop. Preserves all legacy IDs (`fabushi-free-coder`, `deepseek-v3.2`, `claude-sonnet-4.5`, `gpt-5`, `big-pickle`, etc.) and adds canonical modern entries (`fabushi/free-fast`, `deepseek-chat`, `gpt-5.4`, `claude-sonnet-4-6`) with spelling aliases (`claude-sonnet-4.6`, `claude-sonnet-4-5`, `free-fast`, `deepseek-reasoner`, `deepseek-v3`), `context_window`, and `tier_label()` (`"free" | "go" | "frontier"`).
- Optional runtime JSON overlay (`CatalogOverride` via `FABUSHI_MODEL_CATALOG_OVERRIDE_JSON`) supports upserting new models, hiding deprecated models, and adding aliases without recompilation.
- `GET /api/v1/inference/models` remains OpenAI-SDK compatible (`object: "list"`, `data: [...]`) while enriching each item with `HostedModelDescriptor` fields (`tier`, `available`, `is_free`, `included_in_go`, `input_per_million_micros`, `output_per_million_micros`, `go_monthly_cap_micros`, `context_window`) plus top-level `hosted_gateway_ready` and `plan_tier`.

### 4.2 Multi-Upstream Routing Pool (`fabushi_subscription::routing`)
`HostedRoutingPool` supports 11 `HostedUpstreamKind` adapters (`OpenAi`, `Anthropic`, `Google`, `OpenRouter`, `DeepSeek`, `DashScope`, `Zhipu`, `Moonshot`, `MiniMax`, `Xai`, `Custom`) assembled from three precedence layers (lower `priority` = tried first):

1. **Priority `0` — Legacy Override**: `FABUSHI_HOSTED_UPSTREAM_BASE_URL` (+ optional `FABUSHI_HOSTED_UPSTREAM_API_KEY`, `FABUSHI_HOSTED_UPSTREAM_KIND`), passing model IDs verbatim (`supports_all_models = true`) for 100% compatibility with existing deployments and mock-server E2E tests.
2. **Custom Priority (default `100`) — JSON Pool**: `FABUSHI_HOSTED_UPSTREAMS_JSON` (`Vec<HostedUpstreamTarget>`) supporting custom weights, wholesale `upstream_cost_multiplier_bps`, multiple keys per upstream, explicit `model_map`, and disabling auto-discovered IDs (`enabled: false`).
3. **Auto-Discovered Direct Vendors (Priority `10`) & OpenRouter Universal Failover (Priority `50`)**: Reads `DEEPSEEK_API_KEY`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`/`GOOGLE_API_KEY`, `DASHSCOPE_API_KEY`/`QWEN_API_KEY`, `ZHIPU_API_KEY`, `MOONSHOT_API_KEY`, `MINIMAX_API_KEY`, `XAI_API_KEY`, and `OPENROUTER_API_KEY` (supports comma-separated multi-key rotation) with accurate base URLs and real upstream model-ID mappings.

### 4.3 Failover, Key Rotation & Circuit Breaker (`UpstreamHealthTracker`)
- Shared per-`AppState` `Arc<UpstreamHealthTracker>` (pure Rust, `#![forbid(unsafe_code)]`, interior-mutable `RwLock`).
- Each call to `resolve_candidates(model_id, health, now_ms)` advances a single atomic round-robin sequence so every target rotates cleanly across all its `api_keys` without modulo-aliasing.
- Transport errors, timeouts, `429`, and `5xx` responses trigger exponential backoff cooldowns: **`15s -> 30s -> 60s -> 300s`** (reset to `0` on first success).
- On non-streaming requests and prior to emitting the first SSE byte on streaming requests, `magpie_api.rs` automatically fails over across ordered healthy candidates. When no upstream is configured, the gateway honestly returns `503 provider_not_configured` (never a fake LLM response).

---

## 5. Locked FX Quotes, Multi-Rail Payments & Webhooks

All financial math uses exact integer arithmetic (`i64` / `i128` micro-dollars and CNY fen; zero `f64` money drift) in `fabushi_subscription::fx`:

- **Locked FX Rate**: `DEFAULT_CNY_PER_USD_FEN = 720` (`¥7.20 / $1.00`), overridden by `FABUSHI_CNY_PER_USD_FEN` clamped strictly to `100..=5000`.
- **Stripe**:
  - Subscriptions (`is_subscription == true`): `0` processing fee; sends only recurring-compatible `payment_method_types` (`card`, `link`).
  - One-time credit top-ups: transparent `4.6% + $0.31` pass-through fee (`calculate_topup_fee_micros`); one-time checkouts and 30/90/365d time passes allow `card`, `link`, `alipay`, `wechat_pay`.
  - Real upstream Stripe API invoked when `STRIPE_API_BASE` is set, `STRIPE_SECRET_KEY` starts with `sk_live_`, or `STRIPE_FORCE_UPSTREAM=true` (preserving offline `sk_test_` tests).
- **Alipay & WeChat Pay**:
  - Default currency `CNY` with `0` hidden processing fee.
  - Credit top-ups lock `cny_per_usd_fen` at checkout time, storing `total_micros` in CNY micros (`cny_fen * 10_000` for exact webhook amount verification) AND `credited_usd_micros` on `billing_invoices` so webhook fulfillment credits the exact quoted USD micro-dollars. Explicit `currency: "USD"` continues to work for backward compatibility.
  - Native QR checkout (`qr_code_url`) + pollable `GET /api/v1/billing/orders/{order_id}` (`OrderStatusResponse`) scoped to the caller's workspace.
- **Credit Balance**: `0` fee for Go / Go Plus / Go Team subscriptions and 30/90/365d passes.
- **Landing Pages** (`routes/billing_pages.rs`): Strict HTML-escaped self-contained `/billing/success` (with `fabushi://billing/success` deep link), `/billing/cancel`, and `/billing/portal`.

---

## 6. Partial Streaming Settlement, Bot Metering & `BillingSweeper`

### 6.1 Anti-Freeloading Partial Stream Settlement
- `stream_gateway_sse` tracks `emitted_output_bytes` and `emitted_reasoning_bytes` in real time.
- On mid-stream client disconnect before normal `[DONE]` settlement:
  - If `emitted_output_bytes + emitted_reasoning_bytes > 0`: `estimate_partial_stream_tokens(estimated_prompt_tokens, out_bytes, reasoning_bytes)` (`ceil(bytes / 4)`, min `1` token when non-zero) settles atomically via `billing_capture_partial_stream_usage` (guarded on reservation state `== 'reserved'`, preventing double-charging).
  - If `0` bytes were emitted or upstream errored before output: releases reservation cleanly.

### 6.2 Server-Side Bot & Feed Hosted Fallback Metering
- When a user invokes a server-hosted bot (`routes/hermes.rs`, `routes/community/bot_dispatch.rs`) without personal BYOK credentials, the server seamlessly routes through the hosted metered inference pipeline (atomic reserve -> multi-upstream failover -> capture with `caller_kind = "bot_im"` / `"feed"`) and returns actionable `429`/`402` guidance when quota is exhausted.

### 6.3 Background `BillingSweeper` Daemon
- Spawned cleanly in `server.rs` with deterministic `run_billing_sweep_once(&AppState, now_ms)` for E2E verification:
  - **Every 60s**: expires stale `billing_usage_reservations` across all workspaces.
  - **Every 15m**: scans due `billing_subscriptions` for `pay_with_credit` auto-renewal / grace-retry (`+1d -> +3d -> +7d -> end`) and downgrades expired `cancel_at_period_end` subscriptions to `free`.

---

## 7. Real-Time WS Push, Security Hardening & Admin Margin Ops

- **WS Billing Push**: Upon any balance or entitlement mutation (Stripe/Alipay/WeChat/IAP webhook, Redeem, Pay-with-credit, Admin grant, Sweeper renewal), server broadcasts `WsServerFrame::Update(UpdateEvent::BotActivityChanged { chat_id: ChatId(0), bot_user_id, state: "billing_updated:<reason>", detail: Some(json) })` to workspace members without breaking existing WS clients.
- **Key Management Hardening**: `derive_byok_master_key()` eliminates hardcoded fallback literals in production — derives from `FABUSHI_BILLING_SECRET_KEY` / `FABUSHI_VAULT_MASTER_KEY` / `JWT_SECRET` / `SERVER_SECRET_KEY`, or generates and persists a `0600` random 32-byte key file alongside the SQLite DB (fail-closed if inaccessible).
- **Margin Accounting & Admin API** (`routes/billing_admin.rs`, strictly gated by `caller_is_admin` -> `403` for non-admin):
  - Every `billing_usage_events` row records `upstream_cost_micros` (`compute_upstream_cost_micros(list_cost_micros, route.cost_multiplier_bps)`) and `caller_kind`.
  - `GET /api/v1/admin/billing/overview`: workspace counts by plan, active subscriptions, total credit liability, 30d billed revenue vs upstream COGS & gross margin (`micros` & `bps`), live `UpstreamHealthTracker::status_snapshot`, and `PaymentRailAvailability`.
  - `POST /api/v1/admin/billing/grant-credits`: idempotent audited credit adjustment.
  - `POST /api/v1/admin/billing/redeem-codes`: batch generation of plan-duration or USD credit promo codes.
  - `GET /api/v1/admin/billing/workspaces/{workspace_id}`: inspect workspace summary and ledger.

---

## 8. Desktop & CLI UX Closed Loop

- **Zero-Setup Auto-Registration**: On sign-in, `shell_magpie_sync.rs` automatically registers first-party `fabushi` pointing to `{server_base_url}/api/v1/inference/openai/v1` with session bearer + `x-fabushi-client`, hydrating models dynamically from `GET /api/v1/inference/models` (with honest `hosted_gateway_ready` status banner if unconfigured).
- **Billing Center (`settings_billing.rs`)**: 30d / 90d (-5%) / 365d (-15%) time-pass selector; live CNY + USD locked FX display; `available_rails` configuration badges; inline QR code checkout card with countdown timer and 2.5s `GET /api/v1/billing/orders/{order_id}` polling + WS live refresh.
- **Model Picker & Composer `LimitTray`**: Tier pills (`免费` / `Go` / `按量`) distinguish Fabushi Cloud models from external BYOK/OAuth providers; `provider.go-limit` (`429`) and `insufficient_funds` (`402`) errors auto-populate and reveal `LimitTray` with reset countdown, one-click Extra Usage enablement, one-click switch to free model, and direct Billing Center jump.

---

## 9. Protocol Compatibility & Delivery Gates

- All new fields on `BillingSummary`, `CheckoutRequest`, `CheckoutResponse`, and `BillingInvoice` use `#[serde(default)]` (`skip_serializing_if = "Option::is_none"` for options) so older clients and persisted JSON deserialize seamlessly.
- **Mandatory Gates**:
  1. `cargo test -p fabushi_subscription -p gpui_telegram_proto -p fabushi_harness -p gpui_telegram_client -p gpui_telegram_server -p gpui_telegram_desktop --offline --locked`
  2. `python3 scripts/check_opencode_guardrails.py` (R1–R6 green)
  3. `python3 scripts/check_fabushi_harness_guardrails.py` (H1–H7 green)
  4. `python3 scripts/verify_ledger_closure.py --ci-without-upstream --skip-cargo`
