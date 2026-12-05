# PRD：Fabushi 统一 Agent Harness 深度融合与架构升级方案

- **文档日期**：2026-12-04
- **目标版本基线**：`gpui-telegram`（Fabushi `v2.2.6` → 统一 Harness 架构里程碑）
- **状态**：已实施落地并推送（M1–M6 代码与护栏全线落盘；M1–M3 全部核心/安全/融合自动化测试全绿；按用户指令停组收口并推送阶段成果）
- **核心原则**：KISS 简洁至上、单一真实内核（Single Source of Truth）、零账本破坏、P0 安全清零、全自动回归验证

---

## 1. 背景与核心问题

前期多次跨产品能力引入采用“平行新增 crate / 路由 / UI 面板”的方式，导致当前仓库（`crates/` 约 169 万行 Rust）同时堆叠了 4~5 套割裂的 Agent 运行时（`gpui_telegram_agent/hermes`、`openbot_runtime`、`orca_core/orca_bots/orca_ide`、`gpui_telegram_coding`、`opencode_core`），产生五大结构性病灶：

1. **严重重复建设与大面积空壳实现**：
   - 全仓并存 **6 套 MCP 管理器**、**4 套 Skills 加载器**、**5 套 Browser 封装**、**7 套 Memory/Vault/FTS**、**3 套 Worktree 管理器**、**5 套 Multi-Agent 编排器**、**5 套 Provider 路由**、**17+ 个碎片 SQLite DB**。
   - `openbot_runtime` 默认走字符串拼接假回答 `synthesize_turn_answer` 且 4,194 行 `browser_service.rs` 为纯内存假浏览器（截图返回 32×24 纯灰 PNG）；`orca_ide` 的 `start_worker`/`WorktreeManager`/`ComputerUseService`/`PtyMultiplexController` 均为状态机或管道模拟壳；设计最干净的 `opencode_core` 则是 0 生产依赖的孤岛。
2. **上下文熵增**：主力引擎 Hermes 每轮将 122+ 内置工具及全部外部 MCP 工具的完整 JSON Schema 全量灌入模型请求，未接入两级按需工具发现；上下文压缩存在 `profile_window` 被硬编码覆盖、`pinned` 失效、中段压缩丢图片等隐蔽缺陷。
3. **高危安全与信任边界倒置（P0）**：
   - 存在多处信任 LLM 工具入参的提权/RCE 漏洞（Hermes `delegate_subagent` 未与父权限取交集、OpenBot `save_mcp_server`/`allowedRoots`/`approveNode`/`costCredits`/`activeTurnOwner`/`userControlled` 直接采信工具入参）；
   - `browser-policy::network` 完整实现了非规范 IP/IMDS/内网 SSRF 防护却在生产代码 **0 处调用**，Hermes 与 `bot-browser` 仅靠 2 个硬编码字符串拦云元数据；
   - Chrome CDP fallback 绕过 `browser_policy::check_cdp`；Vault 原点核验与页面观察器运行在不可信网页主世界 JS 中，缺乏不可伪造的宿主侧事实校验（`BrowserHostFacts`）；
   - Hermes `ApproveOnce` 写入 `session_allowed_keys` 后从不消费移除等于永久允许；`gpui_telegram_coding` `AllowSession` 仅按命令首词放行（如批准一次 `bash` 即放行全部 `bash`）；`orca_ide` 生产默认用一次性 `InMemoryKeyringProvider` 加密磁盘文件导致重启无法解密。
4. **并发隔离与事件驱动残缺**：Hermes 并发子代理（最多 16 个）共享同一工作区与状态注册表且父取消不联动；`WatchRuntime` 除终端外均为 `sleep` 轮询；外部 CLI 驱动全链路缺超时且存在孤儿进程组泄漏。
5. **三端与品牌分裂**：Desktop `AppShell` 挂 4 套本地 Runtime 与 4 处平行面板；CLI 反向编译依赖整个 `gpui_telegram_desktop`；UI/CLI/配置目录/环境变量混杂 `Fabushi`/`Hermes`/`OpenBot`/`Orca`/`OpenCode`/`Magpie` 6 套代号；根目录 `AGENTS.md` 为 0 字节，非测试生产代码存在 32 个超过 5,000 行的巨石文件。

---

## 2. 已确认的 4 项架构边界

| 决策项 | 拍板结论 |
|---|---|
| **1. 统一品牌命名** | 统一使用自有品牌 **`Fabushi`**（核心内核 `fabushi_harness`，主配置目录 `~/.fabushi/`，环境变量主前缀 `FABUSHI_*`，Keyring 服务 `com.fabushi.*`；对外 UI、CLI、API 与文档全面清除 `Hermes`/`OpenBot`/`Orca`/`OpenCode`/`Magpie` 等旧代号，旧目录/环境变量/Keyring 保留只读回退迁移）。 |
| **2. 旧 Crate/路由收敛策略（方案 A）** | **内核彻底归一 + 薄适配层平滑过渡**：彻底删除所有平行假实现与重复核心逻辑，全部业务收束到唯一一套 `Fabushi Harness` 真内核；仅对历史路由（`/api/v1/orca/*`、`/api/v1/hermes/*` 等）与受账本/CI 保护的旧 crate 入口保留**零独立业务逻辑的薄转发适配层**。 |
| **3. 桌面端 UI 收敛** | 同步合并平行的 Bot Fusion / OpenBot Workspace / Orca Bots / Orca IDE 入口为**唯一一套 Fabushi Agent & Workspace 界面体验**，严格遵守 `check_opencode_guardrails.py` 布局常量与文件存在性契约。 |
| **4. `inherited/` 历史目录** | 严格遵循账本锁（`194 inherited/ paths` 及 Gate 6.1a/6.4/6.5），**保持原样不动**。 |

---

## 3. 不可触碰的 6 条工程保护红线（源码实证）

在全部融合重构过程中，必须 100% 满足以下 6 条硬红线（任意一条不通过即阻塞合入）：

