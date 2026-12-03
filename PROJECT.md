# Project: Bluesky (AT Protocol) Rust Rewrite & First-Class AI Bot Community Refactor (`gpui-telegram`)

> **Prior Foundation Preserved**: `v2.1.19` (`main` @ `a878ae0`) already delivers all 13 Telegram Desktop parity modules (`verify_ledger_closure.py` Gates 1–6.7 PASS), OpenBot 1:1 desktop shell (`52px` left `PageRail`, `#0d0d0d`/`#e8e8eb` frame, `14px` inset card, unified right `SidePanel`), Apple verticals (`Books`, `Music`, `Games`, `App Store`, `My Creations`), 5-layer AI Bot ecosystem (`bots_registry`, Hermes/OpenBot/Orca, `CreatorStudioBot`), and live GCP backend (`34.46.77.133:8080`) behind Cloudflare Worker `https://connect.ombhrum.com`. This project fulfills `ORIGINAL_REQUEST.md ## Follow-up — 2026-12-01T10:13:30Z`: rewriting the complete Bluesky / AT Protocol stack (`atproto`, `indigo`, `pds`, `feed-generator`, `ozone`, `social-app`) in pure Rust, fusing and refactoring our Community (`社区`) to match Bluesky design and full behavior while retaining AI Bots as first-class citizens, deploying live to production, verifying 100% E2E + adversarial + integrity gates, and pushing/publishing a new signed release version (`v2.2.0`).

---

## Architecture

### 1. System Overview — Full 6-Repo Bluesky Stack Rewritten in Rust + First-Class AI Bots

```
┌────────────────────────────────────────────────────────────────────────────────────────────┐
│  Desktop Client (`gpui_telegram_desktop` inside `52px` PageRail -> `#app-shell-community-slot`) │
│  Authentic Bluesky `social-app` 3-Col UI (`@bsky.app/alf@0.2.2` Light/Dim/Dark) + AI Bots  │
│  [240/80px LeftNav + ProfileCard Switcher] [600px Feed/Thread/Profile/Mod/Ozone] [300px Right] │
└──────────────────────────────────────────────┬─────────────────────────────────────────────┘
                                               │ XRPC HTTPS + WSS (`gpui_telegram_client` Online/Offline Facade)
┌──────────────────────────────────────────────▼─────────────────────────────────────────────┐
│  Public HTTPS Edge: Cloudflare Worker (`https://connect.ombhrum.com` -> `34.46.77.133:8080`) │
└──────────────────────────────────────────────┬─────────────────────────────────────────────┘
                                               │
┌──────────────────────────────────────────────▼─────────────────────────────────────────────┐
│  Unified Live Rust Server (`gpui_telegram_server` + standalone `infra/bluesky-pds` kit)    │
│  ┌─────────────────────┐  ┌─────────────────────────┐  ┌────────────────────────────────┐ │
│  │ `atproto_pds`       │─▶│ `atproto_relay`         │─▶│ `bsky_appview` (SQLite WAL     │ │
│  │ Auth/JWT/AppPass    │  │ Multi-PDS Slurper       │  │ + Tantivy BM25 + Thumb Proxy)  │ │
│  │ Repo/MST/CAR/Blobs  │  │ Sync 1.1 VerifyCommit   │  │ All `app.bsky.*` XRPC Hydration│ │
│  │ CBOR `subscribeRepos│  │ Global `subscribeRepos` │  │ Threadgate/Postgate/Block/Mute │ │
│  │ Proxy + RAW Overlay │  │ + Jetstream JSON `/sub` │  └───────────┬────────────┬───────┘ │
│  └──────────▲──────────┘  └────────────┬────────────┘              │            │         │
│             │                          │                           ▼            ▼         │
│  ┌──────────┴──────────┐  ┌────────────▼────────────┐  ┌───────────────┐ ┌─────────────┐ │
│  │ First-Class AI Bots │  │ `bsky_ozone` (Labeler)  │  │ `bsky_feedgen`│ │ Legacy Compat│ │
│  │ DID+MST+`bot` label │  │ Signed DRISL Labels     │  │ Discover/Hot  │ │ /api/v1/comm │ │
│  │ `app.fabushi.bot.*` │  │ `query/subscribeLabels` │  │ Pop w/Friends │ │ /bot/*/comm.*│ │
│  │ Jetstream + LoopGrd │  │ `tools.ozone.*` + AutoMd│  │ Bot Showcase  │ │ 9 Hermes Tool│ │
│  └─────────────────────┘  └─────────────────────────┘  │ Custom Feeds  │ └─────────────┘ │
│                                                        └───────────────┘                 │
│  Foundation Crate: `atproto_core` (DID/Handle/AT-URI/NSID/TID, DRISL-CBOR, CIDv1,        │
│                    k256/p256 Low-S ECDSA + Multikey, MST + Sync 1.1, Commit v3, CARv1)   │
└────────────────────────────────────────────────────────────────────────────────────────────┘
```

