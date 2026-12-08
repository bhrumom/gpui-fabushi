# PRD：Fabushi Local-First Bot 运行时与双轨边界架构（Local-First Bot Runtime & Dual-Track Boundary）

- **文档日期**：2026-12-08
- **目标发布基线**：`bhrumom/gpui-fabushi` `v2.22.1` → **`v2.23.0`**
- **涵盖层级**：Layer 0（`gpui_telegram_proto`）、Layer 1（`crates/fabushi_harness`、`crates/bot-browser`）、Layer 2（`crates/gpui_telegram_agent`）、Layer 3（`crates/gpui_telegram_server`、`crates/gpui_telegram_client`、`crates/gpui_telegram_desktop`）
- **状态**：架构契约已锁定，分三阶段（Phase 1–3）全面实施与验收
- **治理依据**：严格遵守根目录 [`AGENTS.md`](../AGENTS.md) 四层单一内核铁律、品牌统一（`Fabushi`）与 6 条工程保护红线；承接 [`PRD/2026-12-04-fabushi-unified-agent-harness-fusion.md`](2026-12-04-fabushi-unified-agent-harness-fusion.md) 与 [`PRD/2026-12-07-fabushi-miniapp-auth-and-payments.md`](2026-12-07-fabushi-miniapp-auth-and-payments.md)

---

## 1. 执行摘要与根因分析（Executive Summary & Root-Cause Analysis）

### 1.1 背景与战略目标

Fabushi 桌面端已经内置完整的本地单一内核运行时 `LocalFabushi`（`FabushiBotHost` + `fabushi_harness` + `bot-browser` + 原生文件系统/终端/WebView），同时服务端保留云端托管运行时以支撑 Mobile/Web 接入、离线异步任务及外部标准机器人。

但在当前实现中，桌面端与云端处于**“半本地、半云端、边界不透明”**的割裂状态：用户无法感知当前对话究竟跑在本机还是云端，旗舰伴生 Bot（如 `@fabushi_bot`）被迫绕行云端，本机桥接面存在多处功能断档，云端共享 Bot 存在严重的工作区/CWD 泄漏与 OAuth 凭证边界漏洞，而云端回调本机的远程 `computer_*` 管线在默认 `AskEveryTime` 策略下近乎 100% 超时。

本 PRD 确立 **Local-First + 清晰双轨边界（Clear Dual-Track Boundary）** 目标架构，并通过 **Phase 1（本机一等公民运行时与透明状态栏）→ Phase 2（云端严格隔离与 OAuth 凭证边界）→ Phase 3（云端→本机 `computer_*` 远程控制高可靠化）** 三阶段彻底闭环。

### 1.2 三大核心根因（经代码审计核实）

#### 根因 1：对 `@fabushi_bot` 与公开伴生 Bot 的非必要云端往返
- **路由被 `owner_user_id` 硬编码截断**：`resolve_fabushi_bot_target()`（`crates/gpui_telegram_desktop/src/views/app_shell/shell_bot_browser.rs:3225–3466`）在三条主要分支中均硬编码拒绝 `bot_user_id != OFFICIAL_DEFAULT_BOT_USER_ID (777_000) && owner_user_id != viewer_uid`：
  1. `miniapps.fabushi_bots` 分支（`L3275–3279`）；
  2. `miniapps.bot_profiles_cache` 分支（`L3341–3345`）；
  3. `my_bots` / `attach_menu_bots` 负向守卫（`L3408–3410`）。
- **旗舰伴生 Bot 误落云端**：兜底分支（`L3416–3464`）仅匹配 `OFFICIAL_DEFAULT_BOT_USER_ID = 777_000`（`@fabushi_ai_bot`），无法识别由 `resolve_flagship_companion_bot_id`（`shell_miniapp_catalog.rs:1957–2002`）解析的 `@fabushi_bot`（服务端独立分配 `bot_user_id`）及任何已发布的官方/第三方公开伴生 Bot。
- **公开配置拉取缺失与 persona Bug**：`archive_local_bot_reply`（`routes/messages.rs:1773–1787`）早已通过 `bot_is_member` 放行 DM 归档，但桌面端对非自有 Bot 调 `GET /api/v1/fabushi/soul`、`GET /api/v1/fabushi/skills`、`GET /api/v1/bots/{bot_id}/computer` 均返回 `403 Forbidden`，且 `shell_bot_browser.rs:3358` 误传 `prof.bot.description` 而未优先读取 `prof.bot.ai_persona`，导致即使放开路由也无法完整还原伴生人设、公开技能与用户的 `cloud_kv`。

#### 根因 2：桌面端 `LocalFabushi` 桥接面不完整（WebMCP / `PlatformImBridge` / `ComputerCloudProvider`）
1. **本地 WebMCP 存在 4 处功能/稳定性缺口**（`local_miniapp_bridge.rs`、`shell_overlays_render.rs`）：
   - **PiP 接管 waiter 泄漏**：点击 `pip-finish-takeover-btn` 或关闭悬浮 PiP 卡（`shell_overlays_render.rs:1441–1457, 1627–1643`）仅发送 WS 帧 `send_miniapp_takeover_state`，漏掉 `self.miniapps.local_takeover_waiters.remove(&key)`，导致本机 Bot 在接管结束后永久挂起直至 300s 超时。
   - **漏接 `invoke_miniapp_action`**：`CompositeDesktopPlatformImBridge::is_miniapp_webmcp_tool`（`local_miniapp_bridge.rs:2353–2363`）遗漏该工具名，落入 `DesktopPlatformImBridge` 报错。
   - **无接管并发阻塞守卫**：`dispatch_webmcp`（`L1667–1695`）缺少类似服务端 `MiniAppWebMcpBroker::wait_if_user_taking_over`（`miniapp_webmcp.rs:259–266`）的互斥等待。
   - **无 HTTP 回退**：嵌入式 WebView 不可用（如 Linux `desktop_webview_unavailable`，`bot_attach_web_view.rs:3288–3325`）或 `Hybrid` 工具未回退至 `api_miniapps::send_mini_app_action_with_token`。
2. **`PlatformImBridge` 覆盖率仅 17/38 且存在跨引擎传播隐患**：
   - `ToolsetId::PlatformIm` 共 38 个工具，桌面端仅实现 9 个 `community_*` + 6 个 WebMCP + `send_message` + `search_messages`；其余 **19 个已有客户端 HTTP 与服务端端点的工具**（11 个 IM/MiniApp + 8 个 Creations）全部未转发。
   - `send_message` 的 `ArchiveLocalBotReplyRequest` 丢失 `topic_id`、`silent`、`generative_card`；`edit_message` 在本机 Bot 编辑自身归档消息时被服务端 `edit_impl`（`sync_polls.rs:103–118`）的 `msg.sender_id != auth.user_id` 拦截。
   - `attach_local_fabushi_host`（`L2059`）与 `attach_desktop_platform_im_bridge_with_events`（`L2460`）分两阶段覆写桥接，需收口为单一传播机制确保所有既有与动态创建的 per-bot 引擎（含 Phase 2 per-user 引擎）100% 同步持有最新桥接。
3. **桌面端完全缺失 `ComputerCloudProvider`**：服务端挂载 `ComputerControlService`（`server.rs:494`），而桌面端 `attach_local_fabushi_host` 从未调用 `host.set_computer_provider(...)`，本机 Bot 无法操作用户的其他远端设备或云沙盒节点。

