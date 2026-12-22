# PRD：Fabushi × NOCA 架构深度融合方案（扬长补短 — 证据驱动型安全代理与 Computer-Use 4.0 规范）

- **文档日期**：2026-12-22
- **目标仓库**：`bhrumom/gpui-fabushi`（统一单内核源码仓）
- **基线版本**：Fabushi `v2.70.0`（`03248877`）→ 融合发布版本 **`v2.71.0`**
- **参考对象**：`NVIDIA/NOCA`（Apache-2.0，arXiv:2612.29645 — OSWorld 1.0 88.1% / OSWorld 2.1 44.4% (83.0% partial) / WebArena-Verified 76.4% / MyPCBench 63.6% / WeaveBench 42.1%）
- **核心原则**：**取长补短（扬长补短，单一内核）**——100% 完整保留 Fabushi 既有原生 Rust/GPUI 桌面、单一浏览器引擎（`bot-browser` + `browser-policy`）、CUA 3.0 零抢焦点后台操控/帧漂移门控/零模型即时指令/11 语种安全底线/Guide 引导叠加层/人类优先被动监听/六时钟瀑布流/原生 PTY 终端/OS Keyring/联邦生态等绝对护城河；系统吸收 `NVIDIA/NOCA` 在**「提议与权威分离」证据驱动任务编排、角色分权紧凑白板账本、安全断点上下文压缩、验证感知双类 Skills、状态版本化乐观并发与幂等墓碑、视觉无损缩放精确定位、字段独立归一化 BM25F、Fail-Closed 模型输入预检护栏与双快照热重载、至多一次 MCP 分发账本、Linux Landlock ABI 3+ 无依赖写隔离、原子分阶段文件传输中继、Model-Free Lite 直控模式与 Ed25519/SSH 供应链信任**方面的工程精华，全部内聚落位于唯一 **`Fabushi`** 单内核。

---

## 1. 十维深度横评矩阵：Fabushi 既有优势 vs NOCA 核心长板 vs 统一 Fabushi v2.71.0 目标态

