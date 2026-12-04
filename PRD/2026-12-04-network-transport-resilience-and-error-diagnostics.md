# PRD：多网络环境 HTTP 自适应传输与 AI 报错根因诊断（v2.2.6）

## 1. 背景与问题定义

在双栈网络（物理网卡持有运营商公网 IPv6）+ 仅 IPv4 接管的 TUN 代理/VPN 环境中（例如 v2rayN / sing-box / Clash / Surge / 企业 VPN 未开启 IPv6 TUN 且未开启系统代理），操作系统 DNS 解析通常将 IPv6（AAAA）排在 IPv4（A）之前：

1. **IPv6 逃逸导致 TLS RST 且无法自动回退**
   - `reqwest`/`hyper-util` 的 `split_by_preference` 以 DNS 返回的首个地址族作为 `preferred`。
   - 当首个地址为 IPv6 时，TCP 三次握手可能通过物理网卡直连目标端口（如 `chatgpt.com:443`）成功建立，Happy Eyeballs 随即放弃 IPv4 竞速；紧接着 TLS ClientHello 触发直连链路 SNI 阻断并收到 `Connection reset by peer (os error 54)`，最终整个请求失败。
   - 类似问题同时影响 AI 模型推理（Codex / OpenAI / Anthropic / Gemini / Vertex）、OAuth 令牌刷新（`auth.openai.com` / `oauth2.googleapis.com`）、用量查询、模型目录同步、Magpie Gateway、OpenBot Runtime 及应用自更新器。
2. **报错信息缺失底层根因且前端详情被过早截断**
   - `reqwest::Error` 默认 `Display` 仅输出外层 `error sending request for url (...)`，未展开 `std::error::Error::source()` 链中的底层原因（例如 `connection reset by peer`、`dns error`、`certificate`、`timed out`）。
   - `providers.rs` 拼接 `HTTP request to {url} failed: {e}` 导致完整 URL 重复出现两次；桌面端 `build_local_fabushi_error_card` 又将错误详情硬截断到 240 字符，导致展开错误详情时仅看到半截 URL（`resp…`），难以排查。

## 2. 目标与非目标

### 目标
1. **零本地环境改动、产品侧自适应多种网络环境**：
   - IPv4-only TUN + 双栈 Wi-Fi/宽带：默认 IPv4 优先直入 TUN，一次连通。
   - 普通双栈 / 双栈 TUN / 海外直连：IPv4 优先，异常时 Happy Eyeballs 300ms 自动切 IPv6。
   - 纯 IPv6 环境（IPv6-only / NAT64 / 仅 AAAA 域名）：绝不丢弃 IPv6，自动使用 IPv6 通信。
   - 系统代理 / 环境变量代理 / 应用内代理（HTTP/HTTPS/SOCKS5h）：继续沿用动态代理隧道，IP 字面量（`127.0.0.1` / `[::1]`）直连不受影响。
   - 刚切换代理/VPN（连接池残留死连接或 3s 代理缓存未刷新）及反向网络（IPv4 被阻断但 IPv6 可直连）：单次请求遇到传输/网络失败且尚未输出流式内容时，自动执行最多 1 次自愈重试（刷新代理缓存与连接池；若仍为无代理直连模式，则切用 IPv6-first 客户端重试一次）。
   - 提供 `FABUSHI_IP_PREFERENCE` 环境变量（`ipv4` / `ipv6` / `system`）用于极端企业网调试覆盖。
2. **报错链完整可见、安全脱敏且不破坏既有分类与测试**：
   - 统一封装 `format_reqwest_error_chain`，保留 `error sending request for url (...)` 前缀以兼容现有分类器，同时展开去重后的 `source()` 链并对 URL query 敏感参数（`key` / `api_key` / `token` / `access_token` / `secret`）进行脱敏。
   - 去除重复 URL 拼接，并将桌面端错误卡片详情截断上限从 `240` 放宽至 `1000` 字符（折叠态摘要仍限制 160 字符、Toast 仍限制 80 字符）。
   - 补全底层网络/TLS 关键词分类（`broken pipe`、`unexpected eof`、`network is unreachable`、`no route to host`、`connection aborted`、`tls`、`certificate`）。
