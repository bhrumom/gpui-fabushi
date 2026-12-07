# PRD：Fabushi 小程序统一登录认证与双轨支付体系（MiniApp Login & Payments）

- **文档日期**：2026-12-07
- **目标发布基线**：`bhrumom/gpui-fabushi` `v2.15.0` → **`v2.16.0`**
- **涵盖层级**：Layer 0（`fabushi_subscription`、`gpui_telegram_proto`）、Layer 1（`fabushi_harness::apps`）、Layer 3（`gpui_telegram_server`、`gpui_telegram_client`、`gpui_telegram_desktop`、Mobile UniFFI）与开发者双栈 SDK（`sdk/typescript` `@fabushi/app-sdk` + `sdk/rust` `fabushi_app_sdk`）
- **状态**：架构契约已锁定，全面实施并交付验收
- **治理依据**：严格遵守根目录 [`AGENTS.md`](../AGENTS.md) 四层统一内核架构、品牌铁律（统一 `Fabushi`）与 6 条工程保护红线；承接 [`PRD/2026-12-06-fabushi-installable-miniapp-ecosystem.md`](2026-12-06-fabushi-installable-miniapp-ecosystem.md) 与 [`PRD/2026-12-06-fabushi-ai-native-miniapp-ecosystem.md`](2026-12-06-fabushi-ai-native-miniapp-ecosystem.md)

---

## 1. 背景、战略目标与核心设计原则

### 1.1 现状缺口与升级动因

在 `.fapp` 可安装小程序与 FAMAP v1 AI 原生协议落地之后，第三方（3P）商业开发者与企业服务商在接入 Fabushi 小程序生态时，仍面临两项基础设施缺口：

1. **安全且可独立校验的身份体系缺失**：
   - 传统 WebView 桥接脚本若把宿主会话 `AuthBearer`（如 `window.__TG_AUTH_TOKEN__`）暴露给第三方页面，任何恶意或被 XSS 攻破的小程序都能直接冒充用户调用宿主全量 IM 与钱包接口，造成严重的信任边界倒置。
   - 现有 `WebAppData` HMAC-SHA256 `initData` 直接携带平台内部 `user_id`，既缺乏**跨应用隐私隔离（`openid`/`unionid`）**，也未提供行业标准的 **OIDC / ES256 JWKS `id_token`**、**一次性授权码 `code2session` (+ PKCE S256)** 以及**细粒度用户资料显式授权（`profile` / `email` / `phone`）**。
2. **闭环、防篡改且跨平台合规的商业支付体系缺失**：
   - 第三方小程序缺少统一的下单、原生收银台唤起、平台合规支付轨自动路由、原子清结算、商户分账账本、防 SSRF 签名 Webhook 回调以及原路退款基础设施。
   - 移动端（iOS / Android）销售数字内容必须严格遵循 Apple App Store Guideline 3.1.1 与 Google Play Billing 规则；而桌面端、Web 端及实体商品/线下服务则需要直连 Alipay RSA2、WeChat Pay v3、Stripe 等法币收单通道。

### 1.2 六大架构设计原则（世界级安全与合规基准）

| 原则 | 核心要求 |
|---|---|
| **1. 零宿主凭证暴露** | 彻底移除面向第三方 WebApp 的 `window.__TG_AUTH_TOKEN__` 宿主 Bearer Token 注入；第三方小程序**永远无法获取**宿主 IM 会话凭证或平台内部原始 `user_id`（除非用户授权后的应用隔离身份）。 |
| **2. 隐私隔离的 `openid` / `unionid`** | 通过服务端持久化主密钥（`FABUSHI_MINIAPP_IDENTITY_SECRET` / `server_kv`）结合确定性 HMAC-SHA256 派生不可逆的 `openid = fb_oid_<...>`（按 `app_id` 隔离，阻断跨应用用户画像关联）与 `unionid = fb_uid_<...>`（按已验证 `developer_org_id` 共享）。 |
| **3. 双模密码学可验身份** | 同时提供零摩擦前端上下文 `initData` + **P-256 ES256 JWKS `id_token`**（支持离线公钥验签，免每次查主站）与高安全服务端回源 **`auth.login()` → 一次性 `code` → `code2session` (+ PKCE S256)**，并强制校验 `auth_date` 时效窗（默认 ≤ 300s，时钟偏差 ≤ 30s）。 |
| **4. 绝不轻信前端与 LLM 金额** | 订单金额、币种、商品类别、商户主体**全部以商户服务端预下单为准**并封装于平台 ES256 签名 `pay_token`；宿主 RPC 白名单**仅允许 `payToken` 与可选 `preferredRail`**，无条件剥离 `amount`/`amountMinor`/`walletBalance`/`approveNode`/`bypassApproval`/`userId` 等不可信字段；原生收银台直接向服务端拉取权威订单摘要展示给用户。 |
| **5. 值绑定单次审批（`ApproveOnce`）与 Fail-Closed** | 每笔支付、订阅与高敏资料授权（`email` / `phone`）均强制经过宿主原生弹窗与 `fabushi_harness` **值绑定单次原子审批**；未挂载真实宿主代理（Delegate）或离线状态下严格返回结构化错误，绝不伪造成功或退化为内存假签。 |
| **6. 双轨合规与防 SSRF 异步回调** | `iOS` / `Android` 平台的 `digital` 商品强制锁定 **Fabushi Stars（`XTR`）** 唯一轨，违规请求直接返回 `-32014 COMPLIANCE_BLOCKED`；所有 `pre_checkout` 与商户 Webhook 回调统一经 `SafeHttpPolicy` / DNS-Pinned SSRF 护栏发送，禁止重定向并附带 HMAC-SHA256 `v1=<hex>` 防重放签名。 |

