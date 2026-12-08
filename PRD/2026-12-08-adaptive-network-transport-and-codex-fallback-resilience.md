# PRD：多网络自适应传输加固、诊断根因保真与 Codex 多账号容灾（v2.23.1）

## 1. 背景与根因分析

在真实桌面运行环境（`v2rayN` + `sing-box` 纯 IPv4 TUN `utun6: 172.18.0.1/30`、未开启系统代理、物理网卡 `en0` 持有运营商公网 IPv6、多轮大上下文 Agent 对话 `~110k tokens / ~250KB`）中，观测到「Agent 第一轮先输出开场进度回复并执行本地工具，紧接着第二轮请求模型时报错」的故障。通过 `x-bot/hermes_state.db`、`client_cache.db` 与现场网络实测定位出 5 项产品侧可自适应修复的根因：

1. **双栈 `Ipv4First` 仍可能滑向直连 IPv6，且单候选恢复计划被 `Ipv6First` 失败覆写根因**
   - `order_socket_addrs(Ipv4First)` 在双栈域名上保留全部 IPv6 地址；若 IPv4 TUN 连接超时、抖动或慢于 Happy Eyeballs 300ms 竞速窗口，底层 `hyper-util` 会自动切至物理网卡 IPv6 直连触发 TLS SNI RST（`Connection reset by peer (os error 54)`）。
   - `send_provider_http_json_recovery_candidates` 在仅存在 `[Direct]` 候选时，仅在 `120ms` 后重试 1 次 `Ipv4First`，紧接着切 `Ipv6First` 并用最后一次失败覆盖 `last_cause`，不仅恢复窗口过短，还会用纯 IPv4 TUN 下必然失败的 IPv6 RST 彻底掩盖主路径（IPv4）真实死因。
2. **粘性生效路由未记住生效的 `IpPreference`**
   - `STICKY_WORKING_ROUTES` 仅记住 `ProxyRouteCandidate`，未记住自愈成功的 IP 协议族偏好；无论是在纯 IPv4 TUN 环境（需稳定走 `Ipv4Only`）还是纯 IPv6 / IPv4 不可达环境（需稳定走 `Ipv6Only`），下一轮主客户端都会重新踩坑。
3. **ChatGPT Codex OAuth 多账号容灾与默认模型缺陷**
   - ChatGPT 订阅后端（`https://chatgpt.com/backend-api/codex/responses`）明确不支持 `codex-mini-latest`（上游返回 `HTTP 400: The 'codex-mini-latest' model is not supported when using Codex with a ChatGPT account`）。
   - 现有 `subscriptions` / `providers` / `local_subscription_bridge` / `magpie_api` 多处将 `codex-mini-latest` 作为 ChatGPT Codex 订阅默认回退模型，且 `providers.rs` 遍历 `fallback_chain` 切换同族备用 Codex 账号时，未优先继承当前请求的合法模型（如 `gpt-6.1-sol`），导致备用账号网络连通时仍因模型名被拒 400 而救场失败。
4. **长上下文/推理请求头超时与零输出 SSE 断流缺乏自愈**
   - 100k+ tokens 且开启推理（`thinkingLevel: medium/high`）时单次请求常达 40~80s，默认 `timeout_secs = 90` 裕度偏紧；且在未向调用方输出任何内容（`!already_emitted`）时，若等待首个 SSE 帧期间连接被对端关闭，未执行连接池刷新与短暂退避重试。
5. **全局网络瞬断导致全部候选失败时误冷却主账号**
   - 当存在多个外部供应商（如主 Codex + 备用 Codex + 不可用的中转）且全部遭遇传输错误（`AllExhausted`）时，主账号仍被记入 seat 冷却，导致用户紧接着重试时被强制切离主账号。

## 2. 目标与非目标

### 目标（零本地系统环境改动，代码自适应所有网络与订阅场景）
1. **单栈严格隔离与智能粘性路由（Layer 1 `fabushi_harness::gateway::http_proxy`）**
   - 扩展 `IpPreference` 增加 `Ipv4Only` 与 `Ipv6Only`（仅在目标域名存在对应地址族时过滤，纯单栈域名如纯 IPv6 域名无 A 记录时自动保底不丢弃）。
   - 粘性缓存同时记住生效的 `(ProxyRouteCandidate, Option<IpPreference>)`，`PreferredIpDnsResolver` 在未显式强制覆盖时按 host 复用当前代理指纹下已验证通畅的 IP 偏好，切换代理/刷新时同步失效。
   - 同步加固 `GoogleVertexTokenManager` 与 `CodexOAuthTokenManager` 的 OAuth 刷新恢复逻辑：分离尝试 `Ipv4Only` 与 `Ipv6Only` 并保留主路径失败原因。