1. **`inherited/` 原样不动**：保留 6 个 crate 对 `fabushi-messaging-core`/`mahayana-node-agent-coordinator`/`mahayana-host-runtime` 的依赖声明与 5 个 crate 的 `use` 引用（`verify_ledger_closure.py` Gate 6.1a/6.4/6.5）。
2. **3,441 条 tdesktop Ledger 零破坏**：`gpui_telegram_agent/src/wallet/*` + `assets/*`、`gpui_telegram_server/src/statistics/*` 及 `core`/`client`/`media`/`proto`/`webrtc`/`desktop` 中已映射的 1,897 个目标文件与导出 `pub` 符号不得删除或改名（Gate 6.1/6.2）。
3. **Gate 6.7 (`CAP-01..05`) 禁止裸 `pub use` 转发**：`gpui_telegram_agent/src/{acp/runner.rs, tasks/fsm.rs, mcp/registry.rs, computer/cua_executor.rs, talk/coordinator.rs}` 与 `gpui_telegram_server/src/routes/acp.rs` 等 58 条 capability 入口必须保留真实 Rust `pub struct/fn` 包装定义（≥5 行、非 `bare_pub_use_shim`）并维持从 `lib.rs` 的 `mod` 可达性。
4. **`check_opencode_guardrails.py` 6 大不变式全绿**：
   - **R1**：全仓 `crates/*/src/**/*.rs` 零 `#![allow(dead_code)]` / `#![allow(unused)]`；
   - **R2/R6**：`crates/opencode_core` 保持 `#![forbid(unsafe_code)]` 且单文件 ≤ 800 行（并接入 `fabushi_harness` 成为真正的状态机底座）；
   - **R3**：保留 `shell_observers.rs`、`shell_orca.rs`（薄兼容文件，禁用 `.expect("open OrcaDesktopRuntime")`）及 `server.rs` 带 `AuthBearer` 的 `alipay_{create,query}_order`；
   - **R4**：全仓零 Telegram 运行时域名/IP 回归；
   - **R5**：保留 6 个桌面文件中的全部 9 个锁定 `pub const` 精确名称与值（如 `apple_sidebar.rs:35` 保留 `OPENBOT_PAGE_RAIL_WIDTH: f32 = 52.0` 并新增 `FABUSHI_PAGE_RAIL_WIDTH` 别名）。
5. **发布打包兼容锚点**：`scripts/package_release.py` 维持 `gpui_telegram_desktop` 内部二进制名与 `dist/GPUI Telegram.app` 镜像，确保 Gate 6.7 `packaged_accepted` 持续通过。
6. **新代码质量红线**：新建 `crates/fabushi_harness` 严格实行单文件 **≤ 800 行**、零 `#[allow(dead_code)]`、零生产路径测试模拟开关（如 `simulate_*` 仅限 `#[cfg(test)]`）。

---

## 4. 目标架构：`Fabushi Harness` 统一设计

遵循 KISS 原则，**不把工作区拆成十几个碎片 crate**，而是通过“复用 2 个优质底层纯 crate + 新建 1 个高内聚统一内核 crate `crates/fabushi_harness` + 加固 `crates/bot-browser` + 抽离轻量 `crates/fabushi_ui_specs`”完成四层极简拓扑：

```text
┌────────────────────────────────────────────────────────────────────────────┐
│ Layer 3 — 统一三端接入面（单一品牌 Fabushi）                                │
│  • Desktop: AppShell 唯一 Arc<FabushiLocalHarness> + 统一 Workspace & UI   │
│  • Server : AppState 唯一 Arc<FabushiHarnessService> + /api/v1/fabushi/*   │
│             (旧 /api/v1/hermes/*, /api/v1/orca/* 退化为纯薄兼容转发路由)     │
│  • CLI    : fabushi <domain> <action> (彻底解除对 gpui_telegram_desktop 依赖)│
└───────────────────────────────────┬────────────────────────────────────────┘
                                    │
┌───────────────────────────────────▼────────────────────────────────────────┐
│ Layer 2 — 方案 A 薄兼容适配层（零重复核心逻辑、零假实现）                    │
│  • gpui_telegram_agent (保留 wallet/talk + Gate 6.7 真实包装，内核委托)     │
│  • openbot_runtime / orca_bots / orca_ide / gpui_telegram_coding (薄转发)   │
└───────────────────────────────────┬────────────────────────────────────────┘
                                    │
┌───────────────────────────────────▼────────────────────────────────────────┐
│ Layer 1 — 唯一统一内核：crates/fabushi_harness + 加固 crates/bot-browser   │
│  ├── brand        统一品牌/路径(~/.fabushi)/环境变量/Keyring双读迁移        │
│  ├── engine       唯一 Agent Loop + ProviderRouter + 上下文压缩与续跑       │
│  ├── tools        两级渐进式 FabushiToolCatalog (直连核心 + BM25按需发现)   │
│  ├── mcp          统一 MCP (SharedMcpPool + Loopback ToolRelay + Registry)  │
│  ├── skills       统一 Skills (渐进索引上限 + 静态扫描 + 事务安装 + 审批)    │
│  ├── security     ApprovalLedger + CapabilityToken + SafeHttp + OS Sandbox  │
│  ├── workspace    真 Git Worktree (锁+prune修复) + WorkspaceLease + DAG编排 │
│  ├── scheduler    Notify定时轮 + OS文件监听 + CDP事件订阅 + 持久化恢复      │
│  ├── coding       外部 CLI 驱动 (Claude/Codex/ACP) + SupervisedChild监管    │
│  ├── storage      3 正交库 (fabushi_state / fabushi_vault / search_cache)   │
│  └── browser_facts 宿主权威 BrowserHostFacts + 隔离世界 Observer + 围栏     │
└───────────────────────────────────┬────────────────────────────────────────┘
                                    │
┌───────────────────────────────────▼────────────────────────────────────────┐
│ Layer 0 — 复用既有高质量纯底座（零新增碎片 crate）                           │
│  • crates/browser-policy (URL/SSRF、CDP、local_fs、命令策略)                │
│  • crates/opencode_core  (#![forbid(unsafe_code)] 状态机/排队/流式原语)     │
│  • crates/fabushi_ui_specs (零 GPUI 依赖的纯头像/主题/探针校验器，解耦CLI)   │
└────────────────────────────────────────────────────────────────────────────┘
```

### 六大专业 Harness 支柱设计对照