#### 根因 3：云端共享 Bot 工作区/CWD 泄漏、OAuth 凭证越界与远程 `computer_*` 必超时
1. **P0 服务端进程 CWD 泄漏**：`crates/gpui_telegram_server/src/server.rs:442–443, 472–493` 将 `std::env::current_dir()` 设为 `core_cfg.workspace_root`，且 `FabushiBotHost::new_unified`（`fabushi_bot/mod.rs:423–438`）仅覆盖 `data_dir` 而未覆盖 `workspace_root`；`new_unified_ephemeral`（`L478`）同理。`777_000`（`core_engine`）的终端、文件工具以及 `bot_media_ingress.rs:368–375` 落盘的用户上传附件（`attachments/chat_<cid>/msg_<mid>/`）直接写入**服务端进程当前目录**。此外，`tools_terminal.rs:640–648` 在工作区不存在时会回退到服务端宿主 `HOME`。
2. **P0 云端跨用户状态串档**：`FabushiBotHost.instances`（`fabushi_bot/mod.rs:406`）仅按 `bot_user_id` 建索引，无 `user_id` 维度。`@fabushi_ai_bot` 及所有共享/公开 Bot 的不同用户共用同一 `HermesEngine`、`workspace_root`、`hermes_state.db`、`MEMORY.md`/`USER.md`、`skills/`、`checkpoints`/`todos`/`processes`/`tool_outputs`。同时存在 Honcho 读写键不一致 Bug（`hermes/mod.rs:7416–7424` 按 `req.user_id` 写入，而 `L9359–9365` 按 `chat_<cid>` 读取）。
3. **个人 OAuth 凭证边界存在 4 处上云漏洞**：
   - Settings `Connect` / `+ Add account`（`settings_ai_providers.rs:5464–5473, 5576–5585`）将 `codex`/`claude`/`antigravity`/`grok` 走 `ConnectProviderModal` → 服务端 `POST /api/v1/integrations/*/connect/oauth`，在云端落库 `CredentialValue::OAuth` 并经 `sync_active_integration_to_magpie`（`magpie_api.rs:491–789`）注入 `user_providers_state`（含 `ChatGPT-Account-Id`）；且 `shell_magpie_sync.rs:64–114` 豁免了这些 canonical ID。
   - `POST /api/v1/{fabushi,hermes}/magpie/providers`（`magpie_api.rs:1145–1334`）未拒绝 `ApiMode::CodexResponses` 或 `chatgpt.com/backend-api/codex`；客户端 `local_subscription_bridge.rs:394, 1557–1590, 1836–1865` 未拦截非回环远端推送。
   - `UserProviderRegistry::load_or_seed_router`（`user_providers.rs:157–186`）未在多租户加载时清理历史遗留 `synced_codex_oauths`/`CodexResponses`。
   - `provider_reauth.rs:898–980` 仍保留服务端 OAuth 重授权路径。
4. **云端→桌面端 `computer_*` 默认 100% 超时**：默认策略 `AskEveryTime`（`computer_contracts.rs:56`）下，DERP 静默丢弃未审批帧（`tailnet.rs:2951–2955`）、主 WS 无推送且 `GatewayHub` 无 `device_id` 索引、聊天态 HTTP 轮询休眠 `180s`（DERP 断开时 `30s` 仍大于服务端 `25s` 硬超时）、审批与执行共用单一 `25s` 计时器、审批点击与 DERP 15s claim lease 竞态、桌面弹窗不置顶且无 OS 通知。

---

## 2. 目标双轨架构（Target Dual-Track Architecture）

### 2.1 双轨总体架构图

```mermaid
flowchart TB
    subgraph Client["客户端接入面 (Layer 3)"]
        Desktop["Fabushi Desktop\n(SessionHud 本机/云端徽章\nAppPreferences 每Bot模式\nLocal OAuth 仅限本机)"]
        MobileWeb["Mobile (iOS/Android) & Web"]
    end

    subgraph Track1Local["Track 1 — 本机优先 (Desktop Local-First)"]
        LocalHost["LocalFabushi (FabushiBotHost)\n单一 fabushi_harness 内核 + bot-browser"]
        LocalBridges["全量桌面桥接\n• CompositeDesktopPlatformImBridge (38工具)\n• LocalDesktopMiniAppBridge (WebMCP+接管守卫)\n• DesktopComputerCloudProvider (本机短路+远端转发)"]
        LocalWS["本机隔离工作区\n{prefs}/local_fabushi/{uid}/{agent_id}/workspace"]
        LocalCred["本机凭证 (默认严格本地)\n~/.codex/auth.json / Keyring / Local API Key"]
    end

    subgraph Server["Fabushi Cloud Server (Layer 3 + Layer 1/2)"]
        Router["双轨路由与隔离网关"]
        PublicBundle["GET /api/v1/fabushi-bots/{id}/public-runtime-bundle\n(安全只读: persona/skills/model/caller cloud_kv)"]
        Track1Cloud["Track 1 云端回退引擎\nLRU UserBotEngines(user_id, bot_id)\nfabushi_agents/users/{uid}/{agent_id}/"]
        CloudCred["云端凭证策略 (CloudHostingCredentialMode)\n• PlatformGateway (默认)\n• CustomApiKey\n• ExplicitOAuthOptIn (默认OFF)"]
        Track2Cloud["Track 2 始终云端\n• is_standard_bot (Webhook/LongPoll)\n• @BotFather (777_001)\n• @CreatorStudioBot (777_020)"]
        Push["Phase 3 双通道实时推送\n• GatewayHub WS (device_id 路由)\n• DERP Relay (保留未审批帧)"]
    end

    subgraph CodingTrack["专用编程运行时"]
        CodingRT["CodingAgentBroker / local_coding_runtime\n(coding_agent.is_some())"]
    end

    Desktop -->|"Track 1 DM (默认 LocalFirst)"| LocalHost
    LocalHost --> LocalBridges
    LocalHost --> LocalWS
    LocalHost --> LocalCred
    Desktop -.->|"拉取公开人设/技能/本人cloud_kv"| PublicBundle
    Desktop -->|"archive_local_bot_reply / IM REST"| Router

    Desktop -->|"显式 CloudOnly / 无本地Provider / 群聊"| Router
    MobileWeb -->|"始终云端回退"| Router
    Desktop -->|"Track 2 Bot"| Track2Cloud
    Desktop -->|"Coding Bot"| CodingRT

    Router --> Track1Cloud
    Track1Cloud --> CloudCred
    Track1Cloud -->|"Phase 3 computer_* 两阶段超时"| Push
    Push -->|"WS + DERP (At-Most-Once 去重\ncx.activate + OS通知)"| Desktop
```

### 2.2 双轨分类决策表（唯一权威路由契约）

| 机器人 / 会话类型 | 识别条件 | 归属轨道 | Desktop 默认执行位置 | Mobile / Web 执行位置 | 允许切换「优先本机 / 仅云端」 |
|---|---|---|---|---|---|
| **官方默认 AI 助手（`@fabushi_ai_bot`）** | `bot_user_id == 777_000` | **Track 1** | **本机 (`LocalFabushi`)** | 云端（按用户隔离） | 是 |
| **旗舰伴生 Bot（`@fabushi_bot`）** | `resolve_flagship_companion_bot_id` 命中、`is_fabushi_bot` | **Track 1** | **本机 (`LocalFabushi`)** | 云端（按用户隔离） | 是 |
| **用户自有 Fabushi Bot** | `is_fabushi_bot && owner_user_id == viewer_uid && coding_agent.is_none()` | **Track 1** | **本机 (`LocalFabushi`)** | 云端（按用户隔离） | 是 |
| **已发布/官方公开伴生 Bot** | `is_fabushi_bot && !is_standard_bot && coding_agent.is_none() && bot_id ∉ {777_001, 777_020}` | **Track 1** | **本机 (`LocalFabushi`)** | 云端（按用户隔离） | 是 |
| **标准外部 Bot（Webhook / Long-Poll）** | `is_standard_bot == true` / `!is_fabushi_bot` | **Track 2** | **始终云端** | 始终云端 | 否（锁定云端） |
| **`@BotFather`** | `BOTFATHER_USER_ID == 777_001` | **Track 2** | **始终云端** | 始终云端 | 否（锁定云端） |
| **`@CreatorStudioBot`** | `CREATOR_STUDIO_BOT_USER_ID == 777_020` | **Track 2** | **始终云端** | 始终云端 | 否（锁定云端） |
| **Coding Agent Bot** | `coding_agent.is_some()` | **Track 2（专用编程运行时）** | `local_coding_runtime` / `CodingAgentBroker` | 云端/远端 Host | 否（由编程运行时独立控制） |
| **Track 1 Bot 群组会话** | `chat_type != DM` | **Track 1（群聊协作）** | 保持服务端群组编排（`ServerGroupWorkspaceBridge` + Phase 2 隔离工作区） | 云端 | 否（群聊默认云端协同） |

### 2.3 Track 1 桌面端自动回退云端条件

桌面端对 Track 1 1:1 DM 仅在以下明确条件满足时回退云端，并在顶部状态栏如实展示 `云端` 与原因：
1. 用户在 `AppPreferences.bot_execution_modes` 中将该 `bot_user_id` 设为 `BotExecutionMode::CloudOnly`；
2. `local_fabushi` 尚未初始化完成或当前本机无任何可用 LLM Provider（`!can_run_local_fabushi_turn`）。

---

## 3. Phase 1：桌面端 Local-First 一等公民运行时与透明状态栏

### 3.1 `LocalDesktopMiniAppBridge` / WebMCP 完整对齐

聚焦 `crates/gpui_telegram_desktop/src/views/app_shell/{local_miniapp_bridge.rs, shell_overlays_render.rs, shell_state.rs, shell_bot_browser.rs, shell_miniapps_bots.rs}`：

