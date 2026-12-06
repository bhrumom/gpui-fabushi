# PRD：Fabushi 可安装小程序（`.fapp`）跨平台生态架构与发布方案

- **文档日期**：2026-12-06
- **目标发布基线**：
  - 主仓库 `bhrumom/gpui-fabushi`：`v2.4.6` → **`v2.5.0`**（含核心内核、服务端 API、桌面端、CLI、旗舰 `.fapp`、双栈 SDK 与移动端 UniFFI 宿主 SDK）
  - 扩展仓库 `fabushi-extension/fabushi-Extension`：`v0.2.0` → **`v0.3.0`**（含 MV3 浏览器扩展 `.fapp` 宿主运行时、离线沙盒、插件扩展点与旗舰应用支持）
- **状态**：架构契约已锁定（Board `#6`），全面实施并发布
- **治理依据**：严格遵循根目录 [`AGENTS.md`](../AGENTS.md) 四层统一内核架构与 6 条工程保护红线，复用 [`PRD/2026-12-04-fabushi-unified-agent-harness-fusion.md`](2026-12-04-fabushi-unified-agent-harness-fusion.md) 确立的单一内核 `crates/fabushi_harness`

---

## 1. 背景、战略定位与拍板决策

### 1.1 现状痛点与演进动因

现有 Mini App 体系（`crates/gpui_telegram_proto/src/miniapp_contracts.rs`、`crates/gpui_telegram_server/src/routes/bots_miniapps.rs`、桌面端 `macos_wkwebview.rs` 与扩展端 `MiniAppHost.tsx`）采用传统 **Web-Hosted Mini App（在线 URL 壳）** 模型：应用静态资源和逻辑完全托管于远端 `web_url`，依赖实时网络连接，仅以弹窗/标签页形式挂载，无法作为一等公民深度扩展宿主 UI、斜杠命令、AI 工具与持久化工作流。

要将 Fabushi 从“IM + Agent 工具集”升级为“**本地可安装、离线优先、AI 原生、安全可验证的跨平台应用生态**”，必须构建标准化、可签名、可事务回滚的 **`.fapp` 可安装小程序体系**，实现：

1. **离线即用（Local-First & Offline-First）**：应用包完整落地本地（Desktop `~/.fabushi/apps/`、Mobile App Sandbox、Web/Extension IndexedDB），通过宿主校验协议 `fabushi-app://<app_id>/<rel_path>` 零延迟加载，断网仍可执行逻辑与读写本地状态，联网后自动 LWW 增量同步。
2. **一次构建，全端运行（Write Once, Run Everywhere）**：以纯 WASM 便携逻辑 + L1 原生声明式 UI（`MiniAppUiSchema`） + L2 离线沙盒 Web/Canvas 组成统一包体，在 **Desktop（GPUI）**、**iOS（SwiftUI）**、**Android（Kotlin/Compose）**、**Web / Chrome MV3 扩展** 上共享同一套安全内核与协议契约。
3. **AI 原生与插件扩展点（Plugin-Grade Integration）**：已安装 `.fapp` 可声明式贡献导航栏入口（`navRail`）、聊天斜杠命令（`slashCommands`）、消息动态卡片（`messageCards`）、侧栏上下文面板（`contextInspector`）、悬浮画中画（`floatingPip`）、WebMCP AI 工具（自动接入 `FabushiToolCatalog` 两级 BM25 渐进发现）、安全扫描后的 `SKILL.md` 与零 Token `DurableWorkflow`。
4. **纵深安全防御（Defense-in-Depth）**：所有 `.fapp` 包强制执行 Zip-Slip/Zip-Bomb 防护、逐文件 SHA-256 完整性校验、Ed25519 签名验证、静态安全扫描、**升级权限差分门禁（Permission Diff Gate）**、A/B 双槽原子热切换与崩溃熔断隔离（Circuit Breaker）。

### 1.2 用户已确认的 4 项核心架构决策

| 决策维度 | 拍板结论 | 架构落地约束 |
|---|---|---|
| **1. 移动端架构** | **原生 UI（iOS SwiftUI + Android Kotlin/Jetpack Compose）+ 共享 Rust Core（UniFFI）** | 严格满足 Apple App Store Guideline 3.3.2（无 JIT 动态原生代码下载执行）；安全校验、A/B 槽安装、桥接鉴权、同步存储全收口至 `fabushi_harness::apps::mobile_ffi::FabushiMobileAppCore`，通过 `sdk/mobile/uniffi/fabushi_app_core.udl` 暴露给 SwiftUI 与 Compose。 |
| **2. 开发者 SDK** | **Rust + TypeScript 双栈并行** | 同步交付 `sdk/rust`（`fabushi_app_sdk` `v1.0.0`）与 `sdk/typescript`（`@fabushi/app-sdk` `v1.0.0`，零运行时依赖、内置 Node 22 SHA-256/Ed25519/ZIP 打包器），1:1 遵循 `fabushi.app/v1` 与 `fabushi.host.v1`。 |
| **3. 首个旗舰 `.fapp`** | **改造现有“全球法布施 / 禅房”（`crates/fabushi_miniapp` + `crates/fabushi_miniapp_wasm`）** | 升级为官方签名旗舰包 `com.fabushi.global-dharma`（`v1.4.0`），内嵌离线地球/禅房资产与 WASM 逻辑、声明式卡片/侧栏、AI 功德回向工具、Skill 与每日功德工作流，同时 100% 向后兼容既有在线模式与 `Telegram.WebApp`。 |
| **4. 交付终点** | **全量实现、护栏与测试全绿、双仓提交推送并发布新版本** | `bhrumom/gpui-fabushi` 发布 `v2.5.0`，`fabushi-extension/fabushi-Extension` 发布 `v0.3.0`，确保 CI/Release 流水线与版本锁步检查全绿。 |

---

## 2. 四层架构落位与工程保护红线合规

### 2.1 在 Fabushi 四层极简架构中的归属

严格遵守 [`AGENTS.md`](../AGENTS.md) “**单一内核，严禁平行造轮子**”铁律，不新增平行 Agent Runtime 或平行桌面工作台，全部核心包管理/安全/运行/同步逻辑内聚沉淀在 **Layer 1 (`crates/fabushi_harness::apps`)**：

```mermaid
flowchart TB
    subgraph L3["Layer 3 — 统一多端接入面"]
        Desktop["gpui_telegram_desktop\n(AppStore / InstalledApps / L1 GPUI Card / WKWebView)"]
        Server["gpui_telegram_server\n(/api/v1/fabushi/apps/* 目录/包分发/同步)"]
        CLI["gpui_telegram_cli\n(fabushi app init/pack/sign/verify/install/rollback\n零 gpui_telegram_desktop 依赖)"]
        Mobile["Native Mobile Host SDK\n(iOS SwiftUI + Android Compose + UniFFI)"]
        Ext["fabushi-Extension (MV3)\n(IndexedDB A/B 槽 + WebWorker WASM + Sandboxed iframe)"]
    end

    subgraph L2["Layer 2 — 协议与旗舰适配"]
        Proto["gpui_telegram_proto::miniapp_package_contracts\n(fabushi.app/v1, fabushi.host.v1, Diff, Sync DTO)"]
        Flagship["crates/fabushi_miniapp + fabushi_miniapp_wasm\n(com.fabushi.global-dharma v1.4.0 旗舰 .fapp)"]
        SDKs["Dual-Stack SDKs\n(sdk/rust + sdk/typescript)"]
    end

    subgraph L1["Layer 1 — 唯一内核: crates/fabushi_harness::apps"]
        AppsMod["apps/{manifest, package, installer, runtime, sync_store, mobile_ffi}"]
        Reuse1["复用: skills::scanner + tools::catalog + workflows::durable"]
        Reuse2["复用: security::{approval, capability, http_client, policy} + vault + storage"]
    end

    subgraph L0["Layer 0 — 纯底座"]
        Policy["crates/browser-policy\n(URL/SSRF/Origin/LocalFS 策略)"]
        Core["crates/opencode_core\n(#![forbid(unsafe_code)] 状态机与 0600 落盘)"]
        UiSpecs["crates/fabushi_ui_specs\n(零 GPUI 依赖纯 UI 契约)"]
    end

    Desktop --> AppsMod
    Server --> AppsMod
    CLI --> AppsMod
    Mobile -->|"UniFFI (mobile_ffi.rs)"| AppsMod
    Ext -.->|"同构协议 fabushi.app/v1 + fabushi.host.v1"| Server
    Desktop --> Proto
    Server --> Proto
    CLI --> Proto
    Flagship --> Proto
    SDKs -.->|"1:1 Wire Parity"| Proto
    AppsMod --> Proto
    AppsMod --> Reuse1
    AppsMod --> Reuse2
    Reuse2 --> Policy
    Reuse2 --> Core
```