| 支柱 | 目标实现（借鉴高标准 Harness 设计） | 解决的原项目核心短板 |
|---|---|---|
| **1. 渐进式披露与上下文治理** | 主循环仅注入 ~16 个核心直连工具 + `tool_search`/`tool_describe`/`tool_call` + 场景直连（如 3 个浏览器工具）；其余内置与外部 MCP 工具仅入精简名录，按需拉取 Schema；Skills 索引加条数/Token 上限；修正 `profile_window` 优先级、`pinned`、中段图片保留与 `[Focus:]` 前缀。 | 终结 Hermes 每轮全量灌入 122+ 内置工具与全部 MCP Schema；修复 OpenBot 机械截断与 Hermes 压缩 4 个 Bug。 |
| **2. 响应式事件驱动执行循环** | 接入 `opencode_core` 的 `Attempt`/`SessionRunState`/`QueueMachine`/`LineReveal` 防止晚到事件复活已取消回合；单一 `Notify + sleep_until` 定时轮 + OS 原生 `notify` 文件监听 + `EngineMsg`/CDP 事件订阅取代轮询；到期 Cron 并发派发并持久化 lease。 | 消除 `WatchRuntime` 轮询、`DrainScheduler` 同步假调度与串行 Cron 阻塞。 |
| **3. 真工作区隔离的多代理编排** | 修复 `worktree.rs`（加仓库级互斥锁+文件锁、`prune → list → add` 顺序）；所有子代理与 DAG worker 强持有 `WorkspaceLease`（`ReadOnlyInherit` / `GitWorktree` / `TempSandbox`）；将 `orca_ide` DAG/Mailbox/Generation Fencing 接到真实隔离执行器，父取消通过共享 `CancellationToken` 级联中止子代理。 | 终结 Hermes 并发子代理共享目录写冲突、取消断链，以及 Orca 假 worker/假 worktree。 |
| **4. 最小权限沙盒与宿主权威事实校验** | 全 URL 入口走 `browser_policy::network`（含 DNS 解析后复检与逐跳重定向校验）；Chrome CDP fallback 强制包裹 `PolicyEnforcedCdpTransport`；引入不可伪造的 `BrowserHostFacts`（CEF 协议层 / CDP `Page.getFrameTree`）取代主世界 JS 原点读取；`observer` 迁入 `IsolatedWorld` 并给不可信网页输出加随机 nonce 围栏；`ApprovalLedger` 落实一次性原子消费、禁止首词泛化、剥离所有入参信任字段；`SupervisedChild` 强制 `process_group(0)`/`killpg` + 超时 + OS 沙盒能力探测。 | 清零全部 12+ 项 P0 提权/RCE/SSRF/绕过/逃逸漏洞。 |
| **5. 面向 LLM 防错的工具契约** | `write_file`/`patch` 改为临时文件 + 原子 `rename`，补齐 `@@` 行号锚点与大文件上限；前台终端改为边读边限流；`MiniRegex` 改为线性时间 `regex` 或步数上限防 ReDoS；修复 `tool_relay`/`agent_status_hooks` 真有界行读；`browser_*` 读写操作标为非并发安全防止争抢同一浏览器；`SharedMcpPool` 保留 `stderr` 诊断并补齐 MCP `initialize` 握手；清除假多模态静默 `ok` 降级。 | 消除 OOM、文件写半截损坏、ReDoS、静默假成功与 MCP 协议不兼容。 |
| **6. 可靠持久化与原生 Keyring** | 17+ 碎片 DB 收敛为 `fabushi_state.db`（统一 `PRAGMA user_version` 迁移 + 启动期 `in_progress` 崩溃恢复）、`fabushi_vault.db`（原生 OS `keyring` v3 + 双读旧 Service ID 迁移，生产彻底禁 `InMemoryKeyringProvider` 静默回退）、`fabushi_search_cache.db`（可损坏自建 FTS5/CJK）；修复 `execute_idempotent` TOCTOU 竞态。 | 消除重启密钥丢失、崩溃永久丢任务与 17 库无事务碎片化。 |

---

## 5. P0 安全漏洞清零矩阵（M1 优先止血）

| ID | 漏洞位置 | 问题描述 | 修复验收标准 |
|---|---|---|---|
| **SEC-01** | `gpui_telegram_agent/src/hermes/mod.rs:1489` & `tools_agentic.rs:361` | 子代理直接采信 LLM `req.toolsets` 与 `max_depth`，不继承父权且 `caller_owns_bot` 默认 `true` | `child = parent ∩ requested`，`max_depth` 只减不增，强制继承父安全上下文与取消联动，单测覆盖越权拒绝 |
| **SEC-02** | `gpui_telegram_agent/src/hermes/security.rs:711-718` | `ApproveOnce` 写入 `session_allowed_keys` 后从不移除，变为会话永久放行 | 拆出独立 `single_use_approvals`（值绑定 args hash），命中一次即原子 `remove()`，二次执行必重新拦截 |
| **SEC-03** | `openbot_runtime/src/tool_router.rs:432,802,1271` & `tool_delegate.rs:151,314,638` | `save_mcp_server` 任意 stdio RCE；`allowedRoots`/`approveNode`/`costCredits`/`walletBalance`/`activeTurnOwner`/`userControlled` 直接信任工具入参 | 删除或硬忽略全部 LLM 侧信任入参；敏感注册/审批只允许宿主带 `user_initiated` 鉴权路径执行，单测验证绕过全部返回 `Forbidden` |
| **SEC-04** | `hermes/tools_web_media.rs:401` & `bot-browser/src/{orchestrator.rs:2172, cdp.rs:512}` | SSRF 仅拦 2 个字符串，放行 `127.0.0.1`/内网/十六进制 IP/302 重定向 | 全量接入 `browser_policy::network` + DNS 解析后校验 + 重定向复检（`CdpBridge::navigate` 同步校验），单测覆盖 `127.1`/`0x7f000001`/`[::1]`/`169.254.169.254`/302 全部拦截 |
| **SEC-05** | `bot-browser/src/cdp.rs:356,1092` & `observer.rs:532` | Chrome fallback 绕过 `check_cdp`；原点校验和 observer 运行在不可信网页主世界 | 新增 `PolicyEnforcedCdpTransport` 拦截 Chrome fallback；引入 `BrowserHostFacts` 协议层原点核验；`observer` 迁入隔离世界；快照输出加随机 nonce 围栏 |
| **SEC-06** | `gpui_telegram_coding/src/driver/{claude,codex,acp}.rs` | `AllowSession` 按命令首词（`bash`/`python3`）永久放行；`AutoEdit` 缺审批回调；ACP 忽略权限模式 | 禁止解释器/shell 首词泛化，改为 exact args hash 审批；补全 `AutoEdit` `--permission-prompt-tool stdio` 与 ACP 权限传递 |
| **SEC-07** | `orca_ide/src/facade.rs:131` & `orchestration_engine/mod.rs:309` | 生产默认用一次性内存 Keyring；`execute_idempotent` 释放锁后执行 `op(self)` 存在 TOCTOU | 接入持久化 OS Keyring（测试仅显式注入内存桩）；幂等执行改为事务内预占或持锁原子提交 |
| **SEC-08** | `orca_bots/src/tool_relay.rs:760` & `orca_ide/src/agent_status_hooks.rs:1265` & `hermes/tools_terminal.rs:378,1517` | 无界 `read_until`/`read_to_end` 先 OOM 再检查预算；`execute_code` 透传真实 `HOME` 且后台进程漏 `process_group(0)` | 改为真正按字节预算流式限读；禁止向沙盒透传真实 `HOME`；所有子进程强制进程组隔离与 `killpg` 清理 |

---

## 6. 分阶段实施计划与自动化验收门禁（M1–M6）

采用分波次 Swarm 并行落地（作者使用 `workspace:"share"` 隔离，每波配独立 `verifier` 交叉审查），每个里程碑必须 100% 通过编译与自动化测试后再进入下一阶段：