1. **修复 PiP 接管 Waiter 泄漏（P0 Bug）**：
   - 在 `shell_overlays_render.rs:1441–1457`（点击 `pip-finish-takeover-btn`）与 `shell_overlays_render.rs:1627–1643`（关闭悬浮 PiP 卡片）中，于发送 WS 状态的同时，按 `miniapp_cache_key(bot_username, short_name)` 调用 `this.miniapps.local_takeover_waiters.remove(&key)` 并发送对应的 `MiniAppTakeoverEvent`（完成或取消），与 `shell_miniapps_bots.rs:1671–1673` 保持完全一致。
   - 同步更新 `LocalMiniAppBridgeState` 中该小程序的控制模式为 `MiniAppControlMode::Idle`，唤醒所有等待接管结束的协程。
2. **新增 `wait_if_user_taking_over` 接管互斥守卫**：
   - 在 `LocalMiniAppBridgeState`（`shell_state.rs:461–516`）增加：
     - `control_modes: HashMap<String, MiniAppControlMode>`（按 `miniapp_cache_key` 索引）
     - `takeover_notify: Arc<tokio::sync::Notify>`
   - 在 `LocalDesktopMiniAppBridge::dispatch_webmcp`（`local_miniapp_bridge.rs:1667–1695`）派发任何 `webmcp_*` 工具调用前，先调用 `wait_if_user_taking_over(&key, max_wait)`：若当前模式为 `UserTakeover`，阻塞等待直至用户点击结束接管或超时返回结构化错误（对齐服务端 `MiniAppWebMcpBroker::dispatch_to_client` `miniapp_webmcp.rs:259–266`）。
3. **补齐 `invoke_miniapp_action` 工具路由**：
   - 将 `"invoke_miniapp_action"` 加入 `CompositeDesktopPlatformImBridge::is_miniapp_webmcp_tool`（`local_miniapp_bridge.rs:2353–2363`）。
   - 在 `LocalDesktopMiniAppBridge::execute_im_tool` 中实现 `"invoke_miniapp_action"`：校验小程序归属与可见性（复用 `is_miniapp_visible_to_caller`），优先支持本机活动会话并直接透传 `TelegramClient::send_mini_app_action_with_token`（`api_miniapps.rs:472, 964` → `POST /api/v1/miniapps/{bot_username}/{short_name}/action`）。
4. **WebView 不可用 / `Hybrid` 模式 HTTP 回退**：
   - 为 `LocalDesktopMiniAppBridge` 注入 `Arc<TelegramClient>`；当目标平台返回 `desktop_webview_unavailable`（`bot_attach_web_view.rs:3288–3325`）或小程序工具声明 `server_action_url` / `Hybrid` 模式时，自动降级调用 `POST /api/v1/miniapps/{bot_username}/{short_name}/action`（经 `SafeHttpPolicy` / 平台托管路由）；若两者皆不可用，严格 fail-closed 返回结构化 `unavailable` 错误，禁止伪造空结果。

### 3.2 `DesktopPlatformImBridge` 全量转发、跨引擎传播与 `DesktopComputerCloudProvider`

#### 3.2.1 `PlatformImBridge` 38 工具完整对齐清单

| 工具分组 | 工具名（共 38 个） | 现状 | Phase 1 桌面端目标实现 |
|---|---|---|---|
| **Community（9）** | `community_{browse_feed,search,get_post,create_post,quote_post,comment,vote,follow,mod_action}` | 已就绪 | 保持 `DesktopPlatformImBridge` → `client.community()` + 本地事件刷新 |
| **WebMCP / MiniApp（7）** | `webmcp_{list_miniapps,discover,call_tool,read_resource}`, `launch_miniapp`, `miniapp_request_takeover`, **`invoke_miniapp_action`** | 6/7 已就绪 | 补齐 `invoke_miniapp_action` + 接管守卫 + PiP waiter 修复 + HTTP 回退 |
| **消息基础（2）** | `send_message`, `search_messages` | 已就绪（`send_message` 缺字段） | 扩展 `ArchiveLocalBotReplyRequest` 支持 `topic_id`、`silent`、`generative_card` |
| **IM 消息/互动（4）** | `edit_message`, `delete_message`, `pin_message`, `add_reaction` | 缺失 | 接入 `api_chats.rs` / `http_client_m2_parity.rs`；`edit_message` 新增本机 Bot 归档消息编辑鉴权通道（见下） |
| **频道/话题/成员（4）** | `create_channel`, `manage_topic`, `list_members`, `kick_member` | 缺失 | 接入 `api_chats.rs:61`、`http_client.rs:2246, 2734, 2848, 2880–3008` |
| **投票（2）** | `create_poll`, `vote_poll` | 缺失 | 接入 `api_chats.rs:576, 587`、`http_client_m2_parity.rs:443` |
| **Creations（8）** | `create_{book,music,game}`, `update_my_creation`, `list_my_creations`, `submit_creation_for_review`, `search_public_catalog`, `recommend_public_creations` | 缺失 | 接入 `api_creations.rs:323, 332, 391, 402, 480, 564`（`@CreatorStudioBot` 保持 Track 2 以保留服务端音频 PCM/WAV 合成） |
| **Feed（2，直连）** | `fabushi_feed_*` | 已就绪 | 经 `ctx.feed_service` 直连本地 `FabushiFeedService`，无需改动 |

- **本机 Bot 消息归档与编辑协议补齐**：
  - `ArchiveLocalBotReplyRequest`（`gpui_telegram_proto` & `crates/gpui_telegram_server/src/routes/messages.rs:1682–1859`）：向后兼容新增 `#[serde(default)] pub topic_id: Option<i64>`、`#[serde(default)] pub silent: Option<bool>`、`#[serde(default)] pub generative_card: Option<serde_json::Value>`。
  - **Bot 归档消息编辑鉴权**：在 `crates/gpui_telegram_server/src/routes/messages.rs` 新增 `POST /api/v1/fabushi/chats/{chat_id}/messages/{msg_id}/local-bot-edit`（及兼容路径 `/api/v1/chats/{chat_id}/messages/{msg_id}/local-bot-edit`），要求 `AuthBearer` 满足：① 活跃会话成员；② 目标消息 `sender_id == req.bot_user_id`；③ 与 `archive_local_bot_reply` 完全一致的 Track 1 Bot 准入校验（拒绝 `777_001`、`777_020`、`is_standard_bot`、`coding_agent`）。解决 `edit_impl`（`sync_polls.rs:103–118`）中 `msg.sender_id != auth.user_id` 导致本地 Bot 无法编辑自己消息的障碍。

#### 3.2.2 确保桥接可靠传播至所有 Per-Bot 引擎

- 在 `FabushiBotHost`（`crates/gpui_telegram_agent/src/fabushi_bot/mod.rs`）中抽出单一私有装配方法 `wire_host_bridges_to_engine(&self, engine: &HermesEngine)`，统一复制全部 host-level 桥接（`platform_im_bridge`、`computer_provider`、`bot_browser`、`browser_registry`、`watch_runtime`、`teammate_handler`、`agentic_backend`、`group_workspace_bridge`、`permission_dock`、`shared_mcp_registry`、`workflow_service`、`feed_service`、`miniapp_studio_bridge`）。
- 所有引擎创建点——`provision_bot`（`L1824–1882`）与 Phase 2 `resolve_or_create_user_bot_engine`——**强制且唯一调用** `wire_host_bridges_to_engine`。
- 所有 setter（`set_platform_im_bridge`、`set_computer_provider` 等）**原子写入宿主槽位**并广播更新 `self.core_engine`、全部 `self.instances` 以及 Phase 2 的全部 `self.user_bot_engines`。
- 桌面端 `attach_local_fabushi_host_with_cx`（`shell_bot_browser.rs:2233–2275`）收敛为一次完整挂载带实时事件通道的 `CompositeDesktopPlatformImBridge` 与 `DesktopComputerCloudProvider`，消除两次覆写窗口。

#### 3.2.3 桌面端 `DesktopComputerCloudProvider` 实现

- 新增模块 `crates/gpui_telegram_desktop/src/views/app_shell/desktop_computer_provider.rs`（≤ 400 行），实现 `gpui_telegram_agent::computer::cloud_bridge::ComputerCloudProvider`：
  - `list_computers(user_id, bot_id)` → `client.list_computers_with_token(...)`（`api_computers.rs:2552`）并合成当前桌面端在线节点状态；
  - `bind_bot_computer(user_id, bot_id, node_id)` → `client.update_bot_computer_profile_with_token(...)`（`api_computers.rs:2616`）；
  - `configure_cloud_server(user_id, bot_id, cfg)` → `client.upsert_cloud_computer_with_token(...)`（`api_computers.rs:2665`）；
  - `execute_on_computer(user_id, req)`：
    - **本机节点短路**：若解析到的目标设备 `device_id == self.client.device_id()`，在通过本地 `fabushi_harness` 安全策略与审批检查后，直接调用进程内 `shared_remote_engine()` 执行（零网络 RTT、零 DERP/WS 往返）；
    - **远端桌面 / CloudSandbox 节点**：调用 `client.execute_remote_computer_op_with_token(...)`（`api_computers.rs:2845`）走服务端转发（并自动受益于 Phase 3 可靠推送与两阶段超时）。
