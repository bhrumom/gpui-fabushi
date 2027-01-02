# Fabushi (`fabushi`) 工程治理与代理开发规范 (`AGENTS.md`)

> 本文件为仓库根目录唯一权威工程纪律，适用于所有人类开发者与 AI 编程代理。任何代码提交、重构、多代理并行协作与发布流程均必须无条件遵守。

---

## 1. 架构铁律：单一内核，严禁平行造轮子

本仓库实行四层极简统一架构（详见 [PRD/2026-12-04-fabushi-unified-agent-harness-fusion.md](PRD/2026-12-04-fabushi-unified-agent-harness-fusion.md)）：

| 层级 | 权威组件 | 职责边界 |
|---|---|---|
| **Layer 0（纯底座）** | `crates/browser-policy`、`crates/opencode_core`、`crates/fabushi_ui_specs` | URL/SSRF/CDP/本地路径策略；`#![forbid(unsafe_code)]` 状态机/排队/流式原语；零 GPUI 依赖的头像/主题/UI 探针纯逻辑 |
| **Layer 1（唯一内核）** | **`crates/fabushi_harness`** + 唯一浏览器栈 **`crates/bot-browser`** | 统一品牌解析、安全策略/沙盒/值绑定审批、两级渐进工具目录、统一 MCP Hub & Loopback Relay、Skills 事务管理、3-Tier Memory、响应式事件驱动调度、OS Keyring Vault、版本化 SQLite 状态库、真 Git Worktree 隔离编排、宿主权威 `BrowserHostFacts` |
| **Layer 2（薄适配层）** | `fabushi_agent`、`openbot_runtime`、`orca_bots`、`orca_ide`、`fabushi_coding` | 仅做方案 A 向后兼容薄转发与账本/Gate 6.7 入口保留，**严禁承载独立业务逻辑或第二套实现** |
| **Layer 3（统一接入面）** | `fabushi_desktop`、`fabushi_server`、`fabushi_cli`、`fabushi_proto` | Desktop 收口至单一本地 Harness；Server 收口至单一 `FabushiHarnessService` + `/api/v1/fabushi/*`；**CLI 严禁反向依赖 `fabushi_desktop`** |

**架构绝对禁令**：
- **严禁新增**任何平行 Agent Runtime、独立工具循环或平行桌面工作台入口。
- **严禁新增**假浏览器（纯内存拼图/硬编码假 DOM/假截图）、假 LLM Stub（如生产路径静默拼接 `synthesize_turn_answer`）、假 AX 节点（如硬编码 `default_app_ax_nodes`）。
- **严禁新增**重复的 MCP 管理器、Skills 加载器、Memory/Vault 引擎、Worktree 管理器或轮询调度器；新能力必须内聚演进于 `crates/fabushi_harness`（浏览器能力归口 `crates/bot-browser` + `crates/browser-policy`）。
- **禁止 CLI 反向依赖 Desktop**：`crates/fabushi_cli/Cargo.toml` 不得依赖 `fabushi_desktop`；CLI 与 Desktop 共享的纯逻辑规格必须下沉至零 GPUI 依赖的 `crates/fabushi_ui_specs`。

---

## 2. 品牌铁律：对外一律统一 `Fabushi`

所有面向用户与外部集成的标识均以 **`Fabushi`** 为唯一规范品牌（统一通过 `fabushi_harness::brand` 解析）：

| 维度 | 唯一规范命名 | 历史兼容策略（只读回退，禁新写入） |
|---|---|---|
| **产品 / UI / CLI / 文档** | **`Fabushi`** / `fabushi` | 严禁新增 `Hermes`、`OpenBot`、`Orca`、`OpenCode`、`Magpie` 对外可见文案或新主命令 |
| **规范 HTTP API** | `/api/v1/fabushi/*` | 旧前缀 `/api/v1/hermes/*`、`/api/v1/orca/*`、`/api/v1/magpie/*` 仅保留薄兼容转发并附 `Deprecation` 头 |
| **配置根目录** | `~/.fabushi/` | 只读回退 `~/.openbot`、`~/.hermes`、`~/.config/gpui_telegram`，严禁破坏性删除旧目录 |
| **环境变量主前缀** | `FABUSHI_*` | 只读回退 `OPENBOT_*`、`HERMES_*`、`GPUI_TELEGRAM_*`、`ORCA_*` |
| **OS Keyring 服务 ID** | `com.fabushi.*`（默认 `com.fabushi.harness`） | 只读双读回退 `com.gpui-telegram.*` 并按需非破坏性迁移至主服务 |

> **密码学兼容性例外**：存量加密域分隔符（如 `fabushi_proto/src/user_vault.rs` 中的 `DEVICE_SYNC_CODE_DOMAIN_V1`）严禁修改字节串，避免破坏历史密文解密。

---

