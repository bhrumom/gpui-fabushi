# PRD：Fabushi Chrome MV3 浏览器扩展重构、端云双通道联动与 Marketplace 插件演进方案

- **文档日期**：2026-12-06
- **覆盖仓库**：
  - 主仓：`/home/antigravity/bhrumom/gpui-fabushi`（`bot-browser` / `browser-policy` / `fabushi_harness` / `gpui_telegram_agent` / `gpui_telegram_server` / `gpui_telegram_desktop`）
  - 扩展仓：`/home/antigravity/fabushi-extension/fabushi-Extension`（`browser-extension/` v0.2.0 → **v1.0.0** + `crates/gpui_telegram_ext_wasm/`）
- **协议基线**：`fabushi-client-browser-v1`、`approval-sync-v1`
- **文档状态**：已完成实现、跨平面安全复审、全量自动化验证与 v1.0.0 确定性打包交付（详见第 8 章实测实录）
- **架构纪律**：严格遵循仓库根目录 `AGENTS.md` 单一 `Fabushi Harness` 内核、纯 `Fabushi` 对外品牌、6 条不可触碰工程红线与 `<= 800` 行/文件棘轮

---

## 1. 执行摘要与对标分析（vs `nightly-labs/openbot`）

### 1.1 背景与动机

Fabushi 在 `2026-12-04` 已完成统一 Agent Harness 融合（`crates/fabushi_harness` 单一内核）与双层浏览器子代理框架（`crates/bot-browser` + `crates/browser-policy` + `gpui_telegram_agent::hermes::browser_subagent`）。然而现有 Chrome MV3 扩展仓（`fabushi-Extension` v0.2.0）仍停留在历史阶段，存在五大结构性短板：

1. **违反单一内核架构纪律**：扩展内置了独立多轮 LLM 代理循环 `ext_bot_runner.ts` 以及完整复刻桌面端四栏界面的 `workspace.html` / `HermesStudio.tsx`，与桌面 `FabushiLocalHarness` 及服务端 `/api/v1/fabushi/*` 形成第二套割裂运行时。
2. **过度权限与检测暴露面**：`manifest.json` 申请了 `host_permissions: ["<all_urls>"]`、`content_scripts: ["<all_urls>"]` 全局注入与 `cookies` 权限，且开放了高危远程 `browser_evaluate` 与 `browser_manage_cookies` 工具，违背最小权限原则且易触发站点反自动化检测。
3. **传输鉴权与跨端同步缺口**：旧版 WebSocket 桥接在 URL Query 中携带明文令牌（`?token=<jwt>` / `?token=<pairing_token>`），易在代理日志、进程参数或浏览器历史中泄露；同时缺乏无密码防钓鱼配对（Number-Matching Sign-In）、双向审批同步（`approval-sync-v1`）以及多用户群聊隔离（`only_requester`）。
4. **桌面与内置 CEF 引擎割裂**：`gpui_telegram_agent` 尚未将用户共享的 Chrome 标签页作为一等 `BrowserSessionBackend`（`BrowserBackendKind::ChromeExtension`）纳入 `BrowserSessionRegistry` 与 `HostFactsCollector`（`BrowserHostFacts`）统一治理体系。
5. **品牌残留与插件生态待升级**：扩展 UI 与 `manifest.json` 仍混用 `GPUI Telegram`、`Hermes`、`OpenBot` 等历史代号；`fabushi_harness::marketplace` 尚未对齐插件包版本校验、条件缓存 `ETag`、`pinned_skills` 与安全预览深链 `fabushi://plugins/<slug>`。

### 1.2 核心设计目标

本次升级通过**“瘦身 MV3 三界面 + 统一 `fabushi-client-browser-v1` 协议 + 双引擎安全融合 + 零密码防枚举配对 + 单目录插件演进”**，实现：
- **对标并吸收 `nightly-labs/openbot` 最佳实践**：极简 SidePanel + Offscreen 单连接拓扑、零 `<all_urls>`、无 `Runtime.enable` 隔离世界 CDP 1.3、PKCE S256 + 3 选 1 数字匹配登录（Number-Matching Sign-In）、`only_requester` 群聊个人标签页隔离、以及插件目录分发契约。
- **全面超越 `openbot` 的 Fabushi 独有护城河**：
  1. **本地直连优先 + 云端中继容灾**：桌面端 `127.0.0.1` Loopback WS + Chrome Native Messaging（`com.fabushi.extension_host`）首选低延迟本地直连，无须登录云端即可联动；离线或跨设备时无缝故障转移至 Server Relay。
  2. **零 Query Token + 常量时间 HMAC-SHA256 挑战握手**：彻底消灭 URL 令牌泄露。
  3. **Rust→WASM 本地提示词注入与敏感信息扫描**：复用 `gpui_telegram_ext_wasm` 在扩展侧即时检测间接提示词注入，并将结构化 `ExtResultFacts` 注入宿主不可伪造的 `[BROWSER_HOST_FACTS]`。
  4. **值绑定一次性原子审批账本（`ApprovalLedger`）与 5+1 分类门控**：高敏操作永远禁止 `always` 永久放行，桌面与扩展双向实时消卡。
  5. **内置 CEF 156 E2EE 零知识 Vault vs Chrome 零填密硬边界**：明晰安全信任边界，绝不向 Chrome 扩展暴露任何用户密码或 Vault 密钥。

### 1.3 对标矩阵：Fabushi v0.2.0 vs `nightly-labs/openbot` vs Fabushi v1.0.0