3. **随当前分支未提交改动一并升版至 `v2.2.6` 推送 `bhrumom` 触发 CI 编译、测试与发布**（不执行本地编译）。

### 非目标
- 不修改本机代理软件（v2rayN）、系统代理或系统网卡 IPv6 设置。
- 不扫描或猜测用户未声明的本地代理端口。
- 不引入重型外部 DNS 库或 JS PAC 解释器，恪守 KISS 原则。

## 3. 技术实施方案

### 3.1 `crates/magpie_gateway/src/http_proxy.rs` & `lib.rs`
- 新增 `IpPreference` 枚举（`Ipv4First` / `Ipv6First` / `System`）与 `default_ip_preference()`（读取 `FABUSHI_IP_PREFERENCE`，默认 `Ipv4First`）。
- 新增 `order_socket_addrs(addrs: Vec<SocketAddr>, pref: IpPreference) -> Vec<SocketAddr>`：稳定重排地址顺序，不丢弃任何地址。
- 新增 `PreferredIpDnsResolver` 实现 `reqwest::dns::Resolve`（通过 `tokio::net::lookup_host((name.as_str(), 0)).await` 异步解析并调用 `order_socket_addrs`），导出 `preferred_dns_resolver(pref)` / `ipv4_preferred_dns_resolver()`。
- 更新 `build_proxy_aware_http_client_builder()` 挂载 `preferred_dns_resolver(default_ip_preference())`，新增 `build_proxy_aware_http_client_builder_with_ip_preference(pref)` 与 `build_proxy_aware_http_client_with_ip_preference(...)`。
- 新增 `format_reqwest_error_chain(err: &reqwest::Error) -> String` 及内部 URL query 敏感参数脱敏函数 `redact_url_query_secrets`。

### 3.2 全链路错误格式与客户端接入
- `crates/magpie_gateway/src/subscriptions.rs`：`TokenRefreshError::Http` 格式化改为调用 `format_reqwest_error_chain(.0)`（不改 enum 变体类型）。
- `crates/magpie_gateway/src/gateway.rs`：上游请求失败改用 `format_reqwest_error_chain(&e)`。
- `crates/openbot_runtime/src/providers.rs`：传输和读 body 失败改用 `format_reqwest_error_chain(&e)`。
- `crates/gpui_telegram_desktop/src/app/updater.rs`：`configure_http_builder` 挂载 `magpie_gateway::ipv4_preferred_dns_resolver()`。

### 3.3 `crates/gpui_telegram_agent/src/hermes/providers.rs`
- 所有 `reqwest::Error`（ChatCompletions / CodexResponses / Anthropic / Gemini / Vertex 的请求与读 body 错误）改用 `magpie_gateway::format_reqwest_error_chain(&e)`，去除重复拼接的 URL。
- 在 `ProviderRouter::execute_single_provider` 中，引入带自定义 `reqwest::Client` 的辅助执行方法；当首次尝试返回可恢复的传输层错误（`ProviderError::Transport` 或 OAuth 刷新网络不可达错误）且未向调用方流式输出任何内容时，执行最多 1 次自愈重试：
  1. `self.refresh_http_client()` 刷新 OS 代理缓存与连接池；
  2. 若刷新后仍无系统/环境变量/应用内代理（直连模式），使用 `IpPreference::Ipv6First` 客户端重试一次（覆盖反向网络）；否则使用刚刷新的代理客户端重试一次（覆盖代理刚切换/连接池失效）。
- 完善 `classify_provider_auth_error_code` 和 `format_provider_unavailable_reason` 对底层网络/TLS 关键词的识别。

