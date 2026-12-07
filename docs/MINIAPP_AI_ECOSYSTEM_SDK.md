# Fabushi AI-Native Mini-App Developer SDK & Integration Guide (FAMAP v1)

> 本指南面向所有第三方（3P）与一方（1P）小程序开发者，完整介绍如何基于 **Fabushi AI-Native Mini-App Protocol（FAMAP v1）** 构建、声明、接入、测试并发布一个可被 Fabushi AI 代理在**首轮自然语言对话中直接理解和安全操控**的小程序。

---

## 1. 什么是 AI-Native Mini App（FAMAP v1）？

传统聊天小程序仅是一个被动嵌在 WebView 里的网页——用户必须先手动点击菜单打开页面再层层点击按钮，或者在对话中显式要求“帮我打开某个小程序”。

基于 **FAMAP v1**，你的小程序可以通过**两处标准集成**升级为 Fabushi AI 的一等原生能力：

1. **声明式能力清单（`/.well-known/fabushi-miniapp.json` 或发布期提交）**：在无需启动任何 WebView 的情况下，向 Fabushi 声明你提供的工具（Tools）、参数 JSON Schema（含 `enum` 枚举域）、只读资源（Resources）、意图示例、UI 呈现模式与安全审批级别。Fabushi 会自动将它们投影为模型可直接调用的一等工具（`miniapp__<short_name>__<tool_name>`）。
2. **运行时执行面（支持三种模式）**：
   - **`web_mcp`（前台 / PiP 实时可视操控）**：通过浏览器标准对齐的 `navigator.modelContext` / `window.FabushiMiniApp` JS SDK 注册实时前端操作；AI 调用时桌面端在画中画（PiP）或主视窗内实时演示，用户可随时点击「接管控制」。
   - **`server_action`（无头 HTTPS 回调）**：当操作不需要渲染前端 UI，或用户桌面端离线时，Fabushi 服务端直接向你的 HTTPS `server_action_url` 发送经 `WebAppData` HMAC-SHA256 签名的结构化请求，毫秒级返回结果。
   - **`hybrid`（智能双模与无缝容灾）**：桌面 WebView 在线且需要视觉联动时走 `web_mcp`，静默查询或客户端离线时自动故障转移至 `server_action`，彻底告别冷启动等待与“未打开页面无法操作”的断点。

> **核心优势：零平台硬编码**
> Fabushi 的通用意图匹配引擎会自动索引你的 `title`、`domain_keywords`、`tools[].intents`、`tools[].examples`、**JSON Schema 中的 `enum` 枚举值**以及 `resources[].inline_preview`。无论你构建的是咖啡点单、机票预订、企业审批还是文化公益应用，用户首轮只需说出自然业务表达（例如 `"帮我点一杯少冰燕麦拿铁"` 或 `"发送金刚经"`），伴生机器人即可在 **Turn 1** 精准调用你的工具。

---

## 2. 第一步：编写声明式能力清单（`/.well-known/fabushi-miniapp.json`）

将你的能力清单托管在小程序主域名的固定路径下：

```text
https://<your-miniapp-domain>/.well-known/fabushi-miniapp.json
```

**托管要求**：
- 必须使用公网可路由的 **HTTPS** 域名（严禁内网 IP、回环地址或重定向至内网，Fabushi 会通过 `SafeHttpPolicy` 强校验防 SSRF）；
- 响应头设置 `Content-Type: application/json; charset=utf-8`，建议配置 `Cache-Control: public, max-age=300` 及适当 CORS 头；
- 单份清单体积上限 `256 KiB`，最多声明 `64` 个工具、`32` 个资源。

### 2.1 清单字段规范总览

| 字段 | 类型 / 合法值 | 必填 | 说明 |
|---|---|---|---|
| `schema_version` | `1`（整型） | 是 | FAMAP 协议版本，当前固定为 `1` |
| `short_name` | `string` | 推荐 | 小程序短标识（与 `publishMiniApp` 的 `short_name` 一致，3–32 字符） |
| `title` | `string` | 是 | 小程序对外展示名称 |
| `description` | `string` | 是 | 一句话概括小程序核心能力与适用场景 |
| `routing_policy` | `"explicit_only"` \| `"domain_assist"` \| `"primary_domain_surface"` | 否 | 路由策略，默认 `"domain_assist"`。若该 Bot 专职服务你的小程序（如品牌点单 Bot、官方服务 Bot），推荐设为 `"primary_domain_surface"` |
| `server_action_url` | `string` (HTTPS URL) | 否 | 可选无头回调根地址；存在 `server_action` 或 `hybrid` 工具时必填 |
| `domain_keywords` | `string[]` | 否 | 高辨识度领域关键词（支持中英文） |
| `prompt_guidance` | `string` | 否 | 给伴生 AI 的简短领域行为指南（严禁包含越权或覆盖系统指令的内容） |
| `state_schema` | JSON Schema | 否 | 可选实时状态摘要的结构描述 |
| `tools` | `MiniAppToolSpec[]` | 是 | 可被 AI 直接调用的工具数组（每项 `name` 须符合 `^[a-zA-Z0-9_-]{1,64}$`） |
| `resources` | `MiniAppResourceSpec[]` | 否 | 可被 AI 读取的只读目录、文档或实时状态资源（`uri` 以 `miniapp://` 开头） |

**单个 `MiniAppToolSpec` 关键字段**：
- `name` / `title` / `description`：工具标识与清晰的功能说明；
- `input_schema`：标准 JSON Schema。**强烈建议为有限集合参数（如商品名称、门店列表、服务类型、经典名称）提供精确的 `enum` 数组**，它既是强参数约束，也是 Turn 1 自动意图匹配的核心信号；
- `output_schema`：可选返回值 Schema；
- `annotations`：
  - `read_only: boolean`（是否纯只读无副作用）；
  - `destructive: boolean`（是否不可逆删除/取消/扣款）；
  - `idempotent: boolean`（重复调用是否安全幂等）；
  - `open_world: boolean`（是否会触发外部世界交互，如支付、发通知、真实下单）；
  - `requires_approval`: `"never"` \| `"confirm_once"` \| `"always"`；
- `execution_surface`: `"web_mcp"` \| `"server_action"` \| `"hybrid"`；
- `ui_mode`: `"silent"` \| `"pip"` \| `"expanded"`；
- `intents` / `examples`：触发意图短语与真实用户自然语言示例；
- `server_action_path`：可选相对路径，覆盖或拼接在顶层 `server_action_url` 后。

### 2.2 完整可复制示例：第三方咖啡点单小程序（`CloudBrew Coffee` / 云萃咖啡）

下面是一份可直接复制改造的 3P 商业小程序 `/.well-known/fabushi-miniapp.json` 示例，涵盖只读查询（`silent` + `hybrid`）、下单支付（`confirm_once` + `pip` + `hybrid`）、取消订单（`destructive` + `always`）以及 UI 导航（`web_mcp`）：

