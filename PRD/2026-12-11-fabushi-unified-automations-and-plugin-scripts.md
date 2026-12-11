# PRD：Fabushi 统一自动化引擎与标准 `.zip` 插件脚本规范 (`fabushi.automation/v1`)

- **文档日期**：2026-12-11
- **适用架构**：Fabushi 统一四层 Harness（`fabushi_ui_specs` / `fabushi_harness` / `gpui_telegram_agent` / `gpui_telegram_cli` / `gpui_telegram_server` / `gpui_telegram_desktop`）
- **协议标识**：`fabushi.automation/v1`
- **核心理念**：单一真实内核、零 Token 确定性优先、两级自动化分层（轻量定时 Prompt vs 标准 `.zip` 自动化插件包）、零噪音状态语义、Fail-Closed 静态与沙盒安全治理

---

## 1. 背景与核心痛点

在 `v2.47.0` 完成 `.fapp` 向标准 `.zip`/`.tar.gz` 插件包迁移及基础 Durable Workflow 引擎落盘后，真实使用暴露出四类结构性体验与架构割裂：

1. **视觉与交互过度复杂（无限画布反模式）**：桌面端「工作流」默认暴露 n8n/ComfyUI 风格的无限点阵画布、彩色端口连线、条件菱形节点、手绘笔刷与便签；日常高频需求（“每天早 8 点发简报”、“每小时巡检订单变化”）被迫经历繁琐拖线，结果预览被硬截断为 2 行难以阅读。
2. **脚本缺少统一执行契约**：零 Token 脚本虽已能通过 `SupervisedChild` 运行，但缺乏统一的输入/输出 JSON 协议、跨次运行持久化状态机制、PEP 723 Python 依赖声明解析以及标准退出码语义（脚本无法在无变化时静默跳过，也无法主动触发人工接管，导致用户被迫拼装大量易碎 `Condition` 分支节点或承受通知轰炸）。
3. **插件生态与自动化调度割裂**：标准 `.zip` 插件无法一等公民方式声明零 Token 定时脚本或 Headless WASM 定时任务；桌面端 `shell_fapp_host` 的 `workflow.trigger` 仍是占位 Toast；已安装插件的启用/禁用/隔离/卸载与 `FabushiScheduler` 缺乏双向生命周期同步。
4. **生产级执行链路隐患（“晨间简报” 63,039 Token 事故根因）**：
   - 桌面画布节点字段名不对齐（`workflow_interactive.rs` 写入 `"task"`/`"agentId"`，而 `workflow_executors.rs` 仅读取 `"prompt"`/`"instructions"`/`"text"`），导致真实 Prompt 丢失并回退为 `"Manual run from Workflows canvas"`；
   - Layer-2 `FabushiBotWorkflowAiDriver` 向 LLM 暴露了临时未持久化会话 ID `wf_studio_ai_*` 且挂载全部工具集且无迭代上限，诱发模型反复调用 `workflow_manage` 查找不存在的 ID，空耗 63,039 Token 后报错；
   - `Output` 节点仅机械回显上游诊断文本而未真正投递桌面通知/聊天消息。

---

## 2. 统一两级自动化模型（Two-Tier Automation Model）

Fabushi 将所有周期性与事件驱动自动化收敛为清晰的两级模型，均由唯一底层内核 `FabushiWorkflowService` + `DurableWorkflowEngine` + `FabushiScheduler` 驱动，**严禁安装任何外部 OS 定时器**（`crontab`、`launchctl`、`LaunchAgents`、`schtasks`、`systemd`）：

