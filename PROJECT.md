# Project: Complete `telegramdesktop/tdesktop` Rust/GPUI Fusion, 100% Self-Hosted Production IM & First-Class Human+Bot Platform (`gpui-telegram` v2.2.0)

> **Prior Foundation Preserved (`main` @ `a878ae0`, `v2.1.19`)**: Preserves 100% of existing working capabilities — OpenBot 3-zone inset GPUI desktop shell (`52px` `PageRail`, `280px` Sidebar, `38px` `ConversationHeader`, `48px` pill composer, unified `360px` right `SidePanel` w/ 4-button launcher & embedded Bot Profile / `ChannelSettingsPane`), 3D plush felt avatars (`assets/openbot_plush/`), Apple Sidebar Content Hub (`图书`/`音乐`/`游戏`/`App Store`/`云端创作`, 23 `/api/v1/creations/*` & `/api/v1/catalog/*` routes), Community (`/api/v1/community/*`), Marketplace/MCP OAuth, OpenBot/Orca/Hermes/Magpie native agent runtimes, 516 Axum routes, 118 server SQLite tables, Tantivy + CAS, and all 3,441 ledger-mapped targets (`verify_ledger_closure.py` Gates 1–6.6).
>
> **Authoritative Objective (`ORIGINAL_REQUEST.md ## Follow-up — 2026-12-01T10:28:16Z`)**: Complete 100% genuine Rust/GPUI fusion of all `telegramdesktop/tdesktop` features into `gpui-telegram`, running **100% on self-hosted services (zero official Telegram servers)**, delivering a true **Human & Bot first-class IM platform**, hardened and deployed live to production (`https://connect.ombhrum.com` / self-hosted stack), fully verified end-to-end, and committed, pushed, and published as a new release (`Fabushi v2.2.0`).

---

## Architecture

### 1. Unified Self-Hosted System Topology
```
┌────────────────────────────────────────────────────────────────────────────┐
│  gpui_telegram_desktop (Pure Rust + GPUI 0.2.2 — macOS / Linux / Windows)  │
│  OpenBot 3-Zone Shell + Full tdesktop Feature Parity + First-Class Bots    │
│  • Auth (Split-Key/Phone/Email/2FA/QR/Passkey/Multi-Account/Passcode)      │
│  • Chats (1:1, Groups, Supergroups, Channels, Forums, Discussion, E2EE)    │
│  • Rich Media (Albums, Voice 5-bit, Video, Round Video, Stickers/GIFs, IV) │
│  • Real-Time WebRTC 1:1 & Group SFU Calls + Full-Duplex AI Talk Mode       │
│  • Bot UX (Callbacks, @bot Inline, /cmds, ReplyKeyboards, MiniApps, Tgw)   │
│  • Preserved: OpenBot Runtime, Apple ContentHub (Books/Music/Games/Store)  │
└───────────────────────────────────┬────────────────────────────────────────┘
                                    │ HTTPS / WSS (TLS — Zero Telegram DCs!)
                                    ▼
┌────────────────────────────────────────────────────────────────────────────┐
│  100% Self-Hosted Cloud & Docker Stack (connect.ombhrum.com / own host)    │
│  • Caddy / Cloudflare TLS Reverse Proxy (HTTPS + WSS)                      │
│  • gpui_telegram_server (Axum HTTP/WS + SQLite WAL + Tantivy + SHA-256 CAS │
│    + PTS Engine + Scheduled/TTL/Story/Poll Workers + SSRF-Safe OpenGraph   │
│    + X3DH/SecretChat Relay + Full Self-Hosted Telegram Bot API + Bot WS)   │
│  • fabushi_miniapp_server (Sandboxed MiniApps & HTML Widgets origin)       │
│  • Self-Hosted coturn (STUN/TURN w/ standard RFC 5389 HMAC-SHA1 tokens)    │
│  • Self-Hosted AI Gateway (ACP / OpenBot / Hermes / Translation / STT-TTS) │
└────────────────────────────────────────────────────────────────────────────┘
```

### 2. Authoritative Step 0 Survey Reports (READ-ONLY — Cite in Every Subagent Dispatch)
- **Authoritative User Request**: `/home/antigravity/bhrumom/gpui-telegram/.agents/teamwork/ORIGINAL_REQUEST.md`
- **Upstream `tdesktop` v7.4.7 (`fe59d02db2`, 3,841 files) Spec & 73-Feature Matrix**: `/home/antigravity/bhrumom/gpui-telegram/.agents/teamwork/spec_miner_tdesktop_upstream/handoff.md`
- **Live Desktop/Client/Media/WebRTC Fusion Gap Audit (`60/796` mounted views, P0–P3 matrix)**: `/home/antigravity/bhrumom/gpui-telegram/.agents/teamwork/explorer_desktop_fusion_audit/handoff.md`
- **Self-Hosted Backend, Purity, Deployment, CI/CD & VM Linker Audit**: `/home/antigravity/bhrumom/gpui-telegram/.agents/teamwork/explorer_server_deploy_release/handoff.md`

### 3. Mandatory Build Hygiene (`AGENTS.md`), VM RAM/Linker & Preservation Rules
1. **Lean Cargo Profiles & Single `target/`**: Keep `debug = 0`, `strip = "debuginfo"`, `incremental = false` in root `Cargo.toml`; NEVER create extra `--target-dir` dirs; NEVER break tracked `.cargo/config.toml` (CI `ubuntu-24.04` uses `mold`).
2. **CRITICAL Devbox Linux Linker Rule**: This NixOS devbox (`2` vCPUs, `7.8 GiB` RAM + `8 GiB` swap, `85 GiB` free) has `clang` and GNU `ld` (`/usr/bin/ld`), **NOT** `mold`/`lld`, whereas `.cargo/config.toml` specifies `-fuse-ld=mold`. On this devbox, check if `mold` is installed in PATH/nix-store; if absent, pass `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS=""` (and for direct `rustc` probes omit `-fuse-ld=mold`, using `-C linker=clang -C debuginfo=0`) so Linux builds/tests link cleanly WITHOUT editing `.cargo/config.toml`!
3. **Serialized Build Lock + Cleanup (`7.8 GiB` RAM VM)**: Run ALL `cargo`, `rustc`, and `verify_ledger_closure.py` invocations via:
   `flock /tmp/cargo_build.lock env CARGO_BUILD_JOBS=2 <cmd> && python3 scripts/clean_build_garbage.py`
   (with `-- --test-threads=2` on `cargo test`). NEVER clone repos or put large artifacts in `/tmp` (only `/tmp/cargo_build.lock`).
