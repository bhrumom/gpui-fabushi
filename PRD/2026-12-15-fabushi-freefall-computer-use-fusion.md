# PRD：Fabushi 电脑操作能力深度融合方案（扬长补短 — 水桶型 Computer-Use 3.0 架构规范）

- **文档日期**：2026-12-15
- **目标仓库**：`bhrumom/gpui-fabushi`（桌面 CUA 唯一规范源码仓；`bhrumom/fabushi-backend` 仅承载 `official-device-mcp` 设备代理与站点发布元数据，`fabushi-extension/fabushi-Extension` 仅承载 `/computer` 扩展桥接入口）
- **基线版本**：Fabushi `v2.67.0`（`87f8bd47`）→ 融合里程碑 `v2.68.0`
- **状态**：Wave 1–3 全量落地、三端编译审计与 122 项自动化测试通过（严格遵循 `AGENTS.md` 单一内核、800 行文件棘轮、品牌归一与 6 条工程红线）
- **核心原则**：**扬长补短（水桶理论）**——100% 保留并强化 Fabushi 既有企业级 CUA 2.0 底座优势，系统吸收开源项目 `walidboulanouar/freefall` 在交互模式分离、帧漂移防误点、AX 元素表与三层定位、零模型即时指令、确定性多语言安全底线、Guide/Draw 引导叠加层、人类优先被动输入监听与三端 OS 加固方面的最佳工程实践，全部收束至唯一 **`Fabushi`** 单一内核。

---

## 1. 背景与融合目标：从「长板突出」到「无短板水桶型 CUA」

经过 `v2.3.0` → `v2.66.2` 的演进，Fabushi 已建成业界领先的企业级多后端 Computer-Use 2.0 体系（`crates/fabushi_harness/src/computer_use/*` 19 个模块 10,954 行 + `crates/fabushi_remote_engine/` 50 个模块 52,866 行 + `crates/fabushi_remote_daemon/` 8,966 行 + Desktop Floating CUA / PiP / Notch Pill / Point-and-Chat）。但在与 Freefall 的源码级横评审计后，我们识别出 **9 项可被直接补齐的交互精度、隐私边界与三端底层短板**：

1. **全屏采集未排除自身窗口**：`macos_screen_capture.m` 在全屏 `SCContentFilter` 中传入 `excludingWindows:@[]`，Fabushi 自身主窗、Floating CUA 窗口、Notch Pill 与光标叠加层可能混入 VLM 截图。
2. **缺少零侵入人类优先被动监听（Input Tap）**：`macos_global_hotkey.m` 仅注册离散 Carbon 热键，尚无 listen-only `CGEventTap` / Win32 `WH_*_LL` / X11 XInput2 被动监听用户移动鼠标或按键以瞬时自动礼让（Auto-Yield）并在全模式生效 `Esc×2` 熔断。
3. **缺少像素级局部帧漂移门控（Frame-Drift Gating）**：当前 `expected_frame_id` 仅核对 `SnapshotStore` 序列号（且对 `Desktop` 目标拒绝），缺少非漂移亮度网格 `FrameGate`、±48px 局部脏区碰撞检测与 17×17 目标块像素比对，弹窗/Toast 突现时存在错点风险。
4. **键盘映射硬编码 US-ANSI**：`input/mod.rs` 仅含静态美式键码表，缺少 macOS `TISCopyCurrentKeyboardLayoutInputSource` + `UCKeyTranslate` 与 ASCII 兜底（AZERTY/QWERTZ/JIS/Dvorak 快捷键易错位），且缺少 `IsSecureEventInputEnabled()` 保护与 Electron `axType` 200ms 稳定轮询。
5. **缺少「只教不点」Guide 模式与屏幕标注/回答卡叠加层**：现有 `NativeCursorOverlayManager` 仅绘制 AI 指针与点击涟漪，尚无元素锚定高亮框、弯曲引导箭头、步骤徽章、动画荧光笔与防钓鱼/防伪造 Markdown 回答卡。
6. **交互模式与权限边界未正交拆分**：缺少 `DryRun` / `Background`（禁 OS 全局热键防串窗）/ `Drive`（显式 `drive_consent` 撤权即回退）/ `Guide`（脑端+客户端双强制只读白名单）四模式状态机，以及按 AI 供应商维度的 `VendorDisclosureConsent` 披露机制。
7. **缺少零模型毫秒级即时指令与确定性多语言安全底线**：高频口令（`scroll down`、`next tab`、`again`、`zoom in`）仍需走完整 VLM 回合；LLM 风险评估可能低估 `Delete`/`Send`/`Pay` 等高危按钮，亟需 11 语种确定性 Risk Floor 与 Shell 混淆归一化拦截。
8. **三端 OS 底层隐私与崩溃防护可进一步加固**：Linux X11 Composite 像素复用污染防护（`PaintTracker`）、AT-SPI 数字角色 `ROLE_PASSWORD_TEXT (40)` 与白名单动作、Wayland 私有模式禁选整屏、Windows UWP `ApplicationFrameHost.exe` 防伪造、`GetMessageW == -1` 钩子丢失熔断、`SendInput` 部分发送抬键恢复、以及跨平台 `(pid, start_time_us)` 防 PID 复用校验。
9. **缺少六时钟延迟瀑布流与 Freefall 级 CLI 诊断体验**：缺少以 `verified_t` 为基准的 `See / Send / Think / Act / App / Check` 六时钟观测指标，以及覆盖三端权限、四模式、捕获作用域、指针容差、`Esc×2`、键盘布局/安全输入、显示缩放、本地守护进程、沙盒运行时与零密钥泄露 Provider 探针的 `fabushi computer doctor`。

**架构铁律（严禁违背）**：
- **绝不新增平行 Agent Runtime 或第二套 CUA 引擎**：全部新增能力作为正交子模块（每文件 **≤ 800 行**）内聚并入 `crates/fabushi_harness/src/computer_use/` 与 `crates/fabushi_remote_engine/src/`。
- **绝不泄露第三方品牌**：所有对外 UI、CLI、API、文档、提示词、叠加层防伪标识与环境变量前缀 100% 统一为 **`Fabushi`** / `fabushi` / `FABUSHI_*` / `~/.fabushi/`。
- **绝不触碰单一浏览器栈边界**：所有 `browser_*`/`cdp_*` 仍保持 `BlockedBrowserShadow` 无条件拦截，`crates/bot-browser` 维持唯一浏览器引擎地位。

---

## 2. 11 大领域横评矩阵：Fabushi 既有优势 vs Freefall 最佳设计 vs 统一 Fabushi 目标态