### 2.2 六条工程保护红线合规矩阵

| 红线编号 | 保护要求 | 本方案合规保障措施 |
|---|---|---|
| **红线 1** | `inherited/` 下 194 条锁定路径原样不动；保留 6 crate 依赖与 5 crate `use` | 零改动 `inherited/`；`MiniAppPermission` 继续复用 `fabushi_messaging_core::miniapp::MiniAppPermission` 并做显式双向映射。 |
| **红线 2** | 3,441 条 tdesktop Ledger 零破坏（1,897 个目标 `.rs` 文件与 `pub` 符号） | 所有新增能力以新增模块（`miniapp_package_contracts.rs`、`apps/*`）与增量兼容扩展完成，零删除/改名存量导出符号。 |
| **红线 3** | Gate 6.7 (`CAP-01..05`) 严禁裸 `pub use`；保留 `gpui_telegram_desktop` 二进制名与 `dist/GPUI Telegram.app` 锚点 | 不触碰 `acp/tasks/mcp/computer/talk` 入口包装与 `package_release.py` 兼容锚点。 |
| **红线 4** | `check_opencode_guardrails.py`（R1–R6）与 `check_fabushi_harness_guardrails.py`（H1–H7）全绿 | `crates/fabushi_harness/src/apps/*.rs` 严格拆分（每文件 **≤ 800 行**）；全仓零 `#![allow(dead_code)]`/`#![allow(unused)]`；生产路径零 `InMemoryKeyringProvider`、零 `simulate_*` 开关；`gpui_telegram_cli/Cargo.toml` 严禁依赖 `gpui_telegram_desktop`（H5）；保留 9 个桌面布局 `pub const`（R5）。 |
| **红线 5** | `TEST_INFRA.md` 与 `TEST_READY.md` 严格 append-only | 仅在需要记录新验证基线时于末尾追加，绝不覆写或裁剪既有内容。 |
| **红线 6** | `crates/browser-policy/Cargo.toml` 严禁使用 `{ workspace = true }` | 严禁修改 `crates/browser-policy/Cargo.toml`，保障 `apps/browser-engine` 独立构建不受影响。 |

---

## 3. 八大核心架构支柱详细规范

### 支柱一：标准可移植包格式（`.fapp`）与 `fabushi.app/v1` 清单

#### 1. `.fapp` 归档物理结构与防炸弹限制

- **文件扩展名**：`.fapp`
- **MIME 类型**：`application/vnd.fabushi.app+zip`
- **封装格式**：确定性 ZIP 归档（`Deflate` 或 `Stored`，POSIX UTF-8 相对路径，按字典序排列、固定时间戳以保证可复现构建哈希）。
- **强制解包安全上限（Fail-Closed）**：
  - 禁止绝对路径（`/` 开头）、路径穿越（`..`）、反斜杠（`\`）、NUL 字节、符号链接条目、重复路径条目。
  - 最大条目数：**1,024**；最大压缩包体积：**64 MiB**（`67,108,864` B）；最大解压总体积：**128 MiB**（`134,217,728` B）；单文件解压上限：**32 MiB**；对 > 1 MiB 文件强制检测压缩率 **≤ 100:1**（阻断 Zip-Bomb 内存耗尽攻击）。

```text
<slug>-<version>.fapp (Deterministic ZIP)
├── manifest.json                 # [必需] fabushi.app/v1 规范清单 (camelCase JSON)
├── integrity.sha256              # [必需] 排序后的 "<64-hex-sha256>  <rel_path>\n" 清单（覆盖除自身与签名外的全部文件）
├── signature.ed25519             # [official/verified 必需, localDev 可选] 对 integrity.sha256 原始字节的 Ed25519 签名信封
├── logic/
│   └── plugin.wasm               # [可选] 纯 WASM 便携业务逻辑（斜杠命令、AI 工具、离线计算、状态机）
├── ui/
│   ├── schema.json               # [可选] L1 原生声明式 UI（MiniAppUiSchema，用于卡片/侧栏/离线快速交互）
│   └── web/                      # [可选] L2 离线 Web/Canvas/WASM 完整前端资源（入口 ui/web/index.html）
│       ├── index.html
│       └── ...
├── skills/
│   └── SKILL.md                  # [可选] AI Skill 指令（安装前强制经 skills::scan_skill_content 静态扫描）
├── workflows/
│   └── *.json                    # [可选] 零 Token 4 原语 DurableWorkflow 编排定义
└── assets/
    ├── icon.png / icon.svg       # [可选] 应用图标与静态媒体/数据文件
    └── ...
```

#### 2. `integrity.sha256` 与 `signature.ed25519` 密码学验证规范

1. **`integrity.sha256`**：
   - 每行严格格式：`<64位小写hex SHA-256><两个空格><规范相对路径>\n`，按 `<rel_path>` UTF-8 字节序升序排列。
   - **完整覆盖不变式**：归档内除 `integrity.sha256` 与 `signature.ed25519` 外，**每个文件必须出现且仅出现一次**（既不允许遗漏未签名“走私文件”，也不允许引用不存在路径）。
   - 哈希比对必须使用常量时间比较（`subtle::ConstantTimeEq`）。
2. **`signature.ed25519`**（UTF-8 JSON 信封，签名目标为 `integrity.sha256` 精确原始字节）：
   ```json
   {
     "algorithm": "ed25519",
     "keyId": "fabushi-official-ed25519-v1",
     "publicKey": "<64-hex-32-bytes>",
     "signature": "<128-hex-64-bytes>",
     "signedTarget": "integrity.sha256",
     "signedAt": "2026-12-06T13:30:00Z"
   }
   ```
3. **信任等级（`trustTier`）与签名策略**：

| `trustTier` | 签名要求 | 安装前校验与 UX 策略 | 允许的高危能力 |
|---|---|---|---|
| `official` | 必须由内置 Fabushi 官方根公钥链签发有效 `signature.ed25519` | 完整性 + 官方公钥验签 + 静态扫描通过；展示官方蓝标 | 全量声明能力（高危操作仍走 `ApproveOnce`） |
| `verified` | 必须由受信任开发者公钥签发有效 `signature.ed25519` 且经目录核验 | 完整性 + 开发者公钥验签 + 静态扫描 + 权限审查 | 标准声明能力 + `allowHosts` 白名单 |
| `community` | 必须包含有效自签名 `signature.ed25519`（防中间人篡改与密钥钉扎 TOFU） | 完整性 + 签名钉扎 + 严格静态扫描 + 显著风险提示 | 仅限受限能力，默认禁用高敏能力除非用户显式授权 |
| `localDev` | 仅限开发者模式本地侧载（允许无签名或开发自签名） | 仍强制执行 Zip-Slip/完整性/静态扫描与沙盒隔离，UI 显示 `DEV` 徽标 | 仅限本地开发测试，禁止跨设备同步分发 |

#### 3. `fabushi.app/v1` 清单规范（锁定 `camelCase` JSON）

- `id` 严格匹配反向域名规范：`^[a-z][a-z0-9-]*(\.[a-z0-9][a-z0-9-]*)+$`（长度 `3..=96`）。
- `slug` 严格匹配 `^[a-z0-9][a-z0-9-]{0,63}$`（不以 `-` 结尾），与 `fabushi://apps/<slug>` 预览深链兼容。
- `version`、`minHostApi`、`targetHostApi` 均强制 SemVer 校验；宿主 API 低于 `minHostApi` 时 **Fail-Closed 拒绝安装**。