## 3. 不可触碰的 6 条工程保护红线

任意一条红线破坏均视为阻塞级缺陷（P0），严禁合入：

1. **迁移后的 inherited 账本路径原样锁定**
   - `inherited/` 已迁入 workspace crates。194 条账本锁定路径现位于 `crates/fabushi_messaging_core`、`crates/fabushi_host_runtime`、`crates/fabushi_node_coordinator`（以及 `crates/fabushi_host_protocol`）。Gate 6.1a 必须在这些新位置核验同等文件，严禁删除或放宽任何条目。保留 6 个 workspace crate 对 `fabushi-messaging-core`、`mahayana-node-agent-coordinator`、`mahayana-host-runtime` 的依赖声明及 5 个 crate 的 `use` 引用（`verify_ledger_closure.py` Gate 6.1a / 6.4 / 6.5）。
2. **3,441 条 tdesktop Ledger 零破坏**
   - 严禁删除、重命名或破坏 28 个 ledger shard 映射的 1,897 个目标 `.rs` 文件与导出 `pub` 符号（包括 `fabushi_agent/src/wallet/*` + `assets/*`、`fabushi_server/src/statistics/*` 等，Gate 1–6.2 / 6.6）。
3. **Gate 6.7 (`CAP-01..05`) 严禁裸 `pub use` 转发**
   - `fabushi_agent/src/{acp/runner.rs, tasks/fsm.rs, mcp/registry.rs, computer/cua_executor.rs, talk/coordinator.rs}` 与 `fabushi_server/src/routes/acp.rs`（`tasks_list`、`mcp_servers_list`、`computer_lease_acquire`）等 capability 入口必须保留真实 Rust `pub struct`/`pub fn` 包装实现（严禁 `bare_pub_use_shim`）并维持从 `lib.rs` 的 `mod` 可达性。
   - 发布打包保留 `fabushi_desktop` 内部二进制名与 `dist/Fabushi.app` 兼容锚点（`scripts/package_release.py`）。
4. **`scripts/check_opencode_guardrails.py` 6 条不变式全绿（含 R3 / R5）**
   - **R1**：全仓 `crates/*/src/**/*.rs` 零 `#![allow(dead_code)]` / `#![allow(unused)]`。
   - **R2**：纯 Rust 核心 crate（`opencode_core` 及 `fabushi_subscription`）强制 `#![forbid(unsafe_code)]`。
   - **R3**：零账单/鉴权绕过与 P0 稳定性回归——`crates/fabushi_server/src/server.rs` 必须保留带 `AuthBearer` 的 `alipay_create_order` / `alipay_query_order`，禁 `UserId(10001)` 回退、`sign_mock`、`sign == "invalid"`/`"tampered"`、`.expect("Failed to initialize user-isolated Orca`；桌面端保留 `shell_observers.rs`（禁 `dto.is_premium = true`）与 `shell_orca.rs` 薄壳（禁 `.expect("open OrcaDesktopRuntime")`）。
   - **R4**：全仓生产代码零 Fabushi 运行时域名/IP/外发 `https://t.me/` 回归（仅允许本地入站深链解析白名单）。
   - **R5**：6 个桌面文件中的 9 个导出 `pub const` 布局契约（路径 + 精确值）不可篡改：`NAV_RAIL_WIDTH = 52.0`、`chat_sidebar::DEFAULT_WIDTH = 288.0`、`ROW_HEIGHT = 62.0`、`context_inspector::DRAWER_WIDTH = 320.0`、`MSG_MIN_WIDTH = 160.0`、`MSG_MAX_WIDTH = 430.0`、`apple_sidebar::OPENBOT_PAGE_RAIL_WIDTH = 52.0`。
   - **R6**：纯 Rust 新 crate（`opencode_core` 等）单文件 ≤ 800 行。
5. **`TEST_INFRA.md` 与 `TEST_READY.md` 严格 append-only**
   - 两份 E2E 基准文档只允许在文件末尾追加新章节，**严禁覆盖、裁剪或修改既有验证记录与就绪声明**。
6. **`crates/browser-policy/Cargo.toml` 严禁使用 `{ workspace = true }`**
   - `apps/browser-engine` 位于根 `Cargo.toml` 的 `exclude` 中，作为独立子 Cargo 项目通过 `path = "../../crates/browser-policy"` 复用 `browser-policy`。一旦 `crates/browser-policy/Cargo.toml` 引入 `{ workspace = true }`，独立构建 `apps/browser-engine` 将立即失败。

---

## 4. 安全与代码质量纪律