```json
{
  "schema_version": 1,
  "short_name": "cloudbrew",
  "title": "CloudBrew 云萃咖啡",
  "description": "精品咖啡在线点单、门店自提预约与订单进度追踪小程序。",
  "routing_policy": "primary_domain_surface",
  "server_action_url": "https://miniapp.cloudbrew.example.com/api/fabushi/agent-action",
  "domain_keywords": ["咖啡", "点单", "拿铁", "美式", "自提", "coffee", "order", "CloudBrew"],
  "prompt_guidance": "当用户想看菜单、点咖啡、查询或取消订单时，请直接调用对应投影工具执行，严禁在未调用工具的情况下虚构订单号或声称已下单。涉及付款或取消订单前须等待宿主审批确认。",
  "tools": [
    {
      "name": "browse_menu",
      "title": "浏览咖啡菜单",
      "description": "查询当前门店可点饮品、价格与库存状态。",
      "input_schema": {
        "type": "object",
        "properties": {
          "category": {
            "type": "string",
            "enum": ["all", "espresso", "milk_coffee", "cold_brew", "bakery"],
            "description": "饮品分类"
          }
        }
      },
      "annotations": {
        "read_only": true,
        "destructive": false,
        "idempotent": true,
        "open_world": false,
        "requires_approval": "never"
      },
      "execution_surface": "hybrid",
      "ui_mode": "silent",
      "intents": ["查看菜单", "有什么咖啡", "browse menu"],
      "examples": ["今天有什么咖啡可以点？", "看看冷萃系列的价格"]
    },
    {
      "name": "place_order",
      "title": "下单点咖啡",
      "description": "在小程序中选定饮品、冰度、糖度与自提门店并提交订单。",
      "input_schema": {
        "type": "object",
        "required": ["drink"],
        "properties": {
          "drink": {
            "type": "string",
            "enum": ["冰美式", "燕麦拿铁", "生椰拿铁", "冷萃黑咖", "澳白", "Dirty"],
            "description": "饮品名称"
          },
          "ice": {
            "type": "string",
            "enum": ["热", "去冰", "少冰", "正常冰"],
            "default": "少冰",
            "description": "温度与冰量"
          },
          "sugar": {
            "type": "string",
            "enum": ["无糖", "半糖", "标准糖"],
            "default": "无糖",
            "description": "甜度"
          },
          "pickup_store": {
            "type": "string",
            "description": "自提门店名称，留空默认最近常用门店"
          }
        }
      },
      "annotations": {
        "read_only": false,
        "destructive": false,
        "idempotent": false,
        "open_world": true,
        "requires_approval": "confirm_once"
      },
      "execution_surface": "hybrid",
      "ui_mode": "pip",
      "intents": ["点咖啡", "下单", "来一杯", "order coffee"],
      "examples": ["帮我点一杯少冰无糖的燕麦拿铁", "来一杯冰美式自提"]
    },
    {
      "name": "get_order_status",
      "title": "查询订单状态",
      "description": "查询最近一笔或指定订单号的制作进度与取餐码。",
      "input_schema": {
        "type": "object",
        "properties": {
          "order_id": {
            "type": "string",
            "description": "可选订单号，留空查询最近一笔活跃订单"
          }
        }
      },
      "annotations": {
        "read_only": true,
        "destructive": false,
        "idempotent": true,
        "open_world": false,
        "requires_approval": "never"
      },
      "execution_surface": "hybrid",
      "ui_mode": "silent",
      "intents": ["查订单", "咖啡做好了吗", "取餐码"],
      "examples": ["我的燕麦拿铁做好了吗？", "看一下取餐码"]
    },
    {
      "name": "cancel_order",
      "title": "取消订单",
      "description": "取消尚未开始制作的咖啡订单并原路退款（不可逆）。",
      "input_schema": {
        "type": "object",
        "required": ["order_id"],
        "properties": {
          "order_id": { "type": "string", "description": "需要取消的订单号" },
          "reason": { "type": "string", "description": "取消原因" }
        }
      },
      "annotations": {
        "read_only": false,
        "destructive": true,
        "idempotent": true,
        "open_world": true,
        "requires_approval": "always"
      },
      "execution_surface": "server_action",
      "ui_mode": "silent",
      "intents": ["取消订单", "退单", "cancel order"],
      "examples": ["帮我取消订单 CB-20261206-088"]
    },
    {
      "name": "open_store_map",
      "title": "打开附近门店地图",
      "description": "展开小程序并定位到附近可自提门店地图界面。",
      "input_schema": {
        "type": "object",
        "properties": {
          "city": { "type": "string", "description": "可选城市名" }
        }
      },
      "annotations": {
        "read_only": true,
        "destructive": false,
        "idempotent": true,
        "open_world": false,
        "requires_approval": "never"
      },
      "execution_surface": "web_mcp",
      "ui_mode": "expanded",
      "intents": ["附近门店", "门店地图"],
      "examples": ["看看附近有哪些门店"]
    }
  ],
  "resources": [
    {
      "uri": "miniapp://cloudbrew/menu",
      "name": "今日在售菜单",
      "description": "门店全部在售饮品与价格目录",
      "mime_type": "application/json",
      "read_only": true,
      "inline_preview": "在售招牌：冰美式(¥22)、燕麦拿铁(¥28)、生椰拿铁(¥28)、冷萃黑咖(¥26)、澳白(¥26)、Dirty(¥28)"
    },
    {
      "uri": "miniapp://cloudbrew/active-order",
      "name": "当前活跃订单状态",
      "description": "当前用户进行中的点单状态与取餐码",
      "mime_type": "application/json",
      "read_only": true
    }
  ]
}
```

---

## 3. 第二步：接入前端 JS Bridge SDK（`navigator.modelContext` / `window.FabushiMiniApp`）

### 3.1 引入官方桥接脚本

在小程序 HTML `<head>` 中引入 Fabushi 提供的标准 SDK（与 `window.Telegram.WebApp` 100% 兼容，内置 **Bridge v3 幂等单例**，完全向后兼容 v2，在桌面 `WKWebView`、离线 `.fapp` `fabushi-app://` 与浏览器 iframe 环境下绝不互相覆盖）：

```html
<script src="https://<your-fabushi-im-host>/js/telegram-web-app.js"></script>
```

> 你的自托管服务也可直接反向代理 `/js/telegram-web-app.js` 到对应的 Fabushi IM 服务端，使小程序页面直接使用 `<script src="/js/telegram-web-app.js"></script>`。对于离线 `.fapp` 包，桌面宿主会在 `AtDocumentStart` 自动通过 `WKUserScript` 注入 Bridge v3，无需外网脚本请求。

### 3.2 前端 Bridge v3 API 参考

SDK 同时暴露 W3C 对齐的 **`navigator.modelContext`** 与规范品牌别名 **`window.FabushiMiniApp`**（二者共享同一套底层注册表，并内置 7 个通用 DOM 内建工具：`get_state`、`page_inspect`、`page_click`、`page_fill`、`page_upload_file`、`page_press_main_button`、`page_press_secondary_button`）：

| 方法 | 签名 | 说明 |
|---|---|---|
| `registerTool(spec)` | `{ name, title?, description, inputSchema, annotations?, execute: async (args) => result }` | 注册单个运行时 WebMCP 工具；注册后自动节流通知宿主同步能力表 |
| `registerTools(specs)` | `ToolSpec[]` | 批量注册多个工具 |
| `unregisterTool(name)` | `string` | 动态移除不再适用的上下文工具 |
| `provideContext(ctx)` | `{ tools: ToolSpec[], resources?: ResourceSpec[] }` | 声明式替换当前页面上下文工具/资源集（适用于多视图 SPA） |
| `clearContext()` | `()` | 清空当前动态上下文 |
| `registerResource(spec)` | `{ uri, name, description, mimeType?, read: async () => any }` | 注册可供 AI 通过 `webmcp_read_resource` 读取的只读资源 |
| `unregisterResource(uri)` | `string` | 移除已注册资源 |
| `setStateProvider(fn)` | `() => object` | 注册同步/轻量状态摘要提供函数，供 PiP 状态卡与上下文感知读取 |
| `reportStatus(state)` | `object` | 业务状态变化时主动向宿主推送最新状态摘要 |
| `notifyReady()` | `()` | **强烈推荐**：在异步数据/WASM 初始化与所有工具注册完成后调用，立即唤醒宿主 `discover` 消除冷启动等待 |
| `getFiles(args)` | `(args) => WebMcpFileAttachment[]` | 从工具入参（`_fabushi_files` / `files` / `file` / 内联 `file_name`+`file_base64`/`file_text`）提取规范文件附件数组 |
| `toBytes(att)` | `(att) => Uint8Array` | 将单个附件解码为原始字节；若 `inline_content_available === false` 则 fail-closed 抛错，绝不伪造空字节 |
| `toFile(att)` | `(att) => File` | 将单个附件转换为标准 Web `File` 实例（供 `FormData`、`<input type="file">` 或 WASM 读取） |
| `attachFilesToInput(selectorOrEl, files)` | `(string \| HTMLInputElement, Array<att \| File>) => File[]` | 通过 `DataTransfer` 直接填充 `<input type="file">` 并触发真实 `input` + `change` 事件，无需弹出系统 OS File Picker |

### 3.3 完整可复制前端实现示例（`CloudBrew Coffee`）