---

## 2. 四层架构落位与红线合规

### 2.1 四层统一内核架构图

```mermaid
flowchart TB
    subgraph L3["Layer 3 — 统一接入面与原生宿主"]
        Desktop["gpui_telegram_desktop\n(Native Auth Consent Modal\nNative Payment Sheet + QR\nfapp_auth_payments.rs / bot_attach_web_view.rs)"]
        Client["gpui_telegram_client\n(miniapp_auth_payments.rs\n认证与支付 HTTP 客户端)"]
        Server["gpui_telegram_server\n(/api/v1/fabushi/apps/{app_id}/credentials\n/api/v1/fabushi/apps/auth/*\n/api/v1/fabushi/apps/payments/*\n/api/v1/fabushi/merchants/*\n/.well-known/jwks.json\nMIGRATION_V60_MINIAPP_AUTH_PAYMENTS)"]
        Mobile["Mobile Native Host (iOS / Android)\n(UniFFI fabushi_app_core.udl\napprove_once_payment / approve_once_rpc)"]
        SDKs["Dual-Stack Developer SDKs\n(sdk/typescript @fabushi/app-sdk\nsdk/rust fabushi_app_sdk)"]
    end

    subgraph L1["Layer 1 — 唯一内核: crates/fabushi_harness::apps"]
        Manifest["apps/manifest.rs\n(identity.profile/email/phone\nHIGH_RISK_CAPABILITIES)"]
        Bridge["apps/runtime_auth_payments.rs\n(HostAuthPaymentDelegate\n值绑定 ApproveOnce + 白名单清洗\nFail-Closed + 离线门禁)"]
        MobileFFI["apps/mobile_ffi.rs\n(UniFFI 桥接封装)"]
    end

    subgraph L0["Layer 0 — 纯底座 (#![forbid(unsafe_code)])"]
        SubAuth["fabushi_subscription::miniapp_auth\n(openid/unionid HMAC-SHA256\nES256 id_token + PKCE S256\nauth_date 时效 + 常量时间核验)"]
        SubPay["fabushi_subscription::miniapp_payments\n(合规支付轨路由 + 整数分账\nES256 pay_token JWS\nWebhook HMAC-SHA256 签验)"]
        Proto["gpui_telegram_proto::miniapp_auth_payments_contracts\n(全量 REST / Webhook / Ledger DTO)"]
        Policy["browser-policy / security::ssrf\n(DNS-Pinned 无重定向 SSRF 护栏)"]
    end

    Desktop --> Bridge
    Desktop --> Client
    Mobile --> MobileFFI --> Bridge
    Client --> Server
    SDKs -.->|"fabushi.app/v1 + fabushi.host.v1"| Bridge
    Bridge --> Manifest
    Server --> SubAuth
    Server --> SubPay
    Server --> Proto
    Server --> Policy
    Client --> Proto
    Desktop --> Proto
```

### 2.2 工程保护红线合规核查

- **红线 1 & 2（`inherited/` 与 3,441 条 tdesktop Ledger）**：零触碰 `inherited/` 与存量 Ledger 导出符号，全部以新增模块与向后兼容扩展落地。
- **红线 3（Gate 6.7 `CAP-01..05`）**：不触碰 `acp/tasks/mcp/computer/talk` 真实包装实现与发布兼容锚点。
- **红线 4（`check_opencode_guardrails.py` R1–R6 & `check_fabushi_harness_guardrails.py`）**：
  - `crates/fabushi_subscription/src/{miniapp_auth,miniapp_payments}.rs` 强制 `#![forbid(unsafe_code)]` 且单文件 **≤ 800 行**；
  - `crates/fabushi_harness/src/apps/*.rs` 每文件严格 **≤ 800 行**；
  - 全仓零 `#![allow(dead_code)]` / `#![allow(unused)]`；
  - 完整保留 `crates/gpui_telegram_server/src/server.rs` 中带 `AuthBearer` 的 `alipay_create_order` / `alipay_query_order`（R3）与桌面端 9 个布局 `pub const`（R5）；
  - `ord_mapp_*` 法币回调仅在 `billing_cn.rs` / `billing_stripe.rs` 真实加密验签与防重放校验通过后接入，绝不引入 `sign_mock` 或 `UserId(10001)` 回退。
- **红线 5 & 6**：`TEST_INFRA.md` / `TEST_READY.md` 严格 append-only；不改动 `crates/browser-policy/Cargo.toml`。

---

## 3. 小程序登录与隐私身份架构（MiniApp Login & OIDC Hybrid）