- **单文件行数棘轮**：`crates/fabushi_harness/src/**/*.rs`（及 `crates/opencode_core`、`crates/fabushi_ui_specs`）每个 `.rs` 文件严格 **≤ 800 行**，禁止堆砌巨石文件。
- **零告警压制与零生产测试开关**：严禁在生产代码中添加 `#![allow(dead_code)]` / `#![allow(unused)]`；严禁在生产路径保留 `simulate_*` 测试开关（测试桩与模拟工具仅限 `#[cfg(test)]`）。
- **信任边界不可倒置（禁止 LLM 入参提权）**：
  - 严禁把权限集合、白名单、允许路径根、审批决策、额度/余额或所有权标识暴露给 LLM 工具入参（例如 `allowedRoots`、`approveNode`、`costCredits`、`walletBalance`、`activeTurnOwner`、`userControlled`）。
  - 所有子代理能力必须满足单调衰减（`child = parent ∩ requested`，`max_depth` 只减不增）；`ApproveOnce` 必须值绑定参数哈希且一次性原子消费；严禁按 `bash`/`python3` 等解释器首词做会话永久放行。
- **严禁静默退化内存密钥**：
  - 生产路径（含 `crates/fabushi_harness/src/vault.rs` 与 `crates/orca_ide/src/facade.rs`）严禁默认调用 `InMemoryKeyringProvider::generate_available()` 或任何一次性随机内存密钥；必须使用原生 OS Keyring 或显式隔离 `0600` 密钥文件，不可用时显式报错失败（fail-closed）。
- **严禁静默假成功**：
  - 外部桥接（LLM Provider、AX Computer Use、真实浏览器实例）未就绪时必须诚实返回结构化 `unavailable` / `Err`，严禁返回硬编码节点或伪造回答。
- **网络、浏览器与子进程加固**：
  - 所有出站 HTTP / Webhook / 导航 URL 统一经 `browser_policy::network` / `SafeHttpPolicy` 做非规范 IP / 私网 / IMDS / DNS 解析后与重定向复检。
  - 浏览器原点与导航状态必须走协议层宿主权威事实（`BrowserHostFacts`），不可信网页文本必须加随机 nonce 围栏，Chrome CDP fallback 必须经策略拦截器。
  - 所有 HTTP/IPC 行读取必须真流式有界（禁无界 `read_until`/`read_to_end` 防 OOM）；子进程统一配置超时、最小环境白名单与进程组隔离（Unix `process_group(0)` + `killpg`）。

---

## 5. 构建、清理与交付门禁卫生

1. **单 `target/` 与 Lean Profile**：
   - 仅使用仓库根目录唯一 `target/`，**严禁**创建 `--target-dir`、`.cargo-target-*` 或子 crate 嵌套 `target/`。
   - 保持根 `Cargo.toml` 精简编译配置：`debug = 0`；本地 `[profile.dev]` 与 `[profile.release-fast]` 使用 `incremental = true` 与高 `codegen-units`；`[profile.test]`、`[profile.ci]`、`[profile.release]` 保持 `incremental = false`。CI 工作流继续设置 `CARGO_INCREMENTAL=0`。不随意改动 `.cargo/config.toml`（若 Linux 开发机缺少 `mold`，通过临时环境变量 `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS=""` 覆写）。
2. **串行构建锁与离线并发控制**：
   - 推荐使用 `CARGO_BUILD_JOBS=4` 与 `--offline` 执行编译和测试（低内存机器降至 `CARGO_BUILD_JOBS=2` 并配 `-- --test-threads=2`）。
   - **严禁多进程或多 Agent 并发争抢共享 `target/` 构建锁**；并行开发时先完成代码编写，再由调度方串行执行 `cargo`（或在 Linux 上使用 `flock` 串行化）。
3. **每次编译/测试后强制清理**：
   ```bash
   python3 scripts/clean_build_garbage.py
   ```
   自动回收 `*.dSYM`、中间 `*.rcgu.o`、陈旧测试可执行文件以及临时 SQLite/Tantivy/CAS 残留，同时安全保留 `.rlib`/`.rmeta`/`.fingerprint`。本地 `target/debug/incremental` 与 `target/release-fast/incremental` 在总量上限内保留；`target/ci`、`target/release` 及其他 profile 的 incremental 缓存仍删除，超出上限时按最旧 crate 缓存裁剪。
4. **交付前必跑三大门禁（全部 PASS 方可交付）**：
   ```bash
   python3 scripts/check_opencode_guardrails.py
   python3 scripts/check_fabushi_harness_guardrails.py
   python3 scripts/verify_ledger_closure.py --ci-without-upstream --skip-cargo
   ```
   - 修改护栏脚本后必须额外通过 `python3 scripts/check_fabushi_harness_guardrails.py --self-test` 与 `python3 scripts/check_opencode_guardrails.py --self-test`。
   - 阶段性并行开发（如 CLI 解耦合并前）若需区分待合入里程碑状态，可使用 `python3 scripts/check_fabushi_harness_guardrails.py --allow-pending-m4` 做显式分层预检；正式合入与发布阶段严禁跳过 H5。