| 对比维度 | Fabushi Extension v0.2.0（旧基线） | `nightly-labs/openbot` 参考范式 | **Fabushi v1.0.0（本次目标架构）** |
|---|---|---|---|
| **MV3 界面与运行时** | 4 页面（含重型 `workspace.html`）+ 独立 `ext_bot_runner.ts` LLM 循环 | 极简 `sidepanel` + `offscreen` + `background`，无扩展侧 LLM 循环 | **3 精简面**（`sidepanel.html` / `offscreen.html` / `background.ts`），彻底移除 `ext_bot_runner.ts` 与 `workspace.html`，全部收口至 `Fabushi Harness` |
| **Manifest 权限边界** | `<all_urls>` host_permissions + 全局 `content_scripts` + `cookies` | 零 `<all_urls>`，按需 `debugger` + `sidePanel` + `offscreen` | **零 `<all_urls>`**，限定 `127.0.0.1/*` / `localhost/*` / `api.fabushi.ai/*`，移除全局 `content_scripts` 与 `cookies`，新增 `nativeMessaging` |
| **页面操控引擎** | 全局 `dom_agent.ts` + 24 工具（含 `browser_evaluate` / `browser_manage_cookies`） | 按需 CDP 1.3 Isolated World（禁 `Runtime.enable`）+ 12 原子命令 | **Isolated World CDP 1.3**（禁 `Runtime.enable`，支持跨进程 `iframe`、Shadow-DOM 视觉遮罩、React `_valueTracker` 安全输入、30s 空闲自动 detach）+ **严格 12 安全原子命令**（移除 `eval_js` / `cookies`） |
| **传输通道与容灾** | 独立双连 JSON-RPC 2.0，URL Query 传 `?token=` | 单一云端中继 WS | **双通道单连接（本地优先 + 云端容灾）**：A. Native Messaging 发现 + `ws://127.0.0.1:<port>/v1/fabushi/ext`（HMAC-SHA256）；B. `wss://<server>/api/v1/fabushi/browser/bridge`（首帧 Bearer）；**全链路零 Query Token** |
| **登录配对安全** | 手动粘贴 JWT / 配对码 | PKCE S256 + 3 选 1 Number-Matching + 防枚举隐藏请求 + 限流 | **完整对齐 PKCE S256 + 3 选 1 Number-Matching**（SHA-256 `poll_token`、隐藏请求防枚举、单错即 `blocked`、四维限流）+ **额外支持免云登录 Local Desktop Only 模式** |
| **审批模型与跨端联动** | 默认 `always_allow_authorized` + `sessionApprovedBots` 宽松会话放行 | 站点确认 + 敏感操作拦截 | 默认 **`ask_on_new_site`**；**5+1 分类审批**（`site` vs 禁 `always` 的 `password`/`payment`/`sign_in`/`download`/`prompt_injection`）+ 值绑定 `args_hash` 原子 `ApprovalLedger` + `approval-sync-v1` 双向实时消卡 |
| **凭据与浏览器双引擎** | 仅 Chrome 桥接，与内置 CEF 割裂 | 仅 Chrome 扩展，不自动填密 | **双引擎统一抽象**：`ExtensionBridgeBackend` 实现 `BrowserSessionBackend`（`BrowserBackendKind::ChromeExtension`）与内置 CEF 156 共存；**Chrome 标签页硬拒绝填密/Vault 导出**，仅内置 CEF 支持本地 E2EE `CredentialVault` |
| **多用户群聊隔离** | 无多请求者隔离 | `only_requester` 隔离 | `ExtensionHub::only_requester(&[String])` 强制多请求者群聊隐藏全部个人 Chrome 标签页 + `chrome:<member_hash8>:<device_hash6>:<tab_id>` 命名空间隔离 |
| **事实校验与抗注入** | WASM 扫描仅返回前端告警 | 基础文本返回 | **双通道不可信防线**：扩展侧 Rust→WASM 实时扫描 + 每帧上报 `ExtResultFacts` 写入宿主权威 `[BROWSER_HOST_FACTS]` + 主 Agent 侧动态 nonce 围栏封装 |
| **Marketplace 插件目录** | 静态嵌入式 266 应用目录（缺 ETag / schema 护栏 / 安全深链） | `plugin-distribution.md`（版本校验、ETag、`pinned_skills`、预览深链） | **单目录零重复演进** `fabushi_harness::marketplace`：保留 9 Connectors / 257 Plugins / 29 Agents / 40 Skills 兼容，新增 `schema_version` fail-closed 校验、`catalog_etag`、`pinned_skills`、`fabushi://plugins/<slug>` 仅预览深链 |

---

## 2. 系统总体架构与组件拓扑

### 2.1 四平面双仓库统一融合架构

```mermaid
flowchart TD
    subgraph ChromeExt["Chrome MV3 Extension v1.0.0 (fabushi-Extension/browser-extension)"]
        SidePanel["sidepanel.html (主交互面板 / Number-Matching 登录 / 审批卡 / 设置)"]
        Offscreen["offscreen.html (侧栏关闭且开启共享时的唯一 WS 保活宿主)"]
        BgSW["background.ts (MV3 Service Worker 调度 / 5+1 审批引擎 / 下载守卫 / Alt+Shift+S)"]
        CdpExec["client_browser_executor.ts (按需 CDP 1.3 Isolated World / 跨进程 iframe / Shadow-DOM 遮罩 / 30s detach)"]
        WasmCore["gpui_telegram_ext_wasm (Rust->WASM 间接提示词注入扫描与 Markdown 提取)"]
        Transport["bridge_transport.ts (双通道 fabushi-client-browser-v1 客户端)"]
    end

    subgraph Channels["双通道零 Query Token 传输层"]
        ChanA["Channel A 首选: Native Messaging (com.fabushi.extension_host) + ws://127.0.0.1:port/v1/fabushi/ext (HMAC-SHA256)"]
        ChanB["Channel B 容灾: wss://server/api/v1/fabushi/browser/bridge (首帧 Bearer JWT) + /api/v1/fabushi/extension-sign-in/*"]
    end

    subgraph Desktop["gpui_telegram_desktop (本地唯一 FabushiLocalHarness)"]
        ShellExt["shell_extension_bridge.rs (DesktopExtensionSnapshot / approval-sync-v1 / 轮换密钥 / 急停)"]
        SettingsUI["settings_browser.rs (Chrome Extension 分组卡 + 3选1 Number-Matching 审批卡)"]
        LoopbackSrv["ExtensionLoopbackServer (127.0.0.1 + ~/.fabushi/extension_bridge.json 0600 + Origin 校验)"]
        ApprovalLedger["fabushi_harness::security::ApprovalLedger (值绑定 args_hash 一次性原子消费)"]
        CefEngine["Built-in CEF 156 Sidecar + 本地 E2EE CredentialVault (零凭据外泄)"]
    end

    subgraph Server["gpui_telegram_server (AppState.extension_hub)"]
        SignInRoutes["routes/extension_sign_in.rs (PKCE S256 / 3选1防枚举 / 限流 / SQLite)"]
        BridgeRoutes["routes/extension_bridge.rs (WS Relay <=2MiB / status / exec / emergency-stop)"]
    end

    subgraph Core["Layer 0 & Layer 1 共享内核 (gpui-fabushi)"]
        ExtHub["bot-browser::ExtensionHub (75s TTL / 120s RPC / only_requester / namespaced chrome:tab)"]
        ExtBackend["bot-browser::ExtensionBridgeBackend (BrowserSessionBackend / ChromeExtension)"]
        HostFacts["bot-browser::HostFactsCollector (不可伪造 [BROWSER_HOST_FACTS])"]
        Policy["browser-policy (SSRF network / OriginPolicyConfig / download / 零 workspace=true)"]
        Subagent["gpui_telegram_agent (BrowserSessionRegistry + BrowserSubagentManager 双引擎路由)"]
        Marketplace["fabushi_harness::marketplace (schema_version / catalog_etag / pinned_skills / fabushi://plugins/)"]
    end

    SidePanel <-->|"仅单连接: 打开即销毁 Offscreen"| BgSW
    Offscreen <-->|"侧栏关闭且共享开启时保活"| BgSW
    BgSW --> CdpExec
    CdpExec --> WasmCore
    BgSW --> Transport

    Transport -->|"首选本地直连"| ChanA
    Transport -.->|"本地不可达时故障转移"| ChanB

    ChanA <--> LoopbackSrv
    ChanB <--> BridgeRoutes
    SidePanel -.->|"Number-Matching 登录"| SignInRoutes

    LoopbackSrv --> ExtHub
    BridgeRoutes --> ExtHub
    ShellExt --> LoopbackSrv
    ShellExt <--> ApprovalLedger
    ShellExt <--> SettingsUI
    SettingsUI -.->|"拉取与应答 3选1 请求"| SignInRoutes

    Subagent -->|"chrome:hash:hash:tab"| ExtBackend
    Subagent -->|"cef:tab"| CefEngine
    ExtBackend --> Policy
    ExtBackend --> ExtHub
    ExtBackend -->|"ExtResultFacts"| HostFacts
    Subagent -->|"动态 nonce 围栏 + HostFacts"| ShellExt
    ShellExt --> Marketplace
```

### 2.2 三界面精简 MV3 单连接生命周期（SidePanel ↔ Offscreen 互斥状态机）