```json
{
  "schema": "fabushi.app/v1",
  "id": "com.fabushi.global-dharma",
  "slug": "global-dharma",
  "name": "Global Dharma Offering",
  "version": "1.4.0",
  "description": "Interactive global merit dedication globe, Zen meditation room, and daily sutra companion.",
  "author": {
    "name": "Fabushi",
    "url": "https://ombhrum.com",
    "publicKeyId": "fabushi-official-ed25519-v1"
  },
  "license": "Apache-2.0",
  "icon": "assets/icon.png",
  "iconEmoji": "🪷",
  "category": "lifestyle",
  "trustTier": "official",
  "minHostApi": "1.0.0",
  "targetHostApi": "1.0.0",
  "platforms": ["desktop", "ios", "android", "web", "extension"],
  "i18n": {
    "zh-CN": {
      "name": "全球法布施 / 禅房",
      "description": "离线优先的全球法布施地球、禅房静修与功德回向助手。"
    }
  },
  "entry": {
    "logicWasm": "logic/plugin.wasm",
    "uiSchema": "ui/schema.json",
    "webDir": "ui/web",
    "webIndex": "ui/web/index.html",
    "fallbackWebUrl": "https://connect.ombhrum.com/miniapps/fabushi_bot/dharma"
  },
  "capabilities": {
    "required": ["storage.local", "ui.toast"],
    "optional": ["storage.sync", "net.fetch", "ai.tools", "chat.sendCard", "ui.haptics"]
  },
  "network": {
    "allowHosts": ["connect.ombhrum.com"],
    "allowSubdomains": false,
    "allowLocalhost": false
  },
  "contributions": {
    "navRail": [{ "id": "dharma", "title": "全球法布施", "icon": "lotus", "order": 40 }],
    "slashCommands": [
      { "command": "dharma", "description": "打开全球法布施并选择回向国家", "argsHint": "[country]", "handler": "slash:dharma" },
      { "command": "zen", "description": "进入禅房静修与计次", "argsHint": "[minutes]", "handler": "slash:zen" }
    ],
    "messageCards": [
      { "cardType": "com.fabushi.global-dharma.offering", "title": "功德回向卡片", "schemaPath": "ui/schema.json" }
    ],
    "contextInspector": [
      { "id": "merit-summary", "title": "今日法布施统计", "schemaPath": "ui/schema.json" }
    ],
    "floatingPip": { "enabled": true, "defaultWidth": 360, "defaultHeight": 480 },
    "aiTools": [
      {
        "name": "dedicate_merit",
        "description": "Record a merit dedication for a country or worldwide.",
        "inputSchema": { "type": "object", "properties": { "country": { "type": "string" }, "sutra": { "type": "string" } } },
        "outputSchema": { "type": "object" },
        "riskLevel": "low",
        "requiresApproval": false
      }
    ],
    "skills": [{ "slug": "global-dharma", "path": "skills/SKILL.md" }],
    "workflows": [{ "id": "daily-merit-dedication", "path": "workflows/daily_merit_dedication.json" }],
    "hooks": [{ "event": "chat.message.rendered", "handler": "hook:on_message" }]
  },
  "compat": {
    "botUsername": "fabushi_bot",
    "shortName": "dharma",
    "peerTypes": ["users", "groups", "channels"]
  }
}
```

#### 4. 规范能力字典（Deny-by-Default）与 `MiniAppPermission` 映射

| 规范能力 ID (`fabushi.app/v1`) | 对应 `MiniAppPermission` | 风险级别 | 宿主强制策略 |
|---|---|---|---|
| `identity.read` / `theme.read` | `Identity` / `Theme` | Low | 仅返回最小化匿名/当前会话用户信息与主题色板 |
| `ui.toast` / `ui.modal` / `ui.chrome` / `ui.haptics` | `Notifications` / `Haptics` | Low | 宿主 UI 控制；文本长度有界与转义 |
| `ui.openExternal` | `OpenExternal` | Medium | URL 经 `browser_policy` 校验，禁 `javascript:`/`file:`/`data:`，需用户点击手势 |
| `storage.local` / `storage.sync` | *(扩展能力)* | Low | 按 `app_id` 强隔离；`storage.sync` 严格执行 1024 键 / 128B / 4096B / 5MB 配额 |
| `vault.secrets` | *(扩展能力)* | High | 独占 Keyring 命名空间 `com.fabushi.app.<app_id>`，禁跨应用读取、禁退化内存密钥 |
| `net.fetch` | `ServiceCall` | High | 仅限 `manifest.network.allowHosts` + `browser_policy::network` DNS/重定向 SSRF 复检 |
| `chat.readContext` / `chat.sendCard` / `chat.sendMessage` | `ReadConversation` / `SendMessage` | High | 仅限当前授权会话；`chat.sendMessage` 可触发 `ApproveOnce` 确认 |
| `ai.tools` / `ai.invoke` | *(扩展能力)* | Medium / High | 工具入参严禁携带信任提权字段；高风险工具强制经 `ApprovalLedger` 值绑定审批 |
| `workflow.trigger` | *(扩展能力)* | Medium | 仅允许触发本应用声明的 `workflows/*.json`，受 `DurableWorkflowEngine` 管控 |
| `clipboard.read` / `clipboard.write` | `ClipboardRead` / `ClipboardWrite` | Medium | `clipboard.read` 需显式授权并审计 |
| `media.camera` / `media.microphone` / `device.location` | `Camera` / `Microphone` / `Location` | High | 需 OS 级权限 + 应用授权双重校验；平台无硬件时返回 `-32003` |
| `payments` | `Payments` | Critical | 必须走宿主原生态支付确认与 `AuthBearer` 验单链路（严禁绕过 R3） |

---

### 支柱二：统一宿主桥接协议（`fabushi.host.v1`）与能力协商

#### 1. 信封格式（JSON-RPC 2.0 兼容）

- **App → Host 请求**：
  ```json
  { "protocol": "fabushi.host.v1", "id": "req-01", "appId": "com.fabushi.global-dharma", "method": "storage.sync.set", "params": { "items": { "zen_count": "108" } } }
  ```
- **Host → App 成功响应**：
  ```json
  { "protocol": "fabushi.host.v1", "id": "req-01", "ok": true, "result": { "revision": 42 } }
  ```
- **Host → App 错误响应**：
  ```json
  { "protocol": "fabushi.host.v1", "id": "req-01", "ok": false, "error": { "code": -32001, "kind": "PERMISSION_DENIED", "message": "Capability 'net.fetch' is not granted", "details": { "capability": "net.fetch" } } }
  ```
- **Host → App 主动推送事件**：
  ```json
  { "protocol": "fabushi.host.v1", "event": "host.themeChanged", "payload": { "colorScheme": "dark", "bgColor": "#0B0E14" } }
  ```
  标准事件枚举：`host.themeChanged`、`host.viewportChanged`、`host.visibilityChanged`、`host.takeoverChanged`、`host.syncUpdated`、`host.aiToolInvoke`。

#### 2. 规范方法目录与标准错误码