- 在 `attach_local_fabushi_host`（`shell_bot_browser.rs:2044`）挂载 `host.set_computer_provider(...)`。

### 3.3 放开 `resolve_fabushi_bot_target()` 与安全公开运行包 API

#### 3.3.1 `resolve_fabushi_bot_target()` 路由改造（`shell_bot_browser.rs:3225–3466`）

1. **显式 Track 2 排除守卫（最先执行）**：
   - 非 1:1 DM（群组/频道）→ `None`；
   - `peer_uid == BOTFATHER_USER_ID (777_001)` → `None`；
   - **`peer_uid == CREATOR_STUDIO_BOT_USER_ID (777_020)` → `None`**（新增必选红线）；
   - `is_standard_bot == true` 或 `!is_fabushi_bot` → `None`；
   - `coding_agent.is_some()` → `None`。
2. **用户每 Bot 执行模式覆写**：
   - 查询 `self.preferences.bot_execution_modes.get(&peer_uid)`；若为 `Some(BotExecutionMode::CloudOnly)` → `None`（直接走云端，不置 `skip_server_bot_reply`）。
3. **移除 `owner_user_id != viewer_uid` 阻断**：
   - 在 `fabushi_bots`（`L3275–3279`）、`bot_profiles_cache`（`L3341–3345`）、`my_bots`/`attach_menu_bots`（`L3408–3410`）三条分支移除非 owner 拒绝，允许 `@fabushi_bot` 及所有公开伴生 Fabushi Bot 命中 `LocalFabushiBotTarget`。
4. **修复 `ai_persona` 提取优先级**：
   - `bot_profiles_cache` 分支（`L3358`）改为优先读取非空 `prof.bot.ai_persona`，空时再回退 `prof.bot.description`。
5. **服务端归档同步防线**：
   - 在 `archive_local_bot_reply`（`routes/messages.rs:1735–1768`）显式拒绝 `CREATOR_STUDIO_BOT_USER_ID (777_020)` 与 `coding_agent.is_some()`，防止异常客户端越轨归档。

#### 3.3.2 安全公开运行包端点（Public Runtime Bundle）

- **端点路径**：
  - 规范路径：`GET /api/v1/fabushi/bots/{bot_id}/public-runtime-bundle`
  - 兼容同级路径：`GET /api/v1/fabushi-bots/{bot_id}/public-runtime-bundle`（与既有 `GET /api/v1/fabushi-bots/{bot_id}` 同级对齐）
- **鉴权与准入**：
  - 需有效 `AuthBearer`；
  - 仅对**可见的 Track 1 Fabushi Bot** 返回 `200 OK`（官方 Bot、拥有已发布 MiniApp 的公开 Bot、调用者已有活跃 DM 的 Bot、或调用者自有 Bot）；对 `777_001`、`777_020`、`is_standard_bot`、`coding_agent` 或不可见私有 Bot 返回 `403/404`。
- **响应 DTO（`PublicBotRuntimeBundleDto`，定义于 `gpui_telegram_proto`）**：

```rust
pub struct PublicBotRuntimeBundleDto {
    pub bot_user_id: i64,
    pub agent_id: String,
    pub username: String,
    pub display_name: String,
    pub is_official: bool,
    /// 仅限公开人设/官方 ai_persona/非密 SOUL 摘要；严禁包含 owner 私有指令或密钥
    pub public_persona_prompt: String,
    pub preferred_model: Option<String>,
    pub thinking_level: String,
    pub toolset_preset: String,
    pub approval_mode: String,
    /// 仅限公开或随应用审核发布的技能；严禁返回 owner 私有技能
    pub public_skills: Vec<PublicBotSkillDto>,
    /// 伴生 MiniApp 提示指令（对齐 build_enriched_bot_turn_context）
    pub companion_miniapp_directives: Vec<String>,
    /// 严格按 (auth.user_id, bot_id) 隔离的调用者本人 cloud_kv
    pub caller_cloud_kv: BTreeMap<String, String>,
    pub bundle_etag: String,
    pub updated_at_ms: i64,
}
```

- **严格零泄漏不变式**：该端点**绝不返回** owner 的 `MEMORY.md`/`USER.md`、owner 私有 `skills`、owner API Key / OAuth Token、MCP 凭据、任何其他用户的 `cloud_kv` 或服务端 `hermes_state.db` 对话记录。
- **桌面端同步与缓存**：在 `spawn_local_fabushi_turn_with_attachments`（`shell_bot_browser.rs:6206–6254`）执行前，基于 `bundle_etag`（`If-None-Match`）刷新公开运行包，将 `public_skills` 幂等同步至本机 Bot 的 `HermesEngine`，并把 `public_persona_prompt`、`companion_miniapp_directives` 与 `caller_cloud_kv` 注入回合上下文。

### 3.4 聊天顶部状态栏（`SessionHud`）透明化执行徽章与交互 Popover

#### 3.4.1 状态栏布局与 R5 零冲突保证

- 位置：`crates/gpui_telegram_desktop/src/views/stage/session_hud.rs`（`#stage-session-hud`，`min_h(30px)`，挂载于 `conversation_stage.rs:6948–6979`）。
- 经核查，R5 全部 9 个 `pub const` 布局契约均位于 `nav_rail.rs`、`chat_sidebar.rs`、`context_inspector.rs`、`history_element.rs`、`cards/text_card.rs`、`apple_sidebar.rs`，**`session_hud.rs` / `conversation_stage.rs` / `stage_bars.rs` 不含任何 R5 常量**。
- 在左簇 `Build | <model_label> | Ready`（`session_hud.rs:346–396`）紧邻右侧新增紧凑胶囊 **`#hud-execution-surface-pill`**：
  - **本机态**：绿色状态点 + 文案 **`本机`**
  - **云端态**：蓝色状态点 + 文案 **`云端`**（若由本机自动回退云端，附细微提示标识）

#### 3.4.2 状态扩展与偏好持久化

- **持久化数据结构**（`crates/gpui_telegram_desktop/src/app/preferences.rs:370–609`）：
  ```rust
  #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
  #[serde(rename_all = "snake_case")]
  pub enum BotExecutionMode {
      #[default]
      LocalFirst,
      CloudOnly,
  }
  ```
  在 `AppPreferences` 新增 `#[serde(default)] pub bot_execution_modes: BTreeMap<u64, BotExecutionMode>`，通过既有 `AppPreferences::update_file_in_dir`（`L564–582`，受 `PREFERENCES_FILE_IO_LOCK` 与 `0o600` 原子落盘保护）按 `AccountStorageLayout` 账号隔离目录持久化至 `<preferences_dir>/preferences.json`。
- **`SessionHudState` & `SessionHudAction` 扩展**（`session_hud.rs:68–92`）：
  - `SessionHudState` 新增：`execution_surface: Option<ExecutionSurfaceBadge>`（`Local` / `Cloud`）、`execution_mode: BotExecutionMode`、`can_toggle_execution_mode: bool`、`workspace_path: Option<String>`、`credential_source_label: String`、`execution_fallback_reason: Option<String>`。
  - `SessionHudAction` 新增：`ToggleExecutionPopover`、`SetBotExecutionMode { bot_user_id: u64, mode: BotExecutionMode }`、`OpenLocalWorkspaceDir(String)`、`CopyLocalWorkspacePath(String)`、`OpenAiProviderSettings`。

#### 3.4.3 Hover + Click Popover 交互规格

- 复用 `render_side_chats_popover`（`stage_bars.rs:3818–3920`、`conversation_stage.rs:7205–7236`、`stage_action_handlers.rs:855–975`）成熟的 **Hover 无遮挡桥接 + Click 钉住 + `deferred(...).with_priority(60)` + `palette.popover_shadows()`** 模式：
  1. **执行位置概览**：明确显示当前回合将运行于 `本机 (LocalFabushi)` 或 `云端 (Fabushi Cloud)`；若因本机缺少可用 Provider 自动回退，显示具体原因与快捷配置链接。
  2. **实际工作区路径**：
     - 本机默认官方 Bot（`777_000`）：`<preferences_dir>/local_fabushi/<user_id>/workspace`
     - 本机其他 Fabushi Bot：`<preferences_dir>/local_fabushi/<user_id>/<agent_id>/workspace`（实时读取自 `inst.hermes().config().workspace_root`）
     - 云端托管：逻辑路径 `cloud://users/<user_id>/<agent_id>/workspace`（**严禁暴露云端服务器宿主真实物理路径**）
     - 本机态提供 **「打开文件夹」** 与 **「复制路径」** 按钮。
  3. **生效凭证来源**：清晰标明 `本机 Codex OAuth (仅限本机)` / `本机 API Key` / `Fabushi 云端网关` / `云端自定义 API Key` / `云端已授权 OAuth`。
  4. **每 Bot 执行模式切换**：Track 1 Bot 展示分段开关 **`优先本机`** / **`仅云端托管`**，点击后原子写入 `AppPreferences.bot_execution_modes` 并即时刷新 HUD；Track 2 Bot 展示只读锁定提示（如「系统/外部机器人仅支持云端托管」）。