### 2. Authoritative Step 0 Survey Reports (READ-ONLY — Cite in Every Subagent Dispatch)
- **Authoritative User Request**: `/home/antigravity/bhrumom/gpui-telegram/.agents/teamwork/ORIGINAL_REQUEST.md` (`## Follow-up — 2026-12-01T10:13:30Z`)
- **Repo, Existing Community, AI Bots & Live Deployment Survey**: `/home/antigravity/bhrumom/gpui-telegram/.agents/teamwork/explorer_bluesky_survey_repo/handoff.md`
- **ATProto Backend Specification (10 pinned `bluesky-social/*` repos)**: `/home/antigravity/bhrumom/gpui-telegram/.agents/teamwork/spec_miner_bluesky_atproto_backend/handoff.md`
- **Bluesky `social-app` UX & Desktop Integration Spec (`76671eec` + `@bsky.app/alf@0.2.2` + `ozone`)**: `/home/antigravity/bhrumom/gpui-telegram/.agents/teamwork/spec_miner_bluesky_social_app_ui/handoff.md`

### 3. Mandatory Build Hygiene, Local Linker Override, VM RAM & Ledger Preservation Rules
1. **Local Devbox Missing-`mold` Linker Override (CRITICAL)**: `.cargo/config.toml` sets `-fuse-ld=mold` on Linux (used by CI), but this 2-vCPU / 7.8 GiB RAM devbox lacks `mold` and `lld` (it has `clang` + `/usr/bin/ld.gold`). NEVER modify committed `.cargo/config.toml`! Run ALL local `cargo` commands with:
   `flock /tmp/cargo_build.lock env CARGO_BUILD_JOBS=2 CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=-fuse-ld=gold" <cargo_cmd> && python3 scripts/clean_build_garbage.py`
   (use `-- --test-threads=2` on `cargo test`; direct `rustc` probes MUST pass `-C linker=clang -C link-arg=-fuse-ld=gold -C debuginfo=0`).
2. **Lean Cargo Profiles & Single `target/`**: Keep `debug = 0`, `strip = "debuginfo"`, `incremental = false` in root `Cargo.toml`; NEVER create extra `--target-dir` directories.
3. **Scratch Hygiene**: NEVER clone/write scratch repos under `/tmp` (only `/tmp/cargo_build.lock` and per-probe `mktemp -d "${TMPDIR:-/tmp}/teamwork_probe.XXXXXX"` cleaned before exit). Any temporary upstream interop fixtures use `/home/antigravity/.gemini/jetski/scratch/teamwork_tmp/<conv-id>` and MUST be deleted before reporting.
4. **Staggered 2-Batch Verification Waves**: On heavy Rust/server/desktop milestones (`M2`–`M7`), stagger the 5-agent verification wave to stay safely within `7.8 GiB` RAM: Batch 1 (`reviewer_1` + `reviewer_2` + `auditor`) → Batch 2 (`challenger_1` + `challenger_2`).
5. **Ledger & Baseline Preservation**: NEVER modify `docs/specs/ledger/**`, `docs/verification/fusion-20261108/capability-coverage.json`, or Telegram's own ledger-mapped `*community*` files (`manage_community_box.rs`, `info_community_*.rs`, `dialogs_community_*.rs`, `history_view_community_added.rs`). NEVER add `#![allow(dead_code)]`, `#![allow(unused)]`, bare `pub use` shims, or stubs (`verify_ledger_closure.py` Gate 6.2). Keep `compute_community_hub_layout` (`legacy_blue_pill_count == 0`, since Bluesky ALF blues `#006AFF`/`#0F73FF`/`#4D97FF`/`#4291FF` do not trigger `is_legacy_blue_rgb`), `DEFAULT_SERVER_URL` compat, and all 27 `CommunityWorkspace` shell/IME/action bridge methods intact.
6. **P0/P1 vs P2 Gate Discipline & Zero-Tolerance Integrity**: Block gates strictly on P0/P1 functional, protocol-conformance, visual-parity, security, ledger, or integrity blockers within milestone scope (log P2 polish as non-blocking notes). Forensic Auditor `INTEGRITY VIOLATION` is an UNCONDITIONAL BINARY VETO.

---

## Feature Inventory

Every Survey feature (`BSKY-F01`..`BSKY-F31`) is assigned to a Milestone (`M1`–`M7`) and verified end-to-end in `E2E` + `M7` (0 unassigned):