```html
<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width,initial-scale=1" />
  <title>CloudBrew 云萃咖啡</title>
  <script src="/js/telegram-web-app.js"></script>
</head>
<body>
  <main id="app">正在加载云萃咖啡...</main>

  <script type="module">
    const MENU = [
      { name: '冰美式', priceCny: 22, category: 'espresso', inStock: true },
      { name: '燕麦拿铁', priceCny: 28, category: 'milk_coffee', inStock: true },
      { name: '生椰拿铁', priceCny: 28, category: 'milk_coffee', inStock: true },
      { name: '冷萃黑咖', priceCny: 26, category: 'cold_brew', inStock: true },
      { name: '澳白', priceCny: 26, category: 'milk_coffee', inStock: true },
      { name: 'Dirty', priceCny: 28, category: 'milk_coffee', inStock: true },
    ];

    const appState = {
      activeTab: 'menu',
      selectedStore: '静安嘉里中心店',
      activeOrder: null,
    };

    function getStateSummary() {
      return {
        active_tab: appState.activeTab,
        selected_store: appState.selectedStore,
        has_active_order: Boolean(appState.activeOrder),
        active_order: appState.activeOrder,
      };
    }

    function renderUi() {
      const root = document.getElementById('app');
      root.textContent = appState.activeOrder
        ? `门店：${appState.selectedStore} | 订单 ${appState.activeOrder.order_id}（${appState.activeOrder.drink} · 取餐码 ${appState.activeOrder.pickup_code}）`
        : `门店：${appState.selectedStore} | 在售 ${MENU.length} 款现磨咖啡`;
    }

    function registerAiCapabilities() {
      // 同时兼容 window.FabushiMiniApp.modelContext 与 navigator.modelContext
      const mc = window.FabushiMiniApp?.modelContext || navigator.modelContext;
      if (!mc || typeof mc.registerTool !== 'function') return;

      // 1. 绑定实时状态提供器
      if (typeof mc.setStateProvider === 'function') {
        mc.setStateProvider(getStateSummary);
      }

      // 2. 注册工具（确保参数校验诚实报错，返回结构化 MiniAppRichToolResult）
      mc.registerTool({
        name: 'browse_menu',
        title: '浏览咖啡菜单',
        description: '查询当前门店在售咖啡饮品与价格。',
        inputSchema: {
          type: 'object',
          properties: {
            category: { type: 'string', enum: ['all', 'espresso', 'milk_coffee', 'cold_brew', 'bakery'] },
          },
        },
        annotations: { readOnlyHint: true },
        execute: async ({ category = 'all' } = {}) => {
          const items = category === 'all' ? MENU : MENU.filter(x => x.category === category);
          return {
            ok: true,
            summary: `当前共有 ${items.length} 款在售饮品`,
            data: { store: appState.selectedStore, items },
            state_summary: getStateSummary(),
          };
        },
      });

      mc.registerTool({
        name: 'place_order',
        title: '下单点咖啡',
        description: '选定饮品与定制选项并下单。',
        inputSchema: {
          type: 'object',
          required: ['drink'],
          properties: {
            drink: { type: 'string', enum: MENU.map(m => m.name) },
            ice: { type: 'string', enum: ['热', '去冰', '少冰', '正常冰'] },
            sugar: { type: 'string', enum: ['无糖', '半糖', '标准糖'] },
            pickup_store: { type: 'string' },
          },
        },
        annotations: { readOnlyHint: false, openWorldHint: true },
        execute: async ({ drink, ice = '少冰', sugar = '无糖', pickup_store } = {}) => {
          const clean = String(drink || '').trim();
          const item = MENU.find(m => m.name === clean);
          // 最佳实践：未命中绝不静默假成功，必须诚实返回 ok: false + 可选列表！
          if (!item) {
            return {
              ok: false,
              summary: `未找到饮品 "${clean}"`,
              data: { error: 'drink_not_found', available_drinks: MENU.map(m => m.name) },
              state_summary: getStateSummary(),
            };
          }
          if (pickup_store) appState.selectedStore = String(pickup_store).trim();

          // 实际业务中应携带 window.Telegram?.WebApp?.initData 请求你自己的后端下单接口
          const order = {
            order_id: 'CB-' + Date.now().toString().slice(-6),
            drink: item.name,
            ice,
            sugar,
            price_cny: item.priceCny,
            store: appState.selectedStore,
            pickup_code: 'A' + String(Math.floor(100 + Math.random() * 900)),
            status: 'preparing',
          };
          appState.activeOrder = order;
          appState.activeTab = 'orders';
          renderUi();
          mc.reportStatus?.(getStateSummary());

          return {
            ok: true,
            summary: `已下单 ${order.drink}（${order.ice}/${order.sugar}），取餐码 ${order.pickup_code}，门店：${order.store}`,
            data: order,
            state_summary: getStateSummary(),
            buttons: [
              { text: '查看制作进度', action_type: 'open_miniapp', payload: 'orders' },
            ],
          };
        },
      });

      mc.registerTool({
        name: 'get_order_status',
        title: '查询订单状态',
        description: '读取当前活跃订单的制作进度与取餐码。',
        inputSchema: { type: 'object', properties: { order_id: { type: 'string' } } },
        annotations: { readOnlyHint: true },
        execute: async () => ({
          ok: true,
          summary: appState.activeOrder
            ? `订单 ${appState.activeOrder.order_id} 制作中，取餐码 ${appState.activeOrder.pickup_code}`
            : '当前暂无进行中的订单',
          data: { order: appState.activeOrder },
          state_summary: getStateSummary(),
        }),
      });

      mc.registerTool({
        name: 'open_store_map',
        title: '打开附近门店地图',
        description: '切换界面到门店地图页。',
        inputSchema: { type: 'object', properties: { city: { type: 'string' } } },
        annotations: { readOnlyHint: true },
        execute: async ({ city } = {}) => {
          appState.activeTab = 'store_map';
          renderUi();
          mc.reportStatus?.(getStateSummary());
          return {
            ok: true,
            summary: `已打开${city ? city : '附近'}门店地图`,
            data: { active_tab: 'store_map', city: city || null },
            state_summary: getStateSummary(),
          };
        },
      });

      // 3. 注册只读资源（供 webmcp_read_resource 调用）
      if (typeof mc.registerResource === 'function') {
        mc.registerResource({
          uri: 'miniapp://cloudbrew/menu',
          name: '今日在售菜单',
          description: '门店全部在售饮品与价格目录',
          mimeType: 'application/json',
          read: async () => ({ store: appState.selectedStore, items: MENU }),
        });
        mc.registerResource({
          uri: 'miniapp://cloudbrew/active-order',
          name: '当前活跃订单状态',
          description: '当前用户的进行中订单',
          mimeType: 'application/json',
          read: async () => ({ order: appState.activeOrder }),
        });
      }

      // 4. 通知宿主初始化与工具注册完毕（消除冷启动 discover 竞态）
      mc.notifyReady?.();
    }

    // 启动小程序并完成桥接注册
    window.Telegram?.WebApp?.ready?.();
    renderUi();
    registerAiCapabilities();
  </script>
</body>
</html>
```

### 3.4 前端工具编写四大工程最佳实践

1. **绝不静默假成功**：若参数校验失败或业务条件不满足，必须返回 `{ ok: false, summary: "...", data: { error, available_... } }`，让 AI 能够自我纠错或诚实告知用户；
2. **所有状态写入尽量幂等**：例如设置地区/门店/选项时使用 `set_selection(value)` 而非 `toggle(value)`，防止 AI 重试时把已选状态反选取消；
3. **异步启动务必调用 `notifyReady()`**：若你的页面需要异步加载 WASM、拉取初始配置或挂载 React/Vue 应用，请先完成工具注册再调用 `navigator.modelContext.notifyReady()`；
4. **返回结构化 `MiniAppRichToolResult`**：统一返回 `{ ok, summary, data, state_summary, buttons? }`，其中 `summary` 简明陈述事实，`data` 保留结构化字段，供聊天回复与状态缓存双向复用。

### 3.5 WebMCP 原生文件发送（Direct File Sending，无需 OS File Picker）

沙箱化的 WebView 与 iframe 无法直接访问 `file://`，且调用 `<input type="file">.click()` 会被系统文件选择器阻塞。Fabushi **Bridge v3 + Layer 1 文件解析引擎**提供统一的宿主安全文件投递通道，支持任意在线小程序、离线 `.fapp` 与无头 `server_action` 直接接收本机文件或内联生成文件：

#### 1. 宿主解析线协议（`arguments._fabushi_files`）

当 LLM 调用任意投影工具或 `webmcp_call_tool` 并传入以下任一形式的参数时，Fabushi 宿主会在**进入审批门禁之前**完成安全校验、剥离原始本机路径（`file_path` / `files[].path` 绝不泄露给前端或远端服务器），并注入标准化的 `arguments._fabushi_files` 数组：

- **宿主本机文件**：传入 `file_path`（单文件）或 `files: [{ path }]`（最多 8 个文件）；
- **内联构造文件（不落盘）**：直接传入 `file_name` + `file_text`（UTF-8 文本）或 `file_name` + `file_base64`（可选 `file_mime_type`）。

每个 `WebMcpFileAttachment` 条目的规范结构如下：

```json
{
  "file_name": "经文.txt",
  "mime_type": "text/plain; charset=utf-8",
  "size_bytes": 4096,
  "sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
  "encoding": "base64",
  "content_base64": "5Y2X5peg6Zi/5byl6ZmA5L2b...",
  "text_preview": "南无阿弥陀佛...",
  "inline_content_available": true
}
```

#### 2. 分级体积限制与安全策略（Fail-Closed）

| 约束维度 | 规范上限 / 行为 |
|---|---|
| 单次调用文件数 | 最多 **8 个**（`MAX_UPLOAD_FILES_PER_CALL = 8`） |
| 单文件体积上限 | 最大 **25 MiB**（`MAX_UPLOAD_FILE_BYTES = 25 MiB`） |
| 内联 `content_base64` 上限 | 本地桌面 WebView **4 MiB**；远端 WebSocket / HTTP `server_action` **1 MiB**（无头后端推荐将 JSON body 上限设为 4 MiB） |
| `text_preview` 上限 | 仅针对 UTF-8 文本类文件截取前 **64 KiB**；二进制文件（`.pdf`/`.zip`/`.png`/`.mp3` 等）固定为 `null` |
| 超内联阈值大文件（`inline_cap < size <= 25 MiB`） | 自动降级为 `encoding: "metadata_only"` + `inline_content_available: false`（保留真实 `size_bytes`、`sha256` 与可选文本预览）；需要真实字节的 DOM 上传工具（如 `page_upload_file`、`toFile()`）会诚实报错，绝不伪造空文件或截断文件 |
| 路径与机密文件强拦截 | 复用 `TirPolicy` 与 `browser_policy`：拦截路径穿越（`../`）、任意级符号链接、非普通文件（目录/FIFO/设备）、UNC/Device/AutoFS 路径；**即使桌面端开启 `allow_external_paths: true`，也无条件拒绝 `.env*`、`.ssh/`、`id_rsa`、`id_ed25519`、`*.pem`、`*.key`、`.aws/`、`.gnupg/`、`.kube/`、`.fabushi/vault*`、`Keychains/` 等机密路径** |
| 第三方小程序风险提级 | 非一方认证小程序接收宿主 `file_path` 时，有效风险自动提升至 `>= High` 并强制触发**绑定文件 `sha256` 的值绑定审批（`ConfirmOnce`）**；修改文件内容或更换路径均无法复用旧批准 |

#### 3. 两种接入方式：通用 DOM 内建工具 `page_upload_file` vs 业务工具 SDK