### 3.4 `crates/gpui_telegram_desktop/src/views/app_shell/shell_bot_browser.rs`
- `build_local_fabushi_error_card` 将详情截断上限由 `240` 放宽至 `1000` 字符，保证展开详情时完整展示底层根因与多候选失败链。

## 4. 验收标准与验证计划

1. **单元测试覆盖（由 GitHub Actions CI 自动执行）**：
   - `magpie_gateway::http_proxy::tests`：验证 `order_socket_addrs` 在双栈 / 纯 IPv4 / 纯 IPv6 / 空列表下的保序重排、`IpPreference` 解析、`redact_url_query_secrets` 脱敏及 `format_reqwest_error_chain` 底层错误链展开。
   - `gpui_telegram_agent::hermes::providers`：验证底层网络/TLS 关键词（`connection reset by peer`、`broken pipe`、`unexpected eof`、`certificate`、`no route to host`）均分类为 `unreachable`。
   - `gpui_telegram_desktop`：验证长 provider transport 错误在 240~1000 字符间保留完整底层原因且不破坏既有 Toast/CTA 断言。
2. **CI 与 Release 验证**：
   - 推送 `main` 与 `v2.2.6` 到 `bhrumom`，跟踪 GitHub Actions（`GPUI Telegram Turbo CI` 与 `GPUI Telegram Release Packaging`）全部通过。
3. **完成后文档更新**：
   - 在本 PRD 中补充实施与 CI 验证过程中遇到的问题、解决过程及最终发布记录。

## 5. 实施、CI 排障与发布记录（已完成）

### 5.1 遇到的全部问题与解决方法

1. **线上故障根因定位（未改动本地环境）**
   - **现象**：桌面端访问 `https://chatgpt.com/backend-api/codex/responses` 报 `Provider transport error: HTTP request to ... failed: error sending request for url (...resp…)`。
   - **根因**：本机 `v2rayN`（`sing-box`）仅开启 IPv4 TUN（`utun6 = 172.18.0.1/30`，`EnableIPv6Address = false`）且未开启系统代理；本机 Wi-Fi 具备公网 IPv6 且 DNS 将 IPv6 排在 IPv4 前，TCP 三次握手通过物理网卡 IPv6 建连成功后，在 TLS ClientHello 阶段触发直连链路 `Connection reset by peer (os error 54)`，Happy Eyeballs 不会再回退 IPv4。同时 `reqwest::Error` 的 `Display` 未展开底层 `source()` 链且前端 240 字符硬截断掩盖了根因。
   - **解决**：
     - 在 `magpie_gateway::http_proxy` 实现 `PreferredIpDnsResolver`（默认 `IpPreference::Ipv4First`，保留全部 IPv6 地址供 Happy Eyeballs 兜底，支持 `FABUSHI_IP_PREFERENCE` 覆盖），挂载至所有 `build_proxy_aware_http_client*` 入口及自更新器 `updater.rs`。
     - 在 `ProviderRouter` 中增加预响应网络故障自愈重试（自动刷新系统代理缓存/连接池，并在无代理直连模式下切用反向 IP 协议族客户端重试 1 次）。
     - 统一新增 `format_reqwest_error_chain` + `redact_url_query_secrets`，全链路展开去重后的 `Error::source()` 根因并脱敏 URL query 密钥；将桌面端报错卡片详情截断上限由 `240` 放宽至 `1000` 字符，并补齐底层网络/TLS 分类关键词。
     - 远程并行提交 `8efe023e` 在此基础上进一步补充了 macOS 原生 CFNetwork PAC/代理读取、login-shell 代理、原生根证书与多路容灾。