| 命名空间 | 方法清单 | 关键行为与兼容性 |
|---|---|---|
| `host.*` | `host.getCapabilities`, `host.getContext` | 启动握手返回 `{ hostApiVersion, platform, appId, grantedCapabilities, unsupportedCapabilities, deniedCapabilities, offline, theme, locale }` 及 `Telegram.WebApp.initData` 兼容上下文。 |
| `storage.local.*` | `.get`, `.set`, `.remove`, `.keys` | 设备私有本地 KV，零网络依赖，即时落盘。 |
| `storage.sync.*` | `.get`, `.set`, `.remove`, `.keys` | 跨设备 LWW 同步 KV，1:1 遵循 Telegram CloudStorage 限额（1024 键 / 128B 键 / 4096B 值 / 5MB 总计）。 |
| `vault.*` | `vault.get`, `vault.set`, `vault.delete` | 应用隔离密文保险箱（OS Keyring / 加密存储）。 |
| `net.*` | `net.fetch` | 宿主代发 HTTP（强制 `allowHosts` + `SafeHttpPolicy` SSRF 防护 + 响应体有界读取）。 |
| `ui.*` | `ui.toast`, `ui.modal`, `ui.setChrome`, `ui.haptics`, `ui.openExternal`, `ui.close` | 统一宿主壳层控制（主/副按钮、返回键、顶栏色、震动反馈），兼容 `Telegram.WebApp.MainButton` 等调用。 |
| `chat.*` | `chat.sendCard`, `chat.sendData` | 发送 L1 动态卡片到会话；`chat.sendData` 100% 兼容 `Telegram.WebApp.sendData`。 |
| `ai.*` | `ai.registerTools`, `ai.unregisterTools`, `ai.emitState` | WebMCP 动态注册工具到 `FabushiToolCatalog`，向伴随 Agent 发布结构化可读状态。 |
| `workflow.*` | `workflow.trigger` | 触发包内声明的 `DurableWorkflow`。 |

**锁定错误码**：`-32600 INVALID_REQUEST`、`-32601 METHOD_NOT_FOUND`、`-32602 INVALID_PARAMS`、`-32603 INTERNAL_ERROR`、`-32001 PERMISSION_DENIED`、`-32002 APPROVAL_REQUIRED`、`-32003 CAPABILITY_UNSUPPORTED`、`-32004 NETWORK_BLOCKED`、`-32005 QUOTA_EXCEEDED`、`-32006 APP_QUARANTINED`、`-32007 INTEGRITY_FAILED`、`-32008 TIMEOUT`、`-32009 OFFLINE_UNAVAILABLE`。

#### 3. 能力协商与优雅降级策略

安装与启动时，`manifest.rs` 计算 `NegotiatedCapabilities`：
- 若 `capabilities.required` 中任意一项不被当前平台支持 → **阻止安装/启动并给出明确原因**；
- 若 `capabilities.optional` 中某项不被当前平台支持（例如桌面端无 `ui.haptics`、离线态无 `net.fetch`）→ 归入 `unsupportedCapabilities`，允许正常运行；调用时返回 `-32003 CAPABILITY_UNSUPPORTED` / `-32009 OFFLINE_UNAVAILABLE`，SDK 提供 `client.supports(cap)` 辅助优雅降级。

---

### 支柱三：双层 UI 渲染体系（L1 原生声明式 + L2 离线沙盒 Web/Canvas/WASM）

| 渲染层级 | 数据来源 | 目标载体与渲染引擎 | 典型适用场景 | 性能与安全特性 |
|---|---|---|---|---|
| **L1 原生声明式 UI** | `ui/schema.json` 或运行时动态产出的 `MiniAppUiSchema` | Desktop GPUI 原生组件、iOS SwiftUI、Android Jetpack Compose、Web/Extension React (`DeclarativeCardView`) | 聊天流内交互式消息卡片（`messageCards`）、侧栏上下文面板（`contextInspector`）、极速离线控制面板 | 零 WebView 启动开销（< 5ms）、100% 原生主题/字体/无障碍适配、无任意 JS 攻击面 |
| **L2 离线沙盒 Web/Canvas/WASM** | 包内 `ui/web/*`（入口 `ui/web/index.html`） | Desktop `WKWebView`/WebView2、iOS `WKWebView` (`WKURLSchemeHandler`)、Android `WebView` (`WebViewAssetLoader`)、Chrome Extension 沙盒 iframe + Blob URL | 2D/3D 地球渲染、禅房动画、富文本/图表/交互工作台 | 本地 `fabushi-app://<app_id>/<rel_path>` 校验后直接响应字节流；严格 CSP `default-src 'self' fabushi-app:; script-src 'self' 'wasm-unsafe-eval'; object-src 'none'`；断网全功能可用；兼容在线 `fallbackWebUrl` 与 `Telegram.WebApp` |

> **桌面端布局契约保护**：桌面端将已安装应用接入 `AppStoreHubView`（`crates/gpui_telegram_desktop/src/views/content_hub/app_store_view.rs`）、侧栏快捷入口与 Context Inspector 时，严禁改动 R5 锁定的 9 个 `pub const` 布局常量（如 `NAV_RAIL_WIDTH = 52.0`、`DRAWER_WIDTH = 320.0`）。

---

### 支柱四：便携沙盒逻辑运行时（WASM + 资源配额）

为使 `.fapp` 在**未打开 WebView UI 时**（例如用户输入 `/dharma` 斜杠命令、Agent 调用 `dedicate_merit` AI 工具、后台触发 `hook`）仍可安全、离线、跨平台执行确定性业务逻辑，引入 `logic/plugin.wasm`：

1. **标准 WASM ABI（与旗舰 `fabushi_miniapp_wasm` 向后兼容）**：
   - 规范导出：`fabushi_app_alloc(len: u32) -> u32`、`fabushi_app_dealloc(ptr: u32, len: u32)`、`fabushi_app_invoke(ptr: u32, len: u32) -> u32`、`fabushi_app_result_len() -> u32`
   - 兼容导出：`wasm_alloc`、`wasm_dealloc`、`fabushi_wasm_dispatch`、`fabushi_wasm_result_len`
   - 输入/输出均为有界 UTF-8 JSON（单次调用请求 ≤ 256 KiB、响应 ≤ 1 MiB）。
2. **零 JIT / W^X 跨端兼容**：
   - `fabushi_harness::apps::runtime::WasmLogicRuntime` 校验 WASM 魔数（`\0asm\x01\0\0\0`）、段结构完整性与禁止导入表（拒绝任意 WASI 文件/网络宿主机导入，仅允许宿主机注入的安全桥接调用）。
   - 桌面与移动端不依赖动态 JIT 代码生成，满足 iOS Hardened Runtime / App Store 3.3.2 规范；Web/Extension 端运行于隔离 Web Worker 中的浏览器原生 `WebAssembly.instantiate`，配合可中断超时器。
3. **硬性资源预算**：
   - 指令/步数 Fuel 上限（默认 `5,000,000` steps/call）；
   - 线性内存上限（默认 `32 MiB`，最多 512 WASM pages）；
   - 单次执行墙钟超时（默认 `3,000 ms`），超时立即中止并计入健康度统计，返回 `-32008 TIMEOUT`。

---

### 支柱五：宿主深度扩展点与 AI 原生融合

`.fapp` 安装激活后，由 `fabushi_harness::apps::runtime` 统一向宿主注册声明式扩展点，卸载或熔断（`Quarantined`）时原子回收：

1. **UI 壳层扩展点**：
   - `navRail`：在左侧导航栏挂载应用图标（遵循现有 `52px` 导航轨宽契约）；
   - `slashCommands`：自动并入聊天输入栏 `/` 自动补全与命令路由；
   - `messageCards`：注册自定义 `cardType`，聊天消息气泡渲染 L1 原生交互卡片；
   - `contextInspector`：在右侧 `320px` Context Inspector 抽屉提供实时状态面板；
   - `floatingPip`：支持脱离当前会话的悬浮小窗（如禅房静修计时伴随聊天）。