### 里程碑 M1：建立 `crates/fabushi_harness` 核心骨架 + P0 安全清零（SEC-01 ~ SEC-08）
- **核心交付**：
  1. 新建 `crates/fabushi_harness`（`brand`, `security`, `tools::catalog`, `browser_facts`, `vault`, `storage`, `workspace`），加入根 `Cargo.toml`；
  2. 同步落地全部 8 项 P0 安全漏洞修复（含 `bot-browser` `PolicyEnforcedCdpTransport` / `BrowserHostFacts` / 隔离世界 Observer、`gpui_telegram_coding` 工作树锁与 `prune->list->add` 修复）；
  3. 同步修复 `hermes/tools_file.rs` 原子写盘、大文件限制与 `MiniRegex` 防 ReDoS，以及 `tools_terminal.rs` 有界读取与进程组清理。
- **自动化验收**：`cargo test -p fabushi_harness -p browser-policy -p bot-browser -p gpui_telegram_coding -p gpui_telegram_agent -p openbot_runtime -p orca_bots -p orca_ide` 全绿 + `check_opencode_guardrails.py` 6/6 PASS。

### 里程碑 M2：统一内核能力融合（Loop + 两级懒加载 + 统一 MCP/Skills/Memory/Scheduler/Worktree）
- **核心交付**：
  1. `opencode_core` 状态机（`Attempt`/`SessionRunState`/`QueueMachine`/`LineReveal`）接入 `fabushi_harness::engine`；
  2. 两级 `FabushiToolCatalog` 接入 Hermes/Fabushi 主循环，替换 122+ 工具与 MCP 全量 Schema 注入；修补 Hermes 上下文压缩 4 个 Bug 与 `vision_analyze` 图像链路，移除假多模态静默 `ok`；
  3. 统一 `fabushi_harness::mcp`（融合 `SharedMcpPool` 修 `stderr`/`initialize` + `BotToolRelay` + `McpRegistry`）、`skills`（加索引上限与事务安装）、`scheduler`（OS 文件监听 + `Notify` 定时轮 + 并发 Cron + 超时监管）与真 `WorkspaceLease` 多代理编排（含崩溃恢复）。
- **自动化验收**：核心引擎多轮工具按需发现、压缩、中断恢复、并发 worktree 隔离、MCP 握手、调度唤醒端到端自动化测试全绿。

### 里程碑 M3：清零平行假实现 & 旧 Crate 退化为方案 A 薄适配层
- **核心交付**：
  1. `openbot_runtime`：删除 `synthesize_turn_answer` 生产路径、4,194 行纯内存假浏览器核心逻辑与假成功 workflow/routine，薄转发至 `fabushi_harness` + `bot-browser`；
  2. `orca_bots` / `orca_ide`：清零假 `start_worker`、假 `WorktreeManager` `fs::rename`、假 `ComputerUse` 硬编码节点、假 `browser_tabs` 与抄旧文 `TidyUp`，全面委托 `fabushi_harness`；
  3. `gpui_telegram_agent`：保留 `wallet/*`/`talk/*` 与 Gate 6.7 `CAP-01..05` 真实包装结构体（非裸 `pub use`），将主运行时桥接至 `fabushi_harness`；
  4. `gpui_telegram_proto`：新增 `fabushi_harness_contracts`，`orca_contracts` 保留薄兼容别名。
- **自动化验收**：`openbot_runtime` / `orca_bots` / `orca_ide` / `gpui_telegram_agent` 集成测试全绿 + `verify_ledger_closure.py --ci-without-upstream --skip-cargo` 6/6 PASS。

### 里程碑 M4：Server 与 CLI 统一收敛 + 解除 CLI 对 Desktop 反向依赖
- **核心交付**：
  1. `gpui_telegram_server`：`AppState` 收敛为单一 `Arc<FabushiHarnessService>`，规范 API 统一 `/api/v1/fabushi/*`；`/api/v1/hermes/*`、`/api/v1/orca/*`、`/api/v1/magpie/*` 降级为纯薄兼容转发路由（带 `Deprecation` 头，零独立 DB）；
  2. 新建零 GPUI 依赖的 `crates/fabushi_ui_specs` 承载 3 个纯逻辑 evaluator，**彻底移除 `crates/gpui_telegram_cli/Cargo.toml:27` 对 `gpui_telegram_desktop` 的依赖**；
  3. `gpui_telegram_cli` 收敛为统一 `fabushi <domain> <action>` 品牌命令树（`openbot`/`orca`/`hermes` 仅留薄兼容别名），帮助文案与环境变量统一 `FABUSHI_*` 主口径。
- **自动化验收**：`cargo check -p gpui_telegram_cli` 不再拉入 `gpui` 依赖树；Server + CLI 集成测试与核心 API 兼容测试全绿。

### 里程碑 M5：Desktop UI 收敛与全仓 `Fabushi` 品牌清洗
- **核心交付**：
  1. `AppShell` 4 套平行本地运行时合并为唯一 `Arc<FabushiLocalHarness>`（统一目录 `~/.fabushi/` 与双读旧 Keyring 迁移）；
  2. 合并桌面平行面板：停用套娃 `OpenBotWorkspaceShell` 与平行全屏 `OrcaBots`/`OrcaIde`，将 `Workflows`/`Library`/`Usage` 抽为轻量页面，保留 `AppleAppSidebar` + `Chats` 主舞台 + 右侧统一 `SidePanel` + 升级为全局组件的 `ScopedJumpPalette`/`SecuritySurfaceModal` + 统一 `FabushiBrowserChrome`；
  3. 全面清洗 Desktop/Server/CLI 用户可见文案中残留的 90+ 处第三方/旧代号，严格保留 `check_opencode_guardrails.py` R3（`shell_orca.rs` 薄壳）与 R5（9 个 `pub const`）。
- **自动化验收**：`cargo check -p gpui_telegram_desktop` + 桌面核心集成测试 + `check_opencode_guardrails.py` 6/6 PASS。

### 里程碑 M6：工程治理护栏、全量回归验证与复盘文档交付
- **核心交付**：
  1. 编写完整的根目录 `AGENTS.md`（明确单一 `Fabushi Harness` 架构纪律、禁止平行造轮子、6 条红线、构建清理规范）；
  2. 新增 `scripts/check_fabushi_harness_guardrails.py`（检查 `fabushi_harness` 单文件 ≤ 800 行、零测试开关混入生产、CLI 零依赖 Desktop、全仓零新增平行假实现）并接入测试门禁；
  3. 执行全工作区编译、自动化测试矩阵、`verify_ledger_closure.py`、`check_opencode_guardrails.py` 与 `scripts/clean_build_garbage.py`；
  4. 更新本 PRD 的实施复盘章节（记录全流程遇到的问题、根因与解决方案）并同步更新受影响的项目文档。

---

## 7. 主要风险与回滚控制