- **零改造成本（通用 DOM 页面）**：任何含 `<input type="file">` 的页面无需编写任何 JS，AI 可直接调用第 7 个内建工具 `page_upload_file`（参数 `{ selector?, file_path?, file_name?, file_text?, file_base64?, mime_type?, files? }`），Bridge v3 自动通过 `DataTransfer` 赋值 `input.files` 并派发 `input` + `change` 事件。
- **业务工具原生集成（Bridge v3 或 `@fabushi/app-sdk`）**：

```typescript
import {
  attachmentToFile,
  attachFilesToInput,
  extractWebMcpFiles,
  type WebMcpFileAttachment,
} from '@fabushi/app-sdk';

// 在你的 WebMCP 工具 execute(args) 中：
async function handleUploadTool(args: Record<string, unknown>) {
  // 方式 A：浏览器内直接调用 window.FabushiMiniApp.getFiles(args) / toFile(att) / attachFilesToInput(...)
  // 方式 B：使用 @fabushi/app-sdk 的类型安全工具函数
  const attachments: WebMcpFileAttachment[] = extractWebMcpFiles(args);
  if (attachments.length === 0) {
    return { ok: false, summary: '未收到有效文件附件' };
  }
  const first = attachments[0]!;
  if (first.inline_content_available) {
    const webFile = attachmentToFile(first); // 标准 Web File 实例
    attachFilesToInput('#file-picker', [webFile]);
  }
  return {
    ok: true,
    summary: `已接收文件 ${first.file_name}（${first.size_bytes} B）`,
    data: { file_name: first.file_name, size_bytes: first.size_bytes, sha256: first.sha256 },
  };
}
```

### 3.6 离线可安装 `.fapp` 小程序的 WebMCP 控制与自动镜像

Fabushi 支持将小程序打包为自包含 Ed25519 签名的 **`.fapp` 离线应用包**（`fabushi.app/v1` + `fabushi.host.v1`），并让 AI 代理像操控在线小程序一样无缝操控本地离线 `.fapp`：

1. **宿主权威原点 `fabushi-app://<app_id>` 与 `[BROWSER_HOST_FACTS]`**：
   - 离线 `.fapp` 在受严格 CSP 保护的自定义协议源 `fabushi-app://<app_id>/ui/web/index.html` 中运行（由 `split_flagship_web_entry` 或构建脚本将脚本抽离至 `/ui/web/app.js`，零 `'unsafe-inline'`）；
   - 桌面宿主从已验签安装的 `.fapp` 元数据中权威注入 `expected_fapp_app_id` 与 `observed_origin = "fabushi-app://<app_id>"`（绝不轻信页面 JS 自报或 WebKit 不透明 `"null"` 原点），Layer 1 校验通过后在 `[BROWSER_HOST_FACTS]` 中输出 `origin_verified: true` 且零误报 `blocked_reasons`，同时严格拦截伪造的跨应用 `fabushi-app://com.evil.other` 原点。
2. **自动离线拉起与无缝容灾**：
   - 当 AI 调用尚未打开的离线专用 `.fapp`、或用户当前离线/未登录、或双模应用在线 `/launch` 失败时，桌面端自动调用本地 `launch_installed_fapp_offline()` 启动已安装的 `.fapp` 沙箱，等待页面就绪事件（`__gpui_webmcp_page_ready`）后再安全排空待执行 WebMCP 指令队列，彻底消除冷启动竞态与在线依赖。
   - 主助手对话自动发现已安装的独立第三方 `.fapp` 与已打开的多标签离线窗口，支持按 `app_id`（如 `com.fabushi.global-dharma`）、`slug` 或 `short_name` 解析路由。
3. **`@fabushi/app-sdk` 自动 WebMCP 镜像（第三方 `.fapp` 零样板代码）**：
   - 使用 `@fabushi/app-sdk` 的 `FabushiHostClient` 时，调用 `client.ai.registerTools(tools, executor)`、`client.ai.unregisterTools(names)` 与 `client.ai.emitState(state)` 会**自动同步镜像**到宿主注入的 `window.FabushiMiniApp` / `navigator.modelContext`（自动绑定 `execute`、`setStateProvider`、`reportStatus` 并在注册后触发 `notifyReady()`），任何第三方离线 `.fapp` 无需手写两套注册代码即可立即获得完整 WebMCP 与文件发送能力：

```typescript
import { FabushiHostClient, extractWebMcpFiles } from '@fabushi/app-sdk';

const client = new FabushiHostClient({ appId: 'com.example.offline-notes' });

await client.ai.registerTools(
  [
    {
      name: 'import_markdown',
      description: '将本机或内联 Markdown 文件导入离线笔记库',
      inputSchema: {
        type: 'object',
        properties: {
          file_path: { type: 'string', description: '本机 .md 文件路径' },
          file_name: { type: 'string' },
          file_text: { type: 'string' },
        },
      },
      outputSchema: { type: 'object' },
      riskLevel: 'low',
      requiresApproval: false,
    },
  ],
  async (_toolName, args) => {
    const [file] = extractWebMcpFiles(args);
    if (!file) return { ok: false, summary: '缺少待导入文件' };
    await client.storage.local.set({ [`note:${file.file_name}`]: file.text_preview ?? '' });
    await client.ai.emitState({ lastImported: file.file_name });
    return { ok: true, summary: `已离线导入 ${file.file_name}` };
  },
);
```

---

## 4. 第三步：实现无头后端 `server_action`（适用于 `server_action` / `hybrid` 工具）

当工具声明为 `server_action` 或 `hybrid` 时，Fabushi 服务端会向 `server_action_url`（或 `server_action_url` + `server_action_path`）发起 HTTPS `POST` 请求。

### 4.1 请求与响应信封

**请求（Fabushi Server → 你的小程序后端）**：
```http
POST /api/fabushi/agent-action HTTP/1.1
Host: miniapp.cloudbrew.example.com
Content-Type: application/json
X-Fabushi-Init-Data: auth_date=1796550000&query_id=AAH...&user=%7B%22id%22%3A10042...%7D&hash=<64-hex>

{
  "tool": "place_order",
  "arguments": {
    "drink": "燕麦拿铁",
    "ice": "少冰",
    "sugar": "无糖"
  },
  "bot_username": "cloudbrew_bot",
  "short_name": "cloudbrew",
  "user_id": 10042,
  "init_data": "auth_date=1796550000&query_id=AAH...&user=%7B%22id%22%3A10042...%7D&hash=<64-hex>"
}
```

**响应（你的小程序后端 → Fabushi Server，`200 OK`）**：
```json
{
  "ok": true,
  "summary": "已下单 燕麦拿铁（少冰/无糖），取餐码 A428，门店：静安嘉里中心店",
  "data": {
    "order_id": "CB-889201",
    "pickup_code": "A428",
    "status": "preparing"
  },
  "state_summary": {
    "selected_store": "静安嘉里中心店",
    "has_active_order": true,
    "active_order_id": "CB-889201"
  },
  "buttons": [
    { "text": "打开订单详情", "action_type": "open_miniapp", "payload": "orders/CB-889201" }
  ],
  "media_urls": []
}
```

### 4.2 强制加密验签：`WebAppData` HMAC-SHA256 验证（Node.js 示例）

**严禁直接信任请求体里的 `user_id`！** 你的后端必须用创建 Bot 时获得的 `BOT_TOKEN` 对 `init_data` 执行标准 `WebAppData` HMAC-SHA256 常量时间验签，并检查 `auth_date` 防重放（推荐允许窗口 `<= 300` 秒）：

```javascript
import crypto from 'node:crypto';
import express from 'express';

const BOT_TOKEN = process.env.FABUSHI_BOT_TOKEN; // 形如 "123456:ABC-DEF..."

function verifyWebAppInitData(initDataRaw, botToken, maxAgeSecs = 300) {
  if (!botToken || !initDataRaw) throw new Error('missing_auth');

  const params = new URLSearchParams(initDataRaw.replace(/^\?/, ''));
  const providedHash = (params.get('hash') || '').toLowerCase();
  if (!/^[0-9a-f]{64}$/.test(providedHash)) throw new Error('invalid_hash_format');
  params.delete('hash');

  // 1. 按 key 字典序拼接 data_check_string
  const entries = [...params.entries()].sort(([a], [b]) => a.localeCompare(b));
  const dataCheckString = entries.map(([k, v]) => `${k}=${v}`).join('\n');

  // 2. secret_key = HMAC_SHA256("WebAppData", bot_token)
  const secretKey = crypto.createHmac('sha256', 'WebAppData').update(botToken).digest();
  const expectedHex = crypto.createHmac('sha256', secretKey).update(dataCheckString).digest('hex');

  // 3. 常量时间比对，防御时序侧信道攻击
  const a = Buffer.from(providedHash, 'hex');
  const b = Buffer.from(expectedHex, 'hex');
  if (a.length !== b.length || !crypto.timingSafeEqual(a, b)) {
    throw new Error('hmac_mismatch');
  }

  // 4. 防重放时间窗检查
  const authDate = Number(params.get('auth_date') || '0');
  const nowSecs = Math.floor(Date.now() / 1000);
  if (!Number.isFinite(authDate) || Math.abs(nowSecs - authDate) > maxAgeSecs) {
    throw new Error('init_data_expired');
  }

  const user = params.get('user') ? JSON.parse(params.get('user')) : null;
  return { user, authDate, params };
}

const app = express();
app.use(express.json({ limit: '256kb' }));

app.post('/api/fabushi/agent-action', async (req, res) => {
  try {
    const initData = req.headers['x-fabushi-init-data'] || req.body?.init_data;
    const { user } = verifyWebAppInitData(String(initData || ''), BOT_TOKEN);
    const { tool, arguments: args = {} } = req.body || {};

    if (tool === 'browse_menu') {
      return res.json({
        ok: true,
        summary: '已查询今日咖啡菜单（共 6 款饮品）',
        data: { user_id: user?.id, items: ['冰美式', '燕麦拿铁', '生椰拿铁', '冷萃黑咖', '澳白', 'Dirty'] },
      });
    }
    if (tool === 'place_order') {
      // 此处写入真实业务数据库并返回订单结果
      return res.json({
        ok: true,
        summary: `已为用户 ${user?.id} 下单 ${args.drink}（${args.ice || '少冰'}/${args.sugar || '无糖'}）`,
        data: { order_id: 'CB-889201', pickup_code: 'A428', drink: args.drink },
        state_summary: { has_active_order: true, active_order_id: 'CB-889201' },
      });
    }
    return res.status(400).json({ ok: false, summary: `不支持的工具: ${tool}`, data: { error: 'unknown_tool' } });
  } catch (err) {
    return res.status(401).json({ ok: false, summary: '鉴权失败', data: { error: err.message } });
  }
});
```