4. **Staggered 2-Batch Verification Waves**: On heavy Rust/GPUI milestone gates (`M1`–`M7`), stagger the 5-agent verification wave to stay safely within `7.8 GiB` RAM: Batch 1 (`reviewer_1` + `reviewer_2` + `auditor`) → Batch 2 (`challenger_1` + `challenger_2`). Run strictly ONE heavy Rust Implementation milestone at a time (`M1 -> M2 -> M3 -> M4 -> M5 -> M6 -> M7`), with the lightweight opaque-box `E2E Track` running in parallel.
5. **Ledger & Baseline Preservation**: NEVER delete/rename any of the 3,441 ledger entries, 1,897 target files, 194 `inherited/` paths, or exported `pub const` contracts (`NAV_RAIL_WIDTH = 52.0`, `chat_sidebar::DEFAULT_WIDTH = 288.0`, `ROW_HEIGHT = 62.0`, `context_inspector::DRAWER_WIDTH = 320.0`, `MSG_MIN_WIDTH = 160.0`, `MSG_MAX_WIDTH = 430.0`, `ContextInspector` live reachability, 23 `/api/v1/creations/*` & `/api/v1/catalog/*` routes). NEVER add `#![allow(dead_code)]`, `#![allow(unused)]`, or boilerplate stubs.
6. **Zero-Telegram Purity Invariant**: ZERO runtime outbound calls to `api.telegram.org`, `telegram.org`, `149.154.*`, `91.108.*`, `2001:b28:*`, `2001:67c:*`, `dns.telegram.org`, `dc*-rtmp.telegram.org`, or `cable.auth.telegram.org`, and ZERO generated `https://t.me/...` URLs (local incoming `t.me/`/`tg://` deep-link parsers allowed for compatibility only).
7. **P0/P1 vs P2 Gate Discipline**: Block milestone gates on P0/P1 functional, security, purity, crash/panic, build/test, ledger-closure, or integrity violations within milestone scope; log minor P2 polish outside scope as non-blocking notes. Forensic Auditor `INTEGRITY VIOLATION` is an unconditional binary veto.

---

## Feature Inventory

Every single one of the **73** Survey features (`TD-F01`..`TD-F73`) is assigned to an Implementation Milestone (`M1`–`M6`) and verified end-to-end in `E2E Track` + `M7` (**0 unassigned features**):