1. **存量 E2E 测试强耦合旧字段/旧路由**：通过方案 A 薄兼容层 + 逐里程碑跑对应 crate 集成测试拦截；若某旧测试依赖假实现（如假浏览器 32×24 灰图或假 LLM 字符串），将其更新为断言真实 `Fabushi Harness` 行为或受控 `#[cfg(test)]` mock transport，严禁在生产路径留 mock。
2. **用户本地数据与 Keyring 迁移安全**：目录（`~/.fabushi/`）与 OS Keyring（`com.fabushi.*`）采用“只读双读回退 + 幂等迁移，绝不破坏性删旧文件”策略；密码学域分隔符（如 `user_vault.rs:10` `DEVICE_SYNC_CODE_DOMAIN_V1`）维持 V1 兼容不改字节串。
3. **本机/CI 编译资源控制**：严格遵循 Lean Cargo Profile 与单 `target/`，每次 `cargo check/test` 后按规执行 `python3 scripts/clean_build_garbage.py`，Swarm 并行开发时仅让编辑不同模块的作者持有独立 `workspace:"share"`，同一时间避免过多重型 `cargo` 并发编译争抢内存。

---

## 8. 实施交付汇总与自动化测试实证（2026-12-05）

### 8.1 已交付核心资产
1. **Layer 0 底座升级与解耦**：
   - 演进 `crates/browser-policy`（统一 SSRF/OriginPolicy/ProtectedPage/Sandbox 策略），保持零 `{ workspace = true }` 兼容独立 `apps/browser-engine`；
   - 正式将孤岛 crate `crates/opencode_core` 接入 `crates/fabushi_harness`（状态机/排队/流式原语）；
   - 新建零 GPUI 依赖的 `crates/fabushi_ui_specs`（41 个 `.rs` 文件，最大 783 行，`#![forbid(unsafe_code)]`），**彻底斩断 `gpui_telegram_cli` 对 `gpui_telegram_desktop` 与 `gpui` 的反向编译依赖**（`cargo tree -p gpui_telegram_cli` 0 命中）。
2. **Layer 1 唯一统一内核 `crates/fabushi_harness` + 加固 `crates/bot-browser`**：
   - 新建 `crates/fabushi_harness`（25 个 `.rs` 文件、11,169 行、最大单文件 771 行 ≤ 800 行、0 `#![allow(dead_code|unused)]`）：完整落地 `brand`、`security/{approval,capability,policy,sandbox}`、`tools/catalog`（两级渐进式 BM25 工具发现）、`mcp/{registry,stdio_pool,tool_relay}`、`skills`、`memory`（3-Tier + FTS5/CJK + 14 天 Re-Add Guard）、`scheduler`（`Notify` 定时轮 + OS 原生 `notify` 文件监听 + V2 持久化 lease 恢复）、`storage`（WAL + `0600` + `PRAGMA user_version` + 原子幂等）、`vault`（原生 OS `keyring` + 双读旧 Service ID）、`workspace`（仓库锁 + `prune->list->add`）、`engine`（`FabushiAgentEngine` + DAG/Mailbox/Generation Fencing）；
   - 加固 `crates/bot-browser`：DNS 解析后逐 IP 校验、`click`/`go_back`/`go_forward`/`CdpBridge::navigate` 落点 Origin Policy 复检、`inspect_true_origin_internal` 严格 Fail-Closed 与协议层核验、`observer.rs` 迁出网页主世界至隔离世界并补齐宿主 CDP 事件缓冲、128-bit 随机 nonce 不可信数据围栏、QR 跳转 OAuth 参数脱敏、Click 协助 TOCTOU 复检与 `cards` TTL 上限清理。
3. **Layer 2 方案 A 薄适配融合 & P0 漏洞清零（SEC-01 ~ SEC-08）**：
   - `gpui_telegram_agent` (Hermes)：清零子代理提权/取消断链/超时、`ApproveOnce` 永久化、SSRF、终端 OOM/孤儿进程/透传真实 `HOME`、非原子写盘/ReDoS；接入 `FabushiToolCatalog` 两级渐进工具发现（含回合内动态刷新与场景直连）、修复上下文压缩 5 处缺陷与 Skills 索引预算、清零 5 个假多模态工具静默 `ok` 回退、补齐 `PRAGMA user_version` 迁移；
   - `openbot_runtime` & `gpui_telegram_coding`：封堵 `save_mcp_server` RCE 及全部 9 类工具入参信任绕过漏洞；彻底清除 `synthesize_turn_answer`、`encode_minimal_png` 32×24 假灰图、9 字符串假 JS、伪造 Token 与 `workflows`/`routines` 假成功，真桥接 `bot-browser` 与增量 SSE 流式 + `SafeHttpPolicy`；修复 `coding` 的 `AllowSession` 外壳/解释器首词放行、`AutoEdit`/ACP 权限传递、全链路超时、`spawn_blocking`、`worktree.rs` `prune->list->add` 顺序与锁、`libc::killpg` 进程组清理与启动崩溃恢复；
   - `orca_bots` & `orca_ide`：接入原生 OS Keyring（移除生产 `InMemoryKeyringProvider` 静默回退）、修复 `execute_idempotent` TOCTOU、真流式有界 `read_line_bounded`、跨 bot `mcp-session-id` 隔离、`SharedMcpPool` 握手与 `stderr` 环形诊断；替换为真 Git Worktree、清零硬编码假 AX 节点 `default_app_ax_nodes` 与假浏览器 `browser.snapshot`、桥接 `FabushiHarnessWorkerExecutor`。
4. **Layer 3 三端接入面统一与品牌归一 & M6 工程治理**：
   - `gpui_telegram_proto` & `gpui_telegram_server`：新增 `fabushi_harness_contracts` 与 `FabushiHarnessService` 收口 `AppState`，统一 `/api/v1/fabushi/*` 规范路由，旧前缀 `/api/v1/{hermes,orca,magpie}/*` 挂接 `Deprecation` 兼容头，清除 `ServerTidyUpDraftProvider` 抄旧文假实现；
   - `gpui_telegram_cli`：彻底解耦 Desktop，统一 `fabushi agent/workspace/workflow/serve` 品牌命令树与 `FABUSHI_*` 环境变量（保留薄兼容别名）；
   - `gpui_telegram_desktop`：收敛单一 `FabushiLocalHarness` 挂载于 `AppShell`，统一 UI 入口与全面清洗 90+ 处对外旧代号泄露，100% 守住 R3 与 R5 全部 9 个 `pub const`；
   - 补全根目录 `AGENTS.md`（11,260 字节），落地零依赖门禁脚本 `scripts/check_fabushi_harness_guardrails.py`。