---

## 5. 第四步：注册 Bot、发布小程序与刷新能力清单

### 5.1 创建伴生 Bot

```bash
curl -sS -X POST "https://<fabushi-server>/api/v1/bots" \
  -H "Authorization: Bearer <USER_JWT>" \
  -H "Content-Type: application/json" \
  -d '{
    "display_name": "CloudBrew 咖啡助手",
    "username": "cloudbrew_bot",
    "description": "云萃咖啡官方 AI 点单与自提助手",
    "ai_persona": "你是云萃咖啡官方 AI 助手，擅长根据用户口味推荐饮品并通过绑定小程序直接完成查询、下单与进度追踪。"
  }'
```

记下返回的 `bot_token`（格式 `<bot_id>:<secret>`）。

### 5.2 发布小程序并绑定声明式能力清单（`publishMiniApp`）

你可以在 `publishMiniApp` 中直接传入 `manifest_url`（推荐，便于后续独立发版），也可以同时传入内联 `capability_manifest` 立即生效：

```bash
curl -sS -X POST "https://<fabushi-server>/bot${BOT_TOKEN}/publishMiniApp" \
  -H "Content-Type: application/json" \
  -d '{
    "short_name": "cloudbrew",
    "title": "CloudBrew 云萃咖啡",
    "description": "精品咖啡在线点单与门店自提",
    "category": "lifestyle",
    "icon_emoji": "☕",
    "web_url": "https://miniapp.cloudbrew.example.com/",
    "is_main_app": true,
    "is_attach_enabled": true,
    "manifest_url": "https://miniapp.cloudbrew.example.com/.well-known/fabushi-miniapp.json"
  }'
```

同时配置聊天输入框左侧的小程序菜单按钮：

```bash
curl -sS -X POST "https://<fabushi-server>/bot${BOT_TOKEN}/setChatMenuButton" \
  -H "Content-Type: application/json" \
  -d '{
    "menu_button": {
      "type": "web_app",
      "text": "点咖啡",
      "web_app": { "url": "https://miniapp.cloudbrew.example.com/" }
    }
  }'
```

### 5.3 通过规范 API 增量更新与主动刷新清单

当你的小程序上线了新工具或更新了菜单 `enum` 时，可调用规范 `/api/v1/fabushi/miniapps/*` 接口刷新服务端缓存：

```bash
# 方式 A：令 Fabushi 服务端经 SafeHttpPolicy 重新抓取 /.well-known/fabushi-miniapp.json
curl -sS -X POST "https://<fabushi-server>/api/v1/fabushi/miniapps/cloudbrew_bot/cloudbrew/manifest/refresh" \
  -H "Authorization: Bearer <USER_JWT>"

# 方式 B：直接 PUT 内联更新 capability_manifest 或变更 manifest_url
curl -sS -X PUT "https://<fabushi-server>/api/v1/fabushi/miniapps/cloudbrew_bot/cloudbrew/manifest" \
  -H "Authorization: Bearer <USER_JWT>" \
  -H "Content-Type: application/json" \
  -d '{
    "manifest_url": "https://miniapp.cloudbrew.example.com/.well-known/fabushi-miniapp.json",
    "refresh_from_origin": true
  }'

# 查看当前合并后的完整工具/资源能力快照（诊断用）
curl -sS "https://<fabushi-server>/api/v1/fabushi/miniapps/cloudbrew_bot/cloudbrew/capabilities" \
  -H "Authorization: Bearer <USER_JWT>"
```

---

## 6. 安全边界与宿主治理约束（第三方开发者必读）

为了保障终端用户安全，Fabushi 对所有第三方小程序强制执行以下**不可绕过**的宿主安全策略：

1. **严格公网 HTTPS 与防 SSRF**：`manifest_url` 与 `server_action_url` 必须指向公网可路由地址；解析至环回（`127.0.0.0/8`、`::1`）、RFC 1918 私网、云元数据（`169.254.169.254`）或 302 跳转至内网的请求将被 `SafeHttpPolicy` 直接拦截（`fabushi-app://` 仅限已验签安装的本地 `.fapp` 运行时原点，严禁作为远程清单抓取地址）。
2. **原点锁定（Origin-Locked Bridge & Channel-B 验证）**：iframe 宿主中继严格校验 `ev.origin === registeredOrigin`，禁止跨源伪造；离线 `.fapp` 由宿主权威注入 `fabushi-app://<app_id>` 并核对 `expected_fapp_app_id`；每次执行结果均由宿主注入独立系统级 `[BROWSER_HOST_FACTS]` 核对真实原点，页面不可跳转至无关域名或伪造其他 `.fapp` ID 冒充原小程序。
3. **分层风险、文件安全与值绑定审批**：
   - 只读工具（`annotations.read_only: true` 且 `requires_approval: "never"`）可无缝静默执行；
   - 第三方非只读操作在 `Prompt` 模式下默认触发用户确认；标记 `destructive: true` 或 `requires_approval: "always"` 的高危工具（支付、退款、删数据）**每次均须显式值绑定确认（绑定 `args_sha256`）**，且单次批准不可被复用到不同参数；
   - 第三方小程序接收宿主 `file_path` 时强制先过 `TirPolicy` + 机密文件黑名单（拒绝 `.env*`、`.ssh/`、`*.pem`/`*.key`、`.fabushi/vault*`、符号链接等），剥离本机路径并提级为绑定文件 `sha256` 的值绑定审批。
4. **不可信数据随机 Nonce 围栏与入参清洗**：
   - 所有 3P 清单描述、资源内容、工具输出与实时状态在送回模型前均会被施加 **128-bit 随机 nonce 围栏**，防止间接提示词注入操控用户本地工具或窃取隐私；
   - 宿主会自动递归剥离 LLM 入参中的特权字段（如 `allowedRoots`、`approveNode`、`walletBalance`、`costCredits`、`userControlled`），请勿在业务工具 Schema 中使用这些保留字段名。

---

## 7. 本地调试、验证与上线前检查清单

### 7.1 浏览器控制台快速自测（Bridge v3）

在桌面端打开在线小程序或离线 `.fapp` 窗口后，可在 DevTools Console 直接调用底层桥接验证注册结果、文件辅助 API 与执行返回值：

```javascript
// 1. 确认 Bridge 版本（Bridge v3 >= 3，向下兼容 v2）
console.log('Bridge Version:', window.__FABUSHI_WEBMCP_BRIDGE_V__);

// 2. 模拟宿主执行 discover（应立即返回业务工具与资源，以及 7 个内建 DOM 工具含 page_upload_file）
window.__GPUI_WEBMCP__.invoke('dev_discover_1', 'discover', '', {});

// 3. 模拟宿主调用业务工具
window.__GPUI_WEBMCP__.invoke('dev_call_1', 'call_tool', 'place_order', {
  drink: '燕麦拿铁',
  ice: '少冰',
  sugar: '无糖',
});

// 4. 模拟宿主调用 page_upload_file 或向业务工具注入 _fabushi_files
window.__GPUI_WEBMCP__.invoke('dev_upload_1', 'call_tool', 'page_upload_file', {
  selector: '#file-picker',
  _fabushi_files: [{
    file_name: 'demo.txt',
    mime_type: 'text/plain; charset=utf-8',
    size_bytes: 5,
    sha256: '2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824',
    encoding: 'base64',
    content_base64: 'aGVsbG8=',
    text_preview: 'hello',
    inline_content_available: true,
  }],
});

// 5. 模拟宿主读取已注册资源
window.__GPUI_WEBMCP__.invoke('dev_res_1', 'read_resource', 'miniapp://cloudbrew/menu', {});
```

### 7.2 静态清单与 `server_action` 命令行验证

```bash
# 校验 /.well-known/fabushi-miniapp.json 可达性、JSON 合法性与 schema_version == 1
curl -fsS "https://miniapp.cloudbrew.example.com/.well-known/fabushi-miniapp.json" \
  | jq '{schema_version, short_name, routing_policy, tools: (.tools | map(.name)), resources: (.resources | map(.uri))}'
```

### 7.3 上线前验收清单（Pre-Publish Checklist）