| 层级 | 形态 | 适用场景 | Token 消耗 | 跨平台能力 | 演进路径 |
|---|---|---|---|---|---|
| **Tier 1：轻量定时 Prompt (`AiPrompt`)** | 自然语言指令 + 定时规则 + 投递目标（类似 Codex / Antigravity Automations） | 开放式信息检索、晨间简报、内容综述等语义模糊任务 | 按需消耗（精简执行上下文 + 禁递归工具 + 迭代上限 `max_iterations`） | 全平台（Desktop / Server / Mobile） | 稳定后可一键 **「⚡ 沉淀为 0-Token 插件 (.zip)」** |
| **Tier 2：标准 `.zip` 自动化插件包 (`fabushi.automation/v1`)** | 确定性脚本（Python PEP 723 / Shell / Node）、`BrowserScript`、`ComputerScript` 或 `logic/plugin.wasm` + `automations.json` + 可选 `SKILL.md` + 可选 `ui/web/` 或 `ui/schema.json` | 数据巡检、报表抓取、财务/电商流程、监控告警、跨平台定时计算 | **严格 0 LLM Token**（仅在开启 `SelfHealPolicy` 且失败时按需生成需人工审批的修复补丁） | `logic/plugin.wasm` 跨全平台；本地脚本/浏览器/桌面自动化自动约束为 `platforms: ["desktop"]` | 可本地一键安装、导出分享、导入即自动注册到调度器 |

---

## 3. 零 Token 脚本执行协议规范 (`fabushi.automation/v1`)

所有 `RunOp::ShellScript`（及 `.zip` 插件中打包的 `scripts/*`）遵循统一的 `fabushi.automation/v1` 协议（Layer-0 契约定义于 `crates/fabushi_ui_specs/src/contracts/automation_protocol.rs`，Layer-1 运行时实现于 `crates/fabushi_harness/src/workflows/script_protocol.rs` 与 `ops_script.rs`）：

### 3.1 结构化输入输出契约 (`FABUSHI_INPUT` / `FABUSHI_OUTPUT`)

每次节点执行前，引擎创建一个仅属主可访问（Unix `0700`）的临时 I/O 目录（随执行结束通过 `TempDir` RAII 自动清理），并将其以 `extra_writable_dirs` 形式安全挂载至 `SupervisedChild`（**即使在 `SandboxProfile::ReadOnly` 只读工作区模式下，脚本依然可写 `FABUSHI_OUTPUT` 与 `FABUSHI_STATE_FILE`，同时保持工作区严格只读**）：

- **输入环境变量 `FABUSHI_INPUT`（同时以只读文件描述符重定向至子进程 `stdin`）**：
  文件权限 `0600`，内容为 JSON 对象：
  ```json
  {
    "protocol": "fabushi.automation/v1",
    "workflow_id": "wf_github_releases",
    "run_id": "wfr_0195...",
    "node_id": "run_script",
    "params": { "repo": "bhrumom/gpui-fabushi" },
    "trigger_payload": { "trigger_source": "schedule", "params": { "repo": "bhrumom/gpui-fabushi" } },
    "state_file": "/tmp/fabushi-script-io-xxxx/state.json",
    "output_file": "/tmp/fabushi-script-io-xxxx/output.json",
    "workdir": "/Users/alice/.fabushi/workflows/wf_github_releases/work",
    "dry_run": false
  }
  ```
- **输出环境变量 `FABUSHI_OUTPUT`**：
  脚本将结构化结果写入 `FABUSHI_OUTPUT` 指定文件路径（上限 4 MiB，防 OOM）：
  ```json
  {
    "status": "ok",
    "summary": "发现 2 个新版本发布",
    "markdown": "### 新版本\n- `v2.48.0` ...",
    "data": { "new_count": 2 },
    "artifacts": [
      "diff.csv",
      { "path": "preview.png", "mime_type": "image/png", "label": "页面截图" }
    ],
    "checkpoint_reason": null,
    "checkpoint_url": null,
    "notify": true
  }
  ```
- **输出解析优先级与日志隔离**：
  1. 若 `FABUSHI_OUTPUT` 文件存在且非空：严格按 `AutomationScriptOutput` JSON 解析（非法 JSON 立即报错，便于 Dry-Run 暴露协议缺陷）；
  2. 否则检查 `stdout` 最后一个非空行：若为合法 JSON 对象且包含协议已知键（`status`/`summary`/`markdown`/`data`/`artifacts`/`checkpoint_reason`/`checkpoint_url`/`notify`），自动降级采纳为 `stdout_last_line_json`；
  3. 否则保持向后兼容纯文本 `plain_stdout` 模式；
  4. **`stderr` 严格保留为诊断日志流，永远不参与结构化结果解析**，且所有轨迹预览与持久化值均经过 `redact_secrets_in_str`/`redact_secrets_in_value` 脱敏。