| # | Feature ID & Name | Description | Milestone | Source |
|---|---|---|---|---|
| 1 | `TD-F01` Phone/Email Registration & Login | Self-hosted phone OTP, email OTP, Split-Key V2 password/Alipay login; hide plaintext OTP `debug_code` by default | M1, M5 | spec_miner #1, server §1.1B, desktop D1 |
| 2 | `TD-F02` QR Code Device Pairing Login | `qr_pair_init`/`poll`/`accept`/`verify` desktop UI & server pairing flow without retyping credentials | M5 | spec_miner #2, desktop P0-4 |
| 3 | `TD-F03` Cloud 2FA Password & Recovery | `LoginWizardStep::TwoFactorPassword` (`verify_2fa`) during login + recovery/disable flows | M5 | spec_miner #3, desktop P0-4 |
| 4 | `TD-F04` Real WebAuthn Passkeys (FIDO2) | Real COSE P-256/Ed25519 signature + `authenticator_data`/`client_data_json` verification in `PasskeyService` + desktop Passkey login/settings CRUD | M1, M5 | spec_miner #4, server P0, desktop P0-4 |
| 5 | `TD-F05` Local Passcode Lock & Auto-Lock | Local passcode lock (`Cmd+L`), idle auto-lock, pending media stash before layer teardown | M5 | spec_miner #5, desktop D1 |
| 6 | `TD-F06` Multi-Account Pool & Generation Fencing | Up to 6 isolated accounts, instant switch, monotonic `accountScopeGeneration` fencing | M5 | spec_miner #6, desktop D1 |
| 7 | `TD-F07` Active Sessions & Remote Termination | Device list + single/all-other revoke with immediate WS disconnect | M1, M5 | spec_miner #7, server §1.1B |
| 8 | `TD-F08` Self-Hosted Server Discovery & HTTPS Default | Default HTTPS/WSS (`https://connect.ombhrum.com`), capability discovery in `/api/v1/status`, zero Telegram DC fallback | M1 | spec_miner #8, server §1.3B |
| 9 | `TD-F09` Virtualized Dialog List & Unread Badges | Virtualized dialog list, PTS sync, delivery ticks, felt badges, offline SQLite hydration | M4 | spec_miner #9, desktop D2 |
| 10 | `TD-F10` Chat Folders / Filters & Shareable Links | Full folder edit (`update_folder`), include/exclude chat rules, muted/read/archived filters, shareable self-hosted folder links | M5 | spec_miner #10, desktop D2 |
| 11 | `TD-F11` Archive Folder & Unarchive | Persistent `ToggleHide`/`set_chat_archived` synced to backend & WS across devices | M4 | spec_miner #11, desktop P1-6 |
| 12 | `TD-F12` Pin, Mute, Mark Read/Unread | Persist `ToggleUnread` to server (`POST /chats/{id}/mark-unread`), live outbox `Read` checkmarks on bubbles | M2, M4 | spec_miner #12, desktop P1-4/P1-6 |
| 13 | `TD-F13` Cloud-Synced Drafts (Per-Chat & Per-Topic) | Debounced draft persistence keyed by `(chat_id, topic_id)` + WS `DraftUpdated` | M4 | spec_miner #13, desktop D2/D3 |
| 14 | `TD-F14` Saved Messages & Message Tags | Dedicated self-chat (`chat_type=5`), sender sublists, and persisted emoji/custom-emoji `saved_tags` filtering | M2, M4 | spec_miner #14, server §1.1B |
| 15 | `TD-F15` 1:1 Direct Chats (Human↔Human & Human↔Bot) | Unified direct messaging, typing, presence, block enforcement, idempotent `client_nonce` | M2, M4 | spec_miner #15, desktop D3 |
| 16 | `TD-F16` Basic Groups & Supergroups | Multi-human + multi-bot groups with author gutter, permissions, seamless upgrade | M2, M4 | spec_miner #16, desktop D3 |
| 17 | `TD-F17` Broadcast Channels & View Counters | Admin broadcast posts, signatures, unique views counter, subscriber Mute/Join/Discuss bar | M2, M4 | spec_miner #17, desktop D3 |
| 18 | `TD-F18` Linked Discussion Groups & Channel Comments | Persist `linked_chat_id` on server + desktop `"N Comments"` thread view & linked discussion setup | M2, M4 | spec_miner #18, server §1.1B, desktop D3 |
| 19 | `TD-F19` Forum Topics, General Topic & Bot Forums | Mount Forum Topics list pane for `is_forum` supergroups & bot forums, pass real `topic_id`, live `ForumTopicChanged` | M4 | spec_miner #19, desktop P1-2 |
| 20 | `TD-F20` PTS Sequence Sync & Gap Catch-Up | Monotonic `pts`, `sync/get_difference`, gap buffering, live UI application of all `UpdateEvent`s | M2, M4 | spec_miner #20, desktop D2 |
| 21 | `TD-F21` Rich Text Entities (All 24 Upstream Types) | Full 24 `MessageEntityType` variants in proto + UTF-16 validation + desktop serialize/render (spoiler, blockquote, code copy) | M1, M4 | spec_miner #21, desktop P1-4 |
| 22 | `TD-F22` Message Edit & Edit History Indicator | Live in-place text/caption/entities/reply_markup edits across all peers with `"edited"` badge | M2, M4 | spec_miner #22, desktop D4 |
| 23 | `TD-F23` Delete Messages (For Me / For Everyone) | Separate `message_hidden_for_user` table for `for_everyone=false` vs global tombstone for `for_everyone=true` | M2, M4 | spec_miner #23, server §1.1B |
| 24 | `TD-F24` Reply & Cross-Chat Quote Reply | Reply & quote substring (`quote_text`, `quote_entities`, `reply_to_chat_id`) + jump-flash anchor | M4 | spec_miner #24, desktop D4 |
| 25 | `TD-F25` Forward Messages (Hide Sender / Captions) | Batch forward with `drop_author`, `drop_captions`, `NoForwards` protection enforcement | M2, M4 | spec_miner #25, desktop D4 |
| 26 | `TD-F26` Pin / Unpin Messages & Pinned Banner | Multi-pin cycling banner, pinned popover, WS `PinnedMessagesChanged` | M4 | spec_miner #26, desktop D4 |
| 27 | `TD-F27` Scheduled Messages, Send When Online & Repeating | Server `scheduled_messages` queue + background delivery worker + desktop Date/Time Picker & Scheduled Queue view | M2, M4 | spec_miner #27, server P1, desktop P1-4 |
| 28 | `TD-F28` Silent Send & Auto-Delete Timer (TTL) | Silent notification suppression, per-chat/global TTL purge worker, armed self-destruct media TTL fence | M2, M4 | spec_miner #28, desktop D4 |
| 29 | `TD-F29` Reactions, Custom Emoji & Who-Reacted List | Atomic reaction toggle, custom emoji support, Who-Reacted voter list popover | M4 | spec_miner #29, desktop D4 |
| 30 | `TD-F30` Polls & Quizzes (Full 11 Flags) | Multi-choice, quiz correct-option + explanation, retract vote, `close_poll`, `GET /polls/{id}/voters`, `close_date` worker | M2, M4 | spec_miner #30, server P1, desktop P1-4 |
| 31 | `TD-F31` Albums / Grouped Media (Mosaic Layout) | `grouped_id` in proto/server/desktop + multi-file album send + proportional mosaic rendering & album lightbox | M1, M2, M4 | spec_miner #31, server P1, desktop P1-4 |
| 32 | `TD-F32` Checklists / Todo Lists | Server toggle/append endpoints (`TodoUpdated`) + desktop `MessageContent::Todo` create/check/append UI | M2, M4 | spec_miner #32, server P1, desktop P2-3 |
| 33 | `TD-F33` Message Selection & Multi-Action Bar | Multi-select (Shift range) + Forward/Copy/Delete/Pin/Report contextual bar | M4 | spec_miner #33, desktop D4 |
| 34 | `TD-F34` Text Flight, Effects & Typed Dice/Slot | Typed `MessageContent::Dice` (server-rolled value, no longer plain text) + effects rendering | M1, M2, M4 | spec_miner #34, desktop P0-2 |
| 35 | `TD-F35` Photos (Compression, Spoiler, Invert Caption) | `media_spoiler` & `invert_caption` in proto/server/desktop + working `SendEditedMedia` & `MediaViewer` Save/Forward/Edit | M1, M3, M4 | spec_miner #35, desktop P0-3/P2-2 |
| 36 | `TD-F36` Videos & Round Video Notes (`240px`) | Real video frame playback in `MediaViewer`, HTTP 206 streaming, circular `240px` `VideoNote` record/play bubble | M1, M3, M4 | spec_miner #36, desktop P0-3/P2-3 |
| 37 | `TD-F37` Voice Messages (Cross-Platform Record, 5-Bit Waveform, Play) | Fix `Voice.file_id` (drop fake `"voice_{mid}"`), cross-platform macOS/Linux/Windows audio record & play, `1x/1.5x/2x` speed | M3 | spec_miner #37, desktop P0-3 |
| 38 | `TD-F38` Files/Documents & Resumable Chunked Transfer | Wire `upload_file_resumable`, raise direct upload body limit, private `Cache-Control`, save downloaded files to disk + Downloads Manager UI | M1, M3, M4 | spec_miner #38, server §1.1B, desktop P0-2/P1-6 |
| 39 | `TD-F39` Stickers (Static/Animated/Packs) & Pack Upload | Server sticker pack create/upload + desktop `list_sticker_sets`/`install_sticker_set` + typed `MessageContent::Sticker` send/decode | M1, M2, M4 | spec_miner #39, server P1, desktop P0-2/P1-6 |
| 40 | `TD-F40` GIFs & Emoji Picker (Unicode + Custom Emoji) | Server GIF upload/catalog + desktop `search_gifs` hydration + typed `MessageContent::Animation` send/decode | M1, M2, M4 | spec_miner #40, server P1, desktop P0-2/P1-6 |
| 41 | `TD-F41` Contacts, Location, Live Location & Venue Cards | Typed `Contact`/`Location`/`LiveLocation`/`Venue` in proto/desktop + interactive Location/Contact picker modal (replace toast stub) | M1, M4 | spec_miner #41, desktop P0-2/D4 |
| 42 | `TD-F42` Web Link Previews (OpenGraph) & Real Instant View | SSRF-safe server OpenGraph & IV article extractor + desktop `WebPage` preview card & populated `IvViewer` blocks (no blank modal) | M1, M2, M4 | spec_miner #42, server P1, desktop P2-2 |
| 43 | `TD-F43` Built-In Photo, Video & Story Media Editor | Wire `SendEditedMedia` (crop/rotate/flip/spoiler/caption/quality) into live send pipeline instead of dropping outcome | M4 | spec_miner #43, desktop P2-2 |
| 44 | `TD-F44` Global Universal Search (Peers, Channels, Bots, Hashtags) | Server public channels/peers & `#hashtag` search + desktop `msg:{cid}:{mid}` jump-and-highlight + remove fake `t.me/{id}` links | M2, M4 | spec_miner #44, server P1, desktop D6/P2-3 |
| 45 | `TD-F45` In-Chat Search (Text, Sender, Date, Voice Filter) | Wire Tantivy `sender_id`/`from_date`/`to_date`/`media_type` filters in `search_unified` + desktop in-chat filter bar | M2, M4 | spec_miner #45, server P1, desktop D6 |
| 46 | `TD-F46` Shared Media Tabs (All 13 Types + Members + Common) | Server `GET /api/v1/chats/{id}/shared_media` pagination + desktop Inspector tabs across Media/Files/Links/Voice/Music/GIFs/Polls/Members | M2, M4 | spec_miner #46, desktop D6 |
| 47 | `TD-F47` Contacts Roster CRUD & Blocklist | Wire `delete_contact` & Edit Contact modal in desktop alongside existing Add/List/Block | M4 | spec_miner #47, desktop P2-3 |
| 48 | `TD-F48` Usernames, Bio, Profile Photos & QR Card | Wire real User/Group/Channel Avatar Upload (`avatar_media_id`), self-hosted QR card, `@username` deep-link resolve | M4 | spec_miner #48, desktop P2-3 |
| 49 | `TD-F49` Invite Links & Join Requests Queue | Server `chat_join_requests` table + approve/decline honoring `request_needed` + self-hosted invite URLs + desktop `create_invite`/`join_invite`/Join Requests UI | M1, M2, M4 | spec_miner #49, server P1, desktop P1-5 |
| 50 | `TD-F50` Admin Rights (20 Flags), Custom Titles & Ownership Transfer | Server full 20-flag `admin_rights`, `custom_title`, 2FA ownership transfer + desktop `CycleMemberRole` & Admin Rights editor | M2, M4 | spec_miner #50, server P1, desktop P1-5 |
| 51 | `TD-F51` Member Permissions (18 Flags), Slow Mode & Bans | Fix `chats_members_update` to write `banned_rights`/`until_date_ms`, enforce `slowmode_seconds` (429 countdown) + desktop Permissions/SlowMode/Bans UI | M2, M4 | spec_miner #51, server P1, desktop P1-5 |
| 52 | `TD-F52` Recent Actions (Admin Event Log) & Channel Stats/Boosts | Server `chat_admin_log` & `chat_boosts` tables/routes + desktop Admin Log viewer & Boosts/Stats UI | M2, M4 | spec_miner #52, server P1, desktop P1-5 |
| 53 | `TD-F53` 1:1 WebRTC Voice & Video Calls + 333-Emoji Fingerprint | Replace hardcoded `127.0.0.1` SDP with live `WebRtcPeerTransport`, wait for Accept/Answer, add Incoming Accept/Decline buttons, wire CallOverlay controls/timer/rating, coturn HMAC-SHA1 TURN | M1, M3 | spec_miner #53, desktop P0-1 |
| 54 | `TD-F54` Group Voice/Video Chats (SFU), Raise Hand & Screen Share | Expose server `/api/v1/calls/group/*` SFU routes + desktop Group Call join/leave/mute/raise-hand/screen-share/participant tile grid | M2, M3 | spec_miner #54, server P1, desktop P1-3 |
| 55 | `TD-F55` Secret Chats / E2EE (X25519 + Double Ratchet + Sender Keys) | Server secret-chat lifecycle (`init/accept/rekey/destroy`) + desktop auto-publish prekeys, Start Secret Chat, decrypt `encrypted` history/WS, real safety-number emojis | M2, M3 | spec_miner #55, server P1, desktop P1-1 |
| 56 | `TD-F56` Granular Privacy Controls (14 Categories Server-Enforced) | Enforce 14-category privacy rules & real disconnect `last_seen_ms` server-side on `GET /users/{id}`, presence, calls, invites, forwards + desktop Settings sync | M2, M5 | spec_miner #56, server §1.1B |
| 57 | `TD-F57` Stories (Privacy-Scoped Tray, Viewer, Creator, Replies) | Fix P0 global Story privacy leak on server + reply/expiry worker + desktop Stories tray hydration, Story Creator modal, `SendStoryReply`, `StoryUpdated` | M1, M2, M5 | spec_miner #57, server P0, desktop P2-1 |
| 58 | `TD-F58` Media Viewer Lightbox & Video PiP | Wire `MediaViewer` Save, Forward, Edit, Copy, real video playback, and floating Video PiP | M3 | spec_miner #58, desktop P0-3 |
| 59 | `TD-F59` Global Floating Audio Player & Playlist | Persistent top audio dock for voice/music across chat switches with play/pause/scrub/speed/next/prev | M3 | spec_miner #59, desktop P2-3 |
| 60 | `TD-F60` Downloads Manager & Local Storage / Auto-Download | Live Downloads Manager tracking active/completed files, saving to user folder (`ask_download_path`), cache breakdown & clear | M3, M5 | spec_miner #60, desktop P1-6 |
| 61 | `TD-F61` Chat & Account Data Export (JSON & HTML) | Selective single-chat & full-account export with media & progress/cancel | M4, M5 | spec_miner #61, desktop D10 |
| 62 | `TD-F62` Complete Settings Tree, Translation, Reports, Wallet & CI Fix | Real self-hosted Translation (drop `[Lang]` stub), `SubmitReport`/`ReportBot`, `ConfirmSendCredits`, backend-synced Settings (Withdraw/Premium/Websites/Business/Advanced), fix macOS IME test panic | M2, M4, M5 | spec_miner #62, desktop P2-2/P2-4, server §1.4B |
| 63 | `TD-F63` Unified Human + Bot Peer Model & Discovery | Symmetric Human & Bot peer identity, search, directory, presence, mentions, groups/channels/forums participation | M2, M5 | spec_miner #63, desktop D11 |
| 64 | `TD-F64` BotFather-Grade Creation, Token Rotate & Localized Info | Bot creation, token rotation, localized name/bio/commands, media previews/preview stories, ownership transfer in BotFather & `打开 助手设置` | M2, M5 | spec_miner #64, server P1 |
| 65 | `TD-F65` Full Self-Hosted Telegram Bot API (`/bot/{token}/{method}`) | `Authorization: Bot <token>` + all missing media/poll/checklist/moderation/forum/streaming-draft/`getFile` Bot API methods & update types | M2 | spec_miner #65, server P1 |
| 66 | `TD-F66` Bot Event Delivery: Long-Poll, SSRF-Safe Webhooks & Bot WS | Real blocking long-poll `getUpdates` + 409 webhook conflict guard, SSRF-safe retrying webhooks, persistent `/api/v1/bots/ws` push gateway | M1, M2 | spec_miner #66, server P0/P1 |
| 67 | `TD-F67` Interactive Inline Keyboards, Callbacks, ReplyKeyboards & ForceReply | Real `answerCallbackQuery` WS toast/alert + desktop callback RPC (never plain-text fallback!) + full `ReplyKeyboardMarkup` (`RequestPhone/Location/Poll/Peer`) & `ForceReply` | M1, M2, M5 | spec_miner #67, desktop P0-5 |
| 68 | `TD-F68` Slash Command `/` Autocomplete & Bot Menu Button | Scoped command autocomplete (`/cmd` & `/cmd@bot`), configurable Menu Button (`commands`/`web_app`), menu hold | M5 | spec_miner #68, desktop D11 |
| 69 | `TD-F69` Inline `@bot query` Picker (All 13 Result Types) | Real `answerInlineQuery` + `GET /api/v1/bots/inline-query` + live `@bot <query>` popup picker in `CanonicalComposer` + `"via @bot"` attribution | M2, M5 | spec_miner #69, desktop P0-5 |
| 70 | `TD-F70` Sandboxed WebApps / Mini Apps & HTML Widgets (`Tgw`) | Self-hosted MiniApps (`initData` HMAC, WebMCP) + typed `MessageContent::HtmlWidget` sandboxed interactive bot widget bubbles | M1, M2, M5 | spec_miner #70, upstream `tgw/` |
| 71 | `TD-F71` Multi-Human + Multi-Bot Group Orchestration & Real Talk Mode | Enforce Bot Privacy Mode (`can_read_all_group_messages`), anti-bot-loop `max_hops`, streaming drafts, real audio AI Talk Mode (drop `MockLoopback`/`[Voice Xs]`) | M2, M3, M5 | spec_miner #71, desktop P2-4 |
| 72 | `TD-F72` Zero-Telegram Purity, Self-Hosted Production Packaging & Live Deploy | Purge all Telegram IPs/URLs/APIs; ship `Dockerfile`, `docker-compose.yml` (+ `coturn` + `Caddy`), `/ready`, `/metrics`, JSON logs, rate-limit, SQLite backup; deploy `v2.2.0` live to `https://connect.ombhrum.com` & publish GitHub Release | M1, M6, M7 | spec_miner #72, server §1.2–1.4 |
| 73 | `TD-F73` Preserved OpenBot Shell, Apple ContentHub & Ledger Closure | Zero regression on OpenBot 3-zone UI, 3D plush avatars, Apple Books/Music/Games/AppStore/Cloud Creations (23 routes), fix `payments_checkout_process.rs` forensic stub, reconcile `capability-coverage.json` & `verify_ledger_closure.py` | M1, M5, M6, M7 | spec_miner #73, desktop P3-1 |