2. **AI-Native 工具与技能融合**：
   - `aiTools`：经 `sanitize_tool_arguments`（剥离全部 `UNTRUSTED_ARG_TRUST_FIELDS` 防 LLM 入参提权）后注册为 `ToolSource::App(app_id)` 进入 `FabushiToolCatalog` 延迟目录（Tier-2 BM25 按需发现），避免上下文膨胀；调用时以命名空间 `app:<slug>:<tool_name>` 路由至 `logic/plugin.wasm` 或活跃 WebMCP 桥接。
   - `skills`：包内 `skills/SKILL.md` 安装前强制通过 `fabushi_harness::skills::scan_skill_content`（拦截 Prompt Injection、BiDi 不可见字符、`curl | sh`、宿主机凭据窃取），通过后以只读受控来源加入渐进技能索引（受 `SkillIndexBudget` 条数与 Token 预算约束）。
   - `workflows`：包内 `workflows/*.json` 校验通过后注册至 `DurableWorkflowEngine`（4 原语：`Trigger`/`Run`/`AiStep`/`Approval`），支持零 Token 定时/事件驱动执行及移动端 `HumanCheckpoint` 人工接管横幅（`host.takeoverChanged`）。

---

### 支柱六：安全模型、威胁矩阵与权限差分门禁（Permission Diff Gate）

#### 1. 威胁模型与纵深防御矩阵

| 威胁编号 | 攻击面 / 威胁场景 | 风险等级 | 架构强制防线 | 验证验收用例 |
|---|---|---|---|---|
| **TH-01** | **Zip-Slip / 路径穿越 / 符号链接逃逸**：恶意 `.fapp` 含 `../../.ssh/authorized_keys` 或 symlink | P0 | `package.rs` & TS/Extension 解包器统一拒绝绝对路径、`..`、`\`、NUL、symlink、重复路径；所有写入经 `canonicalize` 前缀锚定在 `staging/` 内 | 构造含 `../evil` 的 `.fapp`，安装必须 Fail-Closed 拒绝且无残留文件 |
| **TH-02** | **Zip-Bomb 磁盘/内存耗尽**：极高压缩比伪造条目撑爆内存或磁盘 | P0 | 边读边计流式限流：单文件 ≤ 32 MiB、总解压 ≤ 128 MiB、条目 ≤ 1024、压缩比 ≤ 100:1 | 构造超限归档，读取器立即中止返回 `QuotaExceeded` |
| **TH-03** | **包内容篡改 / 文件走私**：修改 `ui/web/index.html` 或追加未列于清单的额外脚本 | P0 | `integrity.sha256` 常量时间比对 + 双向全覆盖检查（不允许未记录文件，不允许缺失文件）+ `signature.ed25519` 验签 | 修改包内任意 1 字节或注入 1 个未清单文件，校验必报 `-32007 INTEGRITY_FAILED` |
| **TH-04** | **升级期静默提权（Silent Privilege Escalation）**：`v1.0` 仅要 `storage.local`，`v1.1` 偷加 `vault.secrets` 或新 `allowHosts` | P0 | **Permission Diff Gate**：升级时计算 `PermissionDiffReport`，只要新增任意 `required`/`optional` 能力、新增任意 `allowHosts` 或 `trustTier` 降级，`approved_diff=false` 时硬拒绝 | 升级包新增 `net.fetch` 或 `evil.com` 主机，未显式确认必阻止安装 |
| **TH-05** | **SSRF / DNS Rebinding / 云元数据窃取**：`net.fetch` 请求 `127.0.0.1`、`169.254.169.254`、`0x7f000001` 或 302 跳转内网 | P0 | `net.fetch` 必须先匹配 `manifest.network.allowHosts`，再全量经 `browser_policy::network` + `SafeHttpClient` 做 DNS 解析后与逐跳重定向复检 | 请求未列白名单域名、十六进制回环 IP 或 302 内网跳转必返 `-32004 NETWORK_BLOCKED` |
| **TH-06** | **打包 Skill 携带 Prompt Injection / 恶意 Shell**：恶意 `skills/SKILL.md` 诱导 Agent 窃取密钥或执行破坏性命令 | P0 | 安装阶段强制调用 `skills::scan_skill_content`，`Blocked` 级别直接中止整个 `.fapp` 安装并清理 `staging/` | 打包带 `curl \| sh` 或注入指令的 `SKILL.md`，安装必被阻断 |
| **TH-07** | **跨应用存储 / Keyring 越权读取**：App A 伪造 `appId` 读取 App B 的 `storage.sync` 或 `vault.secrets` | P0 | 宿主侧绑定会话 `app_id`（不采信请求体伪造的 `appId` 覆盖）；SQLite 表按 `(app_id, key)` 隔离；Vault 强制前缀 `com.fabushi.app.<app_id>` 且生产禁 `InMemoryKeyringProvider` | App A 尝试用 App B 的 `appId` 调 `storage.local.get`/`vault.get`，必返 `-32001` 或隔离空值 |
| **TH-08** | **LLM 工具入参提权 / 重复放行**：AI 调用应用工具时在 JSON 入参注入 `approveNode`/`allowedRoots` | P0 | `HostBridgeDispatcher` 复用 `sanitize_tool_arguments` 剥离信任字段；高危工具走 `ApprovalLedger` 值绑定一次性 `ApproveOnce` | 入参带 `userControlled: true` 仍需真实审批，二次执行必重新拦截 |
| **TH-09** | **恶意死循环 / 崩溃循环拖垮宿主**：应用持续 panic / OOM / 渲染崩溃 | P1 | WASM Fuel/内存/超时硬限 + **Circuit Breaker**（滑动窗口内连续崩溃 3 次自动转 `Quarantined`/`SafeDisabled`，释放槽位并阻断后续调用） | 模拟 3 次崩溃触发熔断，后续 RPC 返回 `-32006 APP_QUARANTINED` |

#### 2. Permission Diff Gate 升级裁决流

```mermaid
flowchart LR
    NewPkg["候选升级包\n(appId, toVersion)"] --> Verify["1. 解包上限 + integrity.sha256\n+ Ed25519 验签 + Skill 扫描"]
    Verify -->|失败| Abort["清理 staging/\nFail-Closed 拒绝"]
    Verify -->|通过| Diff["2. compute_permission_diff(\noldManifest, newManifest)"]
    Diff --> Check{"addedRequired != []\n|| addedOptional != []\n|| addedHosts != []\n|| trustTier 降级?"}
    Check -->|否 (权限不变或收缩)| AutoPromote["3. 静默平滑升级\n写入非活跃槽位并原子切换"]
    Check -->|是 (requiresUserApproval=true)| Gate{"approved_diff == true?"}
    Gate -->|否| Prompt["阻断安装\n返回 PermissionDiffReport\n驱动原生/Web 权限差分确认弹窗"]
    Gate -->|是| AutoPromote
```

---

### 支柱七：事务型 A/B 双槽安装器、原子回滚与崩溃熔断

#### 1. 本地目录与状态拓扑（Desktop / CLI / Mobile Rust Core）

```text
~/.fabushi/apps/
├── registry.db                        # SQLite WAL (0600 权限)，记录已安装元数据、激活槽位、健康计数、同步游标
└── <app_id>/
    ├── active.json                    # 原子写入 (write_file_atomic): { activeSlot: "slot-a", previousSlot: "slot-b", activeVersion, previousVersion, updatedAt }
    ├── staging/                       # 临时解包与校验区，失败立即清理
    ├── slots/
    │   ├── slot-a/                    # 不可变已验证内容 (manifest.json, integrity.sha256, logic/, ui/, skills/, workflows/, assets/)
    │   └── slot-b/                    # 上一稳定版本保留槽位（支持毫秒级原子回滚）
    └── data/
        └── storage.db                 # 应用隔离 SQLite (0600 权限): storage.local + storage.sync + delta_log