### 3.2 跨次运行持久化状态契约 (`FABUSHI_STATE_FILE`)

- **隔离命名空间**：每个工作流独享 `FabushiStateDb` 中的 SQLite KV 键 `wf:kv:<workflow_id>:_script_state`（默认种子 `{}`）。
- **执行前注入**：引擎从 `WorkflowStateStore` 读取种子 JSON 并以 `0600` 原子写入 `FABUSHI_STATE_FILE`。
- **执行后提交语义（防状态污染）**：
  - 仅当退出码属于正常业务语义（`0` 完成、`10` 无变化跳过、`20` 人工接管）且文件内容相对初始字节发生变化时，校验合法 JSON + 密钥脱敏后原子写回 SQLite；
  - **`dry_run == true`**：脚本可读真实种子状态并验证其写出的状态 JSON 合法性，但**绝不回写 SQLite**；
  - **非预期失败（其他非零退出码或超时）**：**绝不回写 SQLite**，避免崩溃半写破坏既有游标或去重集合。

### 3.3 标准退出码语义（彻底消灭复杂 `Condition` 分支图）

| 退出码 | 枚举值 (`AutomationExitCode`) | 工作流运行态 (`WorkflowRunStatus`) | 下游与通知行为 | 状态回写 / 重试策略 |
|---|---|---|---|---|
| **`0`** | `Completed` | `Completed` | 继续后续节点；当且仅当 `notify != false` 时投递桌面通知/聊天消息 | 变更则持久化 `FABUSHI_STATE_FILE`；无重试 |
| **`10`** | `NoOpSkipped` | **`Skipped`** | **干净跳过下游节点与一切通知/聊天推送**（零告警、零垃圾消息）；`summary` 记录跳过原因 | 变更则持久化 `FABUSHI_STATE_FILE`（允许更新 `etag`/`last_checked_at`）；调度器记为正常完成 |
| **`20`** | `NeedsHuman` | **`PausedForTakeover`** | 持久化检查点并填充 `TakeoverRequest`（`checkpoint_reason` / `checkpoint_url` / 截图附件），触发 `CheckpointRequired` 引导用户在桌面/移动端人工接管并恢复 | 变更则持久化 `FABUSHI_STATE_FILE`；不触发重试与自愈 |
| **其他非零 / 超时** | `Failed(Option<i32>)` | `Failed` | 触发 `NodeErrorPolicy`（`Fail` / `Continue` / `PauseForHuman`）、`retry_max` 退避重试，以及可选的需人工审批 `SelfHealPolicy` 补丁提案 | **禁止**回写 `FABUSHI_STATE_FILE` |

### 3.4 PEP 723 内联 Python 元数据与 `uv run --script`

- **纯 Rust 解析器**：`workflows::script_store::parse_pep723_metadata`（及 Layer-0 `fabushi_ui_specs::contracts::automation_protocol::parse_pep723_inline_metadata`）解析标准 `# /// script ... # ///` 块中的 `requires-python` 与单行/多行 `dependencies` 数组（支持单/双引号与行内注释），并在校验期即拦截未闭合或畸形元数据块。
- **确定性运行时调度**：
  1. 检测到 Python 脚本包含 PEP 723 元数据块时，在安全水合的 `PATH`（含 `/opt/homebrew/bin`、`/opt/pipx/bin`、`/opt/pyenv/shims`、`/usr/local/bin`、`~/.local/bin`、`~/.cargo/bin` 等）中查找 `uv`；
  2. 若存在 `uv`：以 `uv run --script <script_path> [args...]` 在隔离 `HOME`/`TMPDIR` 沙盒内执行；
  3. 若未安装 `uv`：透明回退至已解析的 `python3` 执行，并在输出 JSON（`pep723_note`）及执行轨迹 `stderr_preview` 中明确记录元数据回退说明，绝不静默隐瞒。