### 8.2 自动化测试与门禁验收实录
| 模块 / 门禁 | 执行命令 | 实测结果 |
|---|---|---|
| **`fabushi_harness`** | `cargo test -p fabushi_harness --offline` | **54 passed; 0 failed**（0 warning） |
| **`bot-browser`** | `cargo test -p bot-browser --offline` | **132 passed; 0 failed**（0 warning） |
| **`gpui_telegram_agent`** | `cargo test -p gpui_telegram_agent --lib / browser_subagent_e2e_tests / hermes_engine_tests --offline` | **198 passed; 0 failed**（168 + 18 + 12） |
| **`orca_core` / `orca_bots` / `orca_ide`** | `cargo test -p orca_core -p orca_bots -p orca_ide --offline -- --test-threads=1` | **239 passed; 0 failed**（139 + 46 + 54，0 warning） |
| **`openbot_runtime`** | `cargo test -p openbot_runtime --offline -- --test-threads=2` | **86 passed; 0 failed**（36 lib + 6 M3 + 13 M3-int + 22 M4 + 9 SEC-03，0 warning） |
| **`gpui_telegram_coding`** | `cargo test -p gpui_telegram_coding --offline` | **35 passed; 0 failed**（0 warning） |
| **`fabushi_ui_specs`** | `cargo test -p fabushi_ui_specs --offline` | **9 passed; 0 failed**（0 warning） |
| **三端 + Proto 全量编译检查** | `CARGO_BUILD_JOBS=4 cargo check -p gpui_telegram_cli -p gpui_telegram_proto -p gpui_telegram_server -p gpui_telegram_desktop --offline` | **PASS（exit 0，0 error）** |
| **CLI 依赖树隔离验证** | `cargo tree -p gpui_telegram_cli --offline \| grep -E "gpui_telegram_desktop\|^.*gpui v"` | **0 命中（彻底解耦）** |
| **OpenCode 护栏** | `python3 scripts/check_opencode_guardrails.py` | **6/6 PASS**（3,250 文件全绿） |
| **Fabushi Harness 护栏** | `python3 scripts/check_fabushi_harness_guardrails.py` (+ `--self-test`) | **7/7 strict PASS** + **8/8 self-test PASS** |
| **Ledger 闭环校验** | `python3 scripts/verify_ledger_closure.py --ci-without-upstream --skip-cargo` | **Gate 1–6.6 100% PASS**（Gate 6.7 代码符号 0 违规，仅缺本地未打包 `dist/GPUI Telegram.app`） |

---

## 9. 实施过程遇到的问题与解决方案复盘

1. **多进程并发争抢共享 `target/` 构建锁与 macOS 内存颠簸**：
   - **现象**：M1 初期多个并行作者同时启动未限并发的 `cargo test`，与本机外部会话同时编译巨型依赖 `mahayana_host_runtime`（1,310 文件），导致 macOS 进入深度 swap 颠簸（`U+` 状态），后续 `orca_*`、`openbot_runtime` 等轻量包被迫排队等待 30+ 分钟。
   - **解决**：确立“**并行写代码、严格单构建令牌自底向上串行跑 `cargo test`（强制 `CARGO_BUILD_JOBS=4 --offline`）**”的 Swarm 调度协议，并写入根目录 `AGENTS.md`；切回单令牌后单包验证速度恢复至 5~15 秒。
2. **宿主机磁盘 100% 写满（`No space left on device`）阻塞编译与 Shell 注入**：
   - **现象**：反复改动 `Cargo.toml` / `Cargo.lock` 导致 `target/debug/deps/` 中堆积了 5 代陈旧重复哈希的 `.rlib`/`.rmeta`（单 `libmahayana_host_runtime` 5 份占 1.5 GB），`clean_build_garbage.py` 默认保留全部 `.rlib`/`.rmeta` 未回收多代旧哈希，致使磁盘剩余仅 704 MiB。
   - **解决**：锁定根 `Cargo.toml` 不再频繁增改成员；编写无损去重回收策略（按 `(crate_name, ext)` 仅保留最新 mtime 一份哈希缓存、清理 4,100+ 份废弃历史重复哈希），瞬间无损释放 ~7 GiB 空间且保留最新编译缓存不重编。
3. **工作区并发未提交改动衔接（`Browser Subagent Framework`）**：
   - **现象**：启动 M1 前发现工作区已存在新的未提交浏览器子代理改动（`bot-browser/src/{host_facts,sandbox}.rs`、`browser-policy/src/{origin_policy,sandbox}.rs`、`hermes/browser_subagent.rs`）。
   - **解决**：放弃从 HEAD 隔离克隆以免覆盖/冲突，改为共享工作区严格零重叠目录所有权并行开发，先派 `guardrail-auditor` 做逐行差额审计精准定位残留的 9 项缺口，再针对性派 `m1-sec-browser` 增量补齐，实现 100% 保留叠加且 `bot-browser` 132/132 全绿。
4. **上游/下游跨 Crate 契约演进与测试夹具对齐**：
   - **现象**：`openbot_runtime` 移除 `synthesize_turn_answer` 假回答、`browser_service` 假灰图并收紧非 `user_initiated` 权限后，部分依赖旧占位回退的测试夹具与 `hermes` 渐进工具发现下的 `computer_use` 首轮直连用例出现预期变化。
   - **解决**：在生产路径坚持 fail-closed 与真实执行绝不妥协的前提下，为 `openbot_runtime` 抽取显式 `ProviderBackend` / `BrowserBackendBridge` / `WorkflowNodeExecutor` 测试可注入边界；在 `hermes` 中通过 `DirectScene { scene: "computer_use" }` 按需场景提升兼顾 Tier-1 精简预算与首轮直连效率。
5. **待后续跟进项（因用户指令提前停组推送）**：
   - M1–M3 全部 753 项核心单元测试与 `fabushi_ui_specs` 9 项单测已全部跑通；M4 CLI/Server 与 M5 Desktop 的完整集成测试套件（`gpui_telegram_cli`、`gpui_telegram_server`、`gpui_telegram_desktop` 含 E2E）可在下一轮空闲时段按串行令牌补跑全量 `cargo test`。

---

## 10. 与 `bhrumom/main` (`fda15910`) 无损合并与验收实录（2026-12-05）

### 10.1 合并范围与无损冲突融合策略
将包含完整统一 Harness 成果的 `main` (`170484f8`) 与远端 `bhrumom/main` (`fda15910`，含 `OC-M2..M6`、`fabushi_subscription` 统一计费、OAuth 集成与桌面统一改动) 执行无损合并（解决 19 个源码冲突文件共 31 处冲突块 + 重算 `Cargo.lock`）：
- **Agent 层（4 文件）**：
  - `lib.rs` / `browser_session.rs`：同时保留 `OriginPolicyConfig` + `OriginApprovalGate` + `browser_subagent` 导出与 `opencode::browser_policy::BrowserPolicy` (`BrowserSafetyPolicy`)；
  - `hermes/mod.rs`：保留 `resolve_turn_tool_surface` 两级渐进工具发现与子代理血缘隔离上下文，将 `AgentMode`（`Plan`/`Explore`）与 `LayeredConfig` 指令提示精准融合至 `prefetch_hints`（且对隔离 `browser_subagent_runtime` 保持不污染）；上下文压缩同时保留 `pinned_ids` 与 Stage 1 pruning 所需可变绑定；
  - `hermes/toolsets.rs`：保留 `LockedToolPolicy` 不可变子代理策略守卫、MCP `mcp_enabled` 检查，同时集成 `ToolInputRepair::normalize_tool_name`（并对别名规范化后的真实工具名追加二次 `LockedToolPolicy` 校验防别名绕过）与 `ReverseMcpBridge`。