---

## Milestones

> **Adjusted Execution Strategy (`ORIGINAL_REQUEST.md ## Follow-up — 2026-12-01T11:22:56Z`: *"先把所有代码落盘了，及时提交推送最后再统一验证"*)**:
> - **Phase 1 — Code-First Landing + Timely Checkpoint Commits/Pushes (`M1` → `M2` → `M3` → `M4` → `M5` → `M6` + parallel `E2E` authoring)**: Each milestone lands 100% genuine, zero-stub code onto disk, verifies clean compilation (`cargo check --workspace` + `clean_build_garbage.py`), stages ONLY owned milestone files, and commits + pushes a clean checkpoint to `origin main` promptly, deferring heavy per-milestone 5-agent verification waves & full test sweeps to `M7`.
> - **Phase 2 — Unified Post-Code Verification, Live Cloud Deploy & Release (`M7`)**: Once all code (`M1`–`M6` + E2E files) has landed & pushed cleanly, `M7` runs unified verification: E2E 5/5 Gate + `TEST_READY.md`, Tiers 1–4 E2E pass, full workspace Rust test suites, `verify_ledger_closure.py`, Tier 5 Adversarial Hardening, mandatory Whole-Project Forensic Auditor (`teamwork_preview_auditor`, binary veto), live backend deploy (`deploy-backend.yml` -> `https://connect.ombhrum.com`), `v2.2.0` tag & GitHub Release publication (`release.yml` + `ci.yml`), and final handoff to Sentinel for independent Victory Audit.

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
| **TD-M1** | Zero-Telegram Purification, Security Hardening, Production Probes & Protocol Expansion | `TD-F01` (OTP default), `TD-F04` (Passkey crypto), `TD-F07`, `TD-F08`, `TD-F21` (proto), `TD-F31`/`F34`/`F35`/`F36`/`F38`/`F39`/`F40`/`F41`/`F42`/`F67`/`F70` (proto types & headers), `TD-F49` (invite base URL), `TD-F53` (HMAC-SHA1 TURN), `TD-F57` (Story privacy ACL), `TD-F66` (webhook SSRF), `TD-F72` (purity + `/ready`/`/metrics`/rate-limit/JSON logs/host bind), `TD-F73` (`payments_checkout_process.rs` stub fix) | none | CODE_COMPLETE + PUSHED (`a4eea92`, 144 files, `--all-targets` PASS, 0 Telegram hits, 0 forensic stubs; 5-agent gate deferred to M7) |
| **TD-M2** | Complete Self-Hosted Telegram IM Backend, First-Class Bot API & Client SDK Parity | `TD-F12`, `TD-F14`..`TD-F18`, `TD-F20`, `TD-F22`, `TD-F23`, `TD-F25`, `TD-F27`, `TD-F28`, `TD-F30`..`TD-F32`, `TD-F34`, `TD-F39`, `TD-F40`, `TD-F42`, `TD-F44`..`TD-F46`, `TD-F49`..`TD-F52`, `TD-F54`..`TD-F57`, `TD-F62` (translate/reports), `TD-F63`..`TD-F67`, `TD-F69`..`TD-F71` (server routes, workers, Bot API, Bot WS & `gpui_telegram_client` SDK) | M1 | CODE_COMPLETE + PUSHED (`2aa38f6` Part 1 + `521f257` Part 2 + `aae6f3b` Part 3; workspace `--all-targets` PASS, `13/13` server parity + `17/17` creator bot + `6/6` client SDK tests PASS, ledger Gates 1–6.6 PASS, 0 purity/stub hits; 5-agent gate deferred to M7) |
| **TD-M3** | Cross-Platform Media Engine, Real WebRTC 1:1 & Group Calls, Live AI Talk Mode & E2EE Secret Chats | `TD-F35`..`TD-F38`, `TD-F53`..`TD-F55`, `TD-F58`..`TD-F60`, `TD-F71` (real audio Talk Mode) | M2 | CODE_COMPLETE + PUSHED (`f442347` Part 1 + `fbb3b4e` Part 2; workspace `--all-targets` PASS, `209/209` tests PASS, ledger Gates 1–6.6 PASS, 0 purity/stub/`127.0.0.1`/`MockLoopback` hits; 5-agent gate deferred to M7) |
| **TD-M4** | Desktop Core Messaging, Forums, Group/Channel Admin Suite, Search, Translation & Instant View Fusion | `TD-F09`, `TD-F11`..`TD-F36`, `TD-F38`..`TD-F52`, `TD-F61`, `TD-F62` (desktop messaging/admin/search/IV/translate/reports wiring) | M2, M3 | CODE_COMPLETE + PUSHED (`3f40f43` Part 1 + `e2e1dbb` Part 2; workspace `--all-targets` PASS, `147/147` tests PASS, ledger Gates 6.1–6.6 PASS, 0 purity/stub/`[Lang]`/`QR CODE` hits; 5-agent gate deferred to M7) |
| **TD-M5** | Desktop Auth (2FA/Phone/QR/Passkey), Stories, Complete Settings/Folders, First-Class Bot Interactive UX & macOS CI Fix | `TD-F01`..`TD-F07`, `TD-F10`, `TD-F56`, `TD-F57`, `TD-F60`..`TD-F64`, `TD-F67`..`TD-F71`, `TD-F73` (plus `desktop_text_input_ime_tests` macOS CI fix) | M4 | CODE_COMPLETE + PUSHED (`86d73e0` Part 1 + `7cc5c62` Part 2; workspace `--all-targets` PASS, `189/189` tests PASS across 16 suites incl. macOS IME CI fix, ledger Gates 1–6.6 PASS, 0 purity/stub hits; 5-agent gate deferred to M7) |
| **TD-M6** | Self-Hosted Production Packaging (`Dockerfile`/`docker-compose`/coturn/Caddy/Backup), Local Live Smoke & Ledger Closure | `TD-F72` (packaging + local live smoke), `TD-F73` (ledger & `capability-coverage.json` closure) | M5 | CODE_COMPLETE + PUSHED (`ed6aec9`, 11 files: `Dockerfile`, `docker-compose.yml` w/ coturn+Caddy, `deploy/*`, `scripts/backup_sqlite.sh`, `docs/DEPLOY_SELF_HOSTED.md`, `deploy-backend.yml` hardening, `capability-coverage.json` 28/28 shard closure; local live smoke + SQLite restore PASS, `37/41` static E2E, `7/7` baseline, 0 purity hits; 5-agent gate in M7) |
| **TD-E2E** | Opaque-Box 4-Tier Full Fusion E2E Suite (`TEST_INFRA.md` §13 + `tests/e2e_tdesktop_fusion/**` + `TEST_READY.md`) | All `TD-F01`..`TD-F73` (Tiers 1–4 + zero-Telegram purity + OpenBot/Apple regression checks) | none (parallel w/ M1–M6) | DONE (`7879346`, `356` tests / `73/73` features, Phase 0 Iter 4 **strict 5/5 `APPROVE / CLEAN`** Gate, `TEST_READY.md` Section 10 `TDESKTOP_FULL_FUSION_E2E: READY` published bit-for-bit append-only, `--self-test` `39/39`, `--baseline` `7/7`) |
| **TD-M7** | Final Milestone: 100% E2E Tiers 1–4 Pass, Tier 5 Adversarial Hardening, Whole-Project Audit, Live Cloud Deploy (`connect.ombhrum.com`) & Release Publication | All `TD-F01`..`TD-F73` (Tiers 1–4 sequential + Tier 5 Challenger loop + Whole-Project Auditor + version bump + commit/push/tag + `deploy-backend.yml` live verify + `release.yml` & `ci.yml` verify) | M6, E2E (`TEST_READY.md`) | IN_PROGRESS (Gen 4: `M7A-0` DONE `7879346`; `M7A-1` DONE & PUSHED `eb59b956` [`356/356` E2E + `1,203/1,203` Rust + double-gated `APPROVE`/`CLEAN`]; **`M7B` RUNNING** `sub_orch_m7b_tier5_and_whole_project_audit` `40b0595ba5aad99e7125aeb122ba8737` -> `M7C`) |