- [ ] `GET /.well-known/fabushi-miniapp.json` 返回 `200 OK`，`schema_version === 1`，所有有限集合参数已填写精确 `enum`。
- [ ] 前端正确加载 `/js/telegram-web-app.js`（或离线 `.fapp` 通过 `@fabushi/app-sdk` 自动镜像）并在初始化后调用 `navigator.modelContext.notifyReady()`。
- [ ] 接收文件的工具同时兼容 `_fabushi_files` 与内联 `file_name`+`file_text`/`file_base64`，且对大文件 `metadata_only` 与非法 Base64 诚实报错。
- [ ] 所有工具在参数无效时诚实返回 `{ ok: false, summary, data }`，无静默假成功、无 toggle 反选陷阱。
- [ ] 所有 `server_action` / `hybrid` 后端接口已实现常量时间 `WebAppData` HMAC-SHA256 验签与 `auth_date` 防重放检查。
- [ ] **Turn 1 实测**：在从未手动打开小程序的冷会话中直接发送自然语言业务指令（不提及“小程序”三字），验证 Bot 在首轮即直接调用 `miniapp__<short>__<tool>` 并返回真实执行结果。
- [ ] **审批与接管实测**：验证 `confirm_once`/`always` 写操作与 3P 宿主文件传输弹出值绑定审批卡；验证桌面端 PiP 实时联动期间可点击「接管控制」并「完成接管恢复 AI」。
- [ ] **离线容灾实测**：关闭桌面 WebView 后验证 `hybrid` 工具无缝降级至 `server_action`，断网状态下验证已安装 `.fapp` 自动以 `fabushi-app://<app_id>` 离线启动并完成 WebMCP 调用。

---

## 8. 仓库一方旗舰参考实现：`全球法布施`（`@fabushi_bot/fabushi` / `com.fabushi.global-dharma`）

本仓库内置的旗舰小程序 **「全球法布施」** 是 FAMAP v1、WebMCP 文件发送与离线 `.fapp` 双模运行的完整端到端参考样板，开发者可直接对照阅读以下源码文件：

| 参考模块 | 仓库源码路径 | 学习要点 |
|---|---|---|
| **动态声明式清单（零漂移）** | `crates/fabushi_miniapp/src/manifest.rs`<br>`crates/fabushi_miniapp/src/sutras.rs` | 直接从 `sutras::all_sutras()`（8 部权威经典：`金刚经`、`心经`、`法华经`、`华严经`、`楞严经`、`圆觉经`、`维摩诘经`、`地藏经`）与 `all_dharma_packages()`（12 个法宝包）动态生成 JSON Schema `enum`、文件发送参数（`file_path` / `file_name` / `file_text` / `file_base64` / `file_mime_type`）、`domain_keywords` 与 `miniapp://fabushi/*` 资源预览，以单元测试强制零漂移。 |
| **Well-Known 清单 & 无头 `server_action`** | `crates/fabushi_miniapp/src/web_server.rs` | 暴露 `GET /.well-known/fabushi-miniapp.json` 与 `POST /api/v1/fabushi-miniapp/agent-action`（4 MiB body 上限）；复用 `verify_telegram_init_data`（常量时间 `WebAppData` HMAC-SHA256）驱动 `hybrid` 工具及无头文件法布施（`_fabushi_files` + 内联文件 + 后台循环）直连真实 SQLite 存储并发送 Bot API DM 回执。 |
| **WASM 前端 Bridge v3 & 离线 `.fapp` 集成** | `crates/fabushi_miniapp_wasm/host_shell.html`<br>`crates/fabushi_miniapp/assets/hosted_bundle.html`<br>`crates/fabushi_miniapp_wasm/src/bridge_v1.rs`<br>`crates/fabushi_miniapp/fapp/manifest.json` | 在线与离线 `.fapp`（`split_flagship_web_entry` 零 `'unsafe-inline'` CSP）字节一致：演示异步 WASM 实例化、文件直发（`_fabushi_files` + 内联文本/Base64/元数据，二进制文件免预览、文本 <= 64 KiB 预览）、`dedicate_merit`/`fabushi_send_dharma` 双入口与 `host.aiToolInvoke` 兼容。 |
| **TypeScript SDK（`@fabushi/app-sdk`）** | `sdk/typescript/src/bridge.ts`<br>`sdk/typescript/src/index.ts` | 提供 `WebMcpFileAttachment`、`attachmentToFile`、`extractWebMcpFiles`、`attachFilesToInput` 以及 `FabushiHostClient.ai` 自动镜像至 `window.FabushiMiniApp` / `navigator.modelContext`。 |
| **自动化发布脚本** | `crates/fabushi_miniapp/src/bin/publish_fabushi_miniapp.rs` | 演示如何通过 `POST /api/v1/bots`、`POST /bot{token}/publishMiniApp`（同时携带 `capability_manifest` 与 `manifest_url`）及 `setChatMenuButton` 一键完成小程序与 AI 能力的上线配置。 |
| **平台 Layer 1 协议内核** | `crates/fabushi_harness/src/miniapp/{manifest,file_attachment,file_lease,projection,policy,sdk_js}.rs` | 可直接查阅 Fabushi 宿主侧的清单净化规则、宿主文件安全解析器、零拷贝文件句柄租约、零硬编码意图匹配算法、`fabushi-app://` 原点校验策略与 Bridge v3 权威 JS 源码。 |

---

## 9. 小程序统一登录认证与双轨支付集成指南（Auth & Dual-Rail Payments）

> 完整架构设计与安全不变量见权威规范 [`PRD/2026-12-07-fabushi-miniapp-auth-and-payments.md`](../PRD/2026-12-07-fabushi-miniapp-auth-and-payments.md)。

Fabushi 为 `.fapp` 离线小程序与在线托管小程序提供统一的 **隐私隔离身份登录（`openid` / `unionid` + ES256 JWKS `id_token` + `code2session` + PKCE S256）** 与 **防篡改双轨支付（Fabushi Stars `XTR` + Alipay RSA2 / WeChat Pay v3 / Stripe 法币结账）**。

> **核心安全红线**：Fabushi 宿主**严禁**向第三方小程序注入宿主 IM Bearer Token（`window.__TG_AUTH_TOKEN__` 已对第三方 WebApp 彻底移除）；前端与 LLM 也**永远不能决定支付金额**——所有金额必须由你的后端预下单后通过平台签名 `pay_token` 绑定，并由宿主原生收银台展示服务端权威摘要与单次值绑定确认（`ApproveOnce`）。

### 9.1 在 `manifest.json`（`fabushi.app/v1`）声明身份与支付能力

按最小权限原则在清单中声明所需的身份细粒度能力与支付能力（新增 `identity.email`、`identity.phone` 或 `payments` 属于高危能力，升级时将自动触发 Permission Diff Gate 并要求用户显式授权）：

```json
{
  "schema": "fabushi.app/v1",
  "id": "com.cloudbrew.coffee",
  "slug": "cloudbrew",
  "name": "CloudBrew 云萃咖啡",
  "version": "2.0.0",
  "capabilities": {
    "required": ["identity.read", "payments", "theme.read"],
    "optional": ["identity.profile", "identity.email", "identity.phone"]
  },
  "network": {
    "allowHosts": ["api.cloudbrew.example.com"]
  }
}
```

### 9.2 TypeScript SDK（`@fabushi/app-sdk`）完整接入示例

#### 1. 登录认证、PKCE 换票与细粒度 Scope 申请

```typescript
import {
  BRIDGE_ERROR_CODES,
  FabushiBridgeError,
  FabushiHostClient,
} from '@fabushi/app-sdk';

const client = new FabushiHostClient({ appId: 'com.cloudbrew.coffee' });

// 监听用户在系统设置中变更或撤销授权范围
client.on('host.authScopeChanged', (payload) => {
  console.log('Updated scopes:', payload.grantedScopes, 'revoked:', payload.revokedScopes);
});

async function signInWithFabushi() {
  // 方式 A：零摩擦获取当前会话 initData 与 ES256 id_token（可离线通过 JWKS 公钥验签）
  const init = await client.auth.getInitData();
  console.log('App-isolated openId:', init.openId, 'unionId:', init.unionId);

  // 方式 B：高安全服务端会话 —— 生成 PKCE S256 并向宿主申请一次性 code
  const verifier = crypto.randomUUID() + crypto.randomUUID();
  const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(verifier));
  const codeChallenge = btoa(String.fromCharCode(...new Uint8Array(digest)))
    .replace(/\+/g, '-')
    .replace(/\//g, '_')
    .replace(/=+$/, '');

  const { code, state } = await client.auth.login({
    codeChallenge,
    codeChallengeMethod: 'S256',
    state: 'csrf_nonce_01',
  });

  // 将一次性 code + verifier 交给商户后端调用 /api/v1/fabushi/apps/auth/code2session
  const sessionResp = await client.net.fetch({
    url: 'https://api.cloudbrew.example.com/auth/fabushi-session',
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ code, codeVerifier: verifier, state }),
  });
  return JSON.parse(sessionResp.body);
}

async function requestReceiptEmailScope() {
  const current = await client.auth.getScopes();
  if (current.grantedScopes.includes('email')) return current;
  try {
    return await client.auth.requestScope(
      ['profile', 'email'],
      '用于自动发送电子发票与门店取餐提醒',
    );
  } catch (err) {
    if (err instanceof FabushiBridgeError && err.isScopeDenied()) {
      await client.ui.toast('已跳过邮箱授权，可在设置中随时开启', 'info');
      return current;
    }
    throw err;
  }
}
```