---

## 4. Phase 2：云端严格隔离与 OAuth 凭证边界治理

### 4.1 云端按 `(user_id, bot_user_id)` 严格工作区与状态隔离

#### 4.1.1 根治服务端 CWD 泄漏（P0）

1. **`crates/gpui_telegram_server/src/server.rs:442–443, 472–493`**：删除 `std::env::current_dir()` 作为 `core_cfg.workspace_root` 的逻辑；显式构造 `<db_parent>/fabushi_agents/fabushi-ai-bot/workspace` 并创建目录。
2. **`crates/gpui_telegram_agent/src/fabushi_bot/mod.rs:423–438, 478–486`**：
   - `FabushiBotHost::new_unified` 中确保 `core_config.workspace_root` 位于受控目录（若为空或等于进程 `current_dir()` 则强制重定向为 `core_dir.join("workspace")`）；
   - `new_unified_ephemeral` 强制设定 `workspace_root = root.join("fabushi-ai-bot/workspace")`，彻底消除 `current_dir()` 依赖。
3. **`crates/gpui_telegram_agent/src/hermes/tools_terminal.rs:640–648`**：当 `ctx.workspace_root` 目录尚不存在时，尝试 `create_dir_all(&ctx.workspace_root)`；若失败则显式报错返回 `Err`（fail-closed），**绝对禁止回退到服务端进程 `HOME`**。

#### 4.1.2 权威云端隔离目录布局与 LRU 引擎池

```text
<data_root>/fabushi_agents/
├── <agent_id>/                          # 只读 Bot 模板层（绝不存放多用户运行时文件）
│   ├── profile.json
│   ├── settings.json
│   └── SOUL.md                          # 模板人设，仅用于新用户首次 seed
└── users/
    └── <user_id>/                       # 严格按人类用户 ID 隔离（系统任务固定 users/0/）
        └── <agent_id>/
            ├── workspace/               # HermesEngineConfig.workspace_root (TIR 沙盒根 / 终端 CWD / @file)
            │   └── attachments/         # bot_media_ingress 入站附件落盘目录
            ├── hermes_state.db          # 独立 SQLite（会话 / session_search / Honcho / 审计）
            ├── MEMORY.md                # 用户专属长期记忆
            ├── USER.md                  # 用户专属画像
            ├── SOUL.md                  # 从模板 seed 的副本
            ├── skills/                  # 用户隔离技能目录
            ├── tool_outputs/            # ToolOutputSpiller 落盘目录
            └── browser_sandboxes/       # BrowserSubagentManager 沙盒目录
```

- **收敛 `harness_service.rs` 路径**：将 `crates/gpui_telegram_server/src/harness_service.rs:99–123, 508–566` 中既有的 `agent_users_root`（原 `user_<uid>/core`）与上述 `fabushi_agents/users/<user_id>/<agent_id>` 统一，避免同一用户在服务端产生两套平行目录树。
- **LRU 有界 `user_bot_engines` 缓存**：
  - 在 `FabushiBotHost`（`fabushi_bot/mod.rs`）新增 `user_bot_engines: RwLock<LruCache<(u64, i64), Arc<HermesEngine>>>`，默认容量 `256`（支持 `FABUSHI_MAX_USER_BOT_ENGINES` 配置，对齐 `harness_service.rs:526`）。
  - 新增 `FabushiBotHost::resolve_or_create_user_bot_engine(user_id: u64, bot_user_id: i64) -> Result<Arc<HermesEngine>>`：
    - 构造指向 `fabushi_agents/users/<user_id>/<agent_id>/` 的 `HermesEngineConfig`（`workspace_root = .../workspace`，`data_dir = Some(...)`）；
    - 自动调用 `sync_providers_from`、`share_user_providers_from(&self.core_engine)` 与统一的 `wire_host_bridges_to_engine(&engine)` 挂载全部宿主桥接与用户级 `feed_service`；
    - 为隔离引擎解锁用户个人记忆权限：在 `(user_id, bot_user_id)` 专属引擎中，非 Bot Owner 亦可安全使用 `memory` 工具维护**本人目录**下的 `MEMORY.md`/`USER.md`，同时继续禁止越权修改全局 Bot 模板或执行 owner 管理操作。

#### 4.1.3 非破坏性单 Owner 迁移与零交叉污染红线

- **允许迁移（仅单 Owner 私有 Bot）**：当且仅当 `owner_user_id > 0 && caller_user_id == owner_user_id && bot_user_id != OFFICIAL_DEFAULT_BOT_USER_ID (777_000)` 且目标 `users/<owner_user_id>/<agent_id>/` 尚未存在 `.migrated_v1` 标记时，执行**非破坏性 copy-if-missing** 迁移，将历史 `fabushi_agents/<agent_id>/{workspace, hermes_state.db, MEMORY.md, USER.md, SOUL.md, skills}` 复制到 owner 专属隔离目录并写入 `.migrated_v1`（保留旧目录不删除，便于回滚）。
- **严禁迁移（多用户共享 Bot）**：**绝对禁止**将 `fabushi_agents/fabushi-ai-bot/`（`777_000`）或任何历史多用户共享 Bot 的旧文件/数据库拷贝至任何个体用户的 `users/<user_id>/` 目录，杜绝历史跨用户对话、附件或记忆泄漏给新老用户。

#### 4.1.4 全量云端回合入口收口与附带缺陷修复

- **统一路由至 `resolve_hermes_for_user_and_bot(state, user_id, bot_id)`**：
  - `routes/hermes.rs`：`execute_bot_turn_streamed`、`resolve_and_apply_bot_session_policy`、`hermes_turns_create`、`talk_mode`、`openai_chat_completions`；
  - `routes/bot_media_ingress.rs:286, 368–375`：入站媒体/语音/PDF 必须落盘到当前用户的 `workspace/attachments/chat_<cid>/msg_<mid>/`；
  - `server.rs:9715–9860`（`chat_agent_run`）、`routes/bots_miniapps.rs:7431–7468`（MiniApp Copilot）；
  - `server.rs:5686–5710`（teammate handoff）与 `routes/community/bot_dispatch.rs:401–438`（透传触发用户 `user_id`；系统后台事件固定落入 `users/0/<agent_id>/`）。
- **群组聊天隔离策略**：保持 `group:<chat_id>` 会话键与 `GroupWorkspaceBridge` 共享群资产，Bot 私有执行工作区默认隔离至触发者 `fabushi_agents/users/<caller_user_id>/<agent_id>/workspace`，保证群聊成员间私密文件与记忆零交叉。
- **修复两处已知实现缺陷**：
  1. `build_turn_system_prompt_with_group_context`（`fabushi_bot/mod.rs:2185, 2197`）：改为报告当前用户隔离工作区路径，禁止将服务端全局 `agents_root` 注入提示词；
  2. 修复 Honcho 读写键不一致（`hermes/mod.rs:7416–7424` vs `L9359–9365`）：读写统一按 `user_<user_id>:chat_<chat_id>` 键对齐。

### 4.2 清洁的本地 OAuth 凭证边界（Local-Only Default & Opt-In Guard）

#### 4.2.1 凭证模式契约（`AppPreferences`）

在 `crates/gpui_telegram_desktop/src/app/preferences.rs` 新增：

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudHostingCredentialMode {
    /// 默认：云端执行走 Fabushi 平台托管计费网关（Go / Free / Balance / Credits）
    #[default]
    PlatformGateway,
    /// 使用用户显式配置并加密存储的云端自定义 API Key / Workspace BYOK
    CustomApiKey,
    /// 高风险显式授权：仅当 allow_cloud_oauth_sync == true 时允许启用
    ExplicitOAuthOptIn,
}
```

并在 `AppPreferences` 新增：
- `#[serde(default)] pub allow_cloud_oauth_sync: bool`（**默认 `false`**，不可由服务端配置或热更新远程开启）；
- `#[serde(default)] pub cloud_hosting_credential_mode: CloudHostingCredentialMode`（默认 `PlatformGateway`）。

不变式：**若 `allow_cloud_oauth_sync == false`，客户端与服务端均强制将 `ExplicitOAuthOptIn` 降级拒绝，绝不允许本机 ChatGPT / Codex（及 Claude、Antigravity、Grok 等消费级个人订阅）OAuth Token 离开本机设备。**