### 3.5 静态脚本安全门禁 (`workflows::script_safety`)

`workflows::validator` 与 `apps::preflight_scan` 共享同一套静态安全扫描规则（`scan_script_safety` / `has_path_traversal`），在保存、Dry-Run 与 `.zip` 插件导入 Stage-1 预检阶段统一拦截：

1. **禁止外部 OS 调度器逃逸**（`external_os_scheduler_forbidden`）：拦截 `crontab`、`/etc/cron`、`launchctl`、`LaunchAgents`、`LaunchDaemons`、`schtasks`、`Register-ScheduledTask`、`systemd-run`、`systemctl enable` 等；
2. **禁止远程下载管道执行**（`remote_pipe_to_shell_forbidden`）：拦截 `curl ... | sh/bash/python/eval`、`wget ... | bash`、`bash <(curl ...)`、`iwr/Invoke-WebRequest ... | iex`；
3. **禁止硬编码凭据与高熵密钥字面量**（`hardcoded_secret_literal`）：拦截 `sk-proj-`/`sk-ant-`/`sk_live_`/`ghp_`/`github_pat_`/`xoxb-`/`AKIA...`/`AIza...`/PEM 私钥头以及敏感变量名（`api_key`/`access_token`/`password`/`webhook_secret` 等）赋予高熵（Shannon 熵 ≥ 3.4 且长度 ≥ 16）字面量；放行 `{{ $secrets.<key> }}`、`os.environ`、`YOUR_*` 等安全引用；
4. **禁止路径穿越与宿主机敏感凭据访问**（`path_traversal_forbidden`）：拦截 `cwd`/`program`/`args`/脚本中的 `../`/`..\`、根目录 `cwd: "/"` 及 `~/.ssh/id_*`、`~/.aws/credentials`、`/etc/shadow` 等路径。

---

## 4. 标准 `.zip`/`.tar.gz` 自动化插件包与 Headless WASM 定时执行

### 4.1 统一插件包解剖结构

延续 `v2.47.0` 标准归档规范（`LegacyFapp` 仅作历史只读兼容），一个标准 `.zip` 插件包可同时承载 **无头自动化（无 UI）** 或 **富交互 UI + 自动化**：

```text
my-invoice-monitor.zip
├── manifest.json            # FabushiAppManifestV1（可由 archive_synth 自动合成）
├── SKILL.md                 # 可选：教导 AI 如何使用/排查本自动化插件
├── automations.json         # 或 automations/*.json / workflows/*.json 声明定时与参数
├── scripts/                 # 可选：桌面端 0-Token 脚本（PEP 723 Python / Shell / Node）
│   └── check_invoices.py
├── logic/
│   └── plugin.wasm          # 可选：跨平台零 JIT wasmi 无头定时逻辑
└── ui/                      # 可选：纯自动化插件无需 UI；有 UI 则在 Automations Studio 提供“打开插件界面”
    ├── web/index.html       # 或 ui/schema.json
    └── ...