为杜绝 MV3 Service Worker 30 秒休眠导致的 WebSocket 断连，同时彻底消除“多界面并发建连导致 Presence 抖动与 RPC 重复派发”的竞态，扩展严格执行**全局单传输连接不变量**：

1. **Toolbar 图标直开侧边栏**：`manifest.json` 移除 `action.default_popup`，Service Worker 启动时调用 `chrome.sidePanel.setPanelBehavior({ openPanelOnActionClick: true })`，点击工具栏图标或按下 `Ctrl/Cmd+Shift+Y` 直接唤起 `sidepanel.html`。
2. **SidePanel 优先托管**：每当 `sidepanel.html` 打开并向 `background.ts` 建立长连接端口时，`background.ts` **立即关闭**任何已存在的 `offscreen.html` 文档，由当前活动路径接管唯一一条 WebSocket 连接，保证同一时刻扩展仅存在 **1 条**活动桥接会话。
3. **Offscreen 条件保活**：仅当用户开启了 **Share Browser Tabs** 总开关且 `sidepanel.html` 关闭时，`background.ts` 通过 `chrome.offscreen.createDocument`（使用合法 MV3 `reasons`）拉起 `offscreen.html` 维持 WebSocket 心跳与指令监听；一旦用户关闭 Tab Sharing 或重新打开 SidePanel，立即销毁 Offscreen 文档释放资源。
4. **零独立代理循环**：彻底删除历史 `ext_bot_runner.ts`、`workspace.html`、`workspace_main.tsx` 与 `HermesStudio.tsx`，所有对话与工具决策统一由 Desktop `FabushiLocalHarness` 或 Server `/api/v1/fabushi/*` 驱动。

### 2.3 核心交互时序（握手、执行、双向审批与登录配对）

#### 2.3.1 双通道零 Query Token 握手、指令执行与 `approval-sync-v1` 双向消卡

```mermaid
sequenceDiagram
    participant Ext as Chrome Extension (bridge_transport)
    participant NM as Native Messaging / 0600 Discovery
    participant Host as Desktop Loopback / Server Relay
    participant Hub as bot-browser::ExtensionHub
    participant Agent as BrowserSubagentManager
    participant DeskUI as Desktop AppShell & ApprovalLedger

    Ext->>NM: sendNativeMessage("com.fabushi.extension_host") 或读取本地配置
    NM-->>Ext: { port, ws_url, host_id, session_secret }
    Ext->>Host: WS Upgrade ws://127.0.0.1:port/v1/fabushi/ext (无 ?token=, 附 Origin: chrome-extension://<id>)
    Host->>Host: 严格校验 Origin 头拒绝网页/DNS 重绑定
    Host-->>Ext: auth_challenge { nonce, protocol_version: 1, host_id }
    Ext->>Ext: Web Crypto HMAC-SHA256(session_secret, "{nonce}:{extension_id}:{device_id}")
    Ext->>Host: auth_hello { extension_id, device_id, auth: { kind: "hmac_sha256", mac } }
    Host->>Host: 常量时间校验 MAC (Server Relay 路径校验 Bearer JWT)
    Host->>Hub: register_session(member_id, device_id, extension_id)
    Host-->>Ext: auth_ok { session_id, heartbeat_ms: 25000, presence_ttl_ms: 75000 }
    Ext->>Host: presence { share_enabled: true, tabs: [sanitize_presence_url(...)], active_tab_id: 42, timestamp_ms }

    Agent->>Hub: ExtensionBridgeBackend::click(chrome:m8:d6:42, Ref("e7"))
    Hub->>Hub: 校验 browser_policy (SSRF/Origin) + only_requester 单请求者约束
    Hub->>Ext: command { request_id, command: { op: "click", tab_id: 42, target: { kind: "ref", ref: "e7" } } }
    Ext->>Ext: 命中敏感操作 (例如 payment / sign_in) -> 生成 args_hash 并挂起
    Ext-->>DeskUI: approval_requested { approval_id, kind: "payment", origin, host, args_hash, created_at_ms }
    Note over Ext,DeskUI: SidePanel 与 Desktop 同时展示高敏审批卡片 (禁 Always 选项)
    DeskUI->>DeskUI: 用户点击 [批准一次] -> ApprovalLedger 原子登记 single_use(args_hash)
    DeskUI->>Ext: approval_resolved { approval_id, decision: "once", args_hash, resolved_at_ms }
    Note over Ext: SidePanel 收到 approval_resolved 立即自动消卡
    Ext->>Ext: Isolated World CDP 1.3 执行点击 + WASM 注入扫描
    Ext->>Hub: result { request_id, ok: true, facts: ExtResultFacts { true_origin, sanitized_url, ... } }
    Hub->>Agent: 写入 HostFactsCollector ([BROWSER_HOST_FACTS]) + 动态 nonce 围栏封装文本
```

#### 2.3.2 PKCE S256 + 3 选 1 Number-Matching 防枚举登录配对

```mermaid
sequenceDiagram
    participant Ext as Extension SidePanel
    participant Srv as Server (/api/v1/fabushi/extension-sign-in/*)
    participant DB as Server SQLite (requests & snoozes)
    participant Desk as Desktop Settings > Browser (AuthBearer)

    Ext->>Ext: 生成高熵 code_verifier 与 client_challenge = BASE64URL_NOPAD(SHA256(code_verifier))
    Ext->>Srv: POST /start { email, extension_id, client_challenge, platform }
    Srv->>Srv: 检查限流 (IP 10/15m, email 5/15m, account 10/hr)
    alt 用户不存在 / 已 Snooze / 超出 10/hr 展示配额
        Srv->>DB: 写入隐藏请求 (user_id = NULL, poll_token_sha256, number=10..99, ttl=5m)
    else 正常用户
        Srv->>DB: 失效旧 pending 请求 + 写入新请求 (user_id, poll_token_sha256, number, ttl=5m)
    end
    Srv-->>Ext: 恒定形态 { poll_token, number, expires_at, poll_interval_ms: 2000 }
    Note over Ext: 界面大字显示 2 位数 number，按 2s 轮询 POST /poll

    Desk->>Srv: GET /requests (AuthBearer)
    Srv-->>Desk: { requests: [{ id, choices: [3个去重洗牌数字], platform, expires_at }], snoozed_until }
    alt 用户点击正确数字
        Desk->>Srv: POST /requests/{id}/answer { number }
        Srv->>DB: 标记 approved + 生成一次性 code (可领取 TTL 2m)
        Ext->>Srv: POST /poll { poll_token }
        Srv-->>Ext: { status: "approved", code } (原子消费 code 领取位)
        Ext->>Srv: POST /exchange { code, code_verifier, extension_id }
        Srv->>Srv: 校验 PKCE S256 + extension_id 并原子销毁 code
        Srv-->>Ext: 签发标准 Fabushi 会话令牌
    else 用户点击错误数字
        Desk->>Srv: POST /requests/{id}/answer { number }
        Srv->>DB: 立即标记 blocked (禁止重试)
        Ext->>Srv: POST /poll { poll_token }
        Srv-->>Ext: { status: "blocked" }
    end
```

---

## 3. `fabushi-client-browser-v1` 线协议规范

### 3.1 传输端点、帧上限与零 Query Token 约束