#### 2. 发起双轨防篡改支付、订阅与订单状态核验

```typescript
import {
  FabushiBridgeError,
  FabushiHostClient,
  installTelegramWebAppShim,
} from '@fabushi/app-sdk';

const client = new FabushiHostClient({ appId: 'com.cloudbrew.coffee' });

// 监听异步法币支付结果或原生收银台关闭事件
client.on('host.invoiceClosed', (evt) => {
  console.log('Invoice closed:', evt.orderId, evt.status, evt.rail);
});

async function checkoutSku(skuId: string, preferredRail?: 'stars' | 'alipay' | 'wechat' | 'stripe') {
  // 1. 仅向商户后端提交业务 SKU，由商户后端权威计价并向 Fabushi 申请签名 pay_token
  const preOrderResp = await client.net.fetch({
    url: 'https://api.cloudbrew.example.com/orders/create',
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ skuId }),
  });
  const { orderId, payToken } = JSON.parse(preOrderResp.body) as {
    orderId: string;
    payToken: string;
  };

  // 2. 拉起宿主原生收银台（SDK 与宿主严格白名单校验，仅传递 payToken 与可选 preferredRail）
  try {
    const result = await client.payments.requestPayment({ payToken, preferredRail });
    if (result.status === 'paid') {
      await client.ui.toast(`支付成功，回执 ${result.receiptId ?? ''}`, 'success');
    }
    // 3. 按需查询权威服务端订单状态（含允许支付轨与退款进度）
    return await client.payments.getOrderStatus(orderId);
  } catch (err) {
    if (err instanceof FabushiBridgeError) {
      if (err.isPaymentCancelled()) {
        await client.ui.toast('已取消支付', 'info');
        return null;
      }
      if (err.isComplianceBlocked()) {
        // 例如 iOS/Android 端数字商品尝试走法币轨（-32014），自动提示改用 Fabushi Stars
        await client.ui.toast('移动端数字商品请使用 Fabushi Stars 完成支付', 'warning');
        return null;
      }
      if (err.isPaymentFailed()) {
        await client.ui.toast(`支付失败：${err.message}`, 'error');
        return null;
      }
    }
    throw err;
  }
}

// 周期订阅同理使用 signed payToken
async function subscribePro(payToken: string) {
  return client.payments.requestSubscription({ payToken, preferredRail: 'stars' });
}

// 向后兼容现有 Telegram Mini App：Telegram.WebApp.openInvoice 自动转发至 payments.requestPayment
const tg = installTelegramWebAppShim(client);
tg.onEvent('invoiceClosed', (ev) => console.log('TG shim invoiceClosed:', ev));
tg.openInvoice('https://pay.fabushi.app/checkout?pay_token=<SIGNED_PAY_TOKEN>&rail=stars', (status) => {
  console.log('openInvoice callback status:', status);
});
```

#### 3. 认证与支付桥接错误码速查

| 错误常量 | 错误码 | 谓词方法 | 典型处理 |
|---|---|---|---|
| `AUTH_CANCELLED` | `-32010` | `err.isAuthCancelled()` | 用户取消登录，保持游客态 |
| `SCOPE_DENIED` | `-32011` | `err.isScopeDenied()` | 用户拒绝授权，优雅降级不阻断主流程 |
| `PAYMENT_CANCELLED` | `-32012` | `err.isPaymentCancelled()` | 用户关闭收银台，保留未支付订单 |
| `PAYMENT_FAILED` | `-32013` | `err.isPaymentFailed()` | 余额不足 / `pre_checkout` 拒绝 / 渠道失败 |
| `COMPLIANCE_BLOCKED` | `-32014` | `err.isComplianceBlocked()` | iOS/Android 数字商品禁用法币轨，切换 `stars` |

### 9.3 Rust SDK（`fabushi_app_sdk`）完整接入示例

适用于使用 Rust 编译便携 `logic/plugin.wasm` 或构建离线 `.fapp` 工具链的开发者：

```rust
use fabushi_app_sdk::prelude::*;

fn build_commerce_manifest() -> Result<FabushiAppManifest, Vec<String>> {
    ManifestBuilder::new("com.cloudbrew.coffee", "cloudbrew", "CloudBrew", "2.0.0")
        .description("精品咖啡点单与会员小程序")
        .trust_tier(TrustTier::Verified)
        .require_capability("identity.read")
        .require_capability("payments")
        .optional_capability("identity.profile")
        .optional_capability("identity.email")
        .allow_host("api.cloudbrew.example.com")
        .build_validated()
}

fn build_auth_and_payment_rpcs() {
    let mut rpc = HostRpcBuilder::new("com.cloudbrew.coffee");

    // 1. 获取签名 initData + ES256 id_token
    let req_init = rpc.auth_get_init_data();

    // 2. 发起 PKCE S256 登录获取一次性授权码
    let req_login = rpc.auth_login(&AuthLoginParams {
        code_challenge: Some("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM".to_string()),
        code_challenge_method: None, // 自动填充 "S256"
        state: Some("csrf_nonce_01".to_string()),
    });

    // 3. 申请额外用户资料授权并查询已授权范围
    let req_scope = rpc.auth_request_scope(&["profile", "email"], Some("发送电子收据"));
    let req_scopes = rpc.auth_get_scopes();

    // 4. 发起原生收银台支付 / 查询权威订单状态 / 发起订阅
    let req_pay = rpc.payments_request_payment("eyJhbGciOiJFUzI1NiJ9...", Some(MiniAppPaymentRail::Stars));
    let req_status = rpc.payments_get_order_status("ord_mapp_20261207_01");
    let req_sub = rpc.payments_request_subscription("eyJhbGciOiJFUzI1NiJ9...", None);

    // 5. 识别新增错误码
    assert_eq!(HostErrorCode::from_code(-32014), Some(HostErrorCode::ComplianceBlocked));
    let _ = (req_init, req_login, req_scope, req_scopes, req_pay, req_status, req_sub);
}
```

### 9.4 商户服务端 REST API 与 Webhook 端到端集成（`curl` & Node.js）

#### 1. 获取平台 JWKS 公钥与 OIDC 发现文档

```bash
# 拉取 ES256 公钥集合（用于本地离线验签 id_token 与 pay_token）
curl -sS "https://<fabushi-server>/.well-known/jwks.json"

# 拉取 MiniApp OIDC 发现文档
curl -sS "https://<fabushi-server>/.well-known/fabushi-miniapp-openid"
```

#### 2. 创建应用凭据与注册商户

```bash
# 为你的小程序创建/轮换 app_secret 与 webhook_secret（明文仅返回一次，请立即存入密钥库）
curl -sS -X POST "https://<fabushi-server>/api/v1/fabushi/apps/com.cloudbrew.coffee/credentials" \
  -H "Authorization: Bearer <DEVELOPER_JWT>" \
  -H "Content-Type: application/json" \
  -d '{ "developer_org_id": "org_cloudbrew" }'

# 注册商户结算主体与公网 HTTPS notify_url（经服务端 SSRF 强校验）
curl -sS -X POST "https://<fabushi-server>/api/v1/fabushi/merchants/register" \
  -H "Authorization: Bearer <DEVELOPER_JWT>" \
  -H "Content-Type: application/json" \
  -d '{
    "display_name": "CloudBrew Coffee Co.",
    "notify_url": "https://api.cloudbrew.example.com/webhooks/fabushi-payments"
  }'
```

#### 3. 服务端 `code2session` 换票与按 Scope 拉取 `userinfo`

```bash
# 原子核销一次性 code + PKCE code_verifier，换取 openid / unionid / id_token / access_token
curl -sS -X POST "https://<fabushi-server>/api/v1/fabushi/apps/auth/code2session" \
  -H "Content-Type: application/json" \
  -d '{
    "app_id": "com.cloudbrew.coffee",
    "app_secret": "<APP_SECRET>",
    "code": "fb_code_onetime_01",
    "code_verifier": "<ORIGINAL_PKCE_VERIFIER>"
  }'

# 使用受限 access_token 获取按已授 Scope 裁剪的用户资料
curl -sS "https://<fabushi-server>/api/v1/fabushi/apps/auth/userinfo" \
  -H "Authorization: Bearer <MINIAPP_ACCESS_TOKEN>"
```

#### 4. 商户后端预下单、退款与查询分账账本

```bash
# 1. 创建预下单（返回 ord_mapp_* 与 ES256 签名 pay_token，支持幂等键）
curl -sS -X POST "https://<fabushi-server>/api/v1/fabushi/apps/payments/orders" \
  -H "Content-Type: application/json" \
  -d '{
    "app_id": "com.cloudbrew.coffee",
    "app_secret": "<APP_SECRET>",
    "idempotency_key": "cb-order-20261207-0001",
    "goods_type": "physical",
    "currency": "CNY",
    "amount_minor": 2800,
    "title": "燕麦拿铁（少冰/无糖）",
    "line_items": [{ "sku": "oat-latte", "label": "燕麦拿铁", "amount_minor": 2800 }],
    "pre_checkout_url": "https://api.cloudbrew.example.com/webhooks/pre-checkout",
    "notify_url": "https://api.cloudbrew.example.com/webhooks/fabushi-payments"
  }'

# 2. 发起全额或部分退款
curl -sS -X POST "https://<fabushi-server>/api/v1/fabushi/apps/payments/refunds" \
  -H "Content-Type: application/json" \
  -d '{
    "app_id": "com.cloudbrew.coffee",
    "app_secret": "<APP_SECRET>",
    "order_id": "ord_mapp_20261207_01",
    "amount_minor": 2800,
    "reason": "用户取消自提订单"
  }'

# 3. 查询商户分账流水账本
curl -sS "https://<fabushi-server>/api/v1/fabushi/merchants/ledger" \
  -H "Authorization: Bearer <DEVELOPER_JWT>"
```