2. **传输自愈与根因诊断保真（`gpui_telegram_agent::hermes::providers`）**
   - 升级 `send_provider_http_json_recovery_candidates`：
     - 纯直连/TUN 场景按主协议族执行 `Ipv4Only (+150ms)` → 瞬时抖动退避重试 `Ipv4Only (+700ms)` → 反向协议族快速探测 `Ipv6Only (+150ms, connect_timeout<=8s)`（若配置 `Ipv6First`/`Ipv6Only` 则对称优先 IPv6）。
     - 显式代理场景对代理候选走代理并保留直连回退（分离 `Ipv4Only`/`Ipv6Only`）。
     - 始终保留主路径真实错误，禁止次选反向协议族失败覆写主路径根因；路由标签标注 `(tried direct/ipv4-only, direct/ipv6-only)`，若有差异则附加次选失败摘要，完全兼容既有错误分类器与 UI 卡片解析。
   - 默认单次请求超时提升至 `180s`（保持 `connect_timeout` 15s/12s/8s 快速失败）；新增 `!already_emitted` 零输出瞬时流断连单次退避自愈。
   - 若所有外部候选均因传输错误全军覆没（`AllExhausted`），不把主账号锁死在临时冷却中。
3. **Codex ChatGPT 订阅默认模型与同族多账号容灾修复**
   - 导出 `DEFAULT_CODEX_CHATGPT_MODEL = "gpt-6.1-sol"`，替换 ChatGPT Codex 订阅发现、配置映射、桌面桥接与服务端列表中的 `codex-mini-latest` 默认回退（保留 OpenAI API Key `api.openai.com/v1` 的 `codex-mini-latest` 能力不受影响）。
   - 在 `normalize_wire_model_for_provider` 与 `select_execution_fallback_models` 中，针对 ChatGPT Codex OAuth 端点（`/backend-api/codex`）自动排除并映射历史残留的 `codex-mini-latest` 至 `gpt-6.1-sol`。
   - 遍历 `fallback_chain` 切换同协议族（如 `CodexResponses`）备用账号时，优先沿用当前请求的合法模型（如 `gpt-6.1-sol`），再退回备用账号自身默认模型。
4. **交付与发布（`v2.23.1`）**
   - 补齐覆盖所有上述边界条件的单元测试，通过 `cargo test`、三大门禁（`check_opencode_guardrails.py`、`check_fabushi_harness_guardrails.py`、`verify_ledger_closure.py`）与 `clean_build_garbage.py`。
   - 升版至 `v2.23.1`，严格 append-only 追加 `TEST_INFRA.md` / `TEST_READY.md`，更新 `whats_new_releases.json` 与本 PRD 复盘记录，推送 `bhrumom/main` 与 `v2.23.1` 标签触发 CI 与正式发布并跟踪结果。

### 非目标
- 不修改本机操作系统网络/代理设置、不修改 `v2rayN`/`sing-box` 配置、不改动 `~/.claude/settings.json`。
- 不盲扫用户未声明的本地端口。
- 不破坏 `inherited/`、3,441 条 Ledger、Gate 6.7 及单文件 ≤ 800 行红线。

## 3. 涉及文件与约束检查

- `crates/fabushi_harness/src/gateway/http_proxy/{mod.rs, part_3.rs, part_4.rs}`（每个文件严格 ≤ 800 行）
- `crates/fabushi_harness/src/gateway/subscriptions/{mod.rs, part_2.rs, part_3.rs}`（每个文件严格 ≤ 800 行）
- `crates/fabushi_harness/src/gateway/mod.rs`
- `crates/gpui_telegram_agent/src/hermes/providers.rs`
- `crates/gpui_telegram_desktop/src/views/app_shell/local_subscription_bridge.rs`
- `crates/gpui_telegram_server/src/routes/magpie_api.rs`
- 发布元数据：`Cargo.toml`、`Cargo.lock`、`scripts/macos/FabushiInstaller.swift`、`scripts/macos/generate_dmg_background.py`、`scripts/windows/FabushiSetup.iss`、`crates/gpui_telegram_desktop/assets/whats_new_releases.json`、`TEST_INFRA.md`、`TEST_READY.md`

## 4. 验证与发布记录

（待自动化测试与发布完成后回填实测结果、遇到的问题与解决办法。）