### 3.1 隐私隔离身份派生（`openid` 与 `unionid`）

- **`openid`（应用级唯一用户标识）**：
  - 算法：`fb_oid_` + Base64URL/Hex(`HMAC_SHA256(platform_secret, "fabushi:miniapp:openid:v1:" || app_id || ":" || user_id)`)。
  - 特性：确定性、单向不可逆、严格按 `app_id` 隔离。同一用户在应用 A（`com.cloudbrew.coffee`）和应用 B（`com.other.shop`）中获得完全不同的 `openid`，彻底防止第三方跨应用串联用户画像。
- **`unionid`（组织级跨应用关联标识，可选）**：
  - 算法：`fb_uid_` + Base64URL/Hex(`HMAC_SHA256(platform_secret, "fabushi:miniapp:unionid:v1:" || developer_org_id || ":" || user_id)`)。
  - 仅当多个小程序归属同一已核验的 `developer_org_id` 时签发，便于同一企业旗下多个小程序打通会员体系。
- **主密钥持久化**：服务端优先读取 `FABUSHI_MINIAPP_IDENTITY_SECRET`，未配置时通过 `db.get_or_init_server_kv("miniapp_identity_secret")` 生成并持久化 32 字节密码学随机密钥，保证重启后 `openid`/`unionid` 稳定不变且绝不回退硬编码弱密钥。

### 3.2 双层认证机制与 ES256 JWKS

#### 层级 A：零摩擦启动上下文（`auth.getInitData` + ES256 `id_token`）

- 当小程序声明并获批 `identity.read` 能力时，可调用 `client.auth.getInitData()`（或通过服务端 `/api/v1/fabushi/apps/{app_id}/auth/init-data`）获得：
  - `initData`：兼容 `WebAppData` 签名格式且附带时效性 `auth_date` 的查询串（强制由 `verify_webapp_init_data_with_max_age` 校验新鲜度，默认 `max_age_secs = 300`、`max_skew_secs = 30`）；
  - `idToken`：由平台 `AppState.billing_actor_signer`（P-256 ECDSA **ES256**）签发的标准 JWT：
    - Header：`{ "alg": "ES256", "kid": "<active_kid>", "typ": "fabushi-miniapp-id+jwt" }`
    - Claims：`{ iss, aud: app_id, sub: openid, unionid?, auth_date, nonce, scopes, iat, exp }`
  - 第三方后端可拉取并缓存 **`GET /.well-known/jwks.json`**（与 OIDC 发现文档 **`GET /.well-known/fabushi-miniapp-openid`**）在本地零网络往返完成 `id_token` 公钥验签，并严格校验 `iss`、`aud == your_app_id`、`exp` 与 `typ`。

#### 层级 B：高安全服务端换票（`auth.login` → `code2session` + PKCE S256）

- 适用于需要建立服务端长会话或调用 `userinfo` 的商业应用：
  1. 前端可选生成随机 `code_verifier` 并计算 `code_challenge = BASE64URL(SHA256(code_verifier))`，调用 `client.auth.login({ codeChallenge, codeChallengeMethod: 'S256', state })`。
  2. 宿主使用已认证用户会话向 `POST /api/v1/fabushi/apps/{app_id}/auth/code` 申请**单次有效、短 TTL（120 秒）** 的授权码 `code`（服务端数据库仅存 `SHA-256(code)` 哈希，绝不明文落盘）。
  3. 小程序后端携带 `app_id`、`app_secret`、`code`（及可选 `code_verifier`）调用 **`POST /api/v1/fabushi/apps/auth/code2session`**。
  4. 服务端原子消费该授权码（重放立即拒绝）、常量时间核验 `app_secret` 哈希与 PKCE S256 挑战值，返回 `{ openid, unionid?, id_token, access_token, token_type: "Bearer", expires_in, scope }`。
  5. 小程序后端使用范围受限的 `access_token` 调用 **`GET /api/v1/fabushi/apps/auth/userinfo`**，服务端**严格按已授权 scopes 裁剪字段**（未获 `email` 绝不返回邮箱，未获 `phone` 绝不返回手机号）。

### 3.3 细粒度权限与显式同意模型（Scopes ↔ Manifest Capabilities）

| 规范 Scope | 对应 `fabushi.app/v1` 能力 | 风险等级 | 审批与门禁要求 |
|---|---|---|---|
| `openid` | `identity.read` | 标准 | 随应用安装或基础登录授予；仅返回应用隔离 `openid`（及同组织 `unionid`） |
| `profile` | `identity.profile` | 标准 | 须在清单声明并通过原生 Scope Consent 弹窗确认；开放展示名、头像与语言偏好 |
| `email` | `identity.email` | **高危（High Risk）** | 列入 `HIGH_RISK_CAPABILITIES`；触发 Permission Diff Gate + **原生同意弹窗 + 值绑定 `ApproveOnce`** |
| `phone` | `identity.phone` | **高危（High Risk）** | 列入 `HIGH_RISK_CAPABILITIES`；触发 Permission Diff Gate + **原生同意弹窗 + 值绑定 `ApproveOnce`** |
| `write_to_pm` | `chat.sendMessage`（或伴生 Bot 授权） | **高危（High Risk）** | 允许应用/伴生 Bot 主动向用户推送服务通知或订单回执 |