| # | 能力领域 | Fabushi 既有优势（MUST 100% 保留） | NOCA 核心长板（深度吸收转化） | 统一 Fabushi `v2.71.0` 目标态 |
|---|---|---|---|---|
| **1** | **任务编排与完成仲裁（Orchestrator & Assessor）** | Acyclic `DagExecutionPlan` + `consumer_generation` 围栏、`AgentMailbox`、WAL SQLite `FabushiStateDb`、`VerifyStateEngine` Kleene 三值 UI 状态断言、`DurableWorkflow` 零 Token 工作流。 | **提议与权威分离**：严格 8 态有限状态机（终态不可变，`stop` 永优于 `pause`）；模型永不自证完成，必须由无工具 **Assessor** 逐条核对 `r1..rN` 需求且每条 `satisfied` 引用 ≥1 合法证据观测（排除 `step_details`/`load_capability`/`search_tools`）；最多 **2 次**结构化纠错 + **1 次**自动恢复被重规划丢弃的已完成步骤；配置指纹不可变 + 恢复期预算**单调收紧**；目标状态指纹防漂移 + 崩溃/漂移后强制**撤销预审批**；三模态并发锁（`browser_use ∥ terminal_use`，`computer_use` 独占）；重规划支持 `reuse=true` 复用已验证步骤。 | `crates/fabushi_harness/src/engine/task_orchestrator.rs`：`FabushiTaskOrchestrator` 挂载于 `FabushiServerOps` 与 `FabushiLocalHarness`，经 `FabushiStateDb` `kv_state` 持久化（保持 `CURRENT_SCHEMA_VERSION = 12`）。 |
| **2** | **跨步骤白板账本与安全上下文压缩（Whiteboard & Compaction）** | 3-Tier Memory（L1 工作内存 / L2 事实 / L3 转录检索）、`TrajectoryStore` 轨迹存储。 | **角色分权紧凑白板**：Executor 仅看传递依赖步骤的引证证据（`2,000` 字）+ 最近 `3` 条观测（`240` 字），Planner 看全局 `240` 字摘要，Assessor 看当前活跃计划全量未截断观测；只读分页 `step_details`（`6,000` 字/页，严格不可自引为证据）；**双触发安全断点压缩**（Token 阈值或累计截图 `20 MiB`），仅在完整工具交易边界切割，保留已发现的延迟工具增量、归档全量轨迹 `context-<32hex>.json` 供 `recall_context` 分页回溯，校验 5 大结构化段与体积净缩减，连续 3 次失败降级为旧截图裁剪（`IMAGE_PLACEHOLDER`）。 | `crates/fabushi_harness/src/engine/task_whiteboard.rs`：纯 Rust 白板渲染器、`step_details`、`ContextCompactor` 与 `recall_context` 归档回溯引擎。 |
| **3** | **验证感知 Skills 路由（Skills Architecture）** | `FabushiSkillsManager` 渐进索引（条目+Token 双预算）、DFA 静态安全扫描（阻断提示词注入/双向字符/恶意管道）、人类审批队列与事务性原子回滚安装。 | 区分 **`planning`** vs **`execution`** 两类技能及 `profiles`（`computer_use`/`browser_use`/`terminal_use`）适用范围；Planner 仅见目录与 `planning` 技能的 `## Planning` 摘要并按步指派（上限 `3` 个）；Executor 将指派技能注入常驻指令（免受压缩丢失），其余同 Profile 技能延迟按需加载；**`## Verification` 段落自动直通 Assessor** 作为验收准绳。 | `crates/fabushi_harness/src/skills/routing.rs`：无损扩展 `FabushiSkillsManager`，复用既有静态安全扫描与原子安装底座。 |
| **4** | **字段独立归一化工具检索（BM25F Tool Discovery）** | 倒排索引 `Bm25InvertedIndex`（支持 ASCII + CJK Unigram/Bigram、零每词分配、`O(P + M + K log K)` Top-K）、二层渐进目录 `FabushiToolCatalog`。 | **字段独立长度归一化（BM25F）**：`name (4.0)` / `summary (1.0)` / `description (1.0)` / `schema/tags (0.5)` 各自按本字段 `avg_len` 独立归一化，避免冗长 JSON Schema 稀释工具名精确匹配；英文停用词过滤；`600` 字符首段紧凑摘要。 | 升级 `crates/fabushi_harness/src/tools/bm25.rs`：融合独立字段 BM25F + 停用词过滤 + 既有 CJK 与倒排高速检索优势。 |
| **5** | **状态绑定乐观并发与视觉无损缩放（State Txn & Zoom）** | `FrameGate` 256×160 非漂移亮度差分、`PrivateFrameGuard`、`CompactElementTable`、`SnapshotStore`、`computer_run_steps` 64 步自愈、原生 3 端背景注入、Apple Vision SoM。 | 进程随机 HMAC-SHA256 `OpaqueIdAuthority`（重启自动使旧 ID 以 `wrong_service_instance` 失效）；`StateHeader(root_id, root_generation, resource_epoch)` 乐观并发提交（并发变更推进 `epoch` 拒绝过期写操作 `409 state_stale`）；13 个 `refresh` / 6 个 `correct` 规范拒绝码；**幂等键与崩溃墓碑账本**（`InFlight`/`Completed`/`OwnerLostTombstone` 防重试双点）；**`zoom_screenshot` 无损裁切缩放**（禁套娃缩放、64 MP 炸弹防护、精确 `orig = origin + crop * scale` 坐标回映）。 | `crates/fabushi_harness/src/computer_use/{state_txn.rs, visual_zoom.rs}` + `fabushi_remote_engine` 进程实例代际校验 + `gpui_telegram_agent` `computer_zoom_screenshot` 工具与规范拒绝码解码。 |
| **6** | **Fail-Closed 输入护栏与双快照模型路由（Gateway Guardrails）** | `fabushi_harness::gateway` 全套协议转换（OpenAI/Anthropic/Gemini）、8 策略智能路由组、隐私脱敏、OAuth DPoP、系统代理自适应。 | **`X-Model-Id` 优先级与 `Chat`/`Parser` 能力分离**（本地零上游 `fabushi/_probe` 探针）；**Fail-Closed 输入预检护栏**：`400 guardrail_input_unsupported`（启用期禁非文本篡改）、`403 guardrail_blocked`、`503 guardrail_unavailable`（超时/超 1 MiB/未知状态/`modified`/返回文本不一致一律拒绝转发）；禁重定向与防自环校验；`stop` 保持 Fail-Closed，仅显式 `disable` 绕过；启用前做真实 `"Hello"` 深度探针；**双快照热重载凭据池**（重载失败保活旧快照并标记 `credential_reload_pending`）。 | `crates/fabushi_harness/src/gateway/guardrails.rs` + Server `/api/v1/fabushi/gateway/guardrails/*` + CLI `fabushi guardrail`。 |
| **7** | **至多一次 MCP 分发账本与严格 JSON 防护（MCP Broker）** | `FabushiMcpHub`、`StdioMcpPool`（SHA-256 去重+`killpg`）、`LoopbackToolRelay`（有界读行+常量时间 Bearer+跨 Bot 会话隔离+SSRF）、PKCE OAuth。 | **至多一次分发状态机**：`Pending → Authorized → Dispatching → Completed(cached) \| Unknown`（绑定调用指纹与 Schema+协议摘要，4h TTL；重启恢复将未决 `Dispatching` 标 `Unknown`，绝不自动重放）；**严格 JSON 重复键与嵌套深度（≤128）校验**；Schema 禁止非本地 `$ref`/`$dynamicRef`；RFC 9728 OAuth 受保护资源同源前缀校验。 | `crates/fabushi_harness/src/mcp/dispatch_ledger.rs` 集成至 `FabushiMcpHub`。 |
| **8** | **Linux Landlock ABI 3+ 无依赖写隔离与原生 OS 卫生** | macOS Seatbelt + Linux `bwrap` + `process_group(0)` + `killpg` + 最小环境白名单 + 隔离 `HOME` + 禁用敏感环境变量。 | **零外部依赖 Linux Landlock ABI 3+ 系统调用写隔离**（`SYS_landlock_*` 444/445/446 + `TRUNCATE` + `O_PATH\|O_NOFOLLOW` + `PR_SET_NO_NEW_PRIVS`），在未安装 `bwrap` 的 Linux 主机上仍自动实现内核级写隔离；Linux `statfs` `tmpfs`/`ramfs` 魔数核验防密钥落盘；`PR_SET_CHILD_SUBREAPER` + `/proc` 子进程安全清理探测。 | `crates/fabushi_harness/src/security/landlock_guard.rs` 接入 `security/sandbox.rs`（新增 `SandboxBackend::LinuxLandlock`）。 |
| **9** | **分阶段文件传输中继、Model-Free Lite 与供应链信任** | `TeleportCoordinator`（3 阶段勾选+SHA-256+32 MiB）、`LocalSandboxManager`（lume/docker/podman/gVisor）、`fabushi-guestd`、原生 PTY 终端（优于 NOCA 无界终端队列）。 | **分阶段文件传输中继**：256 KiB 分片 / 1 GiB / 10,000 条目、Windows 保留名与 `.stage-*`/`.backup-*` 路径过滤、拓扑清单校验、幂等分片续传、祖先/子孙路径锁、**`overwrite=true` 强制显式审批（即便预审批亦不可跳过）**、`.backup-<id>` 原子替换与 `publication.lock` 崩溃探测；**Model-Free Lite 直控模式**（白名单路由、单活跃会话、请求脱敏截断、PNG IHDR 解析）；**原子 `OperationJournal` + Ed25519 JWS 签名清单验签 + SSH `known_hosts` TOFU/预钉与禁 SHA-1 算法钉选**。 | `computer_use/{transfer_broker.rs, lite_mode.rs}` + `security/supply_chain.rs` + Server `/api/v1/fabushi/computer/lite/*` + CLI `fabushi computer doctor` 诊断增强。 |
| **10** | **工程红线与单一品牌治理** | `AGENTS.md` 六大红线、`check_opencode_guardrails.py`（R1–R6）、`check_fabushi_harness_guardrails.py`（H1–H7）、`verify_ledger_closure.py`（Gates 1–6.7）、单一品牌 `Fabushi`。 | 零第三方品牌泄漏，错误码固定化防信息泄露，所有敏感值经 `Zeroizing` 与脱敏边界保护（并在 Rust 中用 `zeroize::Zeroizing` 超越 Go 不可变字符串的堆残留限制）。 | 全新增 `fabushi_harness` 文件均 **≤ 720 行**（远低于 800 行红线），零 `#![allow(dead_code\|unused)]`，零 `simulate_*`，CLI 零依赖 Desktop，对外 100% `Fabushi` 品牌。 |

