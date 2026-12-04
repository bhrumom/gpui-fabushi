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