| 通道 | 端点地址 | 认证机制 | 最大单帧大小 | 适用场景 |
|---|---|---|---|---|
| **Channel A（首选）** | `ws://127.0.0.1:<port>/v1/fabushi/ext` | 首帧 `auth_hello`：`HMAC-SHA256(session_secret, "{nonce}:{extension_id}:{device_id}")` | `2 MiB` | 同机联动 Fabushi Desktop 本地 Harness（含免云账号 Local Desktop Only 模式） |
| **Channel B（容灾）** | `wss://<server>/api/v1/fabushi/browser/bridge` | 首帧 `auth_hello`：`Bearer { token }`（复用服务端 `AuthBearer` JWT 验签） | `2 MiB` | Desktop 离线或跨主机远程中继场景 |

**硬性安全约束**：
- **严禁 Query-String Token**：两条通道的 URL 均**绝对禁止**携带 `?token=`、`?secret=` 或 `?pairing_token=`；若检测到非法查询令牌，客户端拒绝发送、服务端拒绝升级或立即断开。
- **HTTP Upgrade `Origin` 校验**：服务端/本地 Loopback 在升级 WebSocket 前必须校验 `Origin` 请求头，仅放行 `chrome-extension://<extension_id>`（以及显式测试模式下的受控环回来源），阻断任意恶意网页发起的跨站 WebSocket 劫持（CSWSH）与 DNS 重绑定攻击。
- **心跳与超时契约**：
  - `heartbeat_ms`: `25_000` ms（客户端附加随机抖动发送 `ping`，服务端回复 `pong`）。
  - `presence_ttl_ms`: `75_000` ms（超过 75 秒未收到心跳或 Presence 刷新即自动摘除过期设备会话）。
  - `rpc_timeout_ms`: 默认 `120_000` ms（待处理 RPC 映射采用有界 oneshot 通道，超时自动回收）。
  - `cdp_idle_detach_ms`: `30_000` ms（扩展侧 30 秒无指令时移除视觉遮罩并调用 `chrome.debugger.detach`）。
  - 断线重连采用有界指数退避（带随机抖动），避免风暴。

### 3.2 `ExtWireFrame` 全量帧定义（Rust / TypeScript 1:1 对齐）

所有线协议消息均采用 UTF-8 JSON 对象，顶层使用 `#[serde(tag = "type", rename_all = "snake_case")]` 判别标签，共 13 种标准帧（已在跨平面测试中验证 `WIRE_PARITY_OK`）：

| `type` 标签 | 方向 | 关键字段与语义 |
|---|---|---|
| `auth_challenge` | Host → Ext | `nonce: string`, `protocol_version: 1`, `host_id: string`；WebSocket 建连后宿主立即下发的第一帧 |
| `auth_hello` | Ext → Host | `extension_id`, `extension_version`, `device_id`, `protocol_version: 1`, `capabilities: string[]`, `client_kind: "extension"`, `auth: { kind: "hmac_sha256", mac } \| { kind: "bearer", token }` |
| `auth_ok` | Host → Ext | `session_id`, `host_capabilities: string[]`, `heartbeat_ms: 25000`, `presence_ttl_ms: 75000` |
| `auth_error` | Host → Ext | `code`, `message`；认证失败或协议版本不兼容后立即关闭连接 |
| `presence` | Ext → Host | `share_enabled: bool`, `tabs: ExtTabPresence[]`, `active_tab_id?: number`, `timestamp_ms: u64`（所有 URL 必经 `sanitize_presence_url` 净化） |
| `command` | Host → Ext | `request_id: string`, `command: ExtBrowserCommand`（内部携带 `op` 与目标 `tab_id`）, `timeout_ms?: number`, `requester_id?: string`, `task_id?: string` |
| `result` | Ext → Host | `request_id: string`, `ok: bool`, `data?: object`, `error_code?: string`, `error_message?: string`, `facts: ExtResultFacts` |
| `approval_requested` | Bidirectional | `approval_id`, `kind`（`site`\|`password`\|`payment`\|`sign_in`\|`download`\|`prompt_injection`）, `origin`, `host`, `tab_id?: number`, `summary`, `args_hash`（`SHA256("{kind}\x1f{canonical_origin}\x1f{command_json}")`）, `request_id?: string`, `created_at_ms: u64`, `expires_at_ms?: u64` |
| `approval_resolved` | Bidirectional | `approval_id`, `decision`（`once`\|`always`\|`deny`）, `args_hash?: string`, `resolved_by?: string`, `note?: string`, `resolved_at_ms: u64` |
| `policy_sync` | Bidirectional | `default_policy: "ask_on_new_site" \| "ask_every_time" \| "allow_read_only" \| "disabled" \| "deny_unknown"`, `allowed_origins: string[]`, `blocked_origins: string[]`, `share_enabled?: bool`, `revision: u64`（远端 `policy_sync` 绝不可解除本地紧急急停） |
| `emergency_stop` | Bidirectional | `reason: string`, `initiated_by?: string`, `timestamp_ms: u64`（触发后宿主 fail-close 写入 `default_policy = "disabled"`、`share_enabled = Some(false)` 并递增 `revision`，重连扩展立即收到封停态） |
| `ping` | Bidirectional | `timestamp_ms: u64` |
| `pong` | Bidirectional | `timestamp_ms: u64` |

#### 关键帧 JSON 示例

```json
// 1. Host -> Ext: 首帧挑战
{
  "type": "auth_challenge",
  "nonce": "f9a3e2c1b4d8091726354a8c9e01f2b3",
  "protocol_version": 1,
  "host_id": "fabushi-desktop-8c4f1a2b"
}

// 2. Ext -> Host: 本地通道 HMAC-SHA256 应答 (mac = hex(HMAC_SHA256(secret, "{nonce}:{extension_id}:{device_id}")))
{
  "type": "auth_hello",
  "extension_id": "fabushilocalextaaaaaaaaaaaaaaaaa",
  "extension_version": "1.0.0",
  "device_id": "chrome-macbook-01",
  "protocol_version": 1,
  "capabilities": ["atomic_commands_v1", "cdp_isolated_world", "approval_sync_v1", "wasm_injection_scan"],
  "client_kind": "extension",
  "auth": {
    "kind": "hmac_sha256",
    "mac": "3d8c4b2f..."
  }
}

// 3. Ext -> Host: 带宿主权威事实的命令结果
{
  "type": "result",
  "request_id": "req_01J...",
  "ok": true,
  "data": {
    "revision": 4,
    "snapshot": "[e1] button \"Submit Order\" ..."
  },
  "facts": {
    "true_origin": "https://shop.example.com",
    "sanitized_url": "https://shop.example.com/checkout",
    "title": "Checkout - Example Shop",
    "dialog_blocked": null,
    "user_denied": null,
    "downloads": [],
    "injection_detected": null
  }
}
```

### 3.3 12 项安全原子命令（`ExtBrowserCommand`）与定位器（`ExtTarget`）

协议严格收敛为 **12 项结构化原子操作**（`#[serde(tag = "op", rename_all = "snake_case")]`），彻底移除远程 `eval_js` / `browser_evaluate` 与 `cookies` / `browser_manage_cookies`：