#### 4.2.2 彻底封堵 4 处 OAuth 上云漏洞（客户端 + 服务端纵深防御）

| 漏洞编号 | 现有泄漏路径 | 桌面端修复（Desktop） | 服务端纵深防御（Server，`multi_tenant_server_mode` / `!is_loopback_bind_host`） |
|---|---|---|---|
| **Gap #1** | Settings `Connect` / `+ Add account`（`settings_ai_providers.rs:5464–5473, 5576–5585`）将 `codex`/`claude`/`antigravity`/`grok` 导向服务端 `/api/v1/integrations/*/connect/oauth` 并注入 `user_providers_state` | 当目标服务非回环且 `!allow_cloud_oauth_sync` 时，个人消费级 OAuth **一律跳过 `ConnectProviderModal` 服务端流程**，直接调用本机 `run_interactive_subscription_reauth_in_dir`（读写 `~/.codex/auth.json` 或隔离槽位）。同时更新 `shell_magpie_sync.rs:64–114`（`sanitize_remote_magpie_state`），移除 `!allow_cloud_oauth_sync` 时的 canonical integration 豁免 | `integrations_api/{oauth_connect.rs, oauth_device.rs, oauth_exchange.rs}` 拒绝消费级个人 OAuth（如 `chatgpt-*`）写入及阻断 `sync_active_integration_to_magpie`（`magpie_api.rs:491–789`）向 `user_providers_state` 注入 `CredentialValue::OAuth` + `ChatGPT-Account-Id`，除非服务端显式允许且用户完成 Opt-In 授权 |
| **Gap #2** | `POST /api/v1/{fabushi,hermes}/magpie/providers` 未拒绝 `ApiMode::CodexResponses` / `chatgpt.com/backend-api/codex`；桌面 legacy token 刷新可推送 | 在 `local_subscription_bridge.rs:394, 1557–1590, 1836–1865` 强制校验 `is_loopback_server_url(base_url) || allow_cloud_oauth_sync`，阻断向远端 `magpie_save_provider` 推送 Codex/消费级 OAuth token | `magpie_api.rs:1145–1334` 对 `ApiMode::CodexResponses` 或 `base_url` 匹配 `chatgpt.com/backend-api/codex` 的提交默认返回 `403 OAUTH_CLOUD_SYNC_DISABLED` |
| **Gap #3** | `UserProviderRegistry::load_or_seed_router`（`user_providers.rs:157–186`）加载历史遗留 `synced_codex_oauths` / `CodexResponses` | 设置页提供 **「一键清除云端已同步 OAuth」** 按钮调用服务端撤销端点 | 多租户加载 `user_providers_state` 时，若用户未开启显式 Opt-In，自动过滤/剥离历史 `synced_codex_oauths` 与 `CodexResponses`；新增 `DELETE /api/v1/fabushi/providers/cloud-oauth` 物理清除服务端持久化 OAuth 密文 |
| **Gap #4** | `provider_reauth.rs:898–980`（`run_integrations_client_oauth_reauth`）保留服务端 OAuth 重授权包装 | 对个人消费级 OAuth 在远端且 `!allow_cloud_oauth_sync` 时硬拦截并返回明确指引，确保仅使用本机重授权 | 与 Gap #1 服务端拦截双保险 |

#### 4.2.3 Settings UI 清晰分区与云端托管网关衔接

- **Settings UI 改造（`crates/gpui_telegram_desktop/src/views/settings/sections/settings_ai_providers.rs`）**：
  1. **本机推理凭证区（Local-Only）**：明确标识「仅限本机 `LocalFabushi` 使用，不上传云端」，承载本机发现/登录的 ChatGPT/Codex 等 OAuth 账号与内置本机 API Key（`LocalProviderPrefsStore`）。
  2. **云端托管凭证策略区（Cloud Hosting）**：提供 `CloudHostingCredentialMode` 三选一选择器：
     - **`Fabushi 云端网关`（默认）**：使用 Go / Free / Balance / Credits 计费额度；
     - **`云端自定义 API Key`**：使用用户在「自定义服务商」中配置的加密 API Key；
     - **`允许同步个人 OAuth 到云端`（默认 OFF）**：需先显式开启高风险开关 `allow_cloud_oauth_sync` 并通过二次风险确认弹窗，且随时支持一键撤销并清除云端 OAuth 记录。
- **云端 Bot 回合无缝衔接平台托管计费网关**：
  - 针对审计发现的链路缺口（`routes/hermes.rs:3348–3517` 在用户无云端自定义 Key 时直接输出 `⚙️ 选择 AI 供应商` 而未回退 `hosted_upstream_config()`）：当用户处于 `PlatformGateway` 模式且无云端自定义 Key 时，云端 Bot 回合统一接入平台托管计费推理通道（`billing_reserve_inference_quota` + `hosted_upstream_config()`），确保「关闭 OAuth 上云」后，Mobile/Web 与「仅云端托管」Bot 依然开箱即用。

---

## 5. Phase 3：云端到桌面端远程 `computer_*` 可靠性升级

### 5.1 端到端目标时序图

```mermaid
sequenceDiagram
    participant CloudBot as Cloud Bot Turn (HermesEngine)
    participant Svc as ComputerControlService (Server)
    participant Hub as GatewayHub WS (device_id)
    participant DERP as Tailnet DERP Relay
    participant Desktop as Fabushi Desktop (AppShell + Client)

    CloudBot->>Svc: execute_on_computer(req, timeout_ms?)
    Svc->>Svc: 校验策略 (AskEveryTime / AlwaysAllow) 落库 PendingCommandWaiter

    par 双通道亚秒级实时推送
        Svc->>Hub: send_to_user_device(uid, device_id, UpdateEvent::ComputerCommandDispatched)
        Svc->>DERP: dispatch_command_to_device(ServerCommandDispatch)
    end

    Note over Svc: Phase A 启动：审批等待窗 = 90s (独立于执行计时)

    Hub-->>Desktop: WS ComputerCommandDispatched
    DERP-->>Desktop: DERP ServerCommandDispatch (不再丢弃未审批帧)
    Desktop->>Desktop: 按 command_id 去重合并 pending_approvals
    Desktop->>Desktop: cx.activate(true) 置顶窗口 + 原生 OS 通知 + 渲染审批卡

    alt 用户在 90s 内点击「允许一次」
        Desktop->>Svc: POST /api/v1/computers/commands/{id}/approve
        Svc->>Svc: approved=true + approved_notify.notify_one() (不重发DERP撞lease)
        Note over Svc: Phase B 启动：执行等待窗 = clamp(timeout_ms, 5..120s) + 15s grace (默认45s)
        Svc-->>Desktop: 200 OK { command_dto, execute_locally: true }
        Desktop->>Desktop: 检查 in_flight_command_ids (严格 At-Most-Once)
        Desktop->>Desktop: Tokio 直接执行 execute_local_computer_op()
        Desktop->>Svc: POST /complete (或 DERP CommandResult)
        Svc-->>CloudBot: 返回真实 stdout / exit_code / 截图结果
    else 用户拒绝 或 90s 审批超时
        Svc->>Hub: ComputerCommandCancelled { command_id, reason }
        Desktop->>Desktop: 立即移除过期审批卡
        Svc-->>CloudBot: 结构化错误 (user_denied / approval_timeout)
    end
```

### 5.2 双通道实时推送与客户端 At-Most-Once 去重

1. **扩展 `GatewayHub` 支持 `device_id` 定向推送**：
   - `crates/gpui_telegram_server/src/ws/gateway_hub.rs:58–63`：`WsSubscriberEntry` 新增 `pub device_id: Option<String>`；
   - `handle_ws_connection`（`L2749–2770`）将已有 `normalized_device_id` 写入订阅项；
   - 新增 `GatewayHub::send_to_user_device(&self, user_id: u64, device_id: &str, frame: WsServerFrame) -> bool`（精确匹配 `device_id` 推送，无匹配时按安全约束返回 `false` 或仅在单设备会话下回退）；
   - 在 `server.rs:448–457` 将 `Arc<GatewayHub>` 注入 `ComputerControlService`（`routes/computers.rs:119–127`）。
2. **新增主 WS 同步事件**（`crates/gpui_telegram_proto/src/sync/events.rs`）：
   - `UpdateEvent::ComputerCommandDispatched(PendingComputerCommandDto)`（与 `MiniAppWebMcpCommand`、`CodingHostCommand` 同级）；
   - `UpdateEvent::ComputerCommandCancelled { command_id: String, reason: String }`（审批超时或上游取消时即时清理桌面卡片）。