---

## 2. 四层统一架构落点

- **Layer 0（纯底座，零破坏）**：保持 `crates/browser-policy`（零 `{ workspace = true }`）、`crates/opencode_core`（`#![forbid(unsafe_code)]`）、`crates/fabushi_ui_specs` 既有契约不变。
- **Layer 1（唯一内核 `crates/fabushi_harness` + `crates/fabushi_remote_engine`）**：
  - `engine/{task_orchestrator.rs, task_whiteboard.rs, tests_task_orchestrator.rs}`
  - `skills/routing.rs`
  - `tools/bm25.rs`（升级独立字段 BM25F + 停用词）
  - `computer_use/{state_txn.rs, visual_zoom.rs, transfer_broker.rs, lite_mode.rs, tests_noca_cua.rs}`
  - `gateway/guardrails.rs`
  - `mcp/dispatch_ledger.rs`
  - `security/{landlock_guard.rs, supply_chain.rs}` + `security/sandbox.rs`（接入 `SandboxBackend::LinuxLandlock`）
  - `server_ops/mod.rs`（挂载 `tasks()`, `lite_mode()`, `input_guardrails()`）
  - `fabushi_remote_engine/src/snapshot_store.rs`（增加进程实例代际 `service_instance_id` 校验）
- **Layer 2（薄适配层 `crates/gpui_telegram_agent`）**：
  - `computer/cua_executor.rs`（严守 Gate 6.7 CAP-04 真实 `pub struct`/`pub fn`，新增 NOCA 规范拒绝码解析与 `zoom_screenshot` 辅助方法）
  - `hermes/{toolsets.rs, tools_agentic.rs}`（接入 `computer_zoom_screenshot` 与角色化 Skills 提示词支持）