#### 5. 商户 Webhook 常量时间 HMAC-SHA256 验签示例（Node.js）

```javascript
import crypto from 'node:crypto';
import express from 'express';

const WEBHOOK_SECRET = process.env.FABUSHI_WEBHOOK_SECRET;

function verifyFabushiPaymentWebhook(rawBodyBuffer, timestampHeader, sigHeader, maxSkewSecs = 300) {
  const ts = Number(timestampHeader || '0');
  const now = Math.floor(Date.now() / 1000);
  if (!Number.isFinite(ts) || Math.abs(now - ts) > maxSkewSecs) {
    throw new Error('webhook_timestamp_out_of_window');
  }
  const match = /^v1=([0-9a-f]{64})$/i.exec(String(sigHeader || '').trim());
  if (!match) throw new Error('invalid_signature_header');

  const payload = Buffer.concat([Buffer.from(`${ts}.`, 'utf8'), rawBodyBuffer]);
  const expectedHex = crypto.createHmac('sha256', WEBHOOK_SECRET).update(payload).digest('hex');
  const provided = Buffer.from(match[1].toLowerCase(), 'hex');
  const expected = Buffer.from(expectedHex, 'hex');
  if (provided.length !== expected.length || !crypto.timingSafeEqual(provided, expected)) {
    throw new Error('webhook_signature_mismatch');
  }
  return JSON.parse(rawBodyBuffer.toString('utf8'));
}

const app = express();
app.post('/webhooks/fabushi-payments', express.raw({ type: 'application/json', limit: '256kb' }), (req, res) => {
  try {
    const event = verifyFabushiPaymentWebhook(
      req.body,
      req.headers['x-fabushi-timestamp'],
      req.headers['x-fabushi-signature'],
    );
    // 按 event.event_id / event.order_id 做幂等履约
    console.log('Verified Fabushi payment event:', event.event_type, event.order_id, event.status);
    res.json({ received: true });
  } catch (err) {
    res.status(401).json({ error: err.message });
  }
});
```

### 9.5 支付合规与上线前认证验收清单

- [ ] **零宿主凭证依赖**：前端代码不读取、不依赖 `window.__TG_AUTH_TOKEN__`，仅使用 `client.auth.getInitData()` / `client.auth.login()`。
- [ ] **隐私隔离身份存储**：业务数据库以 `(app_id, openid)`（或同组织 `unionid`）为主键，严禁硬编码假定内部整数 `user_id`。
- [ ] **签名与时效核验**：服务端已完成 `/.well-known/jwks.json` ES256 验签或 `code2session` (+ PKCE S256) 换票，并校验 `auth_date` 防重放窗口。
- [ ] **双轨合规策略**：针对 `ios` / `android` 的 `digital` 商品默认使用 `currency: "XTR"` 与 `stars` 支付轨，并在遇到 `-32014 COMPLIANCE_BLOCKED` 时优雅引导。
- [ ] **权威后端计价与幂等履约**：预下单金额完全由商户后端计算并带 `idempotency_key`；Webhook 端点完成常量时间 `X-Fabushi-Signature` 验签、时间窗检查与 `event_id` 幂等去重，且指向公网 `https://` 地址。

---

## 10. 双通道执行：无头 WASM 优先 + 实时 WebMCP 自动回退（`.fapp` 进阶指南）

对于已安装的 `.fapp` 小程序（包含 `logic/plugin.wasm`），Fabushi 宿主实行**三层无感路由（Tiered Execution）**，兼顾零弹窗高速自动化与前台实时视觉互动：

1. **Tier 1 — 无头 WASM 沙箱（默认优先，`wasmi` 零 JIT）**：当工具未声明 `requiresUi: true` 且 `executionMode !== "web_mcp_only"` 时，宿主在 `wasmi` 沙箱中直接执行 `logic/plugin.wasm`（燃料上限 50,000,000、线性内存上限 64 MiB、10s 超时），**不启动也不抢占桌面 WebView**。
2. **Tier 2 — 实时 WebMCP WebView（自动回退）**：当工具声明 `requiresUi: true` / `executionMode: "web_mcp_only"`，或无头 WASM 在运行时按入参动态返回 `{"ok": false, "requiresUi": true, "code": "REQUIRES_UI", "error": "..."}`（例如 `fabushi_read_sutra(open_reader=true)` 或 `open_zen_room(startSession=true)`），宿主自动无缝拉起前台 WebMCP WebView 执行。
3. **Tier 3 — 无头 `server_action`**：适用于无本地 `.fapp` 的纯在线 `hybrid` / `server_action` 小程序。

### 10.1 `fabushi_host` WASM 宿主导入表（6 个标准 C-ABI 导入）

所有 `.fapp` 的 `logic/plugin.wasm` 可直接通过 `#[link(wasm_import_module = "fabushi_host")]`（或 Rust SDK `fabushi_app_sdk::wasm_abi::host_*` 安全封装）调用以下 6 个宿主能力：

| 导入函数 | C-ABI 签名 | 说明与限额 |
|---|---|---|
| `storage_get` | `(ns: i32, key_ptr: i32, key_len: i32, out_ptr: i32, out_cap: i32) -> i32` | 读取共享 SQLite 存储（`ns=0` 为 `local` 64 KiB，`ns=1` 为 `sync` 4 KiB）；`out_cap=0` 返回所需字节数。 |
| `storage_set` | `(ns: i32, key_ptr: i32, key_len: i32, val_ptr: i32, val_len: i32) -> i32` | 写入共享 SQLite 存储；受 App 权限与单值配额约束。 |
| `storage_delete` | `(ns: i32, key_ptr: i32, key_len: i32) -> i32` | 删除指定键（超 4096 B 时删除旧 `sync` 副本防止脏读）。 |
| `file_meta` | `(handle_id: i32, out_ptr: i32, out_cap: i32) -> i32` | 返回 `_fabushi_files[].handle_id` 的权威 JSON 元数据（`handle_id`、`file_name`、`mime_type`、`size_bytes`、`sha256`、`text_preview`）。 |
| `file_read` | `(handle_id: i32, offset: i64, out_ptr: i32, out_len: i32) -> i32` | **零拷贝大文件流式读取**（突破 4 MiB Base64 上限；单次 ≤ 1 MiB、单次调用累计 ≤ 256 MiB）。 |
| `emit_event` | `(kind_ptr: i32, kind_len: i32, payload_ptr: i32, payload_len: i32) -> i32` | 发送宿主事件（如 `"state_invalidated"` 通知已打开的 WebView 刷新，或 `"ai.state"` 更新状态摘要；单次调用 ≤ 32 条、单条 ≤ 64 KiB）。 |

错误码统一约定：`>= 0` 成功/长度，`-1` `INVALID_ARGS`，`-2` `NOT_FOUND`，`-3` `PERMISSION_DENIED`，`-4` `BUFFER_TOO_SMALL`，`-5` `QUOTA_EXCEEDED`，`-6` `IO_OR_INTERNAL`，`-7` `LIMIT_EXCEEDED`。在浏览器 WebView 侧实例化同一 `.wasm` 时，传入 `{ fabushi_host: { storage_get: () => -1, storage_set: () => -1, storage_delete: () => -1, file_meta: () => -1, file_read: () => -1, emit_event: () => 0 } }` 即可保持**单份 WASM 二进制通吃无头与前台**。

### 10.2 共享 SQLite 存储一致性与 `host.stateInvalidated`

- **写路径**：无头 WASM 与前台 WebView 读写同一份 App 隔离 SQLite（`storage.local` 64 KiB 为权威源），附单调递增 `updated_at_ms`；若序列化长度 `<= 4096 B` 则同步镜像至 `storage.sync`，超出 `4096 B` 时显式删除 `storage.sync` 中的旧副本。
- **读路径**：同时读取 `local` 与 `sync`，取 `updated_at_ms` 更大者（相等时优先 `local`），杜绝同步副本覆盖较新本地状态。
- **实时联动**：无头 WASM 变更状态后调用 `emit_event("state_invalidated", ...)`，桌面宿主广播 `host.stateInvalidated` 至已打开的 WebView；前端经 `@fabushi/app-sdk` 的 `client.onStateInvalidated(...)` 无焦损重新水合（`withFocusRestoreSuppressed`），前台画面即刻同步。

### 10.3 CLI 无头调试与工具直调

```bash
# 查看已安装 .fapp 声明的全部工具、执行模式（auto/wasm_only/web_mcp_only）与逻辑入口
fabushi app tools com.fabushi.global-dharma --json

# 离线无头直接调用 .fapp 工具（支持 --file 零拷贝流式注入 >4 MiB 本机文件，不启动 WebView）
fabushi app call com.fabushi.global-dharma dedicate_merit \
  --args '{"targetCountry":"JP","looping":true}' \
  --file ./large_sutra.txt \
  --json
```