---

## Interface Contracts

### 1. Self-Hosted Config & Purity Contract (`M1` ↔ All Crates)
- **`gpui_telegram_server::config::ServerConfig`**: Honors `HOST` (bound cleanly in `main.rs`), `PORT`, `PUBLIC_BASE_URL` (default `https://connect.ombhrum.com`, used for all generated invite/miniapp/bot/call links — zero `t.me` generation), `TURN_URLS` + `TURN_SECRET` (RFC 5389 HMAC-SHA1 REST credentials), `GPUI_EXPOSE_DEBUG_OTP` (default `false`), `SSRF_ALLOW_PRIVATE_NETS` (default `false`, test opt-in only), `LOG_FORMAT` (`pretty` | `json`).
- **Observability & Readiness (`M1`)**: `GET /health` (liveness), `GET /ready` (verifies SQLite read/write + Tantivy availability, returns `200` / `503`), `GET /metrics` (Prometheus exposition), `GET /api/v1/status` (includes `version`, `public_base_url`, `bot_api_base`, `turn_enabled`, `auth_methods`, `max_upload_bytes`, `capabilities`).
- **`gpui_telegram_client::config::ClientConfig`**: `DEFAULT_SERVER_URL = "https://connect.ombhrum.com"` (overridable by CLI `--server-url`, `GPUI_TELEGRAM_SERVER_URL`, `FABUSHI_SERVER_URL`, or persisted account server config). Zero fallback to official Telegram DCs or `api.telegram.org`.