3. **修复 DERP 静默丢弃未审批帧（Bug #1）**：
   - `crates/gpui_telegram_client/src/net/tailnet.rs:2951–2955`：删除 `if requires_user_approval && !approved { return; }`；改为推送至客户端事件通道并触发 `relay_poll_wake_notify()`，由桌面端与 WS 事件走同一入口处理。
4. **客户端严格 At-Most-Once 去重**：
   - 在 `crates/gpui_telegram_client/src/net/api_computers.rs` 维护进程级 `in_flight_command_ids: Mutex<HashSet<String>>` 及短 TTL 已完成缓存 `completed_command_ids`（防止双通道延迟帧重放）；
   - 无论命令经由主 WS、DERP、HTTP 轮询还是 Approve 响应直执到达，执行 `execute_local_computer_op` 前均须原子插入 `command_id`，重复帧直接幂等忽略。

### 5.3 服务端两阶段超时、透传 `timeout_ms` 与消除竞态

1. **两阶段超时状态机**（`crates/gpui_telegram_server/src/routes/computers.rs:47–73, 397–404, 965–1041`）：
   - 在 `PendingCommandWaiter` 新增 `approved_notify: Arc<tokio::sync::Notify>`；`approve_pending_command_by_device`（`L401–403`）在置 `approved = true` 后立即 `notify_one()`。
   - **Phase A（审批等待窗，仅 `requires_user_approval == true` 时进入）**：
     - 独立常量 `LOCAL_APPROVAL_TIMEOUT_SECS = 90`（支持环境变量 `FABUSHI_COMPUTER_APPROVAL_TIMEOUT_SECS` 配置，范围 `30..=300`）；
     - `tokio::select!` 同时监听 `approved_notify.notified()` 与结果 `rx`（用户拒绝会立刻经 `rx` 返回）；
     - 超时则移除等待项、通过主 WS 推送 `ComputerCommandCancelled`，返回结构化错误（`error_code: "approval_timeout"`，不再混报 `exit_code: 124`）。
   - **Phase B（命令执行窗，审批通过后或预授权命令立即开始计时）**：
     - `exec_timeout_ms = op_timeout_ms.unwrap_or(30_000).clamp(5_000, 120_000) + 15_000`（默认总执行等待 **`45s`**，最长 `135s`，取代原 `25s` 硬超时）。
2. **打通 `timeout_ms` 透传（修复 Bug #3）**：
   - `crates/gpui_telegram_agent/src/hermes/tools_agentic.rs:2375–2415`（`tool_computer_exec`）解析可选参数 `timeout_ms` 并安全裁剪至 `[1_000, 120_000]`；
   - `crates/gpui_telegram_server/src/routes/computers.rs:1565`（`agent_input_to_remote_op`）采用 `req.timeout_ms.unwrap_or(30_000).clamp(1_000, 120_000)` 取代硬编码 `15_000`。
3. **根治 Approve 点击 vs DERP 15s Claim Lease 竞态（修复 Bug #6）**：
   - 服务端 `computers_command_approve`（`routes/computers.rs:3805–3838`）：当审批请求的发起方即为目标 `device_id` 时，标记 `approved = true`、唤醒 `approved_notify`，并返回 `{ command: PendingComputerCommandDto, execute_locally: true }`，**不再重复下发 DERP 帧设置 15s `claimed_at_ms` 锁**。
   - 桌面端 `decide_pending_computer_approval`（`shell_computers_sync.rs:5006–5099`）：收到 `200 OK` 后，直接把返回的 `PendingComputerCommandDto` 交由本地 Tokio 任务执行 `execute_local_computer_op`（经 `in_flight_command_ids` 去重）并回报 `/complete`，不再绕行 `process_ready_local_computer_commands_with_token` 撞 15s 租约。
4. **修复 HTTP 降级轮询间隔**：
   - `crates/gpui_telegram_desktop/src/views/app_shell/shell_computers_sync.rs:1283–1290`：
     - 当 `!derp_healthy && !ws_connected`（双实时通道均不可用）时，降级轮询间隔设为 **`3s–5s`**（彻底消灭原 `30s > 25s` 必超时死局）；
     - 当主 WS 或 DERP 至少一条健康且 `!active_remote_ui` 时，保持 `180s` 低功耗兜底对账，依靠实时推送 + `relay_poll_wake_notify()` 实现亚秒级响应。
5. **`AlwaysAllowAuthorized` 策略防误配置**：
   - 保留 `evaluate_node_authorization`（`routes/computers.rs:1231–1239`）fail-closed 校验（绝不隐式放行未授权 Bot），但在桌面端/服务端绑定 Bot 到设备且用户选择 `AlwaysAllowAuthorized` 时，引导同步将该 `bot_id` 写入 `authorized_controllers` 并给出明确反馈。

### 5.4 桌面端审批即时置顶与原生 OS 通知

- 在 `crates/gpui_telegram_desktop/src/views/app_shell/shell_pts_updates.rs`（紧邻 `MiniAppWebMcpCommand` / `CodingHostCommand`）与 DERP 回调共同汇入 `handle_incoming_computer_command_dispatch(cmd, cx)`：
  1. 校验 `cmd.target_device_id == self.client.device_id()`；
  2. 若 `cmd.requires_user_approval && !cmd.approved`：
     - 幂等写入 `self.computers.pending_approvals` 并调用 `cx.notify()` 渲染悬浮审批卡（`render_pending_computer_approval_banner`，`shell_overlays_render.rs:3824–3985`）；
     - 立即执行 **`cx.activate(true)`** 唤起并置顶主窗口；
     - 立即投递**原生 OS 通知**（macOS 经 `NotificationsManagerMacUn` `platform/mac/notifications_manager_mac_un.rs:64, 173`，Linux/Windows 经对应系统通知适配器），标题与正文清晰标明请求 Bot、操作类型（Shell/文件/CUA）与命令摘要；
     - 唤醒 `relay_poll_wake_notify()`。
  3. 若 `!cmd.requires_user_approval || cmd.approved`：经 `in_flight_command_ids` 去重后立即在 Tokio 执行并上报结果。
- 收到 `UpdateEvent::ComputerCommandCancelled` 时立即从 `pending_approvals` 清除对应条目并 `cx.notify()`。

---

## 6. 架构合规、工程红线与验证计划（Architecture Compliance, Guardrails & Verification Plan）

### 6.1 `AGENTS.md` 架构铁律与红线核查表

| 规范条目 | 合规约束与本方案落地保证 |
|---|---|
| **单一内核铁律** | 本机 `LocalFabushi` 与云端 `UserBotEngines` 共享唯一 `crates/fabushi_harness` 内核 + `crates/bot-browser` 浏览器栈与现有 `FabushiBotHost`/`HermesEngine` 薄适配层；**零新增平行 Agent Runtime、零假浏览器/假 LLM/假 AX**。 |
| **品牌铁律** | 所有对外 UI 文案（`本机`/`云端`、`Fabushi 云端网关`）、新 API（`/api/v1/fabushi/*`）、环境变量（`FABUSHI_MAX_USER_BOT_ENGINES`、`FABUSHI_COMPUTER_APPROVAL_TIMEOUT_SECS`、`FABUSHI_ALLOW_CLOUD_CONSUMER_OAUTH`）统一以 **`Fabushi`** 命名。 |
| **红线 1 & 2（`inherited/` & 3,441 Ledger）** | 零修改 `inherited/` 194 条路径及 6 crate 依赖 / 5 `use` 引用；零删除或破坏 3,441 条 tdesktop Ledger 目标文件与导出符号。 |
| **红线 3（Gate 6.7 `CAP-01..05`）** | 保留 `acp/tasks/mcp/computer/talk` 真实包装实现与发布打包锚点，严禁 `bare_pub_use_shim`。 |
| **红线 4（`check_opencode_guardrails.py` R1–R6）** | **R1**：全仓零 `#![allow(dead_code)]`/`#![allow(unused)]`；**R2**：`opencode_core`/`fabushi_subscription` 保持 `#![forbid(unsafe_code)]`；**R3**：`server.rs` 保留带 `AuthBearer` 的 Alipay 端点与零回退，桌面保留 `shell_observers.rs`/`shell_orca.rs` 约束；**R4**：零 Telegram 运行时域名/IP；**R5**：6 文件 9 个 `pub const` 布局常量一字不改（HUD 改造位于 `session_hud.rs`）；**R6**：纯 Rust 新 crate 单文件 ≤ 800 行。 |
| **Harness 护栏（`check_fabushi_harness_guardrails.py` H1–H7）** | **H1**：`crates/fabushi_harness/src/**/*.rs`（及本次新增模块如 `desktop_computer_provider.rs`）单文件严格 ≤ 800 行；**H2**：零告警压制与零生产 `simulate_*` 开关；**H3**：零内存随机密钥退化（fail-closed）；**H4**：零硬编码假 AX/假回答；**H5**：CLI 不反向依赖 `gpui_telegram_desktop`；**H6**：`AGENTS.md` 锚点完整；**H7**：`fabushi_harness/Cargo.toml` 生产依赖完整。 |
| **红线 5 & 6** | **`TEST_INFRA.md` 与 `TEST_READY.md` 严格 append-only**（仅末尾追加本次验证记录）；**绝不修改 `crates/browser-policy/Cargo.toml`**（禁止 `{ workspace = true }`）。 |
| **安全与信任边界纪律** | 绝不向 LLM 工具暴露权限/审批/额度提权入参；`ApproveOnce` 值绑定且单次消费；出站 HTTP 统一走 `SafeHttpPolicy`/SSRF 校验；子进程超时+最小环境+进程组隔离。 |