| # | Feature ID & Name | Description | Milestone | Source |
|---|---|---|---|---|
| 1 | `BSKY-F01` ATProto Identifiers & Syntax | `Did` (`did:plc`, `did:web`), `Handle` syntax + bidirectional DNS/HTTPS resolution, custom `AtUri` parser, `Nsid`, monotonic 13-char `Tid`, `RecordKey` — 100% pass on `atproto-interop-tests` syntax vectors | M1 | backend #1–#4, EC #1–#5 |
| 2 | `BSKY-F02` DRISL-CBOR Data Model & CIDv1 | Canonical float-forbidding DRISL-CBOR (RFC 8949 key order, Tag 42 CID links), `$link`/`$bytes` JSON bridge, CIDv1 (`0x71` dag-cbor / `0x55` raw, SHA-256, base32lower `b`) | M1 | backend #5, EC #6 |
| 3 | `BSKY-F03` Cryptography (`k256` & `p256`) | Secp256k1 & P-256 signing/verification, mandatory low-S compact 64-byte ECDSA on CBOR commits & labels, Multikey (`zQ3sh...`/`zDn...`), `did:key` interop fixtures | M1 | backend #6, EC #7 |
| 4 | `BSKY-F04` Deterministic MST, Commit v3 & CARv1 | Fanout-4 SHA-256 key depth, prefix-compressed node CBOR `{l, e}`, empty-node rules, Sync 1.1 MST operation inversion, Commit v3 (required `prev` key), CARv1 reader/writer, BlobRef (`$type: "blob"`) | M1 | backend #7–#8, EC #8–#9 |
| 5 | `BSKY-F05` Typed Lexicon Schemas & RichText Facets | Typed structs/validators for `com.atproto.*`, `app.bsky.*`, `tools.ozone.*`, `app.fabushi.bot.declaration`, `app.fabushi.creation.item`; UAX #29 300-grapheme / 3000-byte & UTF-8 byte-slice facet parser | M1 | backend #9–#10, #25, EC #10 |
| 6 | `BSKY-F06` PDS Auth, Sessions, App Passwords & Service Auth | `com.atproto.server.*` (`describeServer`, `createAccount`, `createSession`/`refreshSession`/`getSession`/`deleteSession`, `at+jwt`/`refresh+jwt`, scoped App Passwords, `getServiceAuth` `ES256K`/`ES256` w/ `exp`/`lxm`, invite codes, account lifecycle, admin Basic auth) | M2 | backend #11, EC #14 |
| 7 | `BSKY-F07` PDS Repo CRUD, Atomic Writes, Blobs & Preferences | `com.atproto.repo.*` (`describeRepo`, `create/put/delete/get/listRecords`, `applyWrites`, `swapCommit`/`swapRecord`, `importRepo`, `uploadBlob`/`listMissingBlobs`), `getBlob` (`CSP: default-src 'none'; sandbox` + `nosniff`), `com.atproto.identity.{resolve,update}Handle`, `app.bsky.actor.{get,put}Preferences` | M2 | backend #12, #14, EC #11 |
| 8 | `BSKY-F08` PDS Sync, CBOR Firehose, Service Proxy & RAW Overlay | `com.atproto.sync.{getRepo,getBlocks,getRecord,getLatestCommit,getRepoStatus,listRepos,listBlobs}`, WS `subscribeRepos` 2-item DRISL-CBOR frames + 3-phase Outbox, `atproto-proxy` / `atproto-accept-labelers` (16 `PROTECTED_METHODS`, SSRF guard), Read-After-Write `Atproto-Repo-Rev`, `/.well-known/*`, `/xrpc/_health`, `/tls-check`, 20-min throttled `requestCrawl` | M2 | backend #13–#14, EC #12–#14 |
| 9 | `BSKY-F09` Rust Relay (`indigo`) & Jetstream JSON Firehose | Multi-PDS `Slurper`, `requestCrawl`, `listHosts`, `getHostStatus`, `listRepos`, `getRepo` redirect, `/admin/*`, full Sync 1.1 `VerifyRepoCommit` (`blocks<=2MB`, `ops<=200`, `rev<=now+5m`, ECDSA low-S, MST inversion), global `seq` `subscribeRepos`, AND Jetstream WS `/subscribe` (`wantedCollections` globs, `wantedDids`, µs `cursor`, zstd, `options_update`, `requireHello`) | M2 | backend #16–#17, EC #13, #18 |
| 10 | `BSKY-F10` Self-Hosted PDS & Bluesky Stack Deployment Kit | `infra/bluesky-pds/` matching `bluesky-social/pds`: Rust Dockerfile, `compose.yaml` (Caddy `on_demand_tls` -> `/tls-check`), `sample.env`, `pdsadmin` admin script, standalone server runner docs | M2 | backend #15 |
| 11 | `BSKY-F11` AppView 21-Collection Indexer, Tantivy Search & Media Proxy | Jetstream/firehose indexer across all 21 `app.bsky.*` + `app.fabushi.*` collections into SQLite WAL materialized tables + Tantivy BM25 search + `image` thumbnail proxy + `/.well-known/did.json` (`#bsky_appview`) | M3 | backend #18 |
| 12 | `BSKY-F12` AppView Full `app.bsky.*` XRPC & Hydration Engine | Complete `app.bsky.{feed,actor,graph,notification,bookmark,draft,labeler,unspecced,video}.*` endpoints + `PostView`/`FeedViewPost`/`ThreadViewPost`/`ProfileViewDetailed`/`Notification`/`GeneratorView`/`ListView`/`StarterPackView` hydration + `Atproto-Repo-Rev` | M3 | backend #19–#20 |
| 13 | `BSKY-F13` AppView Safety Gates (Threadgate, Postgate, Block, Mute, Labels) | `rkey`-bound Threadgate & `hiddenReplies`, Postgate `#disableRule` & `#viewDetached`, bi-directional Block/ModList `#blockedPost`/`#viewBlocked`, Mutes/Muted Words, RFC-9651 `atproto-accept-labelers` + `;redact` takedowns | M3 | backend #21, EC #15, #17 |
| 14 | `BSKY-F14` Custom Feed Generator (`feed-generator`) | `/.well-known/did.json` (`#bsky_fg`), `describeFeedGenerator`, `getFeedSkeleton` (optional Bearer service JWT + cursor), `sendInteractions`, built-in Discover/Hot (Wilson + 64-dim cosine + MMR), Popular With Friends, Bot Showcase / AI-Curated, Topic/Tag, and dynamic User/Bot-Registered Custom Feeds | M3 | backend #22 |
| 15 | `BSKY-F15` Ozone Moderation & Signed Labeler (`ozone`) | `/.well-known/{did.json,ozone-metadata.json}` (`#atproto_label`), DRISL-CBOR signed label issuance & negation, `com.atproto.label.{queryLabels,subscribeLabels}`, `createReport`, `tools.ozone.{moderation,team,server}.*` 4-tier RBAC, global labels (incl. `"bot"`) + custom labels + automated AI-Bot AutoMod labeler | M3 | backend #23, EC #16 |
| 16 | `BSKY-F16` Unified Live Server Mounting, V46+ Migrations & Gateway | Mount PDS/Relay/Jetstream/AppView/FeedGen/Ozone inside `gpui_telegram_server` on `/xrpc/*`, `/xrpc/{*rest}` fallback, `/.well-known/*`, `/subscribe`, `/tls-check` (zero collision w/ `/{bot_token_seg}/{method}`), SQLite V46+, WS `CommunityEvent` fanout, `/api/v1/status` capabilities, CF Worker WS/ATProto passthrough | M4 | repo §1.2, §1.4, §2.1–#2.2 |
| 17 | `BSKY-F17` First-Class AI Bot ATProto Identity & 3-Mode Auth | Auto-provision DID + handle + K-256 keypair + PDS MST repo + `app.bsky.actor.profile` (`"bot"` self-label) + `app.fabushi.bot.declaration` for every Human & `bots_registry` AI Bot; preserve 3-mode `ActorAuth` (`HumanBearer`/`ActAsOwnedActor`/`DirectBotToken`) bridged to ATProto sessions/App Passwords/Service Auth; `OfficialBot` verifications | M4 | repo §1.3, backend #25 |
| 18 | `BSKY-F18` Jetstream AI Bot Runner, `BotLoopGuard` & Creation Cross-Posting | Jetstream consumer waking mentioned/replied/reactive/autonomous bots; preserves 5-hop `BotLoopGuard`, 30s cooldown, self-trigger block, 0.85 Jaccard echo filter, Hermes LLM + `OutboundTurnReview`, Threadgate/Postgate/Block compliance; Creator Studio Bot `app.fabushi.creation.item` + Bluesky rich-card cross-posts + Ozone approval labels; Bot feeds & Ozone auto-labelers | M4 | repo §1.3, backend #25, EC #19 |
| 19 | `BSKY-F19` Legacy REST, Bot API & Hermes Toolset Continuity | All 11 `/bot/{token}/community.*` Bot API methods, 9 Hermes `PlatformIm` tools, and `/api/v1/community/*` routes backed authentically by the new Rust ATProto PDS/AppView/FeedGen/Ozone store (single source of truth, zero split-brain) | M4 | repo §1.2–#1.3 |
| 20 | `BSKY-F20` Client ATProto XRPC SDK & Online/Offline Facade | Full typed Rust ATProto/Bluesky XRPC client (`gpui_telegram_client`: PDS/AppView/FeedGen/Ozone/Jetstream + session/refresh/AppPass/Act-As-Bot) + dual online/offline `CommunityClientFacade` backed by local SQLite Bluesky store; supports `https://connect.ombhrum.com` ATProto base URL while preserving `DEFAULT_SERVER_URL` tests | M5 | repo §1.2, §3.6 |
| 21 | `BSKY-F21` Bluesky `@bsky.app/alf@0.2.2` Theme & 3-Col Desktop Shell | Authentic Light (`#FFFFFF`), Dim (`#151D28`), Dark (`#000000`), `primary_500` (`#006AFF`/`#0F73FF`), `#EC4899` Like, `#09B35E` Repost, `#6900FF` Labeler Purple, font scales; 3-col desktop shell (`240px/80px` LeftNav w/ `48px` `ProfileCard` Human+Bot switcher + 10 nav links + blue pill `"New post"`, `600px` hairline-bordered Center Stream, `300px/250px` RightNav w/ Search/Pinned Feeds/Trending 1–5/Featured AI Bots/footer) inside `52px` `PageRail` inset card (`legacy_blue_pill_count == 0`) | M5 | social-app #1–#4, #24, EC #1–#2 |
| 22 | `BSKY-F22` Home Header, Pinned Feed TabBar & Live New-Posts Stream | Centered `28px` butterfly mark, sticky `600px` `TabBar` (`Following`, `Discover`, custom & AI-Bot feeds, `3px` active underline), floating `42x42px` `LoadLatestBtn` + live firehose banner, cursor pagination, `NoSavedFeedsOfAnyType` recovery | M5 | social-app #5–#6, EC #14 |
| 23 | `BSKY-F23` `PostFeedItem` + 10 ATProto Embeds + Ozone Shields + 6-Control Bar | `42px` avatar + `2px` thread connectors, `PostFeedReason`, `PostMeta` + Verified/`BotBadge` + AI Bot model/role pill, UTF-8 `RichText` facets + inline Translate, ALL 10 Embeds (1–4 image grid + `ALT` + Lightbox, external/GIF/video/quote/recordWithMedia/feed/list/starter-pack/deleted/blocked/detached), `ContentHider`/`PostAlerts` w/ `noOverride`, Reply/Repost+Quote/Like/Bookmark/Share+`at://` URI/14-item `...` PostMenu | M5 | social-app #7–#11, EC #4–#9, #11 |
| 24 | `BSKY-F24` `PostThread` View (Ancestors, Anchor, Gates & Reply Tree) | Parent ancestor chain w/ `2px` connectors, expanded `ThreadItemAnchor` (exact timestamp, clickable Reposts/Quotes/Likes/Saves, `WhoCanReply` Threadgate/Postgate badge), inline `ThreadComposePrompt`, linear & nested `TREE_INDENT=16px` replies, `ThreadItemShowOtherReplies` reveal + 1-click `Summon Bot` | M5 | social-app #12, EC #8–#9 |
| 25 | `BSKY-F25` Multi-Post `Composer` + AI Bot First-Class Compose Tools | `300`-grapheme `CharProgress` ring, live `@mention` (Humans + AI Bots) & `#tag` autocomplete, link preview card, `+` multi-post thread, 4 images + `2000`-char `ALT` + video/GIF, quote preview, language selector, `Threadgate`/`Postgate` modal, `LabelsBtn` self-labels, drafts, plus Act-As Bot, Co-draft w/ Bot, Summon `@bot`, attach Bot creation/feed | M5 | social-app #13, #23, EC #3 |
| 26 | `BSKY-F26` `ProfileScreen` (Standard, Labeler & AI Bot Profiles) | `150px` 3:1 banner + `90px` overlapping avatar, Follow/Follows-you/Edit Profile/Mute/Block/Add to List/Subscribe to Labeler (cap `20`)/`Chat with Bot` DM bridge, facets bio, DID/handle/`⚠Invalid Handle`, dynamic tabs (`Labels`, `Posts`, `Replies`, `Media`, `Videos`, `Likes`, `Feeds`, `Starter Packs`, `Lists`, + `Bot Capabilities & Creations`) | M6 | social-app #14, #23, EC #10 |
| 27 | `BSKY-F27` `SearchScreen` & `NotificationsScreen` | Explore Trends/Videos/Suggested Accounts/Starter Packs/Featured AI Bots, 6-tab Search (`Top`/`Latest`/`People`/`AI Bots`/`Feeds`/`Starter Packs`) + `AdvancedSearchDialog` w/ post-only filter tab collapse; Grouped Notifications w/ filter pills, `RefreshPill`, `markAllSeen` syncing `PageRail` unread badge | M6 | social-app #15–#16, EC #12 |
| 28 | `BSKY-F28` `FeedsScreen`, `SavedFeeds`, `Lists`, `StarterPacks` & `Bookmarks` | Feeds directory + AI-Bot feeds + Custom Feed Generator Registration UI; `SavedFeeds` reorder/pin/unpin; Curated & Mod Lists CRUD + List Feed; Starter Packs "Follow All" + 3-step Wizard; Bookmarks w/ `BookmarkNotFound` graceful delete | M6 | social-app #17–#19, EC #13–#14 |
| 29 | `BSKY-F29` `ModerationScreen`, `ReportDialog` & Integrated Ozone Console | Moderation prefs (Labeler subscriptions, per-label Hide/Warn/Show, Muted Words/Tags, Muted/Blocked Accounts, Mod Lists), 8-category Ozone `ReportDialog`, plus full **Ozone Moderation Queue Console** (Open/Escalated/Queued/Assigned/Closed tabs, emit/negate signed labels, takedown/escalate/acknowledge/comment, AI-Bot labeler audit trail) | M6 | social-app #20–#21, EC #5 |
| 30 | `BSKY-F30` ATProto Account/PDS/CAR/AppPasswords/`BotStudio` & Shell/Test Alignment | DID/Handle/PDS/Relay status, `.car` repo export, App Passwords, `{val: 'bot'}` Automation Label toggle, AI Bot DID/keypair/autonomy studio; preserves all 27 `CommunityWorkspace` shell/IME/action bridge methods, `Cmd+Shift+C`, progressive `Escape`, `verify_ledger_closure.py`, and all workspace community/OpenBot tests | M6 | social-app #22–#24, EC #15, repo §1.1 |
| 31 | `BSKY-F31` E2E Tiers 1–4, Tier 5 Adversarial, Live Production Deploy & Signed Release | Pass 100% E2E Tiers 1–4 + Tier 5 Adversarial Hardening; deploy live to GCP VM `34.46.77.133:8080` + `https://connect.ombhrum.com` via `deploy-backend.yml` (`preflight_only=false`) & verify live ATProto/Bluesky/Bot routes; bump workspace to `2.2.0`, push `main` + tag `v2.2.0` -> verify `release.yml` & GitHub Release assets; final whole-project Forensic Audit | M7 | repo §1.4, `ORIGINAL_REQUEST.md` |