```

### 4.2 平台边界强制约束

- 包含桌面本地脚本（`python`/`sh`/`browser_script`/`computer_script`）的插件包：在 `archive_normalize` 与 `preflight_scan` 阶段自动将 `platforms` 约束为 `["desktop"]`（拒绝伪装声明支持 `ios`/`android` 本地执行）；
- 纯 `logic/plugin.wasm` 自动化插件：保持全平台可执行（Desktop / Server / Mobile 均可零 JIT 沙盒运行）。

### 4.3 跨平台 Headless WASM 定时执行 (`RunOp::WasmAutomation`)

- **Workflow 算子**：`RunOp::WasmAutomation { app_id, automation_id, params, output_key }`（配套 `DurableWorkflow::wasm_automation` 与 `has_wasm_automation`）；
- **统一后端抽象**：`WorkflowWasmBackend::run_wasm_automation(&WasmAutomationRequest) -> Result<WasmAutomationOutcome, String>`，通过 `with_wasm_backend` / `set_wasm_backend` 挂载到 `DurableWorkflowEngine` 与 `FabushiWorkflowService`；
- **语义对齐**：`WasmAutomationOutcome::{Completed, Skipped, NeedsHuman}` 与脚本退出码 `0`/`10`/`20` 保持 1:1 语义一致；
- **底层桥接**：`apps::wasm_headless::HeadlessWasmOp::ScheduledRun { automation_id, trigger_payload }` 经 `HostBridgeWorkflowWasmBackend` 在 `wasmi` 燃料与内存预算沙盒中执行，受 SHA-256 资产校验、衰减 Capability Token 与熔断隔离保护。

### 4.4 插件 ↔ 调度器双向生命周期与所有权元数据

- `WorkflowRecord` / `CreateWorkflowInput` / `UpdateWorkflowInput` 新增三项向后兼容元数据（通过 `ensure_workflow_columns` 幂等 `ALTER TABLE` + `idx_workflows_plugin_app` 索引升级现有 SQLite 库，不破坏 `PRAGMA user_version`）：
  - `source_plugin_app_id: Option<String>`
  - `source_plugin_automation_id: Option<String>`
  - `has_plugin_ui: bool`
- `FabushiWorkflowService::list_workflows_by_plugin(plugin_app_id)` 支持插件安装/更新时自动注册或更新定时任务，禁用/隔离时暂停调度，卸载时级联清理调度与托管脚本目录；
- 桌面端 `shell_fapp_host.rs` 的 `workflow.trigger` 动作直连 `FabushiLocalHarness::workflow_service()` 真实触发执行，彻底移除历史占位 Toast。

---

## 5. 强制 Dry-Run 校验与权限审计 (`dry_run_and_verify`)

在启用任何无人值守定时自动化之前（无论是通过 Agent 工具、CLI 还是 Desktop Automations Studio），调用 `FabushiWorkflowService::dry_run_and_verify(workflow_id, inputs)` 执行四段式闭环验证并返回 `DryRunVerificationReport`：

1. **Schema 与 DAG 校验**：`validate_workflow` 检查节点 ID、DAG 无环、5 字段 Cron + IANA 时区、`ZeroToken*` 模式禁止 `AiStep`；
2. **静态安全扫描**：执行 `scan_script_safety` 与 PEP 723 语法校验，静态未通过时直接拒绝启动任何子进程；
3. **权限与依赖清单采集 (`WorkflowPermissionSummary`)**：自动提取 `strictly_zero_token`、`requires_desktop_local_script`、`requires_workspace_write`、`requires_browser`、`requires_computer_use`、`requires_wasm_plugin`、`requires_ai_step`、`secret_keys`（扫描所有 `$secrets.*` 引用，零明文暴露）、`http_hosts`、`tool_names`、`wasm_app_ids`、`pep723_dependencies` 与插件归属信息；
4. **非落盘试跑契约验证**：以 `dry_run = true` 执行真实引擎（不写 KV/SQLite 状态），校验零 Token 纯度、输出协议合法性及 `0`/`10`/`20` 合法终态/暂停态。

---

## 6. 统一「自动化 / Automations」Studio UX 与三端对齐

### 6.1 Desktop Automations Studio（Master-Detail 取代无限节点画布）

- **左栏（Master 列表）**：
  - 筛选胶囊：`全部` · `0-Token 脚本/插件` · `AI 智能任务` · `待接管`；
  - 卡片高密度信息：名称、启用开关、模式徽标（`⚡ 0-Token` / `🧩 插件自动化` / `🤖 AI 智能任务`）、可读调度摘要（`每天 08:00 · 唤醒补跑`）、最近运行状态徽标（`完成` / `无变化跳过` / `待人工接管` / `失败`）、耗时与 Token 计数（`0 Token` vs `N Token`）；
  - 顶部快捷操作：`+ 新建自动化`（轻量 AI Prompt 或 0-Token 脚本）、`📦 导入插件 (.zip)`；
  - 全局任务中心 `Cron` 视图与 Automations Studio 统一数据源并支持直达跳转。
- **右栏（Detail & 运行时间线）**：
  - 顶栏操作：模式与插件徽标（`has_plugin_ui == true` 时显示 `打开插件界面`）、启用开关、`▶ 立即运行`、`🧪 试跑 (Dry-Run)`、`⚡ 沉淀为 0-Token 插件 (.zip)`、`📦 导出 .zip`、`删除`；
  - **调度与投递卡片**：预设（每小时 / 每天 / 每周 / 每月 / 自定义 Cron）+ IANA 时区 + 休眠唤醒补跑 + 投递目标（`桌面通知` / `指定会话` / `静默记录`）；
  - **模式感知主体**：
    - *AI 任务*：独立 Prompt 编辑器 + 模型选择 + 权限与 Dry-Run 摘要；
    - *0-Token 脚本 / 插件*：**纵向线性步骤卡片**（Trigger → Script / Browser / Computer / WASM → Delivery），展示可折叠脚本代码、PEP 723 依赖徽标、Vault 密钥键芯片（零明文）、参数配置与退出码图例（`0 成功 · 10 无变化跳过 · 20 人工接管`）；
  - **运行历史与实时轨迹时间线**：完整可读输出（不再截断 2 行），精确耗时与 Token，内联 **`✋ 人工接管并恢复`**（针对 `PausedForTakeover`）及 **`🩹 AI 自愈补丁`** 审查批准按钮（针对 `SelfHealPatchProposal`）。
- 既有 `workflow_canvas.rs` 导出符号与单测保持完整编译通过（仅退居非默认入口，确保 tdesktop 账本零破坏）。

### 6.2 Agent / CLI / Server 一致性

- **Agent (`workflow_tools.rs`, `context.rs`)**：支持标准脚本引导与静态校验、`package_plugin` / `distill_to_plugin` 一键打包安装为标准 `.zip` 插件、强制 Dry-Run 门禁；`FabushiBotWorkflowAiDriver` 隔离执行上下文与工具策略，彻底根治“晨间简报”失控循环。
- **CLI (`gpui_telegram_cli`)**：新增 `fabushi workflow package <id> --out <file.zip>`、`fabushi workflow kv get|set <id> <key> [value]`，清晰展示 `Skipped (exit 10)` / `PausedForTakeover (exit 20)` 与插件来源，严格维持**零 `gpui_telegram_desktop` 反向依赖**（护栏 H5）。
- **Server (`/api/v1/fabushi/workflows/*`)**：提供自动化打包导出、状态与检查点查询及 `Skipped` 非报错语义对齐，绝不触碰 R3 计费与鉴权路由。

---

## 7. 工程护栏与交付验收标准

1. **红线与护栏 100% 全绿**：
   - `python3 scripts/check_opencode_guardrails.py`（R1–R6 全绿，含 9 个桌面布局 `pub const`、`shell_observers.rs`/`shell_orca.rs`、Server R3 计费鉴权）；
   - `python3 scripts/check_fabushi_harness_guardrails.py`（H1–H7 全绿，含 `fabushi_harness` / `fabushi_ui_specs` / `opencode_core` 全部 `.rs` 文件 **≤ 800 行**、零 `#![allow(dead_code)]` / `#![allow(unused)]`、零 CLI→Desktop 依赖）；
   - `python3 scripts/verify_ledger_closure.py --ci-without-upstream --skip-cargo`（`inherited/` 原样不动、3,441 条账本与 Gate 6.7 零破坏）。
2. **核心端到端测试矩阵**：
   - `FABUSHI_INPUT`（文件 + `stdin`）、`FABUSHI_OUTPUT`（文件 + `stdout` 末行 JSON 回退 + `stderr` 纯日志隔离）、`FABUSHI_STATE_FILE`（跨次 SQLite 持久化 + `dry_run`/失败隔离）；
   - 退出码 `0`（含 `notify: false` 静默）、`10`（`WorkflowRunStatus::Skipped` 零通知轰炸 + 跳过下游）、`20`（`PausedForTakeover` + 接管恢复）、其他非零（失败不污染状态）；
   - PEP 723 元数据解析、`uv run --script` 执行与无 `uv` 时的 `python3` 透明回退轨迹说明；
   - 静态安全拦截（外部调度器、`curl | sh`、硬编码密钥、路径穿越）与 `dry_run_and_verify` 权限报告；
   - 标准 `.zip`（无头脚本 / UI+自动化 / `logic/plugin.wasm` `ScheduledRun`）预检、打包回环、安装自动注册调度与卸载清理；
   - “晨间简报”回归测试（真实 Prompt 路由、禁递归工具、真实投递、零 phantom workflow ID 报错）。

---

## 8. 多 Bot / 多插件工作流编排与双视图融合（Wave 2 · `v2.49.0`）

为同时满足「高密度列表/历史管理」与「多智能体 + 多插件串联编排」两类核心场景，Fabushi 确立清晰的分层定位：**已安装 `.zip` 插件应用（纯脚本 / 浏览器 / 桌面 / WASM / UI 插件）是可复用的原子能力积木，而工作流（Workflow）是顶层多 Bot / 多插件编排器**。

### 8.1 双视图融合（`画布编排` ↔ `列表与历史`）

- 桌面端「工作流」页提供顶栏分段切换器 **`画布编排`** | **`列表与历史`**，双视图共享同一份 `FabushiWorkflowService` 持久化数据源与当前选中状态；
- 用户既可在 **画布编排** 中直观串联 `[Trigger] → [🔌 插件应用 A] → [🔌 插件应用 B] → [🤖 Bot 节点（挂载插件）] → [Output]`，也可一键切换至 **列表与历史**（Automations Studio Master-Detail）查看定时状态、权限审计、完整运行轨迹与人工接管操作；
- 列表详情提供 **`在画布中编排`** 快捷跳转，实现双向无缝衔接。

### 8.2 插件一等公民节点契约（Layer 0 / Layer 1）

1. **Layer 0 UI/CLI 契约 (`fabushi_ui_specs::contracts::workflow_runtime`)**：
   - `WorkflowRunNodeConfig::PluginApp { app_id, automation_id, params }`（`mode = "plugin_app"`、`is_zero_token() == true`），内置非空与防路径穿越校验。
2. **Layer 1 引擎算子 (`fabushi_harness::workflows`)**：
   - **`RunOp::PluginInvoke { app_id, automation_id, params, output_key }`**：0 LLM Token 确定性算子，支持 `app_id`/`automation_id`/`params` 模板求值，将上游节点输出（`upstream_payload`）与显式参数透传给目标插件自动化，并保持退出码 `0`（完成）/ `10`（`Skipped` 静默跳过下游）/ `20`（`PausedForTakeover` 暂停待人工接管）1:1 语义一致；
   - **`WorkflowPluginBackend` 与内置 `ServicePluginBackend`**：`FabushiWorkflowService::new` 默认自动挂载基于 `Weak<DurableWorkflowEngine>` 的 `ServicePluginBackend`（零循环引用，且支持通过 `with_plugin_backend` / `set_plugin_backend` 覆写），开箱支持 `FabushiWorkflowService::invoke_registered_plugin_automation(&PluginInvokeRequest)` 按 `source_plugin_app_id` / `source_plugin_automation_id` 解析并链式执行已注册插件；
   - **Fail-Closed 循环与深度护栏**：强制执行最大嵌套深度 `MAX_PLUGIN_INVOKE_DEPTH = 4` 与活跃调用链循环检测（`visited_workflow_ids`），同时在严格零 Token 模式下禁止子插件消耗 LLM Token，彻底阻断 `Plugin A → Plugin B → Plugin A` 递归死循环与越权消耗。
3. **Bot 节点绑定插件 (`FlowNodeKind::AiStep` / `AiStepRequest`)**：
   - 新增向后兼容可选字段 `bound_plugin_app_ids: Vec<String>` 与 `bound_plugin_automation_id: Option<String>`（`#[serde(default, skip_serializing_if = ...)]`），支持将已安装纯脚本/自动化插件显式绑定至指定 Bot 节点，并在静态校验与 `WorkflowPermissionSummary.plugin_app_ids` 中全程可见可审计。

