# PRD：Fabushi 去中心化开放生态与 Site-as-a-Bot「刷一刷」协议（`fabushi.site/v1`）

- **文档日期**：2026-12-19
- **涵盖层级**：Layer 0（`browser-policy`）、Layer 1（`crates/fabushi_harness/src/federation/*` + `server_ops`）、Layer 3（`crates/gpui_telegram_server`、`crates/gpui_telegram_cli`、`crates/gpui_telegram_desktop`）
- **治理依据**：严格遵守根目录 [`AGENTS.md`](../AGENTS.md) 四层单一内核铁律、统一品牌 `Fabushi`、单文件 `<= 800` 行棘轮（H1）、零告警压制与零生产测试开关（H2/R1）、零假 Stub（H4）、CLI 零反向依赖 Desktop（H5）与 6 条工程保护红线。

---

## 1. 产品愿景与核心抽象：一个网站 = 一个机器人 Bot + 一套 Skills + 全生态内容源

传统内容与电商平台（抖音、小红书、中心化商城）要求外部优质站点与独立站将商品、知识库、小游戏逐条人工上传至中心服务器，成本高、锁死流量且难以规模化。

**Fabushi 去中心化开放生态（Site-as-a-Bot）** 反转这一范式：任何拥有公开网页或只读 API 的网站（知识库如 [`sarvakosa.com`](https://sarvakosa.com)、Shopify/WooCommerce 独立站、H5/3D 小游戏站、博客或工具站）**无需向中心服务器搬迁数据**，只需提供一个网址/API 入口，即可在 Fabushi 生态内一键化身为一名**独立机器人 Bot**：

1. **Bot 身份主权（`bot`）**：站点域名即去中心化身份（`@sarvakosa.com` / `site_bot_sarvakosa_com`），定义名称、头像、简介、`SOUL.md`、分类、语言与 HTTPS 同源校验标识；自动同步至 `FabushiBotsOps`（`BotRecord`）。
2. **Bot 配置的 Skills（`skills`）**：
   - 站点可在 `/.well-known/fabushi.json` 显式声明自己的技能说明与受控只读 API / MCP 端点；
   - **零改造自动合成**：当站点已发布 `openapi.json`、`/.well-known/ai-knowledge.json`、`/.well-known/ucp` 或 `llms.txt` 时（例如 `sarvakosa.com`），内核自动将公开只读 `GET` 操作合成为带参数契约与安全调用边界的 `FederatedSkillSpec` 并经 `FabushiSkillsManager::scan_skill_content` 静态安全扫描后绑定给该 Bot。
3. **全生态内容一键入驻（`feeds` + `apps`）**：同一份站点接入即可同时供给 Fabushi 全部内容形态：
   - **知识 / 文献 / 音视频 / 图文流（`knowledge` / `media` / `moment`）**
   - **独立站商品（`product`）**：含价格（分）、币种、实时库存（`InStock` / `OutOfStock`）、核验接口、购买/结账链接与 UCP 声明
   - **外部小程序与互动游戏 / 3D 场景（`miniapp` / `game` / `scene_3d`）**：直接映射为 `FabushiAppManifestV1`（`AppDistributionKind::HostedUrl` 或外部 `.fapp` 包），复用现有 **120Hz 4-Slot 滑屏舞台** 与插件市场，实现零点击门槛全屏互动体验。

---

## 2. 四级自动发现与零改造入驻漏斗（Tier 0 → Tier 3）

用户或站长只需输入一个域名或 URL（如 `sarvakosa.com`、`https://shop.example.com` 或 `https://game.example.com/.well-known/fabushi.json`），Layer 1 发现引擎按优先级自动探测：

| 接入级别 | 探测目标（HTTPS + `SafeHttpClient` SSRF 加固） | 适用站点 | 自动产出 |
|---|---|---|---|
| **Tier 1/2（原生完整协议）** | `/.well-known/fabushi.json`（兼容 `/.well-known/fabushi-feed.json`） | 按 `fabushi.site/v1` 接入的知识站、独立站、小游戏站 | 完整 Bot 身份 + 显式 Skills + 全品类 JSON Feed 1.1 流 + 小程序/游戏 `apps[]` + 交互 `stage_url` |
| **Tier 0A（AI / GEO 知识库）** | `/.well-known/ai-knowledge.json` + `/openapi.json` + `/feed.xml` + `/llms.txt` | **`sarvakosa.com`（梵音宝典）** 及现代 GEO/AI 开放知识站 | 自动生成站点 Bot + 从 OpenAPI 自动合成检索/引文/实体 Skills + 自动拉取 Atom 专题流与热门实体 + 生成在线互动阅读 MiniApp |
| **Tier 0B（独立站商业）** | `/.well-known/ucp`（Google/Shopify UCP）、`/products.json`（Shopify）、`/wp-json/wc/store/v1/products`（WooCommerce） | 全球存量 Shopify / WooCommerce / UCP 独立站 | 零代码生成品牌店铺 Bot + 商品检索/UCP 能力 Skill + 实时商品刷流卡（价格/库存/购买直达） |
| **Tier 0C（通用 Web / Feed）** | 首页 HTML `<link rel="alternate">`（JSON Feed 1.1 / Atom / RSS）与 OpenGraph 元数据 | 博客、媒体、播客、单页 H5/WebGL 小游戏 | 自动生成站点 Bot + 订阅内容流或 `HostedUrl` 交互入口 |

---

## 3. 规范协议：`fabushi.site/v1`（`/.well-known/fabushi.json`）

```json
{
  "schema": "fabushi.site/v1",
  "bot": {
    "id": "site_bot_sarvakosa_com",
    "handle": "@sarvakosa.com",
    "display_name": "梵音宝典 · Sarva-Dhāraṇī-Kośa",
    "description": "14,522 条梵文陀罗尼、5,017 部 CBETA 藏经原典、152,410 条功德引文与 48kHz 梵音跟诵",
    "avatar_url": "https://sarvakosa.com/og-image.png",
    "homepage_url": "https://sarvakosa.com",
    "soul_md": "你是梵音宝典（sarvakosa.com）的官方文献与梵音机器人，严守原典出处校勘。",
    "categories": ["knowledge", "culture", "audio"],
    "languages": ["zh-CN", "sa", "en"]
  },
  "skills": [
    {
      "slug": "sarvakosa-search",
      "name": "佛典与陀罗尼检索引擎",
      "description": "检索 14,522 条陀罗尼、5,017 部 CBETA 藏经、41,286 词条辞典与 36 专题",
      "triggers": ["大悲咒", "陀罗尼", "佛经", "CBETA", "梵音"],
      "instructions_md": "调用 `/api/geo/search` 按关键词、大正藏编号或梵文词根返回带原典出处的结构化结果。",
      "endpoint": {
        "method": "GET",
        "url": "https://sarvakosa.com/api/geo/search",
        "query_param": "q",
        "static_params": { "type": "all", "limit": "8" }
      }
    }
  ],
  "apps": [
    {
      "app_id": "com.sarvakosa.reader",
      "slug": "sarvakosa-reader",
      "name": "梵音宝典 · 原典与跟诵台",
      "description": "全屏悉昙梵字对照、48kHz 神经梵音跟诵与 30 大国际佛典库检索",
      "category": "reference",
      "distribution_kind": "hosted_url",
      "launch_url": "https://sarvakosa.com/",
      "cover_url": "https://sarvakosa.com/og-image.png",
      "asset_kind": "ui_plugin",
      "swipe_feed_eligible": true,
      "controls_hint": "点击经咒浏览悉昙/拼读 · 点击跟诵播放 48kHz 梵音"
    }
  ],
  "feeds": [
    {
      "id": "topics",
      "title": "佛典专题与原典指南",
      "url": "https://sarvakosa.com/feed.xml",
      "format": "atom",
      "default_kind": "knowledge"
    }
  ],
  "fetch_policy": {
    "min_poll_interval_sec": 900,
    "preferred_ttl_sec": 3600
  }
}
```

### 外部小程序 / 小游戏与独立站商品扩展约定

- **JSON Feed 1.1 扩展块 `_fabushi`**：每条 `items[]` 保持 100% JSON Feed 1.1 合法性，通过 `_fabushi` 声明：
  - `card_type`: `"knowledge" | "product" | "miniapp" | "game" | "scene_3d" | "media" | "moment"`
  - `stage_url`: 可选全屏交互网页地址（必须是 `https://` 且与站点同源或通过安全白名单校验）
  - `commerce`: `{ price_cents, original_price_cents, currency, availability, sku, verify_url, checkout_url, ucp_profile }`
  - `app`: `{ app_id, version, category, distribution_kind, launch_url, fapp_download_url, asset_kind, controls_hint }`
  - `actions`: `[{ kind, label, href }]`

---

## 4. 架构映射与安全红线

1. **Layer 1 唯一内核（`crates/fabushi_harness/src/federation/`）**：
   - `types.rs`：协议模型、Bot 身份、Skill 契约、外部 App 转 `FabushiAppManifestV1`、刷一刷条目与持久化档案；
   - `parsers.rs`：零网络依赖的多标准解析器（`fabushi.site/v1`、JSON Feed 1.1、Atom/RSS、AI Knowledge + OpenAPI 3.x、Shopify `/products.json`、WooCommerce Store API、Google UCP、HTML 发现）；
   - `discovery.rs`：基于 [`SafeHttpClient`](../crates/fabushi_harness/src/security/http_client.rs) 的 SSRF 加固自动发现与实时同步器（单响应硬上限 `2 MiB`、禁私网/环回/云元数据、重定向复检）；
   - `store.rs`：`FabushiFederationService` 持久化于 `FabushiStateDb` 的 `kv_state` 命名空间（`fed:site:*` / `fed:items:*`，零破坏现有 `CURRENT_SCHEMA_VERSION = 12` 迁移约束），联动 `FabushiBotsOps` 创建/更新 Site-as-a-Bot `BotRecord`，通过 `scan_skill_content` 拦截高危 Skill 注入，支持同源受控 `invoke_site_skill` 与基于 `reco_embed` 128 维向量的多源去重个性化重排；
   - 每个文件严格控制在 `<= 650` 行（远低于 H1 `800` 行上限）。
2. **Layer 3 Server（`crates/gpui_telegram_server/src/routes/fabushi_federation.rs`）**：
   - 挂载在规范前缀 `/api/v1/fabushi/federation/*`（`discover`、`sites`、`sites/{domain}`、`sites/{domain}/sync`、`sites/{domain}/skills/{slug}/invoke`、`feed`、`apps`），严格按 `AuthBearer` 用户租户隔离。
3. **Layer 3 CLI（`crates/gpui_telegram_cli`）**：
   - 新增 `fabushi federation <discover|connect|list|sync|feed|apps|invoke|remove>`，纯走规范 HTTP API，严格维持 H5（零依赖 `gpui_telegram_desktop`）。
4. **Layer 3 Desktop（`crates/gpui_telegram_desktop/src/views/scenes/` + `app_shell/`）**：
   - `FabushiLocalHarness` 挂载本地 per-account `FabushiFederationService`（离线本地优先，不强依赖中心服务器登录）；
   - 「刷一刷」`+ 发布 / 接入` 弹窗新增 **`外部网站接入`** 模式（含 `sarvakosa.com` 一键快捷填充 + 已接入站点 Bot 列表、Skills 数与同步/移除操作）；
   - 已接入站点的应用（小程序/小游戏）与内容流自动转换为带站点 Bot 身份（`is_bot: true`, `@domain`）的 `HostedUrl` 交互卡片，直接汇入 120Hz 4-Slot 实时滑屏舞台。

---

## 5. 验收标准

1. **真实 `sarvakosa.com` 端到端闭环**：对 `https://sarvakosa.com` 执行真实探测与接入，零改造自动发现 `/.well-known/ai-knowledge.json`、`openapi.json`、`feed.xml` 与 `/api/geo/search`，成功创建 `site_bot_sarvakosa_com` 机器人身份、派生并通过安全扫描的佛典检索/引文/实体 Skills、生成交互阅读 MiniApp，并拉取真实陀罗尼与专题条目流；调用 `sarvakosa-search` Skill 查询「大悲咒」返回真实原典结果。
2. **全生态协议覆盖单测**：覆盖 `fabushi.site/v1`（含小程序 + 小游戏 + 商品 + 知识）、JSON Feed 1.1、Atom/RSS、Shopify `/products.json`、WooCommerce Store API、Google UCP、高危 Skill 拦截、SSRF 内网地址拦截、同源调用校验、128 维多源推荐排序。
3. **三大交付门禁全绿**：`clean_build_garbage.py`、`check_opencode_guardrails.py`、`check_fabushi_harness_guardrails.py`、`verify_ledger_closure.py --ci-without-upstream --skip-cargo` 全部 PASS。