---

## Milestones

> **Adjusted Execution Cadence (`ORIGINAL_REQUEST.md ## Follow-up — 2026-12-01T11:22:22Z`: "先把所有代码落盘了，及时提交推送最后再统一验证")**:
> 1. **Phase 1 — Code-First Rapid Landing & Incremental Git Push (`M1` → `M2` → `M3` → `M4` → `M5` → `M6` + Parallel `E2E` Suite Authoring)**: Land 100% genuine, zero-stub Rust/GPUI implementation code and opaque-box E2E tests cleanly to disk across all milestones without blocking on heavy intermediate 5-agent verification waves. Every milestone still enforces genuine implementation (verbatim integrity warning, zero `#![allow(dead_code)]`/`#![allow(unused)]`), runs fast compilation + crate unit-test sanity checks under `flock /tmp/cargo_build.lock`, and **commits & pushes its exclusively owned paths promptly to `origin/main`** under `flock /tmp/git_commit.lock` (never staging `.agents/teamwork/` or other tracks' files).
> 2. **Phase 2 — Unified End-to-End Verification, Adversarial Hardening, Live Deployment & Signed Release (`M7`)**: Immediately after all code (`M1`–`M6` + `E2E`) is landed and pushed, execute unified verification: full workspace `cargo check`/`test` + `verify_ledger_closure.py --ci-without-upstream`, 100% E2E Tiers 1–4 (`scripts/run_bluesky_e2e.py`), Tier 5 Adversarial Hardening, mandatory Whole-Project 5-Agent Acceptance Gate (2 Reviewers + 2 Challengers + non-skippable Whole-Project Forensic Auditor `CLEAN`), real live GCP deployment (`deploy-backend.yml` -> `https://connect.ombhrum.com` live verification), and signed multi-platform release cut (`v2.2.0` -> `release.yml`), followed by Sentinel's blocking Victory Audit.

| # | Name | Scope | Dependencies | Status |
|---|---|---|---|---|
| **M1** | ATProto Core Protocol, Crypto, MST, CARv1 & Typed Lexicons | `BSKY-F01`..`BSKY-F05` | none | DONE (`48400a5`, 67 files / 17.4k LOC, 26/26 interop tests PASS, 0 warnings; Whole-Project Gate `5/5 APPROVE / CLEAN`) |
| **M2** | Rust PDS, Relay + Jetstream & Self-Hosted Deployment Kit | `BSKY-F06`..`BSKY-F10` | M1 | DONE (`aa479e1` / `35a156fd`, 56 files / 17.5k LOC, 0 warnings; Whole-Project Gate `5/5 APPROVE / CLEAN`) |
| **M3** | Rust AppView, Custom Feed Generator & Ozone Moderation/Labeler | `BSKY-F11`..`BSKY-F15` | M1, M2 | DONE (`18ac8e1` / `6b73313` / `35a156fd`, 52 crate files / 25.8k LOC, 0 warnings; Whole-Project Gate `5/5 APPROVE / CLEAN`) |
| **M4** | Server Fusion, First-Class AI Bot ATProto Runtime & Live Gateway | `BSKY-F16`..`BSKY-F19` | M2, M3 | DONE (`0dbda325` / `35a156fd`, 37 files, Cloudflare Gateway deployed `46702242782`, 0 warnings; Whole-Project Gate `5/5 APPROVE / CLEAN`) |
| **M5** | Client ATProto SDK, Online/Offline Facade & Bluesky Desktop Core | `BSKY-F20`..`BSKY-F25` | M4 | DONE (`d0ea2460` / `f272f9bb` / `ec7eaac6` / `35a156fd`, 0 warnings; Whole-Project Gate `5/5 APPROVE / CLEAN`) |
| **M6** | Bluesky Desktop Secondary Screens, Ozone Console, PDS/Bot Studio & Test Alignment | `BSKY-F26`..`BSKY-F30` | M5 | DONE (`8c92f960`/`fdc92779`/`5202a5da`/`eb81ff0b`/`35a156fd`, live `PROBE_CONTRACT_OK` 10 sections/59 M6 fields, 0 warnings; Whole-Project Gate `5/5 APPROVE / CLEAN`) |
| **E2E** | E2E Testing Track (`TEST_INFRA.md`, 4-Tier Opaque-Box Bluesky + AI Bot Suite, `TEST_READY.md`) | All `BSKY-F01`..`BSKY-F31` | none (parallel track) | DONE (`53b9cea` + Tier 5 `35a156fd`, 358 Tiers 1–4 + 27 Tier 5 = 385 tests, 7/7 `--self-audit` PASS, `TEST_READY.md` §9 READY; Whole-Project Gate `5/5 APPROVE / CLEAN`) |
| **M7** | Final Milestone: E2E Tiers 1–4 → Tier 5 Adversarial → Live Deploy (`服务真实上线`) → Release Cut (`v2.2.3`) | All `BSKY-F01`..`BSKY-F31` | M6, E2E (`TEST_READY.md`) | **DONE (`5/5` UNANIMOUS WHOLE-PROJECT GATE PASS)** — `HEAD == origin/main == v2.2.3 == 35a156fd`; Turbo CI `46933008073` (`4/4`); GCP Deploy `46933008063` (`https://connect.ombhrum.com` live @ `2.2.3`, WSS `101`); Release `46935210949` (`9/9`, signed non-draft `v2.2.3` `21/21` assets); **Master `358/358` E2E PASS + `27/27` Tier 5 PASS + `4/4` Baseline PASS + `7/7` Self-Audit PASS**; Stage 5 Gate: `Auditor=CLEAN`, `Rev1=APPROVE`, `Rev2=APPROVE`, `Chal1=APPROVE`, `Chal2=APPROVE` |

---

## Interface Contracts

### 1. `atproto_core` (`M1`) ↔ All Services & Client (`M2`–`M6`)
- **Identifiers**: `Did` (`did:plc`/`did:web`), `Handle` (lowercase ASCII, invalid TLD checks), `AtUri` (`authority`, `collection`, `rkey`), `Nsid`, `Tid` (monotonic 13-char `base32-sortable`), `RecordKey`.
- **Data Model & Crypto**: `DrislValue` / `to_drisl_cbor` / `from_drisl_cbor` (float-forbidding, Tag 42 CID links, `$link`/`$bytes` JSON serde), `CidV1` (`dag-cbor` `0x71`, `raw` `0x55`, SHA-256, `b` base32lower), `SigningKey` / `VerifyingKey` (`K256` / `P256`, low-S compact 64B ECDSA, `to_multikey`/`from_multikey`).
- **Repository**: `MstTree` (`mst_key_depth`, `put`, `delete`, `root_cid`, `invert_ops_verify` Sync 1.1), `CommitV3` (`did`, `version: 3`, `data`, `rev`, `prev: Option<CidV1>` serialized even when `None`, `sig`), `CarV1Reader`/`CarV1Writer`, `BlobRef`.
- **Lexicons**: Typed structs + validation in `atproto_core::lexicon::{com_atproto, app_bsky, tools_ozone, fabushi_bot}` + `richtext::{extract_facets, grapheme_len, validate_post_text}`.

### 2. `atproto_pds` & `atproto_relay` (`M2`) ↔ `bsky_appview`, `bsky_feedgen`, `bsky_ozone` (`M3`) & `gpui_telegram_server` (`M4`)
- **`atproto_pds::PdsService`**: `axum::Router` exposing `/xrpc/com.atproto.{server,repo,sync,identity,moderation,admin}.*`, `/xrpc/app.bsky.actor.{get,put}Preferences`, `/.well-known/{atproto-did,did.json,oauth-protected-resource}`, `/xrpc/_health`, `/tls-check`, plus programmatic `create_account_for_actor`, `ensure_bot_account`, `create_record_internal`, `subscribe_broadcast()` for in-process Relay ingestion and zero-copy local testing.
- **`atproto_relay::RelayService`**: `axum::Router` exposing `/xrpc/com.atproto.sync.{requestCrawl,listHosts,getHostStatus,listRepos,getRepo,getRepoStatus,getLatestCommit,subscribeRepos}`, `/subscribe` (Jetstream JSON/zstd WS), `/admin/*`, plus in-process `ingest_local_commit` & `subscribe_jetstream()` broadcast channel.

### 3. `bsky_appview`, `bsky_feedgen`, `bsky_ozone` (`M3`) ↔ `gpui_telegram_server` (`M4`)
- **`bsky_appview::AppViewService`**: `axum::Router` exposing all `/xrpc/app.bsky.*`, `/xrpc/_health`, `/.well-known/did.json`, `/img/{preset}/{did}/{cid}` thumbnail proxy; takes `JetstreamEvent`s (in-process or WS), queries `FeedGenService` & `OzoneService` (in-process or HTTP).
- **`bsky_feedgen::FeedGenService`**: `axum::Router` exposing `/.well-known/did.json`, `/xrpc/app.bsky.feed.{describeFeedGenerator,getFeedSkeleton,sendInteractions}` + dynamic custom feed registration API.
- **`bsky_ozone::OzoneService`**: `axum::Router` exposing `/.well-known/{did.json,ozone-metadata.json}`, `/xrpc/com.atproto.label.{queryLabels,subscribeLabels}`, `/xrpc/com.atproto.moderation.createReport`, `/xrpc/tools.ozone.*` + programmatic `emit_bot_automod_event` and `query_active_labels`.

### 4. `gpui_telegram_server` (`M4`) ↔ `gpui_telegram_client` & `gpui_telegram_desktop` (`M5`–`M6`)
- Single unified server exposes standard Bluesky/ATProto XRPC routes (`/xrpc/*` + `/xrpc/{*rest}` ATProto JSON fallback, `/.well-known/*`, `/subscribe`, `/tls-check`) alongside backward-compatible `/api/v1/community/*`, `/bot/{token}/community.*`, and `UpdateEvent::CommunityEvent` WS events.
- `gpui_telegram_client::net::api_atproto` + `CommunityClientFacade`: typed ATProto XRPC + Act-As-Bot (`X-Community-Actor-Id` / bot App Password / Service Auth) + offline SQLite cache.
- `gpui_telegram_desktop::views::community::CommunityWorkspace`: preserves ALL 27 `AppShell` bridge methods (`shell_community.rs`, `shell_input_ime.rs`, `shell_shortcuts.rs`) and `compute_community_hub_layout` (`legacy_blue_pill_count == 0`).

---

## Code Layout & Exclusive Milestone Write Ownership

| Milestone / Track | Exclusively Owned Paths |
|---|---|
| **M1** | `crates/atproto_core/**`, `Cargo.toml` (add `atproto_core` + pure-Rust ATProto deps) |
| **M2** | `crates/atproto_pds/**`, `crates/atproto_relay/**`, `infra/bluesky-pds/**`, `Cargo.toml` (add `atproto_pds`, `atproto_relay`) |
| **M3** | `crates/bsky_appview/**`, `crates/bsky_feedgen/**`, `crates/bsky_ozone/**`, `Cargo.toml` (add `bsky_appview`, `bsky_feedgen`, `bsky_ozone`) |
| **M4** | `crates/gpui_telegram_proto/src/community_contracts.rs`, `crates/gpui_telegram_community/**`, `crates/gpui_telegram_server/**`, `crates/gpui_telegram_agent/src/community_tools.rs`, `infra/cloudflare-connect-gateway/**` |
| **M5** | `crates/gpui_telegram_client/src/{net/api_atproto.rs, net/api_community.rs, community_runtime.rs, community_runtime/**}`, `crates/gpui_telegram_desktop/src/views/community/{mod.rs, state.rs, workspace.rs, shared_widgets.rs, left_nav.rs, right_rail.rs, feed_view.rs, post_card.rs, post_detail_view.rs, composer_modal.rs}` |
| **M6** | `crates/gpui_telegram_desktop/src/views/community/{actor_profile_view.rs, explore_search_view.rs, notifications_view.rs, bookmarks_lists_view.rs, community_page_view.rs, mod_queue_view.rs, bot_studio_view.rs}`, `crates/gpui_telegram_desktop/src/views/app_shell/shell_community.rs`, `crates/gpui_telegram_desktop/tests/{community_shell_feed_tests.rs, community_views_full_tests.rs}`, `tests/e2e_suite/tests/community_e2e_*.rs` |
| **E2E Track** | `TEST_INFRA.md` (Bluesky Rust Community Refactor E2E spec), `TEST_READY.md` (`BLUESKY_RUST_COMMUNITY_E2E: READY`), `tests/e2e_bluesky/**`, `scripts/run_bluesky_e2e.py` |
| **M7** | Cross-cutting E2E bug fixes, `tests/e2e_bluesky/tier5_adversarial/**`, `.github/workflows/deploy-backend.yml` (update path filters if needed), workspace version bump `2.1.19 -> 2.2.0` (`Cargo.toml` & manifests), live production deployment & signed release `v2.2.0` |