- **Server 层（2 冲突文件 + 2 路由收敛）**：
  - `Cargo.toml` / `server.rs`：同时保留 `fabushi_harness` + `fabushi_subscription`、`AppState` 双方全部字段及 CORS 暴露头（`deprecation`、`x-fabushi-canonical-prefix`、`RETRY_AFTER`）；
  - `routes/fabushi_harness.rs` & `routes/hermes_opencode.rs`：消除 `/api/v1/fabushi/worktrees` 与 `/api/v1/fabushi/worktrees/{id}` 的双路由注册冲突，将 `DELETE` 挂接至 `fabushi_harness::canonical_router()` 单一规范路由，彻底避免 Axum 运行时重复路由 panic。
- **Desktop 层（13 冲突文件）**：
  - `shell.rs` & `settings_router.rs`：双向保留 `FabushiLocalHarness` 与 `DraftJournal`/`SessionGoLimitTray`/`SessionFreeLimitPanel`，并同时保留 `SettingsSectionType::Browser` 与 `Billing | Premium | Credits` 键盘路由；
  - 品牌与文案统一：`strip_legacy_gateway_brand` / `sanitize_provider_display_label` 统一剥离 `Magpie` 与 `(OpenCode CLI)` 后缀；计费文案统一对齐 `Fabushi Credits`；浏览器引擎名称统一为 `Fabushi Browser Engine`（隐藏底层 CEF 版本号）。

### 10.2 合并验收实测记录
| 检查项 | 执行命令 | 实测结果 |
|---|---|---|
| **全 Workspace 离线编译 & `Cargo.lock` 重算** | `CARGO_BUILD_JOBS=4 cargo check --workspace --lib --bins --offline` | **PASS（exit 0，0 error）** |
| **OpenCode 护栏** | `python3 scripts/check_opencode_guardrails.py` | **6/6 PASS**（3,325 文件，`opencode_core` + `fabushi_subscription` R2/R6 全绿） |
| **Fabushi Harness 护栏** | `python3 scripts/check_fabushi_harness_guardrails.py` | **7/7 strict PASS** |
| **Ledger 闭环校验** | `python3 scripts/verify_ledger_closure.py --ci-without-upstream --skip-cargo` | **Gate 1–6.6 100% PASS**（Gate 6.7 代码符号 0 违规，仅缺本地未打包 `dist/GPUI Telegram.app`） |
| **CLI 零 GPUI 依赖校验** | `cargo tree -p gpui_telegram_cli --offline` | **0 命中** `gpui_telegram_desktop` / `gpui` |
| **`fabushi_harness` + `fabushi_ui_specs` + `fabushi_subscription`** | `cargo test -p fabushi_harness -p fabushi_ui_specs -p fabushi_subscription --offline` | **79 passed; 0 failed**（54 + 9 + 16） |
| **`gpui_telegram_agent` 融合回归套件** | `cargo test -p gpui_telegram_agent --lib / browser_subagent_e2e / fabushi_runtime_unification / hermes_engine / opencode_{engine,session_safety,tools_runtime}` | **225 passed; 0 failed**（168 + 18 + 4 + 12 + 4 + 11 + 8） |
| **`gpui_telegram_server` 融合回归套件** | `cargo test -p gpui_telegram_server --test billing_subscriptions_tests / integrations_oauth_tests / server_routes_auth_tests / server_unification_bridges_tests` | **38 passed; 0 failed**（7 + 9 + 18 + 4） |
| **`gpui_telegram_desktop` 融合回归套件** | `cargo test -p gpui_telegram_desktop --test desktop_views_tests / fabushi_desktop_unify_tests / opencode_browser_refactor_tests` | **60 passed; 0 failed**（54 + 3 + 3） |

### 10.3 合并过程中发现并修复的问题
1. **隔离 `SecurityEngine` 跨分支字段缺失**：`bhrumom/main` 为 `SecurityEngine` 新增 `permission_policy` 字段，我方 `for_delegated_subagent` / `for_browser_subagent` 构造器同步补齐全新隔离的 `PermissionPolicyEngine::new()`，保证子代理绝不继承父会话的 auto-accept/session grants。
2. **Axum `/api/v1/fabushi/worktrees` 重复路由**：将 `hermes_opencode::worktree_delete` 收拢至 `fabushi_harness::canonical_router()` 的单一 `.route("/api/v1/fabushi/worktrees/{id}", patch(...).delete(...))`，实测 Server 4 套集成测试 38/38 全绿无路由冲突。
3. **macOS `/var -> /private/var` 软链导致 LSP 诊断路径比对失败**：修复 `crates/gpui_telegram_agent/src/opencode/lsp_format.rs` 的 `scope_and_cap_diagnostics`，在校验通过后将 `d.path` 同步规范化为 canonical path，`opencode_tools_runtime_tests` 8/8 全绿。
4. **macOS 下 `opencode_browser_refactor_tests` headless GPUI 主线程入口缺失**：参照 `desktop_views_tests.rs` 补齐 `__DATA,__mod_init_func` 主线程入口并增加 `GPUIWindow` ObjC 类注册守卫，使 `opencode_browser_refactor_tests` 在 macOS 上 3/3 全绿。
5. **宿主机磁盘写满（`No space left on device`）**：编译 Desktop 测试阶段因多代旧哈希缓存再次占满磁盘，通过 `scripts/clean_build_garbage.py` + 陈旧哈希 `.rlib`/`.rmeta` 与已执行测试二进制去重回收释放 7.35 GiB 后全部测试顺利通过。


---

## 11. `v2.3.0` 深度融合、8 大历史 Crate 彻底退役、P0 安全闭环与实测性能基准验收

> 执行周期：Wave 1–5 端到端全仓重构与发布收口（基线 `1,940,234` 非 `inherited` Rust LOC + `99,021` Python E2E LOC = `2,039,255` LOC，42 个 Workspace 成员；交付版本 **`v2.3.0`**）。

### 11.1 架构收口：8 个历史并行 Crate 彻底退役 + 唯一内核闭环
1. **彻底删除 8 个历史并行 Crate**（Workspace 成员 `42 -> 34` = 30 非继承 + 4 `inherited/*`）：
   - `crates/openbot_contracts`、`crates/openbot_storage`、`crates/openbot_runtime`、`crates/orca_core`、`crates/orca_bots`、`crates/gpui_telegram_coding`、`crates/magpie_gateway`、`tests/e2e_magpie_gateway`。
   - `crates/orca_ide` 精简为 44 行零外部依赖的 H3/H4 Fail-Closed 护栏锚点（保留 `src/facade.rs` 与 `src/system_services.rs`）。