| # | 命令变体（`ExtBrowserCommand` / `op`） | 参数结构 | 安全前置与执行语义 |
|---|---|---|---|
| 1 | `ListTabs`（`list_tabs`） | `{}` | 返回当前共享的净化标签页列表（受 `only_requester` 隔离约束） |
| 2 | `Health`（`health`） | `{}` | 返回扩展版本、WASM 就绪态、CDP 附着数与当前通道健康状态 |
| 3 | `Open`（`open`） | `{ url: String }` | 派发前宿主先跑 `browser_policy` SSRF/Origin 校验；新标签自动归入 `"Fabushi"` TabGroup |
| 4 | `Navigate`（`navigate`） | `{ tab_id, url?: String, direction?: NavDirection }` | `NavDirection = back \| forward \| reload`；含 URL 时派发前校验 SSRF/Origin，落点复核 `true_origin` |
| 5 | `Snapshot`（`snapshot`） | `{ tab_id }` | 隔离世界生成 `[e1..eN]` WeakRef 映射与递增 `revision`（同时携带 `width`/`height`/`device_pixel_ratio` 矩形坐标）；自动脱敏密码/支付卡字段并跑 WASM 注入扫描 |
| 6 | `Screenshot`（`screenshot`） | `{ tab_id, full_page: bool }` | 截屏前自动隐藏 `<fabushi-agent-overlay>`，完成后恢复 |
| 7 | `Click`（`click`） | `{ tab_id, target: ExtTarget }` | 跨进程 iframe 坐标累加；点击前展示平滑光标与波纹；触发支付/登录/下载时转入 5+1 审批 |
| 8 | `Type`（`type`） | `{ tab_id, target: ExtTarget, text: String, submit: bool }` | React `_valueTracker` 兼容输入；若目标为密码/敏感字段则硬拒绝自动填密或要求显式人工接管 |
| 9 | `Press`（`press`） | `{ tab_id, key: String }` | 通过 CDP `Input.dispatchKeyEvent` 派发结构化按键 |
| 10 | `Scroll`（`scroll`） | `{ tab_id, delta_x: f64, delta_y: f64 }` | 通过 CDP 派发滚轮事件并等待轻量布局稳定 |
| 11 | `WaitFor`（`wait_for`） | `{ tab_id, text?: String, ms?: u64 }` | 等待页面出现指定文本或有界毫秒延时，结合 `Network.enable`（不读响应体）与 `Page.domContentEventFired` |
| 12 | `CloseTab`（`close_tab`） | `{ tab_id }` | 先释放 CDP 附着与覆盖层，再关闭受控标签页 |

**统一元素定位器 `ExtTarget`（`#[serde(tag = "kind", rename_all = "snake_case")]`）**：
- `{"kind": "ref", "ref": "e1"}`（基于隔离世界 `WeakRef` 映射表的 `[e1..eN]`，最推荐）
- `{"kind": "css", "css": "..."}`
- `{"kind": "text", "text": "..."}`
- `{"kind": "point", "x": 0.0, "y": 0.0}`

### 3.4 Presence URL 净化、命名空间 Tab ID 与 `ExtResultFacts` → `BrowserHostFacts`

1. **`sanitize_presence_url(raw: &str) -> Option<String>`**：
   - 仅放行 `http:` 与 `https:` 协议（直接丢弃 `chrome://`、`chrome-extension://`、`devtools://`、`file://`、`data:`、`javascript:`、`about:` 等敏感或受限 scheme）；
   - 强制剥离 `username`、`password`、`query`（含 OAuth `code`/`token`/`sig`）与 `fragment`（`#access_token=...`）；
   - 长度严格截断/拒绝超限（`<= 8192` 字节）。
2. **命名空间标签页标识**：
   - `ExtensionHub` 将扩展内局部整数 `tab_id` 封装为全局不可碰撞、含归属域的 ID：
     `chrome:<member_hash8>:<device_hash6>:<tab_id>`
   - `BrowserSessionRegistry` 据此前缀无歧义将操作路由至 `ExtensionBridgeBackend`，而内置引擎保持原有 `cef` 会话路由。
3. **`ExtResultFacts` → `BrowserHostFacts` 映射表**：

| `ExtResultFacts` 字段（扩展采集） | 数据来源（抗页面伪造） | 映射至 `bot_browser::BrowserHostFacts` |
|---|---|---|
| `true_origin: Option<String>` | `chrome.tabs.get(tabId)` 浏览器特权层解析 | `current_origin` & `visited_origins`（`OriginObservation`） |
| `sanitized_url: String` | 经 `sanitize_presence_url` 净化后的特权层 URL | `current_url` & `OriginObservation.url` |
| `title: String` | 特权层 Tab 标题 | `current_title` |
| `dialog_blocked: Option<ExtDialogBlocked>` | CDP `Page.javascriptDialogOpening` 事件（立即返回不死锁） | `takeovers_triggered`（`TakeoverReason::SensitiveAction`） |
| `user_denied: Option<ExtUserDenied>` | 5+1 审批引擎或桌面 `ApprovalLedger` 拒绝结果 | `user_denied_origins`（`UserDeniedOriginEvent`） |
| `downloads: Vec<ExtDownloadFact>` | `chrome.downloads.onDeterminingFilename` 拦截记录 | `downloads`（`SandboxDownloadRecord` 元数据与拦截状态） |
| `injection_detected: Option<ExtInjectionFact>` | `gpui_telegram_ext_wasm` 本地 WASM 扫描器 | `blocked_origins` / `takeovers_triggered` + 告警事实注入 |

### 3.5 Native Messaging 与本地 `0600` 发现文件

- **本地发现文件**：Desktop 启动 `ExtensionLoopbackServer`（默认监听 `127.0.0.1:0` 或配置端口）后，原子写入 `~/.fabushi/extension_bridge.json`，在 Unix 上强制设置权限 **`0600`**（仅当前用户可读）：
  ```json
  {
    "port": 49152,
    "ws_url": "ws://127.0.0.1:49152/v1/fabushi/ext",
    "host_id": "fabushi-desktop-8c4f1a2b",
    "session_secret": "<64-hex-random-secret>",
    "updated_at": "2026-12-06T02:45:00Z"
  }
  ```
- **Chrome Native Messaging Host（`com.fabushi.extension_host`）**：`extension_loopback.rs` 提供 `build_native_messaging_manifest(host_path, allowed_extension_ids)` 生成标准 Chrome/Chromium 清单，仅向白名单内的 `chrome-extension://<id>/` 暴露本地端口与轮换后的 `session_secret`，彻底避免用户手动复制粘贴令牌。

---

## 4. 安全威胁模型与纵深防御矩阵

本节针对扩展权限滥用、反检测风控冲突、提示词注入提权、凭据泄露、多用户越权、钓鱼登录与本地 DNS 重绑定等 7 类核心威胁，建立可验证的纵深防御基线：