- 任何未在小程序清单声明、或未被用户授予对应 `cap_token` 能力的 Scope 请求，在 `fabushi_harness` Layer 1 即**默认拒绝（Deny-by-Default）**，返回 `-32001 PERMISSION_DENIED`；若用户在原生弹窗中拒绝授权，返回 `-32011 SCOPE_DENIED`；用户随时可在已安装应用设置中撤销 Scope，宿主通过 `host.authScopeChanged` 事件通知前端。

### 3.4 登录与授权时序图

```mermaid
sequenceDiagram
    participant App as MiniApp Frontend
    participant Bridge as Fabushi Host Bridge (Layer 1)
    participant Modal as Native Auth Consent UI
    participant Server as Fabushi Server
    participant Merchant as Merchant Backend

    App->>Bridge: auth.getInitData()
    Bridge->>Server: POST /api/v1/fabushi/apps/{app_id}/auth/init-data
    Server-->>Bridge: initData + ES256 id_token + openId + scopes
    Bridge-->>App: AuthInitDataResult

    App->>Bridge: auth.requestScope(["profile", "email"], reason)
    Bridge->>Bridge: 校验 manifest capability (identity.profile / identity.email)
    Bridge->>Modal: 弹出原生授权同意卡 (展示应用名、请求字段与理由)
    Modal-->>Bridge: 用户点击同意 -> 签发值绑定 ApproveOnce
    Bridge->>Server: POST /api/v1/fabushi/apps/{app_id}/auth/scopes
    Server-->>Bridge: grantedScopes = ["openid", "profile", "email"]
    Bridge-->>App: AuthScopesResult + host.authScopeChanged

    App->>Bridge: auth.login({ codeChallenge, codeChallengeMethod: "S256", state })
    Bridge->>Server: POST /api/v1/fabushi/apps/{app_id}/auth/code
    Server-->>Bridge: 一次性 code (TTL 120s, DB 仅存 SHA-256)
    Bridge-->>App: { code, expiresIn, state, appId }

    App->>Merchant: POST /session { code, codeVerifier }
    Merchant->>Server: POST /api/v1/fabushi/apps/auth/code2session (app_id, app_secret, code, code_verifier)
    Server->>Server: 原子核销 code + 常量时间验证 secret + PKCE S256
    Server-->>Merchant: { openid, unionid, id_token, access_token, scope }
    Merchant->>Server: GET /api/v1/fabushi/apps/auth/userinfo (Bearer access_token)
    Server-->>Merchant: 按已授 scope 裁剪的用户资料
    Merchant-->>App: 商户自有业务 Session Cookie / JWT
```

---

## 4. 双轨支付引擎与合规清结算体系（Dual-Rail Payments）

### 4.1 双轨支付与平台合规矩阵

为同时满足全球应用商店审核政策与桌面/Web/线下商业收单需求，Fabushi 构建 **Dual-Rail Payment Engine**：

- **轨 A：Fabushi Stars / Credits（`stars`，币种 `XTR`）**
  - 面向数字商品、虚拟道具、AI 算力包、会员订阅与打赏；
  - iOS / Android 端通过 Apple IAP / Google Play Billing 充值进入用户 Fabushi Stars 余额，小程序消费时在平台账本内完成**单事务原子扣款、手续费拆分与商户入账**，彻底符合 App Store Guideline 3.1.1 与 Google Play 政策。
- **轨 B：法币收单直连（`alipay` / `wechat` / `stripe`，币种 `CNY` / `USD` / ISO-4217）**
  - 复用服务端已验证的 Alipay RSA2、WeChat Pay v3、Stripe 生产支付通道；
  - 适用于 Desktop / Web 全品类商品，以及全平台（含 iOS / Android）的**实物商品（`physical`）与线下服务（`service`）**；
  - 桌面端原生收银台内嵌二维码（`qrcode::QrCode`）或拉起安全托管结账页，经真实渠道加密 Webhook 回调自动完成订单核销与商户账本入账。

#### 强制合规路由表（`resolve_allowed_payment_rails`）

| 客户端平台 (`platform`) | 商品类别 (`goods_type`) | 币种 (`currency`) | 允许支付轨 (`allowed_rails`) | 违规处理 |
|---|---|---|---|---|
| `ios` / `android` | **`digital`** | `XTR` | `["stars"]` | 唯一合法轨 |
| `ios` / `android` | **`digital`** | `CNY` / `USD` / 其他法币 | **禁止（Fail-Closed）** | 返回 `-32014 COMPLIANCE_BLOCKED` |
| `desktop` / `web` | `digital` / `physical` / `service` | `XTR` | `["stars"]` | 仅 Stars 轨 |
| `desktop` / `web` | `digital` / `physical` / `service` | `CNY` | `["alipay", "wechat", "stripe"]` | 支持主流人民币与国际法币轨 |
| `desktop` / `web` | `digital` / `physical` / `service` | `USD`（及其他支持 ISO-4217 法币） | `["stripe"]` | 不支持币种 Fail-Closed |
| `ios` / `android` | `physical` / `service` | `CNY` / `USD` | `CNY` → `["alipay", "wechat", "stripe"]`；其他支持 ISO-4217 → `["stripe"]` | 符合商店实物/线下服务豁免规则 |