| # | 能力领域 | Fabushi 既有优势（MUST 保留） | Freefall 最佳设计（吸收转化） | 统一 Fabushi 目标态（水桶型终态） |
|---|---|---|---|---|
| **1** | **Execution Modes（执行模式与披露同意）** | 启动期不可变 `ComputerUsePermissionMode`（`Standard` / `Bounded{manifest}` / `Unrestricted` 双标记校验）；`Watch` vs 零延迟 `Interactive Takeover`；`delivery: auto\|background\|foreground` 严禁静默抢焦点。 | 4 交互模式严格分层：`dry-run`（规划不注入）、`background`（AX/PID 不动光标 + 拒绝 `GLOBAL_COMBOS` 并中止本轮余下动作防误打字）、`drive`（显式 `drive_consent: true`，撤权即 `stop()` 回退 `dry-run`，零静默重试）、`guide`（脑端+客户端双强校验只读白名单）；闲置态才允许切模式并清理历史；按 AI 厂商粒度的 `VendorDisclosureConsent`。 | **正交三维模型**：启动期不可变安全边界（`Standard`/`Bounded`/`Unrestricted`） × 会话交互模式（`CuaInteractionMode::{DryRun, Background, Drive, Guide}`） × 供应商披露同意（`VendorDisclosureConsent`）。`Background` 遇跨平台 `GLOBAL_COMBOS` 返回 `RefuseAndAbortTurn`；`Guide` 双端强制零输入合成；`Drive` 强制显式同意且活体监听在线。 |
| **2** | **Capture Privacy & Frame-Drift Gating（采集隐私与帧漂移门控）** | 原生 SCK / WGC / X11 / Wayland 单窗离屏采集；`expected_frame_id` 快照序号校验；单次使用 `capture_id` + `SessionCaptureScaleRegistry`；`wait_for_damage_settle` 画面稳定等待。 | 256×160 BT.601 整数亮度网格 `FrameGate`（仅在变更上报时更新基线防止慢变漂移，输出 `changed_rect` 并刷新 `verified_t`）；多层防过期：±48px 局部脏区交叉（>1500ms）、17×17 目标块像素 diff、`FreshFrameBarrier` 中止后强制新帧、流式 `<2%` 微变忽略重规划过滤、感知屏幕变化的 3 次重复 `Stuck` 断路器；`AppPrivate` 绑定 `(pid, start_time_us)` + +8pt 自动裁剪 + 锁存式 `PrivateFrameGuard`（窗外亮度>24像素 >0.5% 即锁存熔断）；全屏 `SCContentFilter` 排除自身应用窗口。 | `fabushi_harness::computer_use::frame_gate` 统一承载 `FrameGate`、`FrameHistory`、`FreshFrameBarrier`、`ScreenAwareRepeatBreaker` 与 `PrivateFrameGuard`；`fabushi_remote_engine` 同步修复 macOS 全屏自身窗口排除、开启 `Desktop` 目标 `expected_frame_id` / 局部漂移检验，并在 Private 模式下对窗外与密码框像素执行双重全黑遮罩。 |
| **3** | **AX Element Table & 3-Tier Live Grounding（无障碍元素表与三层实时定位）** | 跨平台 AX / UIA / AT-SPI2 树遍历（已含密码节点脱敏）；会话 LRU `SnapshotStore` + `element_token` + 紧凑 Markdown `since` 增量 diff；Apple Vision OCR + SoM `[#1]..[#N]` 编号叠图；`inspect_element_at_point` 悬停反查。 | 确定性 `CompactElementTable`（启用控件→禁用控件→文本图像分组、`y/8` 阅读序、上限 150、8 表环形缓存、`same_table` 无变更空包节流）；值无关 `ElementSnapshot` 动作前 ±1pt 复核（输入文本不致自身过期）；跳过整个密码子树；`snap_point_to_element` 自动像素吸附 `#N` 与 `smallest_element_under` 供给安全门；Live 3 层 `Resolver`（1. 毫秒级 AX 模糊+序数词匹配 → 2. Top-40 候选纯文本消歧 → 3. 视觉定位器 + `RAW_TOLERANCE_PX = 16` 原始坐标护栏）。 | 在 `element_table.rs` 落地 `CompactElementTable`、`ElementTableRing` 与 `LiveTargetResolver`，无缝衔接既有 `SnapshotStore`、`element_token` 与 Apple Vision SoM 管线；提供 `Pixels` / `Norm1000` 双坐标空间渲染与 `unchanged: true` 零冗余帧推送。 |
| **4** | **Zero-Model Instant Commands（零模型毫秒级即时指令）** | 零 Token 确定性持久工作流 `ComputerScriptApp`（`RunOp::ComputerScript`）与 `CuaScriptFlowRunner`（批流程脚本）。 | 约 1ms 零 LLM 确定性解析器 `instant.py`：覆盖 `scroll up/down [N\|a little\|a lot]`、翻页、`next/prev tab`、`zoom in/out`（OS 感知 `cmd`/`ctrl`）、`press <chord>`、指针处 `click/double/right`、`type`、`open` 及 15s 窗口内 `again`/`a little more`（1.0x/0.5x）；`is_tasky_phrase` 自动将复合意图退回 LLM；`clean_voice_transcript` 清噪 + 12 语种 `is_stop_phrase` 即停词；全部复用同一 `SafetyGate` 与当前模式。 | `instant_commands.rs` 落地零模型即时指令解析与 12 语种语音即停清洗，**强制经由 `ComputerUsePolicyGate` + 活跃 `CuaInteractionMode` 执行**（`Guide` 拒绝注入、`DryRun` 仅演练），与既有零 Token 工作流形成「单步毫秒口令 + 多步持久脚本」双层零推理加速。 |
| **5** | **Safety Floor & Anti-Spoofing（确定性安全底线与防伪造）** | `ComputerUsePolicyGate` 递归剥离 27 个 `FORBIDDEN_COMPUTER_TRUST_KEYS` 与 `_*` 入参；SHA-256 值绑定一次性 `ApprovalLedger`；`BlockedBrowserShadow` 绝对拦截；`LiveToolApprovalGate` 桌面悬停审批。 | 4 级 `SafetyGate`：`normalize_for_deny` 剥离 `$IFS` / `\s\udo` / 引号拆词 Shell 混淆 + POSIX/Windows `HARD_DENY_PATTERNS`；破坏性删除组合键与含 `\n`/`\r` 多行 `type` 必确认；**11 语种确定性 Risk Floor**（覆盖 EN/ZH/JA/KO/ES/FR/DE/PT/RU/AR/HI 高危词如 `Send`/`Delete`/`Pay`/`Submit`/`发送`/`删除`/`支付`，即使 LLM 风险分偏低仍强制确认）；`CuaTaskOrigin`（`User` vs `Model`/`Replay`/`Live`/`Mcp`）防记忆投毒 + 不可信数据围栏 + `redact_sensitive_text` 全链路密钥脱敏。 | `safety_floor.rs` 直接加固 `ComputerUsePolicyGate`，在既有值绑定审批账本之上叠加 Shell 混淆硬拦截、多行键入/删除键必确认、11 语种确定性 Risk Floor（结合 `smallest_element_under` 像素反查标签）、记忆来源污点隔离与统一凭证脱敏。 |
| **6** | **Guide / Draw Overlay System（引导/标注叠加层系统）** | 原生 AppKit 浮动 AI 光标 `NativeCursorOverlayManager`（Fitts/Bezier 飞行轨迹 + 点击涟漪 + 自身遮挡检测）；Point-and-Chat 全屏 GPUI 选区叠加层。 | 16 动词标注与回答卡语法（`box`/`highlight`/`circle`/`ellipse`/`line`/`arrow`/`stroke`/`pen`/`marker`/`step`/`label`/`card`/`text`/`erase`/`clear`/`answer`），支持 `#N` 元素锚定与 `@id` 替换、15 色+`MIN_ALPHA=0x40`、Catmull-Rom 平滑与二次贝塞尔上弧箭头；`DrawBudget`（12/轮、24/10s、8 常驻、24 同屏、2 回答卡/轮）；防钓鱼/防点击劫持（`asks_for_secret`、`strip_links`、禁 `apple.logo`、`SecureFields.covers`、强制品牌徽标）；**描边选择性点击穿透**（内部可直点底层应用）；8Hz 随窗/随元素漂移追踪。 | `draw_overlay.rs` + `draw_geometry.rs` 在 Layer 1 提供纯 Rust 语法、预算、几何与安全仲裁；`fabushi_remote_engine/src/draw_overlay_bridge.rs` 与 macOS `FabushiDrawOverlayController` 提供多屏 `NSPanel` 渲染与选择性穿透，每条标注强制佩戴 **`"F"` / `"Fabushi"`** 防伪标识，全模式可用并在 `Guide` 模式下零注入辅助教学。 |
| **7** | **Human-Priority Input Tap & Kill-Switch（人类优先接管与紧急熔断）** | `RemoteControlHub` 租约、`PreemptionToken`、`last_kill_switch_epoch`、`FocusGuard` 自动还原焦点与光标、Floating CUA 零延迟 `HumanTakeoverInputDispatcher`。 | 被动只读 `UserInputTap`（macOS `.listenOnly` `CGEventTap` 超时自恢复 / Win `WH_*_LL` / Linux XInput2），所有自发事件打标 `EVENT_TAG = 0x05C7_D1FE` 避免自触发；`KillSwitch`（1.0s 内 `Esc×2` 全模式触发 `KillAll`，单 `Esc` 清标注+停语音）；3 档 `PointerTolerance`（`Sensitive` 2次/250ms、`Standard` 3次/250ms、`Assistive` 3次/500ms 且 ≥48pt 直线位移防辅具抖动）；`InputArbiter`（`Drive`/`DryRun` 自动礼让 + 1.5s 人类空闲冷却，`Background`/`Guide` 静默不打扰）；`Held` LIFO 释放 + 崩溃/信号兜底 + `partial_send_recovery_ups`。 | `fabushi_remote_engine/src/input_arbiter.rs` 与 macOS `fabushi_{start,stop}_human_input_tap` 接入 `RemoteControlHub`：全路径自发事件统一标记 `FABUSHI_EVENT_TAG = 0x05C7_D1FE`，`Esc×2` 全局秒停，人类动鼠标/按键瞬时礼让并原子释放全部按下修饰键/鼠标键。 |
| **8** | **Native OS Hardening [macOS / Linux / Windows]（三端原生 OS 加固）** | macOS `SLEventPostToPid` + SCK + AX + Vision OCR；Windows UIA COM 8 模式 + `PostMessageW` + WGC/PrintWindow；Linux `zbus` AT-SPI2 + `x11rb` + Wayland 检测。 | **macOS**：`CGEventField(91/92)` 精准路由 `postToPid`、`TIS` `UCKeyTranslate` 动态键盘布局 + ASCII 兜底 + ≤20 UTF-16 分片、Electron `axType` 200ms 轮询防重打、`IsSecureEventInputEnabled()`、隐私安全遮挡错误（对 LLM 隐藏遮挡应用名）；**Linux**：X11 Composite+Damage `PaintTracker` 防 foreign 窗口残影、AT-SPI 数字角色 `40` + `PRESS_ACTIONS` 白名单、`/proc/<pid>/stat` 末 `)` 解析、Wayland Private 模式拒选 Monitor；**Windows**：`WaitForSingleObject(0)` 防僵尸进程、`ApplicationFrameHost.exe` 实名核验后才归因 UWP `CoreWindow`、`CachedIsPassword().unwrap_or(true)` Fail-Closed、UIA 动作阶梯、`GetMessageW == -1` 触发 `HooksLost` 停机、`SendInput` 半发抬键恢复。 | 全部纯决策逻辑沉淀至 `fabushi_remote_engine/src/platform_guards.rs`（可在 Linux/macOS/Windows CI 全量单测），平台原生层分别落盘至 `macos_screen_capture.m`、`input/{mod,macos_bg,linux_bg,windows_bg}.rs`、`ax_platform/{macos,linux,windows}.rs` 与 `capture/{macos,linux,windows}_window.rs`。 |
| **9** | **Six-Clock Latency Waterfall & Diagnostics（六时钟延迟瀑布流与诊断）** | `ComputerStreamEventBus` + `TrajectoryStore` + `ffmpeg` 回放拼接；离线零鉴权 `fabushi computer doctor\|status\|permissions` CLI 诊断。 | **Six Clocks**：`observation_ms`（基于 `verified_t`）、`transport_ms`、`inference_ms`、`line_ms`、`dispatch_ms`、`app_response_ms`、`feedback_ms`（+ `confirm_wait_ms`、`total_ms`）；换行即派发的 `StreamingLineParser`（保留模型原生 `source_line`）；`doctor` 提供直白中文/英文 System Settings 修复路径与仅列环境变量名的密钥体检。 | `telemetry_clocks.rs` 提供 `CuaSixClocks`、`CuaClockTracker`、`CuaClockHistory` 与 `StreamingLineParser`；升级 `fabushi computer doctor\|status\|permissions`（JSON + Text 双输出），覆盖三端权限、四模式、捕获作用域、指针容差、`Esc×2`、键盘布局/安全输入、多屏 DPI 缩放、本地 `fabushi-remote-daemon`、沙盒运行时与零密钥泄露 Provider 探针。 |
| **10** | **Sandboxes, Teleport, Batching & Workflows（沙盒/传送/批处理/工作流）** | **Fabushi 核心护城河**：`LocalSandboxManager`（`lume`/`docker`/`podman` + gVisor `runsc`）、`fabushi-guestd`（256-bit `Zeroizing` 令牌 + Loopback WS）、3 阶段 `TeleportCoordinator`（`default_selected=false` + 常量时间 SHA-256 + 一次性审批）、64 步 `computer_run_steps`（1x 过期 token 唯一自愈 + 中途弹窗/切焦中止 + `BatchNudgeTracker`）、`CuaScriptFlowRunner`、零 Token `ComputerScriptApp`、3 维 `CuaTrajectoryBudgetGuard`、Kleene 三值 `VerifyStateEngine`、可选 MIT `cua-driver` Sidecar。 | Freefall 无内置 VM/容器沙盒、无会话传送、无 64 步批处理自愈、无三值状态断言引擎，亦无持久化零 Token 工作流引擎（仅单步 `instant` 与本地 SQLite Taskbook）。 | **100% 完整保留 Fabushi 护城河**，并将新引入的 `FrameGate`、`CompactElementTable`、`SafetyFloor` 与 `CuaSixClocks` 无缝注入批处理、沙盒路由与遥测管线，形成「本地直控极速丝滑 + 沙盒隔离企业级可控」的真正水桶型能力。 |
| **11** | **Brand & Security Guardrails（品牌与工程治理护栏）** | `AGENTS.md` 六大红线；`check_opencode_guardrails.py`（R1–R6）；`check_fabushi_harness_guardrails.py`（H1–H7，含 `fabushi_harness` 单文件 ≤800 行、CLI 零依赖 Desktop）；`verify_ledger_closure.py`（Gates 1–6.7，`cua_executor.rs` 与 `routes/acp.rs` 禁裸 `pub use`）；唯一 `Fabushi` 品牌。 | `CWD_CONFIG_UNTRUSTED` 防仓库配置劫持；`redact.py` 自动清洗错误与日志中的密钥；`origin` 来源标记防模型自污染记忆；CLI `doctor` 严禁打印任何密钥值。 | 全新增代码严格通过三大门禁：零 `#![allow(dead_code|unused)]`、零 `simulate_*` 生产开关、`fabushi_harness` 全文件 ≤750 行（安全低于 800 上限）、CLI 严格零 `gpui_telegram_desktop` 依赖、对外 100% `Fabushi` 品牌与零密钥泄露单测强制锁死。 |