| 威胁编号 | 攻击向量与威胁场景 | 纵深缓解措施 | 强制代码与门禁不变式 |
|---|---|---|---|
| **TH-01<br>权限扩张与检测暴露** | 申请 `<all_urls>` 导致扩展被劫持后可读取任意网银/邮箱 DOM；调用 `Runtime.enable` 触发主流站点的反自动化风控或死锁 `alert()` 弹窗。 | 1. Manifest 彻底移除 `<all_urls>` host_permissions 与全局 `content_scripts`；<br>2. 仅在用户共享且有活动指令时按需 `chrome.debugger.attach({ tabId }, "1.3")`，30s 空闲自动 detach；<br>3. 使用 `Page.createIsolatedWorld({ worldName: "fabushi_isolated" })` + `Runtime.evaluate(contextId)`，**零 `Runtime.enable`**；<br>4. 监听 `Page.javascriptDialogOpening` 立即返回 `dialog_blocked`，永不卡死。 | `dist/manifest.json` 零 `<all_urls>`；TS 源码零 `Runtime.enable`；跨进程 iframe 使用 `Target.setAutoAttach`。 |
| **TH-02<br>远程任意代码执行与 Cookie 窃取** | 恶意提示词或被控服务端调用 `eval_js` 在已登录网银上下文执行任意 JS，或调用 `cookies` 批量导出 `HttpOnly` 会话凭据。 | 1. 线协议与扩展执行器彻底删除 `browser_evaluate` / `eval_js` 与 `browser_manage_cookies` / `cookies`；<br>2. Manifest 移除 `cookies` 权限；<br>3. `ExtensionBridgeBackend::eval_js` 在 Rust 侧硬返回结构化错误，不向扩展下发任何脚本执行请求；<br>4. 每次 `open`/`navigate` 派发前强制经 `browser_policy::network`（SSRF/私网/IMDS）与 `OriginPolicyConfig` 检查。 | 12 项原子命令白名单封闭枚举；`browser-policy/Cargo.toml` 严禁 `{ workspace = true }`。 |
| **TH-03<br>审批疲劳、一次性审批复用与参数篡改** | 旧版默认 `always_allow_authorized` 与 `sessionApprovedBots` 允许单次授权被泛化为任意后续危险操作；攻击者在审批后篡改金额或收款地址。 | 1. 默认运行策略改为 **`ask_on_new_site`**，彻底删除 `sessionApprovedBots`；<br>2. 实行 **5+1 审批分类**：普通 `site` 站点访问支持 `once` / `always` / `deny`，而 5 类高敏操作（`password`、`payment`、`sign_in`、`download`、`prompt_injection`）**在扩展与 Rust `ExtensionHub` / `ApprovalLedger` 双端强制拒绝 `always`**；<br>3. 每张审批卡绑定 `args_hash`（`canonical_args_sha256`），落入 `ApprovalLedger::single_use_approvals` 命中一次即原子删除；<br>4. `approval-sync-v1` 保证桌面或侧栏任意一端处理后另一端瞬间消卡，防止重放。 | `ExtensionHub` 与 `ApprovalLedger` 单元测试覆盖：高敏传 `always` 返回拒绝；二次复用意图被拦截。 |
| **TH-04<br>Chrome 扩展侧密码/Vault 凭据泄露** | 若允许 Agent 将 Fabushi 本地 E2EE `CredentialVault` 密码经 WS 发送给 Chrome 扩展填表，会导致明文凭据跨进程进入扩展内存或被恶意网页诱导读取。 | 1. 确立**双引擎凭据硬边界**：仅本地进程内隔离的**内置 CEF 156** 引擎可使用 `CredentialVault` + `atomic_fill_and_submit`；<br>2. `ExtensionBridgeBackend`（`BrowserBackendKind::ChromeExtension`）收到 `fill_locator(..., is_secret: true)` 或 `submit_secret` 时**无条件拒绝**，返回结构化 `TakeoverReason::Login` / 错误指引，提示用户在 Chrome 页面中亲手输入或使用 Chrome 原生密码管理器；<br>3. 扩展 `Snapshot` 自动脱敏所有密码框、OTP 框与支付卡号输入值。 | `extension_bridge_tests.rs` 与 `extension_subagent_tests.rs` 验证 Chrome 标签页永不接收 Vault 密钥。 |
| **TH-05<br>多人群聊跨用户标签页窥探** | 在包含多名成员的群聊中，成员 B 触发 Bot 执行 `list_tabs` 或 `snapshot`，企图窥探成员 A 共享的个人 Chrome 标签页。 | 1. `ExtensionHub::only_requester(requesters: &[String])` 严格执行单请求者不变量：当 `requesters.len() != 1`（空或多人会话）时返回空集合/拒绝路由，个人 Chrome 标签页完全不可见；<br>2. 单请求者会话仅可见归属于该 `member_id` 且命名空间匹配的 `chrome:<member_hash8>:<device_hash6>:<tab_id>`；<br>3. Server `/api/v1/fabushi/browser/extension/{status,exec,emergency-stop}` 严格绑定 `AuthBearer.user_id`。 | `only_requester` 多人会话隔离专项红队单测全绿。 |
| **TH-06<br>登录配对账户枚举、钓鱼盲点与凭据截获** | 攻击者向 `/extension-sign-in/start` 撞库探测邮箱是否已注册；向受害者发送配对弹窗诱导盲点“允许”；或劫持中间回调窃取 `code`。 | 1. **抗枚举隐藏请求**：邮箱不存在、用户处于 Snooze、或超出每小时 10 次展示配额时，服务端写入 `user_id = NULL` 的隐藏请求并返回完全一致的 `{ poll_token, number, expires_at, poll_interval_ms: 2000 }` 响应（轮询始终 `pending` 至超时）；<br>2. **防钓鱼 3 选 1 数字匹配**：Desktop 展示 `[正确答案 + 2 个不重复随机干扰项(10..=99)]` 洗牌数组，选错一次**立即永久 `blocked`**（无重试）；<br>3. **PKCE S256 + `extension_id` 绑定**：`/exchange` 强校验 `BASE64URL_NOPAD(SHA256(code_verifier)) == client_challenge` 与 `extension_id`，一次性原子消费 `code`；`poll_token` 入库仅存 SHA-256 哈希；<br>4. **四维限流（429 + `Retry-After`）**：每 IP 10/15min、每邮箱 5/15min、每账号 10/hr 展示、每用户 30/15min 应答；请求 TTL 5min，批准后 `code` 领取窗口 2min；新请求自动失效旧 pending 请求。 | `extension_sign_in_and_bridge_tests.rs` 覆盖隐藏请求、单错即 `blocked`、PKCE 不匹配拒绝、重放 `code` 拒绝与 429 限流。 |
| **TH-07<br>本地 Loopback DNS 重绑定与同机越权** | 恶意网页借助 DNS 重绑定将域名解析至 `127.0.0.1:<port>` 试图直连桌面桥接端口；或本机其他低权用户读取桥接密钥。 | 1. `ExtensionLoopbackServer` 仅绑定 `127.0.0.1` 并严格校验 HTTP `Origin` 为 `chrome-extension://<id>`；<br>2. 首帧 `AuthChallenge` + 常量时间 `HMAC-SHA256(session_secret, "{nonce}:{extension_id}:{device_id}")` 验证，未知密钥无法完成握手；<br>3. `~/.fabushi/extension_bridge.json` 强制 Unix `0600` 权限；<br>4. Native Messaging 清单 `com.fabushi.extension_host` 锁定 `allowed_origins` 扩展 ID 白名单；<br>5. Desktop `Settings > Browser` 提供一键 **Rotate Bridge Secret**（轮换密钥并断开旧会话）与 **Emergency Stop Extension**。 | `extension_bridge_tests.rs` 覆盖非法 `Origin` 拒绝、错误 MAC 拒绝、`0600` 权限校验与密钥轮换后旧连失效。 |

---

## 5. Marketplace 插件包演进（`fabushi_harness::marketplace`）

遵循“单一目录、零重复建设”原则，不新建第二套插件注册表，直接在 `crates/fabushi_harness/src/marketplace.rs` 上做向后兼容增量演进（保持单文件 `<= 800` 行，完整兼容现有内嵌 `assets/fabushi_marketplace_catalog.json` 中的 9 Connectors / 257 Plugins / 29 Agents / 40 Skills）：