### 4.2 精确整数分账（零浮点误差）

所有平台手续费与商户净入账均通过 `fabushi_subscription::miniapp_payments::compute_payment_split(amount_minor: i64, fee_bps: u32)` 以纯整数溢出安全算术计算（`fee_bps <= 10_000`，默认基点由商户费率配置）：
- `gross_minor = amount_minor`（`> 0`）
- `platform_fee_minor = ((amount_minor as i128 * fee_bps as i128) / 10_000) as i64`（向上或确定性舍入由 Layer 0 锁定）
- `merchant_net_minor = gross_minor - platform_fee_minor`
- 数学不变式：**`platform_fee_minor + merchant_net_minor == gross_minor`**，杜绝浮点数舍入导致的账本差错。

### 4.3 订单生命周期状态机

```mermaid
stateDiagram-v2
    [*] --> created: 商户预下单 (POST /orders)
    created --> pending_pay: 宿主拉起收银台 / 发起法币结账
    created --> pre_checkout: 配置 pre_checkout_url
    pending_pay --> pre_checkout: 用户确认支付前二次库存核验
    pre_checkout --> paid: pre_checkout 放行 + 原子扣款 / 法币回调成功
    pending_pay --> paid: Stars 原子扣款 / 法币回调成功
    pre_checkout --> closed: pre_checkout 拒绝 (库存不足/超时)
    created --> closed: 用户或商户取消 (/cancel)
    pending_pay --> closed: 用户取消或渠道关闭
    created --> expired: 订单 TTL 超时自动过期
    pending_pay --> expired: 结账会话超时过期
    paid --> refunding: 商户发起退款 (POST /refunds)
    refunding --> refunded: 全额退款完成 (原路退回 + 冲减商户账本)
    refunding --> partially_refunded: 部分退款完成 (支持多次累计至全额)
    partially_refunded --> refunding: 继续发起剩余金额退款
    refunded --> [*]
    closed --> [*]
    expired --> [*]
```

### 4.4 端到端防篡改结账时序图

```mermaid
sequenceDiagram
    participant App as MiniApp Frontend
    participant Merchant as Merchant Backend
    participant Server as Fabushi Server
    participant Bridge as Host Bridge (Layer 1)
    participant Sheet as Native Payment Sheet (Desktop/Mobile)
    participant PSP as Alipay / WeChat / Stripe

    App->>Merchant: 提交商品 SKU / 数量 (仅传业务 ID)
    Merchant->>Merchant: 服务端按权威商品表计算 amount_minor 与 currency
    Merchant->>Server: POST /api/v1/fabushi/apps/payments/orders (App Credentials + Idempotency-Key)
    Server->>Server: 落库 miniapp_payment_orders (ord_mapp_*) + 签发 ES256 pay_token JWS
    Server-->>Merchant: { order_id, pay_token, expires_at }
    Merchant-->>App: 返回 { orderId, payToken }

    App->>Bridge: payments.requestPayment({ payToken, preferredRail? })
    Note over Bridge: 白名单严格清洗：丢弃任何 amount / walletBalance / approveNode 字段
    Bridge->>Server: GET /api/v1/fabushi/apps/payments/orders/{order_id} (校验 pay_token)
    Server-->>Bridge: 权威订单摘要 (merchant_name, app_name, amount_minor, currency, allowed_rails, buyer_stars_balance)
    Bridge->>Sheet: 弹出宿主原生收银台 (展示服务端权威金额与合法支付轨)
    Sheet-->>Bridge: 用户选择支付轨并点击「确认支付」 -> 签发单次值绑定 ApproveOnce

    alt 商户配置了 pre_checkout_url
        Bridge->>Server: POST /orders/{order_id}/pay
        Server->>Merchant: SSRF-Safe POST pre_checkout_url (X-Fabushi-Signature: v1=<hex>)
        Merchant-->>Server: { ok: true }
    end

    alt Rail A: Fabushi Stars (XTR)
        Server->>Server: 单 SQLite 事务：扣减 wallet_balances + 记 wallet_transactions + 更新订单 paid + 记 merchant_ledger
        Server-->>Bridge: { orderId, status: "paid", rail: "stars", receiptId }
    else Rail B: Fiat (Alipay / WeChat / Stripe)
        Server->>PSP: 创建真实渠道收单 (out_trade_no = ord_mapp_*)
        Server-->>Bridge: { orderId, status: "pending_pay", qrCodeUrl / checkoutUrl }
        Sheet->>Sheet: 展示收款二维码 / 拉起托管支付页
        PSP->>Server: 异步 Webhook (RSA2 / AEAD / HMAC 验签 + 防重放)
        Server->>Server: 原子核销 ord_mapp_* -> paid + 计入 miniapp_merchant_ledger
    end

    Server->>Merchant: SSRF-Safe 异步 Webhook (payment.succeeded, HMAC-SHA256 v1=<hex>, 指数退避重试)
    Bridge-->>App: PaymentOrderResult + host.invoiceClosed
```