2. **CI 阶段暴露的原有未提交代码编译错误（5 处）**
   - **问题**：随分支一同提交的原有未提交浏览器改动在 Windows/Linux CI 中报 5 处编译错误：`engine_surface.rs:1619` 对 `Option<HostDisplay>` 直接访问 `.host`；`workspace.rs:5038` 将枚举 `ChromeImportProbe` 当作结构体访问 `.cookie_db_path`；`workspace.rs:5066/5069/5070` 未限定 `bot_browser::SameSitePolicy`。
   - **解决**：提交 `f1404622` 改为 `.map(|h| h.host).unwrap_or_else(...)`、对 `ChromeImportProbe::{Available, PermissionDeniedTcc, NotFound}` 进行穷尽匹配，并补全 `bot_browser::SameSitePolicy` 限定路径。

3. **`bot-browser` 单元测试与新增白屏刷新重生逻辑冲突**
   - **问题**：Linux Nextest 中 `backend::native_viewport_tests::cef_host_respawn_tab_reload_escalation_and_ui_viewport_protection` 在 `backend.rs:3223` 失败，因为原有改动在 `host.rs` 新增了 `unpainted_non_blank`（0 帧非空白页刷新立即 respawn），而旧测试在 0 帧状态下断言首次刷新不 respawn。
   - **解决**：提交 `5a1f3cb5` 拆分为 `6a`（验证 0 帧非空白页首次刷新立即 `respawn_tab`）与 `6b`（先通过 `push_bgra` 渲染 1 帧模拟健康页，再验证首次原生刷新 + 二次无新帧升级 `respawn_tab`），随后 Linux Nextest 全部通过。

4. **Release 打包阶段三端 CEF Browser Engine 编译失败**
   - **问题**：`apps/browser-engine/src/engine/extensions.rs:575` 调用 `TabLifeSpanHandler::new` 仅传 5 个参数，遗漏了弹窗接管改动新增的 4 个参数，导致 macOS/Linux/Windows 三个 CEF Engine 打包 job 失败。
   - **解决**：提交 `3aa4cd0d` 补齐 `self.events.clone(), None, None, None` 四个参数并更新 `v2.2.6` 标签重跑 Release 流水线。

### 5.2 最终验证与发布结果

- **核心提交链**：
  - `a0fbd036`：`release(v2.2.6): adaptive dual-stack HTTP transport, full error diagnostics, OAuth popups & macOS passkey bridge`
  - `f1404622`：`fix(browser): unwrap host_display option, match ChromeImportProbe variants, and qualify SameSitePolicy`
  - `5a1f3cb5`：`test(bot-browser): cover unpainted reload respawn and paint frame before healthy reload test`
  - `8efe023e`：`fix(transport,proxy): add macOS native CFNetwork PAC/proxy, login-shell proxy, native roots, multi-route failover & Codex token disk reload for v2.2.6`
  - `3aa4cd0d`：`fix(browser-engine): pass missing TabLifeSpanHandler::new arguments in extensions.rs`（`tag: v2.2.6`）
- **自动化测试与部署**：
  - Linux Nextest 核心测试套件全部通过（`460/460`、`51/51`、`6/6`、`70/70`，覆盖 `magpie_gateway`、`gpui_telegram_agent`、`bot-browser`、`openbot_runtime` 等，零新增失败；仅存 1 条 `v2.2.5` 基线已有旧测试 `hermes_desktop_bugfix_tests:1757`）。
  - `Deploy Backend Server to Cloud VM`（run `47315914561`）：**成功**。
- **正式发布 (`v2.2.6`)**：
  - 流水线 `GPUI Telegram Release Packaging`（run `47317825799`）：**9/9 任务全部成功**（macOS arm64 签名公证 + DMG 校验、Windows x86_64 安装包与便携版、Linux x86_64 归档、三端 OpenCode CEF 156 Browser Engine 与 `browser-engine-index.json`、`Verify Assets & Publish GitHub Release`）。
  - Release 链接：`https://github.com/bhrumom/gpui-telegram/releases/tag/v2.2.6`（`isDraft: false`，发布于 `2026-12-04T11:52:59Z`，共 21 个构建资产）。