### 2. Extended Protocol Contract (`M1` `gpui_telegram_proto` ↔ `M2` Server/Client ↔ `M3`–`M5` Desktop)
- **`MessageEntityType`** (all 24 variants, backward-compatible serde): existing 13 + `Blockquote { collapsed: bool }`, `MentionName { user_id: i64 }`, `Email`, `Phone`, `Cashtag`, `BankCard`, `FormattedDate { timestamp: i64, format: Option<String> }`, `DiffInsert`, `DiffDelete`, `DiffReplace`.
- **`MessageContent`** (backward-compatible `#[serde(tag = "type")]` / helper decoders): existing variants + `Sticker`, `Animation`, `Contact`, `Location`, `LiveLocation`, `Venue`, `WebPage`, `Dice`, `Call`, `ServiceAction`, `HtmlWidget`, plus optional envelope metadata (`grouped_id: Option<i64>`, `media_spoiler: bool`, `invert_caption: bool`, `ttl_seconds: Option<u32>`).
- **`ReplyMarkup`** union: `InlineKeyboard(InlineKeyboardMarkup)` (extended `InlineKeyboardButton` with `switch_inline_query`, `switch_inline_query_current_chat`, `copy_text`, `login_url`, `pay`, `web_app`, `callback_data`, `url`), `ReplyKeyboard(ReplyKeyboardMarkup)` (`resize`, `one_time`, `persistent`, `selective`, `input_field_placeholder`, `request_contact`/`request_location`/`request_poll`/`request_peer`), `ReplyKeyboardRemove`, `ForceReply`.
- **New `UpdateEvent` variants**: `CallbackQueryAnswered { query_id, chat_id, message_id, text, show_alert, url }`, `GroupCallUpdated { chat_id, room_id, participants, active_speakers, screen_sharer }`, `SecretChatUpdated { chat_id, state, peer_public_key_b64, key_fingerprint, ttl_seconds }`, `AdminLogEntryAdded { chat_id, entry_id }`, `JoinRequestUpdated { chat_id, user_id, status }`.