### 4.5 商户 Webhook 安全规范与退款/结算账本

- **防 SSRF 出站投递**：所有 `pre_checkout_url` 与 `notify_url` 在注册与每次投递前均经 `security::ssrf::{validate_outbound_url, ssrf_http_client_for, read_response_bytes_bounded}` 校验：
  - 仅允许公网 `https://`（解析后禁止回环 `127.0.0.0/8`、`::1`、RFC 1918 私网、CGNAT `100.64.0.0/10`、云元数据 `169.254.169.254`）；
  - 强制 DNS Pinning 并禁用 HTTP 重定向，限制响应体读取上限与超时时间。
- **Webhook 签名与防重放**：
  - 请求头携带 `X-Fabushi-Timestamp: <unix_secs>`、`X-Fabushi-Signature: v1=<64-hex>` 与 `X-Fabushi-Event-Id: <evt_id>`；
  - 签名载荷：`"{timestamp_secs}." || raw_body_bytes`，使用商户 `webhook_secret` 计算 `HMAC-SHA256`；
  - 商户端必须执行**常量时间比对**并校验时间窗口（默认容差 `±300s`），同时按 `event_id` 做幂等去重；
  - 投递状态持久化于 `miniapp_webhook_deliveries`（记录重试次数、HTTP 状态码与下次退避时间）。
- **原路退款与分账冲销**：
  - 商户调用 `POST /api/v1/fabushi/apps/payments/refunds`（支持全额与部分退款，严格校验 `refunded_minor + amount_minor <= order.amount_minor`）；
  - Stars 订单在单事务内原路退回买家 `wallet_balances`，按比例冲减平台手续费与 `miniapp_merchant_ledger` 净入账，并推送 `payment.refunded` 签名 Webhook。
- **商户账本与提现**：
  - `GET /api/v1/fabushi/merchants/ledger` 分页返回每一笔 `sale_net`、`platform_fee`、`refund_debit`、`payout` 流水；
  - `POST /api/v1/fabushi/merchants/payouts` 基于可用已结算余额发起提现申请，记录原子扣减与结算状态。

---

## 5. 完整线协议与 API 契约清单

### 5.1 `fabushi.app/v1` 清单新增能力

在 `CANONICAL_APP_CAPABILITIES`（共 26 项）中新增 3 项细粒度身份能力，并将高敏能力纳入 `HIGH_RISK_CAPABILITIES`：
- 新增能力：`"identity.profile"`、`"identity.email"`、`"identity.phone"`（保留既有 `"identity.read"` 与 `"payments"`）。
- `HIGH_RISK_CAPABILITIES`（6 项）：`"payments"`、`"identity.email"`、`"identity.phone"`、`"chat.sendMessage"`、`"workflow.trigger"`、`"ui.openExternal"`。

### 5.2 `fabushi.host.v1` JSON-RPC 桥接契约

#### 新增错误码（`BRIDGE_ERROR_CODES` / `HostErrorCode`）

| 符号 | 错误码 | 触发场景 |
|---|---|---|
| `AUTH_CANCELLED` | `-32010` | 用户在登录确认流程中主动取消 |
| `SCOPE_DENIED` | `-32011` | 用户在原生 Scope Consent 弹窗中拒绝授予请求的权限 |
| `PAYMENT_CANCELLED` | `-32012` | 用户关闭或取消原生收银台支付 |
| `PAYMENT_FAILED` | `-32013` | 余额不足、`pre_checkout` 拒绝或支付渠道扣款失败 |
| `COMPLIANCE_BLOCKED` | `-32014` | 平台合规拦截（如 iOS/Android 端数字商品尝试走法币轨） |

#### 新增 RPC 方法与宿主事件

| 方法 / 事件 | 权限要求 | 关键参数 | 返回 / 载荷摘要 |
|---|---|---|---|
| `auth.getInitData` | `identity.read` | `{}` | `{ initData, idToken, openId, unionId?, appId, authDate, expiresAt, scopes }` |
| `auth.login` | `identity.read` | `{ codeChallenge?, codeChallengeMethod?: "S256", state? }` | `{ code, expiresIn, state?, appId }` |
| `auth.requestScope` | `identity.read` + 目标能力（`email`/`phone` 须 `ApproveOnce`） | `{ scopes: string[], reason? }` | `{ appId?, grantedScopes, deniedScopes? }` |
| `auth.getScopes` | `identity.read` | `{}` | `{ appId?, grantedScopes }` |
| `payments.requestPayment` | `payments` + **强制单次值绑定 `ApproveOnce`** | `{ payToken, preferredRail? }`（严格白名单） | `{ orderId, status, rail, currency, amountMinor, paidAtMs?, receiptId?, checkoutUrl?, qrCodeUrl? }` |
| `payments.getOrderStatus` | `payments` | `{ orderId }` | `{ orderId, merchantName, appName, status, goodsType, currency, amountMinor, allowedRails, buyerStarsBalance?, paidAtMs?, receiptId?, refundedMinor? }` |
| `payments.requestSubscription` | `payments` + **强制单次值绑定 `ApproveOnce`** | `{ payToken, preferredRail? }`（严格白名单） | `{ orderId, status, rail, currency, amountMinor, paidAtMs?, receiptId?, subscriptionId? }` |
| 事件 `host.invoiceClosed` | — | — | `{ orderId?, url?, slug?, status: "paid"\|"cancelled"\|"failed"\|"pending", rail?, receiptId? }` |
| 事件 `host.authScopeChanged` | — | — | `{ appId, grantedScopes, revokedScopes? }` |