- **Layer 3（统一接入面）**：
  - **Server** (`crates/gpui_telegram_server/src/routes/fabushi_tasks.rs` + `fabushi_harness.rs` + `tests/fabushi_noca_routes_tests.rs`)：规范 `AuthBearer` 路由 `/api/v1/fabushi/tasks/*`、`/api/v1/fabushi/computer/lite/*`、`/api/v1/fabushi/gateway/guardrails/*`
  - **CLI** (`crates/gpui_telegram_cli/src/{computer_cmd.rs, fabushi_harness_cmd.rs, unified_parser.rs}`)：严格零 `gpui_telegram_desktop` 依赖（H5），升级离线 `fabushi computer doctor` 并新增 `fabushi guardrail` / `fabushi lite` / `fabushi tasks` 命令簇
  - **Desktop** (`crates/gpui_telegram_desktop/src/views/app_shell/fabushi_local_harness.rs`)：挂载 `task_orchestrator()`、`lite_mode()`、`input_guardrails()` 至单一本地内核句柄

---

## 3. 验收标准清单（AC-01..AC-16）

- [ ] **AC-01（8 态编排与并发锁）**：`FabushiTaskOrchestrator` 严格执行状态转移矩阵、终态不可变、`stop` 优先于 `pause`、`BrowserUse ∥ TerminalUse` 并发且 `ComputerUse` 独占。
- [ ] **AC-02（配置不可变、单调预算与目标漂移恢复）**：配置指纹变化拒绝恢复；预算限额恢复只减不增；目标漂移或崩溃后撤销 `approve_tools` 且永不自动重放 `uncertain_call_id`。
- [ ] **AC-03（证据驱动 Assessor 仲裁）**：覆盖全量 `r1..rN`，拒绝 `NON_EVIDENCE_TOOLS` 自引，支持 2 次纠错 + 1 次丢弃步骤自动恢复 + `assessment_evidence_invalid` 诚实停机。
- [ ] **AC-04（角色分权白板与安全压缩）**：Executor/Planner/Assessor 视图精确截断（`2000`/`240`/全量）、`step_details` `6000` 字分页、`ContextCompactor` 安全交易边界切割 + 归档 `recall_context` + `20 MiB` 截图阈值 + 旧图裁剪回退。
- [ ] **AC-05（验证感知 Skills）**：`planning`/`execution` 分类、`profiles` 校验、每步 ≤3 技能、`## Verification` 仅路由 Assessor。
- [ ] **AC-06（BM25F 工具发现）**：独立字段归一化防止大 Schema 稀释工具名命中，停用词过滤且保持 CJK 支持。
- [ ] **AC-07（State-Bound 乐观并发与幂等墓碑）**：进程 HMAC `OpaqueIdAuthority`、`resource_epoch` 并发冲突拦截、`OwnerLostTombstone` 阻断盲重放、13 `refresh` / 6 `correct` 规范拒绝码。
- [ ] **AC-08（视觉无损裁切缩放）**：`zoom_screenshot` 真实 PNG 裁切 + Lanczos3 缩放、精确坐标逆映射、禁套娃缩放与 64 MP 防护。
- [ ] **AC-09（Fail-Closed 输入护栏与双快照路由）**：`400`/`403`/`503` 严格状态码、禁重定向与防自环、`stop` 保 Fail-Closed、深度 `"Hello"` 探针、`DualSnapshotCredentialStore` 故障保活。
- [ ] **AC-10（至多一次 MCP 账本与严格 JSON 防护）**：崩溃恢复 `Dispatching → Unknown`、重复键与深嵌套 JSON 拒绝、非本地 `$ref` 拒绝、RFC 9728 同源前缀校验。
- [ ] **AC-11（Linux Landlock ABI 3+ 与 tmpfs 核验）**：无 `bwrap` 时自动启用 `SandboxBackend::LinuxLandlock` 并实际拦截工作区外写入；`verify_tmpfs_or_ramfs` 正确识别内存文件系统。
- [ ] **AC-12（分阶段传输中继、Lite 模式与供应链信任）**：`overwrite=true` 永不绕过审批、Windows/路径遍历拒绝、Lite 白名单路由与脱敏日志、`OperationJournal` 原子锁、Ed25519 JWS 验签与 SSH `known_hosts` 预钉/禁 SHA-1。
- [ ] **AC-13（Server/CLI/Agent/Desktop 端到端接线）**：Server 集成测试、CLI 解析与 `doctor` 零密钥泄漏单测、Agent 工具与拒绝码单测、Desktop 编译全绿。
- [ ] **AC-14（三大强制门禁全绿）**：`check_opencode_guardrails.py` 6/6、`check_fabushi_harness_guardrails.py` 7/7 严格模式（全文件 ≤800 行、H5 零 Desktop 依赖）、`verify_ledger_closure.py --ci-without-upstream --skip-cargo` Gates 1–6.6 PASS 且 0 非 `dist/` Gate 6.7 违例。
- [ ] **AC-15（构建卫生与文档只增不删）**：`clean_build_garbage.py` 清理完毕；`TEST_INFRA.md` 与 `TEST_READY.md` 严格 append-only。
- [ ] **AC-16（v2.71.0 原子版本发布）**：6 处版本锚点原子同步 `2.70.0 → 2.71.0`，推送代码与 Tag `v2.71.0` 并核验 GitHub Actions 发布流水线。