### 3. Self-Hosted Server REST, WS & Bot API Contract (`M2` ↔ `M3`–`M5` Client/Desktop & External Bots)
- **IM REST Additions**:
  - Scheduled: `GET/PUT/DELETE /api/v1/chats/{id}/scheduled`, `POST /api/v1/chats/{id}/scheduled/{msg_id}/send-now`
  - Join Requests & Admin: `GET /api/v1/chats/{id}/join-requests`, `POST /api/v1/chats/{id}/join-requests/{uid}/{approve,decline}`, `GET /api/v1/chats/{id}/admin-log`, `GET/POST /api/v1/chats/{id}/boosts`, `POST /api/v1/chats/{id}/transfer-ownership`
  - Messaging & Content: `POST /api/v1/chats/{id}/mark-unread`, `POST /api/v1/chats/{id}/messages/{msg_id}/todo/{toggle,append}`, `GET /api/v1/polls/{id}/voters`, `GET/POST/DELETE /api/v1/saved/tags`, `POST /api/v1/media/webpage-preview`, `GET /api/v1/iv/fetch`, `POST /api/v1/messages/translate`, `POST /api/v1/reports`, `POST /api/v1/stickers/sets`, `POST /api/v1/gifs`, `GET /api/v1/chats/{id}/shared_media`, `POST /api/v1/stories/{id}/reply`
  - Calls & Secret Chats: `POST /api/v1/calls/group/{create,join,leave,mute,raise-hand,screen-share}`, `GET /api/v1/calls/group/{chat_id}`, `POST /api/v1/secret-chats/{init,accept,rekey,destroy}`