### 5.1 数据模型增量契约

1. **版本化与 Fail-Closed 校验**：
   - `FabushiCatalog` 保持 `schema_version: u32`（当前版本 `1`），新增 `#[serde(default)] pub catalog_etag: Option<String>` 支持远端目录 HTTP `If-None-Match` / `ETag` 增量缓存校验。
   - 新增 `validate_catalog_schema_version(catalog_version: u32, max_supported: u32) -> Result<(), ...>`：当远端或本地目录的 `schema_version == 0` 或高于客户端支持的 `max_supported` 时，**Fail-Closed 显式报错拒绝加载**，禁止静默忽略未知破坏性字段。
2. **插件包技能钉选（`pinned_skills`）**：
   - 在 `FabushiPluginCatalogItem` 上新增 `#[serde(default)] pub pinned_skills: Vec<String>`，声明该插件包推荐绑定的只读技能 Slug 列表，安装确认时可一并呈现给用户审阅，且与现有 JSON 100% 向后兼容。
3. **安全预览深链 `parse_plugin_deep_link(raw: &str) -> Option<String>`**：
   - 规范协议：`fabushi://plugins/<slug>`（兼容只读回退历史协议 `openbot://plugins/<slug>`，严禁写入新 `openbot://` 链接）。
   - 严格 Slug 清洗规则：仅允许小写 ASCII 字母、数字与连字符 `[a-z0-9-]`，禁止首尾连字符、路径穿越（`..`、`/`、`\`）、查询注入或超长输入（长度 `1..=64`）。
   - **只预览不自动安装红线**：命中合法深链时，桌面端仅导航至 Marketplace 详情预览面板供用户人工核验权限、认证字段与 `pinned_skills`，**绝对禁止**经深链触发静默安装、注册 MCP stdio 命令或写入凭据。

---

## 6. 桌面端与扩展端 UX 联动设计及品牌纯净度

### 6.1 桌面端 `Settings > Browser` 与 `AppShell` 集成

- **核心模块**：`crates/gpui_telegram_desktop/src/views/app_shell/shell_extension_bridge.rs`（`<= 800` 行）挂接至 `FabushiLocalHarness`，维护实时 `DesktopExtensionSnapshot`（桥接监听状态、端口、WS URL、已连接 `extension_id`/`version`、共享 Chrome 标签页列表、双向同步的 Allowed/Blocked 域名、跨端待审卡片、以及轮询自 `/api/v1/fabushi/extension-sign-in/requests` 的待确认登录请求）。
- **`Settings > Browser` 新增 Chrome Extension 分组卡片**（纯 `Fabushi` 文案，严格遵守 R5 全部 9 个布局常量）：
  - 连接状态徽章（`Local Direct` / `Cloud Relay` / `Offline`）与共享 Chrome 标签页计数；
  - Native Messaging（`com.fabushi.extension_host`）与本地发现文件状态指示；
  - 双向同步的 Allowed / Blocked Origins 摘要；
  - 运维控制按钮：**Rotate Bridge Secret**（立即轮换本地密钥）与 **Emergency Stop Extension**（广播 `emergency_stop` 立即中断所有扩展操作）；
  - **内联 3 选 1 Number-Matching 审批卡片**：当有待确认的扩展登录请求时实时呈现来源平台、过期倒计时、3 个洗牌数字按钮以及 `Deny` / `Snooze (1h / 8h / 24h)` 选项。

### 6.2 Chrome Extension v1.0.0 SidePanel UX 与品牌净化

- **保留高价值交互体验**：4 套视觉主题（`Night` / `Tinted` / `Day` / `Classic`）、Bloub SVG 头像、可折叠 `TaskChecklistCard`、`ContextUsageMeter`、`TraceWaterfallModal`、Allowed/Blocked Sites 域名管理器、**Share Browser Tabs** 总开关、5+1 场景审批卡片，以及隔离世界 Shadow-DOM `<fabushi-agent-overlay>`（四边呼吸光环、磨砂状态胶囊、丝滑光标与点击波纹、截屏自动隐藏）。
- **双模式接入**：
  - **Local Desktop Only 模式**：无需注册云端账号，直接经 Native Messaging / Loopback 与本机 Fabushi Desktop 联动；
  - **Cloud Sign-In 模式**：输入邮箱触发 PKCE S256 + Number-Matching 配对，在 SidePanel 清晰展示 2 位数字并在 Desktop 确认后自动完成会话交换与故障转移中继。
- **100% 纯 `Fabushi` 品牌**：`manifest.json` 升级为 `name: "Fabushi"`、`short_name: "Fabushi"`、`version: "1.0.0"`，`package.json` 升级为 `1.0.0`，发布产物为确定性打包的 `fabushi-browser-extension-v1.0.0.zip` 与 `SHA256SUMS`；用户可见文本零 `GPUI Telegram` / `Hermes` / `OpenBot` / `Magpie` 残留（底层 `chrome.storage` 保留旧键名只读迁移回退）。

---

## 7. 工程治理与仓库红线清单

所有跨仓库实现必须 100% 通过以下硬性红线（详见 `AGENTS.md`）：

1. **文件行数棘轮**：所有新增 `.rs` 文件及 `crates/fabushi_harness/src/**/*.rs` 单文件严格 **`<= 800` 行**。
2. **零告警压制与零生产桩**：全仓零 `#![allow(dead_code)]` / `#![allow(unused)]`、零生产 `simulate_*` 开关、零生产 `InMemoryKeyringProvider` 回退。
3. **独立子工作区红线**：`crates/browser-policy/Cargo.toml` 严禁引入 `{ workspace = true }`，保障 `apps/browser-engine` 独立构建。
4. **账本与护栏闭环**：`inherited/` 原样不动；3,441 条 tdesktop Ledger 与 Gate 6.7 `CAP-01..05` 零破坏；`check_opencode_guardrails.py`（R1–R6，含 `shell_observers.rs`、`shell_orca.rs`、`AuthBearer` 计费路由与 9 个桌面布局 `pub const`）与 `check_fabushi_harness_guardrails.py` 全绿。
5. **构建卫生**：严禁额外 `--target-dir`，所有 `cargo` 命令经 `flock /tmp/fabushi-cargo.lock` 串行执行后立即运行 `python3 scripts/clean_build_garbage.py`。
6. **文档追加锁定**：双仓库 `TEST_INFRA.md` 与 `TEST_READY.md` 严格 **append-only**，仅允许在文件末尾追加本次实测记录，严禁改写或裁剪既有历史内容。

---

## 8. Verification & Release Record（2026-12-06 全量验收实录）

> **状态**：`VERIFIED_AND_RELEASE_READY` — 跨双仓库编译、安全审计、线协议一致性校验、169 项 Rust 自动化测试、18 项扩展单元与契约测试、Rust→WASM 零导入冒烟、三大护栏门禁与 v1.0.0 确定性打包均已 **100% PASS**。

### 8.1 Rust 后端、Agent 与桌面端验证实录（`gpui-fabushi` — 169/169 PASS）

全部 Cargo 构建与测试均在 `flock /tmp/fabushi-cargo.lock` 串行执行，且每次调用后立即运行 `python3 scripts/clean_build_garbage.py`：