2. **唯一内核与纯契约沉淀**：
   - `crates/fabushi_harness`（106 个模块文件，单文件上限 `787L <= 800L`，H1–H7 strict 全绿）统一承载安全策略/连接期防 DNS 重绑定 `SafeHttpClient`、原语化 0600 原子 I/O、Loopback Relay、`brand_preamble`、`group_coord`、`opencode_ops`、本地编程 CLI 驱动 `drivers`、统一代理与 OAuth 网关 `gateway`、`runtime_downloads`、`marketplace` 及单库 `server_ops`（移除未用 `tower`/`tower-http`/`futures` 依赖）。
   - `crates/fabushi_ui_specs`（零 GPUI 依赖，单文件 `<= 790L`）沉淀纯 Rust `contracts/`、`avatar/`、`theme/`、`ui_probe/`，彻底消除桌面端与 CLI 的拷贝分叉；`cargo tree -p gpui_telegram_cli --offline -e normal` 验证 **0** `gpui_telegram_desktop` 与 **0** 旧栈依赖；`apps/browser-engine/Cargo.toml` 独立 `cargo metadata` PASS（Red Line #6 完好）。
3. **测试与资产收口**：
   - 7 套历史 Python E2E 套件与 5 个旧运行器统一收口至 `tests/e2e/` + `scripts/run_fabushi_e2e.py`（`-92,532` Python LOC / `-93.45%`），清理 26.1 MB 非门禁历史验证截图与死代码 `gpui_telegram_common`、`gpui_telegram_test_harness` 20 项冗余重依赖；`.github/workflows/{ci,deploy-backend}.yml` 同步切至 `fabushi_harness` / `fabushi_ui_specs` / `fabushi_subscription` / 护栏脚本与统一 Python E2E。

### 11.2 P0 安全、计费与稳定性闭环
- **计费与认证**：修复钱包充值未验单无限铸币、实现单事务原子 Webhook/IAP 去重与履约、严格校验 Stripe/Alipay/WeChat/Apple/Google IAP（缺状态/未知 SKU/Sandbox 均 fail-closed）、BYOK ChaCha20-Poly1305 静态加密、`SelfKeys` 所有权校验、从生产路由移除 `/api/v1/auth/alipay/simulate-scan`、去重 `server.rs` Alipay RSA2 至 `fabushi_subscription`、可信代理白名单限流。
- **隔离与防护**：`/v1/chat/completions` 与 OpenCode 会话按租户隔离、规范化 `DELETE /api/v1/fabushi/worktrees/{id}` 消除脑裂、统一 `SafeHttpClient` 防 DNS 重绑定 SSRF 与有界流式读、清空子进程环境变量并强制 Unix `process_group(0)`/`killpg`、清理 12+ 生产 `simulate_*` 开关、修复 HTTP chunked 解码溢出与 10+ UTF-8 字符边界/下溢崩溃风险。

### 11.3 实测性能基准（Wave 4 `--nocapture` 未优化 Debug 实测）
| 基准测试 | 覆盖场景 | 实测耗时 | 阈值 / 提升 |
|---|---|---:|---|
| `fabushi_harness::perf_proof_kv_list_prefix_btree_range_scan_5000_keys_and_wildcard_safety` | 5,000 键 B-Tree 范围扫描 + `_`/`%` 通配符安全 | **`157 µs/scan`** | `< 25,000 µs`（159x 余量） |
| `fabushi_harness::perf_proof_memory_fts5_rowid_1000_facts_rebuild_and_forget` | 1,000 条记忆 rowid FTS5 插入/检索/遗忘/重建 | 检索 **`6 ms`** / 遗忘 **`0 ms`** / 重建 `137 ms` | 消除全表扫描与 O(N) 重建 |
| `fabushi_harness::perf_proof_tool_catalog_bm25_progressive_search_120_tools` | 120 工具 × 100 次 BM25 渐进检索 | **`225 µs/query`** | `< 5,000 µs`（22x 余量） |
| `gpui_telegram_agent::perf_proof_chunked_output_ring_10000_chunks_o1_throughput` | `10,000 × 256B = 2.56 MiB` 流经 `64 KiB` O(1) 环形缓冲 | **`2 ms`** | `< 250 ms`（125x 余量） |
| `gpui_telegram_community::batched_feed_and_sql_search_200_posts_sub_50ms_perf_proof` | 200 帖批量 SQLite 水合 + 零分配 FNV-1a/SplitMix64 推荐特征（现场捕获并消除每次请求 ~20,000 次 SHA-256 热点） | `get_feed_conn` `196.30 ms ->` **`22.98 ms`**（**8.5x**）；`search_posts_sql` **`10.92 ms`** | 双项 `< 50 ms` |

### 11.4 质量底线审计与诚实最终度量（Wave 4 恢复 51 个完整桌面 UI 视图 + 全量 `rustfmt`）
- 在 Wave 4 质量审计中，明确禁止行压缩与空 `div()` 占位，**100% 恢复全部 51 个活跃桌面 GPUI 视图完整实现**（同时保持零旧栈 Crate 依赖），并在全仓 496+ 修改文件上执行 `rustfmt --edition 2024` 保证代码可读性与工程规范。
- **诚实最终代码规模（`rustfmt --edition 2024` 标准格式化后）**：
  - 非 `inherited` Rust 总量：**`1,288,747 LOC`**（3,344 文件：`crates/` 1,247,574L + `tests/` 5,636L + `apps/browser-engine/` 35,537L），较基线 `1,940,234` 净减 **`-651,487 LOC (-33.58%)`**。
  - Fabushi Python E2E 总量：**`6,489 LOC`**（17 文件），较基线 `99,021` 净减 **`-92,532 LOC (-93.45%)`**。
  - 合计非 `inherited` 代码：**`1,295,236 LOC`**，净减 **`-744,019 LOC (-36.48%)`**，另清理 `26.1 MB` 陈旧验证图，Workspace Crate 从 **42 缩减至 34**。
- **交付门禁总览**：全仓 23 个核心 Crate 实测 **`809 / 809 PASS`**（0 失败），`desktop --tests` + `fabushi_app` + `fabushi_miniapp` + `e2e_suite` 编译 0 错误；`check_opencode_guardrails.py` **6/6 PASS**（`--self-test` 7/7）、`check_fabushi_harness_guardrails.py` **7/7 strict PASS**（`--self-test` 8/8）、`verify_ledger_closure.py --ci-without-upstream --skip-cargo` **Gates 1–6.6 100% PASS**，`TEST_INFRA.md` / `TEST_READY.md` 严格 append-only 零删行。