- **`Telegram.WebApp` 向后兼容**：`installTelegramWebAppShim` 与 `/js/telegram-web-app.js` 均新增 `openInvoice(urlOrToken, cb?)`，自动解析直接 `pay_token` 或 `?pay_token=...&rail=...` 链接，优先转发至 `payments.requestPayment`（并在旧宿主环境下回退 `web_app_open_invoice`），统一触发回调与 `invoiceClosed` 事件。

### 5.3 服务端规范 REST API（`/api/v1/fabushi/*` & `.well-known/*`）

| 端点 | 方法 | 鉴权方式 | 职责 |
|---|---|---|---|
| `/.well-known/jwks.json` | `GET` | 公开 | 发布平台 ES256 P-256 公钥集合（供离线验签 `id_token` / `pay_token`） |
| `/.well-known/fabushi-miniapp-openid` | `GET` | 公开 | OIDC 风格发现文档（`issuer`、`jwks_uri`、`token_endpoint`、`userinfo_endpoint`、`scopes_supported`） |
| `/api/v1/fabushi/apps/{app_id}/credentials` | `POST` / `GET` | 开发者 `AuthBearer` | 创建/轮换应用 `app_secret` 与 `webhook_secret`（明文仅创建/轮换时单次返回） |
| `/api/v1/fabushi/apps/{app_id}/auth/init-data` | `POST` | 宿主用户 `AuthBearer` | 签发新鲜 `initData` + ES256 `id_token` + `open_id`/`union_id` |
| `/api/v1/fabushi/apps/{app_id}/auth/code` | `POST` | 宿主用户 `AuthBearer` | 签发一次性短效 `code`（可选绑定 PKCE `code_challenge` 与 `state`） |
| `/api/v1/fabushi/apps/{app_id}/auth/scopes` | `GET` / `POST` / `DELETE` | 宿主用户 `AuthBearer` | 查询、授予或撤销用户在指定小程序上的细粒度 Scope |
| `/api/v1/fabushi/apps/auth/code2session` | `POST` | 商户 `app_id` + `app_secret` | 原子核销一次性 `code`（+ PKCE `code_verifier`），换取 `openid`/`unionid`/`id_token`/`access_token` |
| `/api/v1/fabushi/apps/auth/userinfo` | `GET` | 小程序范围 `access_token` | 按已授 Scope 返回裁剪后的用户资料 |
| `/api/v1/fabushi/merchants/register` | `POST` | 开发者 `AuthBearer` | 注册商户主体、结算费率与默认 `notify_url`（校验 SSRF） |
| `/api/v1/fabushi/merchants/me` | `GET` | 商户 `AuthBearer` | 查询商户资料、余额与状态 |
| `/api/v1/fabushi/merchants/ledger` | `GET` | 商户 `AuthBearer` | 查询分账流水账本（销售净额、平台服务费、退款冲减、提现记录） |
| `/api/v1/fabushi/merchants/payouts` | `POST` / `GET` | 商户 `AuthBearer` | 发起并查询商户余额提现 |
| `/api/v1/fabushi/apps/payments/orders` | `POST` | 商户 `app_id` + `app_secret` | 创建预下单（`ord_mapp_*`），支持幂等键，返回签名 `pay_token` |
| `/api/v1/fabushi/apps/payments/orders/{order_id}` | `GET` | 宿主用户 `AuthBearer` 或商户凭据 | 获取服务端权威订单摘要（含 `allowed_rails` 与买家 Stars 余额） |
| `/api/v1/fabushi/apps/payments/orders/{order_id}/pay` | `POST` | 宿主用户 `AuthBearer` | 执行合规检查、`pre_checkout` 回调并触发 Stars 原子支付或法币收单 |
| `/api/v1/fabushi/apps/payments/orders/{order_id}/cancel` | `POST` | 宿主用户或商户凭据 | 取消未支付订单 |
| `/api/v1/fabushi/apps/payments/refunds` | `POST` | 商户 `app_id` + `app_secret` | 发起全额或部分退款并冲减商户账本 |
| `/api/v1/fabushi/apps/payments/webhooks/{order_id}` | `GET` / `POST` | 商户 `app_id` + `app_secret` | 查询订单 Webhook 投递记录或主动重投 |

### 5.4 SQLite 数据模型（`MIGRATION_V60_MINIAPP_AUTH_PAYMENTS`）