| 验证项 | 执行命令 | 实测结果 |
|---|---|---|
| `bot-browser` 协议 / Hub / Backend / Loopback 全量套件（10 测试目标） | `cargo test -p bot-browser --offline -- --test-threads=2` | **140 passed; 0 failed**（`lib` 26 + `backend_cdp_tests` 12 + `browser_subagent_sandbox_tests` 23 + `e2ee_sync_tests` 9 + `extension_bridge_tests` 7 + `orchestrator_tests` 10 + `script_app_tests` 20 + `session_import_tests` 7 + `sidecar_cdp_tests` 20 + `vault_tests` 6） |
| `fabushi_harness` Marketplace 插件包演进测试 | `cargo test -p fabushi_harness --lib marketplace --offline -- --test-threads=2` | **5 passed; 0 failed**（124 filtered out） |
| `gpui_telegram_agent` 扩展子代理双引擎与 `only_requester` 隔离测试 | `cargo test -p gpui_telegram_agent --test extension_subagent_tests --offline -- --test-threads=2` | **3 passed; 0 failed** |
| `gpui_telegram_server` Number-Matching 登录、WS Relay 与 DB 迁移测试 | `cargo test -p gpui_telegram_server --test extension_sign_in_and_bridge_tests --test db_pts_messaging_tests --offline -- --test-threads=2` | **16 passed; 0 failed**（`extension_sign_in_and_bridge_tests` 8 + `db_pts_messaging_tests` 8） |
| `gpui_telegram_desktop` 全测试目标编译检查 | `cargo check -p gpui_telegram_desktop --tests --offline` | **PASS**（exit 0） |
| `gpui_telegram_desktop` 扩展桥接与 Settings UI 定向测试 | `cargo test -p gpui_telegram_desktop --lib --offline -- shell_extension_bridge settings_browser --test-threads=2` | **5 passed; 0 failed**（`shell_extension_bridge` 2 + `settings_browser` 3；202 filtered out） |
| OpenCode 6 条不变式护栏 | `python3 scripts/check_opencode_guardrails.py` | **6/6 PASS**（R1–R6，3.849s；3,178 文件；9 个桌面布局 `pub const` 完好） |
| Fabushi Harness 治理护栏 | `python3 scripts/check_fabushi_harness_guardrails.py` | **7/7 strict PASS**（H1–H7，0.996s；129 文件，最大 799L；`marketplace.rs` 672L） |
| Ledger 闭环门禁 | `python3 scripts/verify_ledger_closure.py --ci-without-upstream --skip-cargo` | **Gates 1–5 & 6.1–6.6 PASS**（3,441 目标、194 `inherited/` 路径、1,897 符号、0 违规；Gate 6.7 源码与 `CAP-01..05` 违规数为 **0**，仅缺 Linux 宿主上本不存在的 macOS `dist/GPUI Telegram.app` 打包件） |

### 8.2 Chrome MV3 扩展 v1.0.0 与跨平面线协议一致性验证（`fabushi-Extension`）

| 验证项 | 执行命令 | 实测结果 |
|---|---|---|
| Rust→WASM Release 编译与清理 | `cargo build --manifest-path crates/gpui_telegram_ext_wasm/Cargo.toml --target wasm32-unknown-unknown --release && python3 scripts/clean_build_garbage.py` | **PASS**（0 B 构建垃圾残留） |
| Rust→WASM 零导入 Node 冒烟测试 | `node crates/gpui_telegram_ext_wasm/tests/wasm_node_test.mjs` | **PASS**（`3184304 bytes, imports=0, pages=22->22`） |
| TypeScript 类型检查 | `npm --prefix browser-extension run typecheck` | **PASS**（0 errors） |
| 扩展单元与线协议契约测试 | `npm --prefix browser-extension run test` | **18 passed; 0 failed**（6 suites，含紧急急停抗远端覆写回归） |
| 精简 3 界面 MV3 构建 | `npm --prefix browser-extension run build` | **PASS**（`sidepanel.html` / `offscreen.html` / `background.js` / `manifest.json` v1.0.0 / `gpui_telegram_ext_wasm.wasm`） |
| 确定性 v1.0.0 打包与校验和 | `npm --prefix browser-extension run package && (cd browser-extension/release && sha256sum -c SHA256SUMS)` | **PASS**（`fabushi-browser-extension-v1.0.0.zip`，**649.0 KiB**，13 文件） |
| 安全、品牌与线协议一致性审计 | 跨仓静态审查 + 契约核验 | **`WIRE_PARITY_OK`**：13 `ExtWireFrame` 标签、12 原子 `ExtBrowserCommand`、`HMAC-SHA256(secret, "{nonce}:{extension_id}:{device_id}")`、SHA-256 `args_hash`、`/v1/fabushi/ext`、`/api/v1/fabushi/browser/bridge`、`com.fabushi.extension_host` 100% 对齐；零 `<all_urls>`、零 `Runtime.enable`、零 `?token=`、零 `ext_bot_runner.ts`、零旧品牌泄露、`inherited/` 干净 |

### 8.3 文件行数棘轮与独立安全审计闭环

- **全量新增/改造 `.rs` 文件均严格 `<= 800` 行**：`marketplace.rs`（672L）、`extension_protocol.rs`（700L）、`extension_hub.rs`（797L）、`extension_backend.rs`（675L）、`extension_loopback.rs`（603L）、`extension_bridge_tests.rs`（592L）、`extension_sign_in.rs`（799L）、`extension_bridge.rs`（661L）、`extension_sign_in_and_bridge_tests.rs`（657L）、`shell_extension_bridge.rs`（778L）、`extension_subagent_tests.rs`（665L）；零 `#![allow(dead_code)]`/`#![allow(unused)]`、零生产 `simulate_*`、零生产 `InMemoryKeyringProvider`、零 `browser-policy/Cargo.toml` `{ workspace = true }`。
- **跨平面审计缺陷闭环**：独立复审发现并全部修复 3 项跨端边界问题并补充回归单测：
  1. `extension_hub.rs` `sanitize_policy_state` 保留全部 5 种安全策略（`ask_on_new_site | ask_every_time | allow_read_only | disabled | deny_unknown`），`cancel_member_and_broadcast_stop` 在急停后 fail-close 写入 `default_policy = "disabled"` + `share_enabled = Some(false)` 并递增 `revision`，确保重连扩展立即进入封停态；
  2. `browser-extension/src/background/policy_engine.ts` 限制仅本地用户操作可解除 `emergencyStopped`，远端 `policy_sync` 帧无法静默清除本地 `Alt+Shift+S` 急停或重新开启共享；
  3. `extension_backend.rs` 与 `client_browser_executor.ts` 对齐 `ElementRect`（兼容 `width`/`w`、`height`/`h`、`device_pixel_ratio`）与 5 种扩展策略错误码映射（`origin_blocked`/`restricted_url` → `OriginDenied`，`policy_disabled`/`sharing_disabled`/`policy_read_only` → `PermissionDenied`）。

### 8.4 发布产物摘要

- **扩展发布包**：`fabushi-Extension/browser-extension/release/fabushi-browser-extension-v1.0.0.zip`（**649.0 KiB**，13 文件）
- **确定性 SHA-256（`SHA256SUMS`）**：`fee5bc56d4504c8073a423dbb7b930e807016e2052b424deb2f43d30e89b1cda`
- **构建清理与文档红线**：双仓均已执行 `python3 scripts/clean_build_garbage.py`（0 B 残留）；双仓 `TEST_INFRA.md` 与 `TEST_READY.md` 严格 append-only 追加且原有前缀 0 字节改动。