```

*(Chrome MV3 Extension / Web 端采用 1:1 等价的 IndexedDB 对象库：`fapp_registry`、`fapp_slots`（双槽二进制资产 Blob）、`fapp_storage_local`、`fapp_storage_sync`、`fapp_sync_outbox`。)*

#### 2. 事务生命周期与状态机

```mermaid
stateDiagram-v2
    [*] --> Staging: install(fapp_bytes)
    Staging --> Verified: 完整性 + 签名 + 静态扫描 + Diff Gate 通过
    Staging --> [*]: 校验失败 (清理 staging/)
    Verified --> Active: 写入非活跃槽位 -> 冒烟验证 -> 原子翻转 active.json
    Active --> Active: 升级成功 (旧活跃槽自动变为 previousSlot)
    Active --> RolledBack: rollback() -> 原子切回 previousSlot
    RolledBack --> Active: 恢复运行
    Active --> Quarantined: 窗口内连续崩溃 >= 3 次 (Circuit Breaker)
    Quarantined --> Active: 用户显式回滚或确认重启用
    Active --> Uninstalled: uninstall(purge_data)
    Quarantined --> Uninstalled: uninstall(purge_data)
    Uninstalled --> [*]
```

---

### 支柱八：Local-First 存储与跨设备多端同步

#### 1. 存储分层与 LWW 增量同步模型

- **`storage.local`**：设备私有 KV，永不上云，用于缓存大型离线索引、渲染偏好与本地会话态。
- **`storage.sync`**：跨设备同步 KV，严格维持与 `miniapp_contracts.rs` 1:1 的配额常量：
  - `CLOUD_STORAGE_MAX_KEYS = 1024`
  - `CLOUD_STORAGE_MAX_KEY_BYTES = 128`
  - `CLOUD_STORAGE_MAX_VALUE_BYTES = 4096`
  - `CLOUD_STORAGE_MAX_TOTAL_BYTES = 5 * 1024 * 1024`（5 MiB）
- **冲突解决规则（确定性 LWW）**：每条变更记录 `{ key, value?, deleted, revision, updatedAtMs, deviceId }`；合并时按 `(updatedAtMs, deviceId)` 字典序确定性胜出，确保 Desktop / iOS / Android / Extension 离线编辑后多端最终强一致且无时钟回拨丢数。

#### 2. 服务端规范 HTTP API（`/api/v1/fabushi/apps/*`）

全部路由遵循 `AGENTS.md` 品牌铁律统一挂载在 `/api/v1/fabushi/apps/*` 下，用户态接口统一经 `AuthBearer` 鉴权（严禁任何 `UserId(10001)` 回退）：

| 方法与路径 | 鉴权 | 请求 / 查询参数 | 响应契约与关键头 |
|---|---|---|---|
| `GET /api/v1/fabushi/apps/catalog` | 可选 | `?q=&category=&platform=&trustTier=` | `200 JSON`: `{ schemaVersion: 1, etag, items: [FabushiAppCatalogEntry] }`（内置旗舰 `com.fabushi.global-dharma`） |
| `GET /api/v1/fabushi/apps/catalog/{app_id}` | 可选 | 路径参数 `app_id` | `200 JSON`: 应用详情、完整 `manifest`、可用版本列表、`sha256`、`signatureKeyId`、`sizeBytes`、`downloadUrl` |
| `GET /api/v1/fabushi/apps/packages/{app_id}/{version}.fapp` | 可选 | 路径参数 `app_id`, `version` | `200 Binary`: `Content-Type: application/vnd.fabushi.app+zip`, `X-Fabushi-Package-Sha256`, `ETag`, `Cache-Control: public, max-age=31536000, immutable` |
| `POST /api/v1/fabushi/apps/packages` | `AuthBearer` | 原始 `.fapp` 字节流或 multipart | 服务端执行完整 `fabushi_harness::apps::package` 验签、哈希、静态扫描后入库，返回 `201 JSON` |
| `GET /api/v1/fabushi/apps/installed` | `AuthBearer` | — | `200 JSON`: `{ revision, updatedAt, apps: [InstalledAppDesiredState] }`（账户级跨设备期望安装清单） |
| `PUT /api/v1/fabushi/apps/installed` | `AuthBearer` | `{ baseRevision, apps: [InstalledAppDesiredState] }` | 乐观版本检查 + 合并返回最新期望清单（触发多端同步拉取） |
| `DELETE /api/v1/fabushi/apps/installed/{app_id}` | `AuthBearer` | 路径参数 `app_id` | 写入卸载 Tombstone（带递增 `revision`），使其他设备同步卸载 |
| `GET /api/v1/fabushi/apps/{app_id}/sync` | `AuthBearer` | `?sinceRev=<u64>` | `200 JSON`: `AppSyncDeltaBatch { appId, baseRevision, headRevision, entries }` |
| `POST /api/v1/fabushi/apps/{app_id}/sync` | `AuthBearer` | `AppSyncDeltaBatch` | 服务端校验 5MB/1024键配额并执行 LWW 合并，返回新 `headRevision` 与对端增量 `entries` |

---

## 4. 跨平台运行时矩阵与移动端 UniFFI 架构

### 4.1 四端运行时能力与隔离机制对照

| 维度 | Desktop (GPUI: macOS/Linux/Win) | iOS (SwiftUI + UniFFI) | Android (Kotlin/Compose + UniFFI) | Web / Chrome MV3 Extension |
|---|---|---|---|---|
| **包存储与 A/B 槽** | `~/.fabushi/apps/<id>/slots/{a,b}` (`fabushi_harness::apps::installer`) | App Sandbox `Application Support/fabushi/apps/` (Rust Core via UniFFI) | App Internal Storage `filesDir/fabushi/apps/` (Rust Core via UniFFI) | IndexedDB (`fapp_registry` + `fapp_slots` Blob Store) |
| **完整性与验签** | Rust `sha2` + `subtle` + `ed25519-dalek` | 同款 Rust Core (UniFFI) | 同款 Rust Core (UniFFI) | WebCrypto / 纯 TS SHA-256 + Ed25519 验证 |
| **L1 声明式 UI** | GPUI 原生组件 (`webview_widget_renderer.rs`) | SwiftUI `FabushiDeclarativeUiView` | Jetpack Compose `FabushiDeclarativeUi` | React `DeclarativeCardView.tsx` |
| **L2 离线 Web 容器** | `WKWebView` / WebView2 + `fabushi-app://` | `WKWebView` + `WKURLSchemeHandler` (`FabushiAppSchemeHandler.swift`) | `WebView` + `WebViewAssetLoader` / `shouldInterceptRequest` (`FabushiAppAssetLoader.kt`) | 沙盒 `iframe` + 校验后离线 Blob/资源拦截 |
| **桥接通道 (`fabushi.host.v1`)** | 宿主 IPC / `WKScriptMessageHandler` | `webkit.messageHandlers.fabushiHost` | `@JavascriptInterface window.FabushiNativeBridge` | Origin 校验 `window.postMessage` + Service Worker RPC |
| **便携逻辑 WASM** | `WasmLogicRuntime` (有界无 JIT) | 同款 Rust Core (无 JIT，100% 合规 App Store 3.3.2) | 同款 Rust Core (无 JIT) | 隔离 Web Worker + 浏览器 `WebAssembly` (带超时中断) |
| **密钥与凭据隔离** | 原生 OS Keyring (`keyring` v3) | iOS Keychain (via Rust/Swift 桥接) | Android Keystore (via Rust/Kotlin 桥接) | `chrome.storage.session` / 加密本地存储 |
| **同步存储** | SQLite WAL (`0600`) + 后台增量同步 | 同款 Rust Core SQLite WAL + 增量同步 | 同款 Rust Core SQLite WAL + 增量同步 | IndexedDB `fapp_storage_sync` + Outbox 队列 |

### 4.2 移动端 UniFFI 统一边界（`sdk/mobile/uniffi/fabushi_app_core.udl`）

`crates/fabushi_harness/src/apps/mobile_ffi.rs` 导出线程安全核心对象 `FabushiMobileAppCore`，与 SwiftUI (`sdk/mobile/ios/`) 及 Kotlin (`sdk/mobile/android/`) 保持 1:1 签名锁定：

| UniFFI 方法签名 | 职责说明 |
|---|---|
| `constructor(data_dir: string, platform: string)` | 初始化本地 A/B 安装器、SQLite 同步存储与安全策略上下文（`platform` 为 `"ios"` 或 `"android"`） |
| `inspect_package(fapp_bytes: bytes) -> string` | 离线解析并返回 JSON：清单摘要、验签状态、静态安全扫描报告、`PermissionDiffReport` |
| `install_package(fapp_bytes: bytes, approved_diff: boolean) -> string` | 执行完整事务安装（未批准差分时拒绝），返回 JSON `InstalledAppRecord` |
| `rollback_app(app_id: string) -> string` | 原子切回 `previousSlot`，返回更新后的 `InstalledAppRecord` JSON |
| `uninstall_app(app_id: string, purge_data: boolean) -> boolean` | 卸载槽位并按需清除隔离数据 |
| `list_installed_apps() -> string` | 返回全部已安装应用状态、版本、槽位、健康度与扩展点 JSON 列表 |
| `resolve_asset(app_id: string, rel_path: string) -> MobileAssetPayload` | 从激活槽位读取并校验资源，返回 `{ bytes, mime_type, csp_header, sha256 }` 供 `WKURLSchemeHandler` / `WebViewAssetLoader` 零落地直接响应 |
| `dispatch_bridge_rpc(app_id: string, request_json: string) -> string` | 执行 `fabushi.host.v1` JSON-RPC 鉴权、配额与业务分发，返回标准响应 JSON |
| `get_declarative_ui(app_id: string) -> string` | 返回 L1 `MiniAppUiSchema` JSON 供 SwiftUI / Jetpack Compose 原生渲染 |
| `export_sync_deltas(app_id: string, since_rev: u64) -> string` / `merge_sync_deltas(app_id: string, batch_json: string) -> string` | 导出本地待上行 LWW 增量 / 合并远端服务端下发增量 |
| `record_app_crash(app_id: string, reason: string) -> string` | 记录 WebView/逻辑崩溃并触发熔断判定，返回更新后的健康状态 JSON |

---

## 5. 双栈开发者 SDK 与 CLI 工具链

### 5.1 Rust SDK（`sdk/rust/` → `fabushi_app_sdk` `v1.0.0`）

- 面向高性能离线计算、图形/游戏/本地加密及跨端核心逻辑的 `.fapp` 开发者（亦为旗舰应用同源技术栈）。
- 核心能力：
  - `manifest`：`FabushiAppManifestBuilder`（编译期友好构造与本地验证 `fabushi.app/v1`）；
  - `bridge`：`HostBridgeRequest` / `HostBridgeResponse` 强类型编解码器与 `fabushi.host.v1` 方法构造器；
  - `ui`：L1 `MiniAppUiSchema` 链式构造器（Header、Badge、MetricCard、TextInput、Toggle、Counter、ListItem、Button）；
  - `wasm_abi`：标准 `fabushi_app_alloc` / `fabushi_app_dealloc` / `fabushi_app_invoke` 宏与内存安全封装；
  - 独立工程隔离，零污染主仓 `Cargo.toml` 账本与 `crates/browser-policy/Cargo.toml`。

### 5.2 TypeScript SDK（`sdk/typescript/` → `@fabushi/app-sdk` `v1.0.0`）

- 面向 Web / React / Canvas 生态开发者，**零运行时外部依赖**，直接基于 Node 22 原生 `crypto`（SHA-256 + Ed25519）与 `zlib`：
  - `manifest.ts`：`fabushi.app/v1` 完整 TypeScript 类型、严格运行时校验器与 `computePermissionDiff`；
  - `bridge.ts`：`FabushiHostClient`（自动探测 `postMessage` / iOS `webkit.messageHandlers.fabushiHost` / Android `window.FabushiNativeBridge` / Web Worker），支持能力探测降级、`storage.local` / `storage.sync`、`ai.registerTools`（WebMCP）、`net.fetch`、以及 `window.Telegram.WebApp` 双向兼容垫片；
  - `ui_schema.ts`：强类型 L1 `MiniAppUiSchema` 构造器；
  - `packager.ts` + `cli.mjs`：纯 Node 确定性 `.fapp` 脚手架与打包/Ed25519 签名/验签/检查/本地模拟工具（`init`、`pack`、`verify`、`inspect`、`dev-sim`）。

### 5.3 官方 CLI 子命令（`crates/gpui_telegram_cli` → `fabushi app ...`）

由 `fabushi_harness::apps` 直接驱动，**严守 H5 绝不反向依赖 `gpui_telegram_desktop`**：
- `fabushi app init <dir> --id <app_id> --name <name>`：生成标准 `.fapp` 项目模板；
- `fabushi app pack <dir> --out <file.fapp> [--key <ed25519.key>]`：确定性打包并生成 `integrity.sha256`（可选签名）；
- `fabushi app sign <file.fapp> --key <ed25519.key> --key-id <id>`：签发 `signature.ed25519`；
- `fabushi app verify <file.fapp> [--pubkey <hex>]`：离线校验包上限、哈希、签名、清单与静态扫描；
- `fabushi app install <file.fapp> [--approve-diff]`：本地 A/B 槽安装；
- `fabushi app list` / `fabushi app info <app_id>`：查看已安装清单、激活槽位与健康状态；
- `fabushi app rollback <app_id>` / `fabushi app uninstall <app_id> [--purge-data]`：事务回滚与卸载；
- `fabushi app pack-flagship --out <file.fapp>`：一键确定性构建官方旗舰包“全球法布施 / 禅房”。

---

## 6. 旗舰应用改造方案：“全球法布施 / 禅房”（`com.fabushi.global-dharma` `v1.4.0`）

### 6.1 现状盘点与改造目标

- **现有实现**：
  - `crates/fabushi_miniapp/`（`v1.3.0`）：纯 Rust 状态机（`state.rs`）、国家坐标（`countries.rs`）、经文与功德包（`sutras.rs`）、成就系统（`achievements.rs`）、2D/3D 地球与禅房绘制指令（`scene_math.rs`），内嵌 `earth_texture.jpg`、`home_world_lightfield.webp`、`zen_room_backdrop_2d.webp`、`concap.csv`、`r2-files-list.json`、`fabushi_miniapp.wasm`、`hosted_bundle.html`。
  - `crates/fabushi_miniapp_wasm/`：C-ABI WASM 适配层与 `host_shell.html`（当前硬编码 `/api/v1/fabushi-miniapp/assets/*` 与仅支持 `Telegram.WebApp`）。
- **改造目标**：
  1. **保留 100% 向后兼容**：既有 `fabushi_miniapp_server`、`publish_fabushi_miniapp`、在线 `/miniapps/*` 路由及所有既有公开 API/测试零破坏。
  2. **升级为官方首个可安装旗舰 `.fapp`**（`com.fabushi.global-dharma` `v1.4.0`）：
     - 离线资产路径自适配：在 `fabushi-app://com.fabushi.global-dharma/...` 离线模式下直接从本地已验签资产加载地球贴图、光场、禅房背景、国家 CSV 与 WASM；在在线 URL 模式下自动回退 `/api/v1/fabushi-miniapp/assets/...`。
     - 双协议桥接：优先接入 `fabushi.host.v1`（`storage.local` 瞬时保存禅修计次与锁定法门、`storage.sync` 跨设备同步修行记录与回向目标、`ui.setChrome`/`ui.toast`/`ui.haptics`、`ai.registerTools`），当宿主机仅提供 `Telegram.WebApp` 时平滑回退。
     - **完整宿主扩展点贡献**：
       - `navRail`：侧栏快捷入口“全球法布施”；
       - `slashCommands`：`/dharma [country]`、`/zen [minutes]`；
       - `messageCards`：实时“功德回向卡片”（L1 `MiniAppUiSchema`）；
       - `contextInspector`：“今日法布施统计”面板（展示今日回向国家、静修时长、连胜成就）；
       - `aiTools`：`dedicate_merit`、`select_country`、`open_zen_room`、`get_offering_summary`（4 个低风险结构化 WebMCP 工具）；
       - `skills/SKILL.md`：经静态扫描洁净通过的修行伴侣技能说明；
       - `workflows/daily_merit_dedication.json`：每日定时功德回向零 Token `DurableWorkflow`。
     - 提供确定性打包入口 `build_flagship_fapp_bytes()`（以及 CLI `fabushi app pack-flagship`），供 Desktop 内置/预装、Server `/api/v1/fabushi/apps/catalog` 分发、Chrome Extension 测试与 E2E 回归共用。

---

## 7. 验证矩阵、三大门禁与双仓同步发布审计清单

### 7.1 自动化测试覆盖要求

| 测试层 | 覆盖目标与关键断言 | 执行命令（串行化锁 + 垃圾清理） |
|---|---|---|
| **Rust 核心协议与安全单测** | `fabushi.app/v1` 校验、Zip-Slip/Zip-Bomb 拒绝、1 字节篡改拒绝、Ed25519 验签/伪签拒绝、Permission Diff Gate 阻断静默提权、A/B 槽升级与回滚、Circuit Breaker 3 次崩溃熔断、SSRF/非白名单 Host 阻断、跨应用存储隔离、LWW Delta 合并、UniFFI 边界往返 | `flock /tmp/fabushi-cargo.lock cargo test -p gpui_telegram_proto -p fabushi_harness --lib apps -- --test-threads=2` |
| **旗舰 `.fapp` 与 CLI / Rust SDK** | 旗舰 `com.fabushi.global-dharma` 打包/验签/安装/加载全链路、`fabushi app` 全子命令、`fabushi_app_sdk` 编解码与 ABI、既有 `fabushi_miniapp` 测试零回归 | `flock /tmp/fabushi-cargo.lock cargo test -p fabushi_miniapp -p gpui_telegram_cli -- --test-threads=2` + `sdk/rust` 测试 |
| **服务端 HTTP & 桌面端集成** | `/api/v1/fabushi/apps/*` 目录、`.fapp` 下载与 `X-Fabushi-Package-Sha256`、`installed` 期望状态同步、`sync` Delta 配额与合并、桌面端编译零告警 | `flock /tmp/fabushi-cargo.lock cargo test -p gpui_telegram_server` & `cargo check -p gpui_telegram_desktop` |
| **TypeScript SDK & Mobile 契约** | `node --test` 全绿（Manifest 校验、Permission Diff、Bridge RPC 往返与降级、Node 原生 `.fapp` 打包/Ed25519 签名/篡改拦截）；SwiftUI / Kotlin / `.udl` 签名与协议 1:1 对齐核查 | `node --test sdk/typescript/**/*.test.*` |
| **Chrome MV3 Extension** | TypeScript 类型检查、`vite`/esbuild 构建、`.fapp` 管理器单测（解析/校验/Diff Gate/A-B 回滚/熔断/离线加载/同步）、`package.mjs` 打包产出 `fabushi-browser-extension-v0.3.0.zip` + `SHA256SUMS` | `npm --prefix browser-extension run typecheck && npm --prefix browser-extension run build && npm --prefix browser-extension run package` |

### 7.2 交付前必过三大门禁 + 构建卫生

每次 `cargo` 执行完毕立即回收构建垃圾，合入与发布前三大门禁必须 **100% PASS**：

```bash
python3 scripts/clean_build_garbage.py
python3 scripts/check_opencode_guardrails.py
python3 scripts/check_fabushi_harness_guardrails.py
python3 scripts/verify_ledger_closure.py --ci-without-upstream --skip-cargo
```

### 7.3 双仓同步版本升级与发布审计清单（Release Audit Checklist）

#### 仓库 A：`bhrumom/gpui-fabushi`（`v2.4.6` → **`v2.5.0`**）

- [ ] **版本锁步文件核对**：
  1. `Cargo.toml`：`[workspace.package].version = "2.5.0"`（`.github/workflows/release.yml` 的 `prepare-release` 及 macOS/Linux/Windows 冒烟测试严格校验 `Cargo.toml` 版本与 Git Tag `v2.5.0` 完全一致，并自动传播至全部 27 个 `version.workspace = true` crate 及 `Info.plist` / `--version` 输出）
  2. `crates/fabushi_miniapp/Cargo.toml`：`version = "1.4.0"`（与旗舰 `.fapp` `manifest.json` 的 `"version": "1.4.0"` 保持锁步）
  3. `crates/fabushi_miniapp_wasm/Cargo.toml`：`version = "1.4.0"`
  4. `sdk/rust/Cargo.toml`：`version = "1.0.0"`（与 `fabushi.app/v1` & `fabushi.host.v1` 锁步）
  5. `sdk/typescript/package.json`：`version = "1.0.0"`
  6. 刷新 `Cargo.lock` 匹配 `2.5.0` / `1.4.0`
- [ ] **禁碰核验**：确认 `crates/browser-policy/Cargo.toml` 仍为 `version = "0.0.1"` 且无 `{ workspace = true }`；确认 `inherited/` 零变更；确认 `TEST_INFRA.md` / `TEST_READY.md` 未破坏历史记录。
- [ ] **门禁与测试**：三大门禁全绿 + `apps` / `miniapp` / `cli` / `server` / `sdk` 全测通过 + `clean_build_garbage.py` 执行完毕。
- [ ] **发布动作**：提交清晰 Release Commit → 推送主分支 → 创建带注释标签 `git tag -a v2.5.0 -m "Fabushi v2.5.0: Installable Mini-App (.fapp) Ecosystem"` → 推送标签 `v2.5.0` → 触发 `.github/workflows/release.yml` 并核对 GitHub Release `v2.5.0`。

#### 仓库 B：`fabushi-extension/fabushi-Extension`（`v0.2.0` → **`v0.3.0`**）

- [ ] **版本锁步文件核对**：
  1. `browser-extension/package.json`：`"version": "0.3.0"`
  2. `browser-extension/package-lock.json`：根 `"version": "0.3.0"` 且 `packages[""].version = "0.3.0"`（`.github/workflows/release.yml` 执行 `npm --prefix browser-extension ci`，缺失锁步将直接导致 CI 失败）
  3. `browser-extension/public/manifest.json`：`"version": "0.3.0"`
  4. `browser-extension/scripts/package.mjs`：默认回退版本 `'0.3.0'`
  5. `browser-extension/README.md` 与根目录 `README.md`：更新 `v0.2.0` 文档引用至 `v0.3.0`
- [ ] **构建与校验**：`npm --prefix browser-extension run typecheck`、`npm --prefix browser-extension run build`、新增 `.fapp` 单测全绿、`node browser-extension/scripts/package.mjs --version 0.3.0` 成功生成 `fabushi-browser-extension-v0.3.0.zip` 与 `SHA256SUMS` 且验证 MV3 CSP 包含 `'wasm-unsafe-eval'`；确保构建产物（`dist/`、`release/`）不污染 Git 跟踪目录。
- [ ] **发布动作**：提交 Release Commit → 推送主分支 → 创建带注释标签 `git tag -a v0.3.0 -m "Fabushi Extension v0.3.0: Installable .fapp Mini-App Host"` → 推送标签 `v0.3.0` → 触发 `.github/workflows/release.yml` 并核对 GitHub Release `v0.3.0`。