- **First-Class Bot API (`/bot/{token}/{method}`, `/bot{token}/{method}`, AND `Authorization: Bot <token>`) + `GET /api/v1/bots/ws`**:
  - Official `{"ok": true, "result": ...}` / `{"ok": false, "error_code": ..., "description": ...}` contract across all ~60 Telegram Bot API methods (Auth, Messaging, Media, Albums, Polls, Checklists, Streaming Drafts, Moderation, Invite/Join Requests, Forum Topics, `getFile` + `/file/bot{token}/{path}`, `getUpdates` blocking long-poll w/ 409 webhook guard, SSRF-safe retrying `setWebhook`, live `answerCallbackQuery` & `answerInlineQuery`, `can_read_all_group_messages` privacy toggle, token rotation, localized bot info & media previews).

### 4. Media, WebRTC & E2EE Contract (`M3` ↔ `M4`–`M5` Desktop)
- **`gpui_telegram_media::media::audio`**: Cross-platform (`macos`, `linux`, `windows`) non-panicking capture & playback trait + OS implementations + clean software fallback on headless/no-audio CI hosts; `MessageContent::Voice` carries `file_id: Option<String>` end-to-end.
- **`gpui_telegram_webrtc`**: `WebRtcCallEngine` binds real `WebRtcPeerTransport` (`TransportMode::Live`) using TURN HMAC-SHA1 credentials (zero hardcoded `127.0.0.1` SDP); supports 1:1 incoming Accept/Decline + Group SFU room signaling.
- **`AppShell` E2EE Manager**: Auto-publishes X3DH prekeys on session auth; encrypts/decrypts Secret Chat & encrypted-group payloads transparently; feeds authentic `compute_safety_number_emojis` into `ContextInspector`.

---

## Code Layout & Exclusive Milestone Write Ownership

| Milestone / Track | Exclusively Owned Paths |
|---|---|
| **M1** | `crates/gpui_telegram_core/**`, `crates/gpui_telegram_proto/**`, `crates/openbot_runtime/src/platform/connector_driver.rs`, `crates/gpui_telegram_client/src/{config.rs, session_persistence.rs}`, `crates/gpui_telegram_server/src/{config.rs, main.rs, auth/*, routes/auth_factors.rs, routes/auth_advanced.rs, routes/marketplace.rs, routes/chat_lifecycle.rs, db/social_store.rs, db/chat_extras.rs, routes/bots_miniapps.rs, media/streaming.rs, webrtc/signaling_hub.rs, server.rs (probes/middleware/limits)}`, `crates/gpui_telegram_webrtc/src/calls/group/{calls_group_rtmp.rs, calls_group_invite_controller.rs}`, `crates/gpui_telegram_agent/src/wallet/wallet_api.rs`, `crates/gpui_telegram_media/src/media/stories/media_stories_share.rs`, desktop purity URL files (`main_app_config_values.rs`, `session_show.rs`, `platform_webauthn.rs`, `cable_ceremony.rs`, `about_box.rs`, `about_sponsored_box.rs`, `bot_profile_box.rs`, `username_box.rs`, `settings_faq_suggestions.rs`, `settings_websites.rs`, `settings_chat_links.rs`, `sidebar_state_ops.rs` URL lines, `marketplace_wizard_modal.rs` URL lines, `components/ui/boxes/*` URL lines) |
| **M2** | `crates/gpui_telegram_server/src/{db/**, routes/**, messaging/**, search/**, webrtc/**, ws/**, server.rs}`, `crates/gpui_telegram_server/tests/**`, `crates/gpui_telegram_client/src/{client_*.rs, http_client*.rs, ws*.rs, lib.rs}`, `crates/gpui_telegram_client/tests/**` |
| **M3** | `crates/gpui_telegram_media/src/**`, `crates/gpui_telegram_media/tests/**`, `crates/gpui_telegram_webrtc/src/**`, `crates/gpui_telegram_webrtc/tests/**`, `crates/gpui_telegram_desktop/src/views/{call_overlay.rs, media_viewer.rs, stage/media_viewer_ui.rs, context_inspector.rs, app_shell/shell_calls_rtc.rs, app_shell/shell_e2ee.rs}`, `crates/gpui_telegram_desktop/src/views/stage/audio_player_bar.rs`, `crates/gpui_telegram_desktop/src/views/drawer/downloads_manager.rs` |
| **M4** | `crates/gpui_telegram_desktop/src/views/{conversation_stage.rs, stage/** (except M3 files), canonical_composer.rs, composer/**, chat_sidebar.rs, sidebar/**, modal_container.rs, global_search_modal.rs, iv_viewer.rs, app_shell/shell_truth.rs, app_shell/shell_composer_actions.rs, app_shell/shell_stage_actions.rs, app_shell/shell_pts_updates.rs, app_shell/shell_panels_sync.rs, app_shell/shell_modals.rs}` |
| **M5** | `crates/gpui_telegram_desktop/src/views/{auth/**, settings/**, boxes/peers/**, app_shell/shell_observers.rs, app_shell/shell_miniapps_bots.rs, app_shell/shell_bot_fusion.rs, app_shell/shell_settings_sync.rs, shell.rs}`, `crates/gpui_telegram_desktop/tests/**` (incl. `desktop_text_input_ime_tests.rs` macOS CI fix) |
| **M6** | `Dockerfile`, `docker-compose.yml`, `deploy/**`, `scripts/backup_sqlite.sh`, `docs/DEPLOY_SELF_HOSTED.md`, `docs/verification/fusion-20261108/capability-coverage.json`, `.github/workflows/deploy-backend.yml` (hardening if needed) |
| **E2E Track** | `TEST_INFRA.md` (append §13 Full tdesktop Fusion E2E spec), `TEST_READY.md` (publish `TDESKTOP_FULL_FUSION_E2E: READY`), `scripts/run_tdesktop_fusion_e2e.py`, `tests/e2e_tdesktop_fusion/**` |
| **M7** | Cross-cutting E2E Tiers 1–4 fixes, `tests/e2e_tdesktop_fusion/tier5_adversarial/**`, `Cargo.toml` version bump (`2.1.19 -> 2.2.0`), release commit/push/tag `v2.2.0`, `deploy-backend.yml` live rollout verification, `release.yml` & `ci.yml` verification |