### 6.2 分阶段文件变更映射

| 阶段 | 核心涉及文件 | 关键交付物 |
|---|---|---|
| **Phase 1** | `crates/gpui_telegram_proto/src/{bot_contracts.rs, message_contracts.rs}`<br>`crates/gpui_telegram_agent/src/fabushi_bot/mod.rs`<br>`crates/gpui_telegram_server/src/routes/{bots_miniapps.rs, messages.rs}`<br>`crates/gpui_telegram_client/src/net/{api_bots.rs, api_chats.rs, api_computers.rs}`<br>`crates/gpui_telegram_desktop/src/app/preferences.rs`<br>`crates/gpui_telegram_desktop/src/views/stage/{session_hud.rs, stage_bars.rs, stage_action_handlers.rs}`<br>`crates/gpui_telegram_desktop/src/views/conversation_stage.rs`<br>`crates/gpui_telegram_desktop/src/views/app_shell/{shell_bot_browser.rs, local_miniapp_bridge.rs, desktop_platform_im_bridge.rs, desktop_computer_provider.rs, shell_overlays_render.rs, shell_state.rs, shell_observers.rs}` | WebMCP 4 项修补、`PlatformImBridge` 38 工具对齐 + 全引擎桥接传播、`DesktopComputerCloudProvider`、`resolve_fabushi_bot_target()` 放开 + `public-runtime-bundle` 端点、`SessionHud` 本机/云端徽章 + Popover + `AppPreferences.bot_execution_modes` |
| **Phase 2** | `crates/gpui_telegram_server/src/{server.rs, harness_service.rs}`<br>`crates/gpui_telegram_server/src/routes/{hermes.rs, bot_media_ingress.rs, bots_miniapps.rs, magpie_api.rs, integrations_api/*, community/bot_dispatch.rs}`<br>`crates/gpui_telegram_agent/src/{fabushi_bot/mod.rs, hermes/mod.rs, hermes/tools_terminal.rs, hermes/user_providers.rs}`<br>`crates/gpui_telegram_desktop/src/app/preferences.rs`<br>`crates/gpui_telegram_desktop/src/views/settings/sections/settings_ai_providers.rs`<br>`crates/gpui_telegram_desktop/src/views/app_shell/{local_subscription_bridge.rs, shell_magpie_sync.rs, provider_reauth.rs}` | 根治 `server.rs` CWD 泄漏、`fabushi_agents/users/<uid>/<agent_id>/` 隔离 + LRU `user_bot_engines` + 单 Owner 非破坏性迁移、Honcho 键修复、封堵 4 处 OAuth 上云缺口、`allow_cloud_oauth_sync` + `CloudHostingCredentialMode` Settings UI 与托管网关衔接 |
| **Phase 3** | `crates/gpui_telegram_proto/src/sync/events.rs`<br>`crates/gpui_telegram_server/src/{server.rs, ws/gateway_hub.rs, routes/computers.rs}`<br>`crates/gpui_telegram_agent/src/hermes/tools_agentic.rs`<br>`crates/gpui_telegram_client/src/net/{tailnet.rs, api_computers.rs}`<br>`crates/gpui_telegram_desktop/src/views/app_shell/{shell_pts_updates.rs, shell_computers_sync.rs}` | `GatewayHub` `device_id` 定向推送、`UpdateEvent::ComputerCommandDispatched`/`Cancelled`、DERP 保留未审批帧、`in_flight_command_ids` At-Most-Once 去重、两阶段超时（90s 审批 + 45s+ 执行）、`timeout_ms` 透传、Approve 无 Lease 竞态直执、3–5s 断连兜底轮询、`cx.activate(true)` + 原生 OS 通知 |

### 6.3 自动化验收矩阵与交付门禁

#### 关键测试验证项
1. **Phase 1 验证**：
   - 路由单测：`@fabushi_bot`、已发布伴生 Bot、自有 Bot、官方 `777_000` 均命中 `LocalFabushiBotTarget`；`@BotFather (777_001)`、`@CreatorStudioBot (777_020)`、`is_standard_bot`、`coding_agent.is_some()` 以及设置为 `CloudOnly` 的 Bot 严格返回 `None`。
   - 公开运行包安全单测：`GET /api/v1/fabushi-bots/{bot_id}/public-runtime-bundle` 仅返回公开人设/公开技能/调用者本人 `cloud_kv`，验证绝对不含 owner 私有记忆、私有技能、API Key 或其他用户 KV。
   - WebMCP 与桥接测试：PiP 接管完成/关闭 100% 释放 `local_takeover_waiters`；`wait_if_user_taking_over` 在接管期间阻塞工具调用并在结束后恢复；`invoke_miniapp_action` 与 19 个新增 IM/Creations 工具通过 mock HTTP 验证；`DesktopComputerCloudProvider` 命中本机 `device_id` 短路直执、远端节点透传 HTTP；动态创建的 per-bot 引擎热更新 `PlatformImBridge` 生效。
   - UI 状态栏单测：`SessionHudState` 正确映射 `本机`/`云端` 与对应工作区路径，`AppPreferences::update_file_in_dir` 原子持久化并回读 `bot_execution_modes`。
2. **Phase 2 验证**：
   - CWD 零污染测试：服务端启动并执行 `@fabushi_ai_bot` 文件写入与 `bot_media_ingress` 附件上传后，校验进程 `current_dir()` 下无任何新增文件或 `attachments/` 目录。
   - 跨用户严格隔离测试：User A 与 User B 并发调用同一共享 Bot（`777_000` 与公开伴生 Bot）写入文件、记录记忆、上传附件与运行 `session_search`，断言双方目录、SQLite、`MEMORY.md` 100% 隔离不可见；LRU 驱逐重建后各自数据完整保留。
   - 迁移与红线测试：单 Owner 私有 Bot 首次访问幂等复制旧数据且不删除源目录；`777_000` 遗留数据严禁迁移至任何用户目录；Honcho 写入与读取键一致命中。
   - OAuth 边界对抗测试：`allow_cloud_oauth_sync = false`（默认）时，桌面点击连接 Codex/Claude 走纯本机流程不触达 `/api/v1/integrations/*/connect/oauth`；服务端拒绝 `ApiMode::CodexResponses` 与 `chatgpt.com/backend-api/codex` 写入；多租户加载自动过滤历史 `synced_codex_oauths`；`PlatformGateway` 模式下云端 Bot 正常经计费托管网关完成回复。
3. **Phase 3 验证**：
   - 双通道推送与去重测试：同时触发 Gateway WS + DERP + HTTP 轮询投递同一 `command_id`，断言 `execute_local_computer_op` 严格执行 **1 次**（At-Most-Once）。
   - 两阶段超时与竞态测试：模拟 `AskEveryTime` 命令在 t=50s（> 原 25s）获批后执行 10s 命令，断言成功返回（不误报 `124`）；模拟 90s 无响应返回 `approval_timeout` 并向桌面推送 `ComputerCommandCancelled`；验证 Approve 点击后直接本机执行不受 DERP 15s claim lease 阻塞；验证双通道断连时轮询间隔在 `3s–5s` 区间。
   - 桌面提示测试：收到 `ComputerCommandDispatched`（未审批）时验证写入 `pending_approvals`、触发窗口置顶回调与 OS 通知投递；收到 `ComputerCommandCancelled` 时卡片立即清除。

#### 交付前必跑仓级门禁（全部 PASS 方可合入）
1. 单 `target/` 串行编译与定向测试（推荐 `CARGO_BUILD_JOBS=4`，测试后执行 `python3 scripts/clean_build_garbage.py`）；
2. 三大仓库门禁全绿：
   ```bash
   python3 scripts/check_opencode_guardrails.py
   python3 scripts/check_fabushi_harness_guardrails.py
   python3 scripts/verify_ledger_closure.py --ci-without-upstream --skip-cargo
   ```
3. 按 append-only 原则在 [`TEST_INFRA.md`](../TEST_INFRA.md) 与 [`TEST_READY.md`](../TEST_READY.md) 文末追加本里程碑测试证据与就绪声明。