---

## 3. 四层统一架构映射（Single-Kernel Topology）

严格遵循 `AGENTS.md` §1 四层拓扑，不新增任何碎片 crate、不产生平行运行时：

```text
┌──────────────────────────────────────────────────────────────────────────────────┐
│ Layer 3 — 统一三端接入面（单一品牌 Fabushi，零 Freefall 对外露出）                 │
│  • Desktop (`gpui_telegram_desktop`):                                            │
│      - `fabushi_local_harness.rs` / `desktop_computer_provider.rs`               │
│      - `shell_floating_cua*.rs` / `cua_pip_window.rs` / `bot_computer_inspector` │
│      - 模式切换器 (DryRun/Background/Drive/Guide) + 6-Clock 瀑布流 + ConfirmPill  │
│  • Server (`gpui_telegram_server`):                                              │
│      - `routes/computers.rs` & `routes/acp.rs` [Gate 6.7 保护]                   │
│  • CLI (`gpui_telegram_cli`, 严格 H5 隔离 — 零依赖 gpui_telegram_desktop):       │
│      - `src/computer_cmd.rs` (`fabushi computer doctor | status | permissions`)  │
│  • Proto/Client (`gpui_telegram_proto`, `gpui_telegram_client`):                 │
│      - `computer_contracts.rs`, `api_computers.rs`                               │
└────────────────────────────────────────┬─────────────────────────────────────────┘
                                         │
┌────────────────────────────────────────▼─────────────────────────────────────────┐
│ Layer 2 — 薄适配层与 Agent 工具面 (`crates/gpui_telegram_agent`)                  │
│  • `src/computer/cua_executor.rs` [Gate 6.7 CAP-04 真实 struct/fn，禁裸 pub use]  │
│  • `src/computer/lease.rs` + `src/computer/cloud_bridge.rs`                      │
│  • `src/hermes/{toolsets.rs, tools_agentic.rs, approval_gate.rs, context.rs}`    │
│    (直连 `instant_commands` / `interaction_mode` / `safety_floor` / `draw`)       │
└────────────────────────────────────────┬─────────────────────────────────────────┘
                                         │
┌────────────────────────────────────────▼─────────────────────────────────────────┐
│ Layer 1A — 唯一编排内核：`crates/fabushi_harness/src/computer_use/*` (每文件≤800L)│
│  [既有 19 文件保留不动其优势]                                                     │
│   mod, policy, router, live_coordinator, batch, script_flow, recovery_hint,      │
│   budget_guard, stream_events, teleport, vm_sandbox, vm_sandbox_runtime,         │
│   sandbox_guest, sidecar_driver (+ 5 既有测试文件)                                │
│  [Wave 1 新增 8 个核心模块 + 2 个测试模块，全部 ≤750L]                            │
│   • interaction_mode.rs  — 4 模式 + Private 作用域 + GLOBAL_COMBOS + 供应商披露   │
│   • instant_commands.rs  — 零模型毫秒指令 + 15s 重复 + 12 语种即停/清噪           │
│   • safety_floor.rs      — Shell 混淆硬拦截 + 多行确认 + 11 语种 Risk Floor + 脱敏 │
│   • telemetry_clocks.rs  — Six-Clock 瀑布流 + StreamingLineParser (Pixels/1000)  │
│   • frame_gate.rs        — 256×160 FrameGate + ±48px/17×17 过期 + PrivateGuard   │
│   • element_table.rs     — CompactElementTable + ±1pt 复核 + 3-Tier LiveResolver │
│   • draw_overlay.rs      — 16 动词标注/回答卡 + 防钓鱼防伪造 + DrawBudget         │
│   • draw_geometry.rs     — 二次贝塞尔箭头 + Catmull-Rom + 描边选择性穿透 + 追踪   │
│   • tests_freefall_core.rs / tests_freefall_perception_draw.rs                   │
├──────────────────────────────────────────────────────────────────────────────────┤
│ Layer 1B — 唯一跨平台原生引擎：`crates/fabushi_remote_engine/` + `remote_daemon`  │
│  [既有 50 文件升级强化]                                                           │
│   • NEW `src/input_arbiter.rs`       — EVENT_TAG, KillSwitch, PointerTolerance,  │
│                                        HumanInputArbiter, HeldInputTracker, PID  │
│   • NEW `src/platform_guards.rs`     — X11 PaintTracker, AT-SPI/Wayland/UWP/UIA  │
│                                        & WinHookPumpStatus + 隐私安全遮挡判断     │
│   • NEW `src/draw_overlay_bridge.rs` — 跨平台标注状态机 + 穿透区域同步            │
│   • UPGRADED `native/macos_screen_capture.m` — SCK 自窗排除, SecureInput,        │
│     黑底双遮罩, Listen-Only CGEventTap, TIS 键盘布局, FabushiDrawOverlayController│
│   • UPGRADED `input/{mod,macos_bg,linux_bg,windows_bg}.rs`, `ax_platform/*`,     │
│     `capture/*`, `control_lease.rs`, `cua_runtime.rs`                            │
└────────────────────────────────────────┬─────────────────────────────────────────┘
                                         │
┌────────────────────────────────────────▼─────────────────────────────────────────┐
│ Layer 0 — 纯底座（零变更破坏，维持既有契约）                                      │
│  • `crates/browser-policy` (严禁 `{ workspace = true }`，红线 #6)                │
│  • `crates/opencode_core` (`#![forbid(unsafe_code)]`, ≤800L)                     │
│  • `crates/fabushi_ui_specs` (零 GPUI 依赖，隔离 CLI 与 Desktop)                  │
└──────────────────────────────────────────────────────────────────────────────────┘
```

### 3.1 精确模块与文件落点表

| 层级 | 模块 / 文件路径 | 职责与核心导出 | 红线 / 约束 |
|---|---|---|---|
| **Layer 1A** | `crates/fabushi_harness/src/computer_use/interaction_mode.rs` | `CuaInteractionMode`, `CapturePrivacyScope`, `CuaModeSessionState`, `GLOBAL_COMBOS`, `VendorDisclosureConsent` | H1 ≤750L, H2 零 allow/simulate |
| **Layer 1A** | `crates/fabushi_harness/src/computer_use/instant_commands.rs` | `parse_instant_command`, `InstantCommandPlan`, `is_tasky_phrase`, `clean_voice_transcript`, `is_stop_phrase` | H1 ≤750L, 复走 `ComputerUsePolicyGate` |
| **Layer 1A** | `crates/fabushi_harness/src/computer_use/safety_floor.rs` | `normalize_for_deny`, `HARD_DENY_PATTERNS`, `requires_always_confirm`, `evaluate_risk_floor`, `CuaTaskOrigin`, `fence_untrusted_section`, `redact_sensitive_text`, `looks_like_secret` | H1 ≤750L, 11 语种确定性底线 |
| **Layer 1A** | `crates/fabushi_harness/src/computer_use/telemetry_clocks.rs` | `CuaSixClocks`, `CuaClockTracker`, `CuaClockHistory`, `StreamingLineParser`, `ParsedLineCommand`, `CoordSpace` | H1 ≤750L, 保留原生 `source_line` |
| **Layer 1A** | `crates/fabushi_harness/src/computer_use/frame_gate.rs` | `FrameGate`, `FrameHistory`, `FreshFrameBarrier`, `ScreenAwareRepeatBreaker`, `PrivateFrameGuard`, `TargetProcessBinding` | H1 ≤750L, 非漂移基线 + 0.5% 锁存 |
| **Layer 1A** | `crates/fabushi_harness/src/computer_use/element_table.rs` | `CompactElementTable`, `ElementTableRing`, `ElementSnapshot`, `LiveTargetResolver`, `RAW_TOLERANCE_PX` | H1 ≤750L, 跳过密码子树 + ±1pt 校验 |
| **Layer 1A** | `crates/fabushi_harness/src/computer_use/draw_overlay.rs` | `DrawVerb`, `DrawSpec`, `DrawOptions`, `parse_draw_line`, `asks_for_secret`, `strip_links`, `check_secure_field_overlap`, `DrawBoard`, `DrawBudget` | H1 ≤750L, 强制 `"Fabushi"`/`"F"` 品牌 |
| **Layer 1A** | `crates/fabushi_harness/src/computer_use/draw_geometry.rs` | `sample_curved_arrow`, `smooth_stroke_catmull_rom`, `hit_test_draw_item`, `reanchor_for_window_move`, `reanchor_for_element_frame` | H1 ≤750L, 描边点击穿透 |
| **Layer 1B** | `crates/fabushi_remote_engine/src/input_arbiter.rs` | `FABUSHI_EVENT_TAG`, `KillSwitch`, `PointerTolerance`, `HumanInputArbiter`, `HeldInputTracker`, `ProcessIdentity`, `probe_process_identity` | R1 零 allow, 跨平台 PID+启动时间 |
| **Layer 1B** | `crates/fabushi_remote_engine/src/platform_guards.rs` | `CompositePaintTracker`, `is_atspi_password_role`, `is_whitelisted_press_action`, `WaylandPrivateSourceCheck`, `resolve_uwp_window_owner`, `uia_is_password_fail_closed`, `UiaActionPatternLadder`, `WinHookPumpStatus`, `OcclusionResult` | 纯决策逻辑全平台可单测 |
| **Layer 1B** | `crates/fabushi_remote_engine/src/draw_overlay_bridge.rs` | `NativeDrawPrimitive`, `NativeDrawOverlayState`, `NativeDrawOverlayManager` | 选择性穿透区域同步 |
| **Layer 1B** | `crates/fabushi_remote_engine/native/macos_screen_capture.m` + `src/{input,ax_platform,capture,control_lease,cua_runtime}.rs` | SCK 自窗排除、`IsSecureEventInputEnabled()`、黑底双遮罩、Listen-Only `CGEventTap`、`CGEventField(91/92)`、TIS 键盘布局、Electron 200ms 稳定输入、`FabushiDrawOverlayController` | ObjC ARC 命名安全（禁错误 `copy*`/`new*`）；仅 `target_os="macos"` 编译 `.m` |
| **Layer 2** | `crates/gpui_telegram_agent/src/computer/cua_executor.rs` + `src/hermes/*` | 将新内核模式、安全底线、瞬时指令与标注工具透传至 Agent 工具链 | **Gate 6.7 CAP-04**：保留真实 `pub struct CuaExecutor` 与 `pub fn`，禁裸 `pub use` |
| **Layer 3** | `crates/gpui_telegram_desktop/src/views/{app_shell/desktop_computer_provider.rs, app_shell/shell_floating_cua*.rs, cua_pip_window.rs, drawer/bot_computer_inspector.rs}` | 四模式切换、供应商披露提示、6-Clock 瀑布流面板、悬停暂停倒计时 ConfirmPill、Guide 标注联动 | 守住 R3 (`shell_observers.rs`/`shell_orca.rs`) 与 R5 全部 9 个 `pub const` |
| **Layer 3** | `crates/gpui_telegram_server/src/routes/{computers.rs, acp.rs}` | 模式/能力透传与紧急接管联动 | **Gate 6.7**：保留 `computer_lease_acquire` 等真实 handler |
| **Layer 3** | `crates/gpui_telegram_cli/src/computer_cmd.rs` | 升级 `fabushi computer doctor \| status \| permissions`（三端权限与精确修复步骤、四模式矩阵、捕获作用域、指针容差、`Esc×2`、键盘布局/安全输入、DPI 缩放、守护进程、沙盒、零密钥泄露 Provider 检测） | **H5 严格隔离**：`gpui_telegram_cli/Cargo.toml` 严禁依赖 `gpui_telegram_desktop` |

---

## 4. 关键子系统设计不变量与安全协议

### 4.1 正交权限边界 × 交互模式状态机
- **信任不可倒置**：`ComputerUsePermissionMode`（`Standard` / `Bounded` / `Unrestricted`）继续由启动期可信环境锁定，绝不接受 LLM 参数篡改；`CuaInteractionMode`（`DryRun` / `Background` / `Drive` / `Guide`）只能由宿主用户在 `idle` 态切换，且 `Drive` 强制满足 `drive_consent == true` 与被动输入监听在线。
- **撤权即时回退**：一旦 `drive_consent` 置为 `false` 或人工触发 `Esc×2` / 指针接管，立即中止当前回合、原子释放全部 `HeldInputTracker` 按键/鼠标键、写入 `FreshFrameBarrier`，并在撤权场景下自动回退至 `DryRun`。
- **`Background` 禁跨窗逃逸**：拦截全部 OS 级全局快捷键（macOS `cmd+space`/`cmd+option+space`/`cmd+tab`；Windows `win`/`win+s/r/tab`/`ctrl+esc`/`alt+tab`；Linux `super`/`super+space/tab`/`alt+tab`/`alt+f2`），不仅拒绝该行，还立即中止同回合剩余指令，防止后续 `type` 落入原应用敏感输入框。
- **`Guide` 双端只读**：在 Layer 1 策略层与 Layer 1B 原生执行层同时校验 `is_guide_safe_verb` / `is_guide_safe_tool`，硬拒绝一切 HID/AX 写入操作。

### 4.2 零误点感知闭环（FrameGate + 多层过期 + PrivateFrameGuard）
1. **非漂移差分**：`FrameGate` 在 256×160 BT.601 网格上仅当变化超过阈值（6）并上报 `changed_rect` 时才刷新 `last` 基线，防止渐变动画或逐字符输入被心跳静默吞没；丢弃未变帧时更新 `verified_t_ms`，确保 `observation_ms` 反映真实新鲜度而非节流等待时长。
2. **双轨过期门控**：
   - 坐标类动作：若规划帧年龄 >1500ms，检查 `FrameHistory` 中后续非心跳 `changed_rect` 是否命中目标点 ±48px 框，或比较 17×17 目标块像素；命中即返回 `stale_target` 并等待新帧再规划。
   - 元素类动作（`#N` / `element_token`）：跳过像素过期，改由客户端在执行瞬间用值无关 `ElementSnapshot` 复核 `pid`、`role`、`name` 与 `frame`（±1pt）。
3. **Private 纵深防御**：绑定 `ProcessIdentity(pid, start_time_us)`（编码前与编码后双核验防 PID 复用），按层-0 可见窗口联合框 +8pt 自动裁剪；编码前将窗外区域与密码框矩形全部涂黑；服务端/内核侧 `PrivateFrameGuard` 校验窗外（+6px JPEG 渗色容差）亮度 >24 的像素占比必须 ≤0.5%，越界即永久锁存熔断并停止会话。

### 4.3 防钓鱼 / 防伪造 Overlay 与选择性穿透
- **反社工与反伪装**：拒绝诱导输入密码/PIN/2FA/验证码的文本（`asks_for_secret`）；剥离所有 Markdown 与自动链接（`strip_links`）；禁用 `apple.logo`/`applelogo` 等系统图标；透明度下限 `MIN_ALPHA = 0x40`；任何标注落在密码输入框上直接返回 `draw_secure_field`；所有标注气泡与回答卡强制带 **`"F"`** 徽标与 **`"Fabushi"`** 标题栏。
- **描边命中、内部穿透**：`hit_test_draw_item` 对卡片/回答卡/标签/徽章按完整矩形命中，对高亮框/圆/椭圆/箭头/线条仅按描边宽度 `max(12.0, line_width + 8.0)` 命中，保证用户可直接点击高亮框内部的目标按钮而不被叠加层拦截。

### 4.4 `fabushi computer doctor` 零密钥泄露诊断契约
- `fabushi computer doctor`、`status`、`permissions` 保持**完全离线可用**（无需登录态或远端服务），同时输出结构化 JSON（默认）与人类可读文本（`--format text` / `--text`）。
- 检测 AI Provider 环境变量存在性时，**仅检查非空布尔态并记录环境变量名称**（如 `FABUSHI_OPENAI_API_KEY`、`OPENAI_API_KEY`、`ANTHROPIC_API_KEY`、`GEMINI_API_KEY` 等），原始值在校验瞬间即丢弃，绝不写入任何 JSON 字段、日志或文本摘要（由单测以高熵哨兵密钥断言全量零泄露）。

---

## 5. 诚实的跨平台边界与已知 OS 限制

遵循 `AGENTS.md`「严禁静默假成功」原则，明确声明各平台的客观系统限制并在 CLI `doctor` 与 UI 中诚实提示：

| 平台 | 客观系统边界 | Fabushi 诚实处理策略 |
|---|---|---|
| **macOS** | 1. ad-hoc 签名重编译会改变 CDHash，导致 TCC 权限失效；<br>2. 私有 `CGEventField(91/92)` 用于 `postToPid` 后台鼠标路由，跨大版本需回归验证；<br>3. `IsSecureEventInputEnabled()` 激活期间（密码管理器/登录框）系统会阻断第三方键盘监听与合成；<br>4. Listen-Only `CGEventTap` 依赖 Accessibility 或 Input Monitoring 权限。 | `doctor` 明确提示 ad-hoc CDHash 风险与精确 System Settings 路径；安全输入激活时显式返回受保护状态而非静默失败；沙盒/硬化应用拒绝后台事件时按策略显式提示或走 `FocusGuard` 自动还原。 |
| **Linux (X11 / Wayland)** | 1. Wayland 安全模型不允许未聚焦后台原生像素/键鼠注入，也不向客户端暴露全局鼠标移动接管事件或 ScreenCast 选中窗口的真实 PID；<br>2. X11 下无焦点自由指针合成（后台仅限 AT-SPI2 语义操作与兼容 `XSendEvent` 窗口）；<br>3. Wayland PipeWire / RemoteDesktop / GlobalShortcuts 需在真实 GNOME/KDE/Hyprland 桌面完成实机验证。 | Wayland 明确声明后台仅支持 AT-SPI2 语义，Private 模式严格拒绝用户选中 Monitor 源（只允单窗），使用 `GlobalShortcuts` 作为停止通道；X11 启用 Composite+Damage `PaintTracker` 防止残影泄露。 |
| **Windows** | 1. **UIPI / 管理员提权窗口边界**：非提权 Fabushi 无法向以管理员运行的窗口注入输入，且在提权窗口获焦时 `WH_KEYBOARD_LL`/`WH_MOUSE_LL` 收不到 `Esc×2`；<br>2. 最小化（Iconic）窗口无法离屏截帧；<br>3. `windows` 原生 FFI（WGC/UIA/SendInput/Hooks）需在真实 Windows 10/11 桌面完成端到端实机回归。 | `doctor` 与运行期对 UIPI/UAC 窗口诚实返回 `background_uipi_blocked` 且永不盲目升级重试；`GetMessageW == -1` 立即置 `HooksLost` 触发 Fail-Safe 停机；`SendInput` 部分送达自动执行 `partial_send_recovery_ups` 释放悬空按键。 |

---

## 6. 分波次实施与验证路线图

1. **Wave 1 — Layer 1 核心模块、原生引擎加固、规格与 CLI 诊断（并行写盘、零冲突所有权）**：
   - Slice 1 (`freefall-brain`)：`fabushi_harness/src/computer_use/{interaction_mode, instant_commands, safety_floor, telemetry_clocks, tests_freefall_core}.rs`。
   - Slice 2 (`freefall-clients`)：`fabushi_harness/src/computer_use/{frame_gate, element_table, draw_overlay, draw_geometry, tests_freefall_perception_draw}.rs`。
   - Slice 3 (`fabushi-audit`)：`fabushi_remote_engine` 新增 `input_arbiter.rs`、`platform_guards.rs`、`draw_overlay_bridge.rs` + macOS/Linux/Windows 原生加固与 `cua_runtime`/`control_lease` 集成。
   - Slice 4 (`fusion-doc-cli`)：本 PRD (`PRD/2026-12-15-fabushi-freefall-computer-use-fusion.md`) + `crates/gpui_telegram_cli/src/computer_cmd.rs` 全面升级与单测。
2. **Wave 2 — 内核模块导出、Agent / Desktop / Server 接线**：
   - 将 Wave 1 8 个新子模块挂接至 `crates/fabushi_harness/src/computer_use/mod.rs`（维持 `mod.rs` ≤ 800L）并与 `LiveComputerUseCoordinator`、`ComputerUsePolicyGate`、`cua_executor.rs`（遵守 Gate 6.7）、Desktop Floating CUA / Notch Pill / Inspector 打通。
3. **Wave 3 — 串行编译、全量回归、三大门禁与发布交付**：
   - 严格单令牌串行执行 `CARGO_BUILD_JOBS=4 cargo test --offline`（覆盖 `fabushi_harness`、`fabushi_remote_engine`、`gpui_telegram_cli`、`gpui_telegram_agent`、`gpui_telegram_server`、`gpui_telegram_desktop`），每次编译/测试后强制运行 `python3 scripts/clean_build_garbage.py`。
   - 全绿通过三大门禁脚本；若执行版本发布，原子同步 6 处版本锚点并仅在末尾追加 `TEST_INFRA.md` 与 `TEST_READY.md`。

---

## 7. 发布前完整验收标准清单（Acceptance Criteria）

每项验收标准须在交付前记录 `passed` / `blocked` / `not-applicable` 及实测证据（命令与输出摘要）：

### 7.1 核心功能与融合能力验收
- [ ] **AC-01（四模式与披露同意）**：`CuaInteractionMode` 正确强制 `DryRun` / `Background`（拦截跨平台 `GLOBAL_COMBOS` 并返回 `RefuseAndAbortTurn`）/ `Drive`（`drive_consent` 撤权即停机回退 `DryRun`）/ `Guide`（双端只读白名单零输入）；`VendorDisclosureConsent` 在切换新 AI 厂商时重新触发披露确认。
- [ ] **AC-02（零模型即时指令与语音清洗）**：`parse_instant_command` 覆盖滚动/翻页/标签切换/缩放/快捷键/点击/键入/打开与 15s 内 `again`/`a little more` 重复，`is_tasky_phrase` 将复合意图交回 LLM，`is_stop_phrase` 覆盖 12 语种，全部指令经同一策略门执行。
- [ ] **AC-03（确定性多语言安全底线）**：`normalize_for_deny` 拦截 `$IFS` / `\s\udo` 等 Shell 混淆及 POSIX/Windows 高危命令；删除组合键与多行 `type` 强制确认；11 语种 `evaluate_risk_floor` 在 LLM 风险分偏低时仍强制确认高危按钮；`CuaTaskOrigin` 阻止 `Model`/`Replay`/`Live`/`Mcp` 污染用户记忆；`redact_sensitive_text` 全量脱敏密钥/Bearer/JWT。
- [ ] **AC-04（非漂移 FrameGate 与多层防过期）**：`FrameGate` 256×160 网格在渐进微变下不漂移并准确输出 `changed_rect` 与 `verified_t_ms`；±48px 局部过期、17×17 像素块过期、`FreshFrameBarrier`、`<2%` 微变重规划抑制及 3 次无画面变化 `Stuck` 断路器单测全绿；`PrivateFrameGuard` 对 >0.5% 窗外亮像素触发不可逆锁存熔断。
- [ ] **AC-05（AX 元素表与三层定位）**：`CompactElementTable` 按启用→禁用→内容与 `y/8` 排序、上限 150、完全跳过密码子树、`same_table` 产出无变更节流、值无关 ±1pt `ElementSnapshot` 校验通过；`LiveTargetResolver` 3 层定位与 `RAW_TOLERANCE_PX = 16` 护栏通过单测。
- [ ] **AC-06（Guide/Draw 叠加层与防伪造）**：16 动词与 `#N` 锚定解析全绿；`asks_for_secret`、`strip_links`、禁 `apple.logo`、`MIN_ALPHA = 0x40`、`check_secure_field_overlap` 与 `"Fabushi"`/`"F"` 品牌标识全部强制生效；`DrawBudget` 限额与失败释放槽位正确；`hit_test_draw_item` 验证高亮框内部点击穿透而描边可交互。
- [ ] **AC-07（人类优先接管与全局熔断）**：`FABUSHI_EVENT_TAG = 0x05C7_D1FE` 隔离自身事件；`KillSwitch` 在 1.0s 内 `Esc×2` 全模式触发 `KillAll`，单 `Esc` 清标注+停语音；`PointerTolerance` 三档（`Sensitive`/`Standard`/`Assistive` ≥48pt）准确生效；`HeldInputTracker` LIFO/`Drop`/`partial_send_recovery_ups` 保证零卡键。
- [ ] **AC-08（三端原生 OS 加固）**：`ProcessIdentity(pid, start_time_us)` 跨平台校验防 PID 复用；Linux `CompositePaintTracker` + AT-SPI `ROLE_PASSWORD_TEXT (40)` + `PRESS_ACTIONS` + `WaylandPrivateSourceCheck` 单测全绿；Windows `ApplicationFrameHost.exe` UWP 核验 + `uia_is_password_fail_closed` + `UiaActionPatternLadder` + `WinHookPumpStatus` 单测全绿；macOS `macos_screen_capture.m` 落地 SCK 自窗排除、`IsSecureEventInputEnabled()`、黑底双遮罩、Listen-Only `CGEventTap`、`CGEventField(91/92)`、TIS 键盘布局、Electron 200ms 稳定输入与 `FabushiDrawOverlayController`（ARC 零告警）。
- [ ] **AC-09（Six-Clock 瀑布流与流式解析）**：`CuaSixClocks` 与 `CuaClockTracker`（基于 `verified_t`）准确输出各阶段耗时；`StreamingLineParser` 正确解析增量行并在 `Pixels`/`Norm1000` 间无损保留 `source_line`。
- [ ] **AC-10（CLI `fabushi computer doctor|status|permissions`）**：离线免鉴权运行；JSON 与 `--format text` 输出完整包含三端权限与精确 System Settings 修复步骤、四模式矩阵、捕获作用域、指针容差、`Esc×2` 就绪度、键盘布局/安全输入、多屏缩放、本地 `fabushi-remote-daemon`、沙盒运行时与 AI Provider 环境变量名探针；**单测证明任意哨兵密钥值零泄露**。

### 7.2 既有优势非回归验收
- [ ] **AC-11（沙盒与 Guest Daemon）**：`LocalSandboxManager`（`lume`/`docker`/`podman`/gVisor）、`fabushi-guestd` 256-bit `Zeroizing` 令牌与 Loopback-only WS 全部既有测试 100% 通过。
- [ ] **AC-12（会话传送 Teleport）**：3 阶段 Consented Session Teleport（`default_selected=false`、常量时间 SHA-256、一次性消费授权、32 MiB 归档上限）既有测试 100% 通过。
- [ ] **AC-13（批处理、脚本流、预算与三值验证）**：64 步 `computer_run_steps`、1x 过期 token 自愈、中途弹窗中止、`CuaScriptFlowRunner`、`CuaTrajectoryBudgetGuard`、`VerifyStateEngine` 与 `ComputerScriptApp` 既有测试 100% 通过。
- [ ] **AC-14（单一浏览器栈保护）**：`BlockedBrowserShadow` 在全部模式（含 `Unrestricted`）无条件拦截 `browser_*`/`cdp_*` 工具，`crates/bot-browser` 维持唯一浏览器引擎。

### 7.3 工程治理、安全与发布门禁验收
- [ ] **AC-15（Harness 护栏 H1–H7）**：`python3 scripts/check_fabushi_harness_guardrails.py` 7/7 PASS（含 `crates/fabushi_harness/src/**/*.rs` 全部 ≤ 800 行、零 `#![allow(dead_code|unused)]`、零 `simulate_*` 生产开关、CLI 零依赖 `gpui_telegram_desktop`）。
- [ ] **AC-16（OpenCode 护栏 R1–R6）**：`python3 scripts/check_opencode_guardrails.py` 6/6 PASS（全仓零 `#![allow(dead_code|unused)]`、零 Telegram 运行时域名、R3 与 R5 9 个桌面布局常量完好）。
- [ ] **AC-17（Ledger 闭环 Gates 1–6.7）**：`python3 scripts/verify_ledger_closure.py --ci-without-upstream --skip-cargo` 全部代码级门禁 PASS（`inherited/` 194 路径零改动、3,441 ledger 零破坏、`cua_executor.rs` 与 `routes/acp.rs` 非裸 `pub use`）。
- [ ] **AC-18（CLI 依赖树隔离）**：`cargo tree -p gpui_telegram_cli --offline -e normal` 对 `gpui_telegram_desktop` 与 `gpui` 命中数为 **0**。
- [ ] **AC-19（品牌纯净度）**：新增对外 UI/CLI/提示词/Overlay 文本 0 处露出 `Freefall`、`Hermes`、`OpenBot`、`Orca`、`Magpie`，统一使用 **`Fabushi`** / `fabushi` / `FABUSHI_*`。
- [ ] **AC-20（`browser-policy` 独立构建红线 #6）**：`crates/browser-policy/Cargo.toml` 严禁引入 `{ workspace = true }`，`apps/browser-engine` 独立元数据校验 PASS。
- [ ] **AC-21（构建卫生与文档只增不删）**：每次 `cargo` 后已执行 `python3 scripts/clean_build_garbage.py`；`TEST_INFRA.md` 与 `TEST_READY.md` 严格 append-only 零删改历史记录。
- [ ] **AC-22（发布版本一致性，若发版）**：`Cargo.toml`、`Cargo.lock`、`whats_new_releases.json`、`scripts/macos/FabushiInstaller.swift`、`scripts/macos/generate_dmg_background.py`、`scripts/windows/FabushiSetup.iss` 与 Git Tag `vX.Y.Z` 原子一致。