在 `crates/gpui_telegram_server/src/db/migrations.rs` 幂等新增 v60 迁移（全 `STRICT` 表）：
- `miniapp_merchants`：商户 ID、所属用户/组织、展示名称、结算费率（`fee_bps`）、默认 `notify_url`、状态；
- `miniapp_app_credentials`：应用凭据（`app_id`、`merchant_id`、`developer_org_id`、`app_secret_hash`、`webhook_secret_enc`、轮换时间）；
- `miniapp_auth_codes`：一次性授权码哈希（`code_hash`）、`app_id`、`user_id`、`code_challenge`、`state`、`expires_at_ms`、`consumed_at_ms`；
- `miniapp_auth_tokens`：范围受限 `access_token_hash`、`app_id`、`user_id`、`scopes_json`、`expires_at_ms`、`revoked_at_ms`；
- `miniapp_user_scopes`：`(user_id, app_id, scope)` 显式授权与撤销记录；
- `miniapp_payment_orders`：`order_id`（`ord_mapp_*`）、`merchant_id`、`app_id`、`buyer_user_id`、`idempotency_key`、`goods_type`、`currency`、`amount_minor`、`fee_bps`、`platform_fee_minor`、`merchant_net_minor`、`rail`、`status`、`line_items_json`、`pre_checkout_url`、`notify_url`、`receipt_id`、`paid_at_ms`、`expires_at_ms`；
- `miniapp_merchant_ledger`：商户分账不可变总账条目（`entry_id`、`merchant_id`、`order_id`、`kind`、`currency`、`delta_minor`、`balance_after_minor`、`created_at_ms`）；
- `miniapp_refunds`：`refund_id`、`order_id`、`amount_minor`、`reason`、`status`、`created_at_ms`、`completed_at_ms`；
- `miniapp_webhook_deliveries`：`delivery_id`、`order_id`、`event_type`、`target_url`、`attempt_count`、`last_http_status`、`status`、`next_retry_at_ms`。

---

## 6. 多端接入、开发者 SDK 与验收门禁

### 6.1 桌面端、移动端与双栈 SDK 交付清单

| 组件 | 路径 | 交付要点 |
|---|---|---|
| **TypeScript SDK** | `sdk/typescript/src/{manifest,bridge,index}.ts` | 新增 3 项身份能力、`CANONICAL_APP_CAPABILITIES`/`HIGH_RISK_CAPABILITIES`、`-32010..-32014` 错误码与谓词、`FabushiHostClient`/`FabushiHostBridge` 的 `auth.*` 与 `payments.*` 白名单方法、`host.invoiceClosed`/`host.authScopeChanged` 事件、`Telegram.WebApp.openInvoice` 兼容层 |
| **Rust SDK** | `sdk/rust/src/{manifest,bridge,lib}.rs` | 与 TS SDK 1:1 对齐的 26 项能力常量、`HostErrorCode` 新变体、`MiniAppAuthScope`/`MiniAppPaymentRail`/`MiniAppGoodsType`/`MiniAppOrderStatus`、类型化请求/响应/事件结构体（兼容 camelCase 与 snake_case）、`HostRpcBuilder` 7 个新构建方法 |
| **Mobile UniFFI** | `crates/fabushi_harness/src/apps/mobile_ffi.rs`<br>`sdk/mobile/uniffi/fabushi_app_core.udl` | 暴露 `approve_once_payment` 与 `approve_once_rpc`，供 iOS SwiftUI 与 Android Compose 原生收银台签发单次值绑定审批 |
| **Desktop 原生宿主 UI** | `crates/gpui_telegram_desktop/src/components/bots/{fapp_auth_payments,fapp_host,fapp_host_ui,bot_attach_web_view}.rs` | 原生 Scope Consent 弹窗 + 原生 Payment Sheet（权威金额、支付轨选择、法币二维码、单次 `ApproveOnce`）+ `web_app_open_invoice` 统一路由 + 零 `AuthBearer` 泄漏 |

### 6.2 发布验收门禁（Release Gate for `v2.16.0`）

1. **Layer 0 密码学与合规单测**：OpenID 跨应用隔离、UnionID 同组织一致、ES256 `id_token` / `pay_token` 篡改拒签、`auth_date` 过期与未来时钟偏差拒绝、PKCE S256、整数分账边界、iOS/Android 数字商品合规轨阻断、Webhook 签名与防重放全绿。
2. **Layer 1 宿主桥接单测**：无 Delegate Fail-Closed、离线模式拦截、缺能力默认拒绝、`payments.requestPayment` 值绑定 `ApproveOnce` 单次消费与重放拦截、伪造 `amount`/`walletBalance`/`approveNode` 字段剥离全绿。
3. **服务端集成与对抗测试**：全量登录/换票/范围裁剪、Stars 原子扣款+分账+退款、法币真实 Webhook 回调核销 `ord_mapp_*`、SSRF 私网/回环 `notify_url` 阻断、第三方 WebApp 零 `__TG_AUTH_TOKEN__` 暴露全绿。
4. **双栈 SDK 测试**：`sdk/typescript` `npm test` 100% 通过；`sdk/rust` `cargo test` 100% 通过。
5. **三大仓级工程门禁全绿**：
   - `python3 scripts/check_opencode_guardrails.py`
   - `python3 scripts/check_fabushi_harness_guardrails.py`
   - `python3 scripts/verify_ledger_closure.py --ci-without-upstream --skip-cargo`
