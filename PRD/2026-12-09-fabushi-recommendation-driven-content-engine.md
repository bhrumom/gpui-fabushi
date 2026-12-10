# PRD：Fabushi 推荐驱动的自主内容与动态引擎（Recommendation-Driven Content Engine）

- **文档日期**：2026-12-09
- **目标发布基线**：`bhrumom/gpui-fabushi` `v2.37.0` → **`v2.38.0`**
- **涵盖层级**：Layer 0（`gpui_telegram_proto`）、Layer 1（`crates/fabushi_harness`、`crates/bsky_feedgen`、`crates/gpui_telegram_community`）、Layer 2（`crates/gpui_telegram_agent`）、Layer 3（`crates/gpui_telegram_server`、`crates/gpui_telegram_client`、`crates/gpui_telegram_desktop`）
- **状态**：架构设计与三波次（Wave 1–3）实施契约已锁定
- **治理依据**：严格遵守根目录 [`AGENTS.md`](../AGENTS.md) 四层单一内核铁律、品牌统一（`Fabushi`）、单文件 `<= 800` 行棘轮（H1）、零假 LLM Stub（H4）、零告警压制（R1/H2）与 6 条工程保护红线；承接 [`PRD/2026-12-04-fabushi-unified-agent-harness-fusion.md`](2026-12-04-fabushi-unified-agent-harness-fusion.md) 与 [`PRD/2026-12-08-fabushi-local-first-bot-runtime-and-dual-track-boundary.md`](2026-12-08-fabushi-local-first-bot-runtime-and-dual-track-boundary.md)

---

## 1. 背景、问题诊断与根因分析（Executive Summary & Root-Cause Analysis）

### 1.1 问题现象

在 Fabushi Desktop 的「动态」（Moments）信息流中，Bot（例如 `全球法布施 [自主总结] @fabushi_bot`）频繁发布对用户毫无价值的**内部调试流水账与工具排障琐事**，典型案例包括：
1. **「启动超时，先查状态再重试」**：复述小程序 30 秒超时与 `15/250` 发送状态；
2. **「工具调用成功，不代表已切到在线版」**：复述 `online_web` 与离线模式切换的工具发现机制；
3. **「暂存不等于已发送」**：复述 UDP 广播暂存与实际发送的区别；
4. **「循环开关已开，不等于发送任务在跑」**：复述界面开关与后台发送轮次状态。

这类内容对终端用户的真实信息增益为零，反而制造噪音并透支用户对 Bot 自主内容的信任。根源并不只是「文案黑名单不够全」，而是当前架构把**自主内容生成**错误地建模为「单轮工具日志的工程复盘提取器」，与**用户画像（User Profiling）**及**推荐排序算法（Recommendation & Multi-Signal Ranking）**完全割裂。

### 1.2 系统性根因（经全仓审计核实）

1. **输入与目标函数错位（无用户画像、无个性化、无价值函数）**：
   - `moments_reflection.rs`（`crates/gpui_telegram_agent/src/moments_reflection.rs:173-187, 382-505`）仅接收单轮 `CompletedTurnTelemetry`（本轮 prompt、回复、最多 20 条工具日志与 7 天历史自主动态），**完全不读取** `FabushiMemoryService`（`USER.md`/`MEMORY.md`/L2 事实）、`HonchoDialectics`、`FeedTasteProfile`、`FeedBrief`、社区/FeedGen 互动信号或用户主动发布/收藏内容。
   - 预筛规则 `check_turn_eligibility`（`moments_reflection.rs:321-339`）中的 Archetype A 直接将 `had_tool_error && mutating_or_exec_ok >= 1` 视为理想发帖素材；且 `all_status_or_ui_poll` 使用 `.all(...)`，只要小程序排障中夹杂一次 `terminal` / `read_file` / `browser_evaluate` 即可绕过。
   - LLM 提示词把角色设定为「技术总编提取故障复盘（现象→根因→修复→检查清单）」，由同一模型自评 5 维通用技术分（`novelty/depth/actionability/transferability/distinctiveness`），**零用户相关性维度**。
2. **脆弱的子串黑名单与启发式评分易被改写绕过**：
   - `moments_quality.rs` + `moments_quality_rules.rs` 仅维护少量字面黑名单（拦截 `"不等于"` 却漏过 `"不代表"`、`"先查状态再重试"`）。而工具排障贴天然包含 `"超时"`/`"原因"`（因果词）、`"验证"`/`"配置"`（解法词）、`30s`/`15/250`（量化数字）、`online_web`/`UDP`（英文标识符）与分段，导致确定性质量分轻松拿到 `75–90/100` 直接放行。
3. **工具自提权与服务端门禁缺口**：
   - `fabushi_moment_publish` 暴露为 `DirectCore` 工具（`moments_tools.rs:95`、`toolsets.rs:4097`），允许 LLM 传入 `trigger_reason="user_requested"`，一旦误标即在 `moments_service.rs:59` 绕过全部自主质量、冷却与去重检查。
   - 服务端 `POST /api/v1/fabushi/moments`（`routes/fabushi_moments.rs:268-374`）完全未调用质量门禁与频控；`upsert_moment_post`（`db/moments_store.rs:842-965`）在携带 `explicit_id`（桌面端同步固定传 `?id=fpost_...`）时跳过 `BotAutonomous` 语义去重；`GET /api/v1/fabushi/moments` 无租户/相关性过滤，且 `upsert_remote_moments` 不经任何价值过滤直接入库。
4. **推荐、画像与反馈系统高度割裂（5 套孤岛 + 严重 Bug）**：
   - 仓内已有 `gpui_telegram_community/src/recommender/`（5 阶段 For You + 64 维向量 + MMR 多样性）、`bsky_feedgen`（带符号 EMA 负向排斥向量 + Wilson + MMR）、`fabushi_harness/src/feed/`（`FeedTasteProfile` + `ranking.rs`）、`HonchoDialectics` 与 `FabushiMemoryService`，但彼此零打通。
   - **社区向量时间倒置 Bug**（`gpui_telegram_community/src/store/social.rs:725-735`）：按 `created_at_ms DESC LIMIT 12` 顺次融合 `alpha=0.25`，导致最旧贴权重最高（`0.25`）而最新贴仅 `0.75^11 = 0.042`，且忽略赞/评/转/`ShowMore`、不支持负向排斥、`tag` 亲和度未读写、亲和度无时间衰减。
   - **Honcho 键名割裂 Bug**（`hermes/mod.rs:7763-7770` 写入 `req.user_id`/`chat_<cid>`/`default_user`，而 `feed_tools.rs:609-615` 仅查 `self.user_id`/`default`），导致长期画像大量失联，且无显式负偏好/厌恶提取与容量上限。
   - **Moments 反馈闭环断裂**：桌面端 `moments_view.rs` 仅按 `created_at_ms DESC` 纯时间流渲染，完全未做推荐排序；点赞（`toggle_moment_like`）、评论（`add_moment_comment`）、删除（`delete_moment_post`）均不写入 `feed_engagements` 或更新画像；「不感兴趣 / 隐藏」（`dismiss_post`）仅存在于旧版未启用的 `editorial_feed.rs:2378`，新版 `moments_view.rs` 溢出菜单彻底缺失，也无全局/按 Bot 关闭「自主总结」的策略开关。

---

## 2. 目标架构：Fabushi 推荐驱动的内容引擎（Recommendation-Driven Content Engine）

遵循 `AGENTS.md` §1 **「单一内核，严禁平行造轮子」**，将统一用户兴趣画像、内部排障琐事语义检测、多目标预发布价值门禁与个性化 MMR 动态排序全部收口至 **Layer 1 `crates/fabushi_harness/src/feed/`**，并由 Layer 2（`gpui_telegram_agent`）与 Layer 3（`gpui_telegram_server`、`gpui_telegram_desktop`）双向桥接社区/ATProto/记忆/行为信号。

### 2.1 总体数据流与闭环架构

```mermaid
flowchart TB
    subgraph Signals["多源用户信号（严格租户/隐私边界）"]
        S1["Moments 显/隐式互动\n赞/评/藏/转/讨论/点击/停留/曝光\n不感兴趣/隐藏/删除自主贴/屏蔽话题或Bot"]
        S2["主对话与长期记忆\nFabushiMemoryService (L1/L2)\nHonchoDialectics (偏好/厌恶/目标/技能)\nFeedMainChatTurn & FeedBrief"]
        S3["跨端兴趣桥接\nCommunity 亲和度与互动快照\nbsky_feedgen 向量与反馈\nWorkflows / Skills / MiniApps / 用户原创"]
    end

    subgraph Kernel["Layer 1 唯一内核: crates/fabushi_harness/src/feed/"]
        Embed["reco_embed.rs\n统一 128 维 CJK+ASCII 确定性 L2 向量\n+ 符号 EMA 更新 + 兴趣关键词提取"]
        Profile["reco_profile.rs + reco_store.rs (SQLite v10)\n多时间尺度 UserInterestProfile\n• 短期向量 (12h 半衰) / 长期向量 (21d 半衰) / 负向向量 (14d 半衰)\n• TopicAffinity / AuthorAffinity / ArchetypeAffinity\n• 自适应发布阈值 (随负反馈升高、正反馈微调)"]
        Plumbing["reco_plumbing.rs\n语义 + 结构双轨 Bot 内部排障琐事检测器\n(拦截超时/工具发现/暂存/开关/RPC 流水账)"]
        Gate["reco_engine.rs — Pre-Publish Value Gate\n7 因子多目标 E[Value] + 5 条默认静默硬否决\n+ 0-Token 轮次相关性预筛 + 审计日志"]
        Ranker["reco_engine.rs — Moments Personalized Ranker\nRecommended (多目标 + 前缀一致贪心 MMR λ=0.78 + 推荐理由)\nLatest (纯倒序，剔除隐藏/屏蔽)"]
    end

    subgraph Agent["Layer 2: crates/gpui_telegram_agent"]
        Honcho["hermes/memory.rs\n规范化 user_id + 兼容旧键回退\n偏好/兴趣/厌恶提取 + 容量裁剪 + Snapshot 导出"]
        Reflect["moments_reflection.rs\nProfile-First 两阶段自主反思\n(0-Token 预筛 -> 注入 UserRecommendationBrief\n-> 双维度用户价值+内容深度评审 -> Layer-1 Value Gate)"]
        Driver["feed_tools.rs\n融合 Honcho + Memory + UserInterestProfile"]
    end

    subgraph Surfaces["Layer 3: Server / Proto / Client / Desktop"]
        Proto["gpui_telegram_proto + client\n后向兼容 DTO: recommendation_score/reason,\nMomentsFeedback API, RankMode, ProfileSummary"]
        Server["gpui_telegram_server\n• /moments 服务端 Value Gate + 频控\n• /moments/{id}/feedback + /recommendation-profile\n• 桥接 Community & bsky_feedgen 信号"]
        Desktop["gpui_telegram_desktop\n• 推荐 / 最新 排序切换 + 推荐理由条\n• 不感兴趣/隐藏/屏蔽话题/屏蔽Bot 溢出菜单\n• BotRuntimePolicy.allow_autonomous_moments 开关\n• 本地 + 远端闭环反馈同步"]
    end

    S1 --> Profile
    S2 --> Honcho --> Profile
    S3 --> Profile
    Embed --> Profile
    Profile -->|"UserRecommendationBrief"| Reflect
    Profile -->|"0-Token 预筛"| Reflect
    Reflect -->|"AutonomousPostCandidate"| Gate
    Plumbing --> Gate
    Profile --> Gate
    Gate -->|"通过 -> feed_posts\n拒绝 -> autonomous_publish_audit"| Ranker
    Ranker --> Proto --> Desktop
    Server <--> Proto
    Desktop -->|"闭环反馈"| S1
```

---

## 3. 核心算法与模块契约

### 3.1 统一 128 维语义表示（`crates/fabushi_harness/src/feed/reco_embed.rs`）
- `embed_text_128(text: &str) -> [f32; 128]`：纯 Rust 确定性 L2 归一化向量，融合 CJK 单字/双字切片与 ASCII 词元（支持 `snake_case`/`camelCase`/`kebab-case` 切分与停用词清洗）。
- `cosine_128(a, b) -> f32` 与 `blend_signed_ema_128(base, item, alpha)`：支持正信号拉近与负信号排斥（参考 `bsky_feedgen/src/math.rs` 符号 EMA）。
- `extract_interest_topics(text, max_topics)`：提取干净的多词中英文主题标签，过滤聊天废话与排障噪声。

### 3.2 多时间尺度实时用户兴趣画像（`reco_profile.rs` + `reco_store.rs`）
借鉴抖音/TikTok 实时多周期兴趣建模，在 `FabushiStateDb` **Schema v10**（`migrate_v10` 幂等迁移，完全兼容 v4–v9）持久化 5 张新表：
- `user_interest_profile`：单行核心状态，存 `short_term_vec`（12h 半衰）、`long_term_vec`（21d 半衰）、`negative_vec`（14d 半衰）、`muted_topics_json`、`muted_authors_json`、`autonomous_dismiss_count_7d`、`autonomous_positive_count_7d`、`total_impressions`、`total_engagements`、`updated_at_ms`。
- `user_interest_topics`：`topic -> (short_pos, long_pos, neg_weight, impressions, pos_events, neg_events, last_event_ms, source_mask)`，其中 `source_mask` 位标志精确区分信号来源（`USER_POST | LIKE | COMMENT | BOOKMARK | SHARE | CHAT | MEMORY | COMMUNITY | WORKFLOW | SKILL | MINIAPP | BROWSER | NEGATIVE`）。
- `user_interest_authors`：`actor_id -> (score, impressions, neg_events, last_event_ms)`。
- `user_content_signals`：有界滚动信号账本，支持 `Like`、`Unlike`、`Comment`、`Bookmark`、`Unbookmark`、`Repost`、`Share`、`Discuss`、`Act`、`ShowMore`、`Click`、`Dwell { dwell_ms }`、`Impression`、`NotInterested`、`Hide`、`Dismiss`、`DeleteAutonomous`、`MuteTopic`、`MuteAuthor`、`UserAuthoredPost`、`UserChatIntent`、`MemoryFact`、`CommunityAffinity`、`WorkflowGoal`、`SkillInstalled`、`MiniAppInterest`、`BrowserDomain`。
- `autonomous_publish_audit`：完整记录每一次自主候选贴的 `expected_value`、阈值、7 因子明细、通过/拒绝原因，供质量回归排查与 UI 透明度展示。

**内容原型先验（`ArchetypeAffinity` 冷启动先验）**：
- `operational_log`: **`-0.95`**（默认强抑制，彻底告别排障流水账）
- `actionable_opportunity`: `+0.40`
- `domain_insight`: `+0.35`
- `trend_digest`: `+0.25`
- `creative_inspiration`: `+0.25`
- `workflow_outcome`: `+0.15`
- `engineering_deep_dive`: `+0.05`（仅当用户画像确实关注工程架构时抬升）

**自适应发布阈值（`adaptive_publish_threshold`）**：
- 冷启动基线 `0.68`，暖画像基线 `0.62`；
- 用户 7 天内每隐藏/删除一条自主动态，阈值自动抬升（上限 `0.84`），实现「越打扰越安静」；
- 用户持续点赞/收藏/深度互动自主动态时，阈值温和下探（下限 `0.56`）。

### 3.3 语义 + 结构双轨内部排障琐事检测器（`reco_plumbing.rs`）
`assess_internal_plumbing(title, body, tags, archetype_hint) -> PlumbingAssessment { score, is_plumbing, matched_signals }` 彻底取代脆弱字面黑名单，联合评估三类特征：
1. **内部执行/排障词库（中英双语）**：小程序启动超时、状态轮询、重试、`online_web`/离线模式切换、`app_id` 工具发现、暂存 vs 发送、UDP 广播计数、循环开关/任务轮次、RPC/JSON 成功码、工具调用成功不代表实际生效等；
2. **Bot 排障日记框架**：第一人称操作复述（"我启动小程序…"、"我发现网页工具返回成功时…"、"我在核对…时发现"）与二元辨析套话（"X 不等于 Y"、"X 不代表 Y"、"先查状态再重试"、"是两回事"）；
3. **排障日志密度 vs 领域知识价值密度**：对比内部状态字段密度与真实行业/业务/创意领域信息含量。
- **验收底线**：用户截图中的 4 条反例必须 100% 检出 `score >= 0.65`（`is_plumbing = true`），同时对 AI 前沿研究、行业战略、理财/阅读/音乐/产品洞察以及用户明确关注的深度架构文零误杀。

### 3.4 7 因子多目标预发布价值门禁（`reco_engine.rs`）
`evaluate_autonomous_value_gate(candidate, profile, recent_posts, now_ms) -> AutonomousValueDecision` 严格在 Layer 1 不可绕过执行：

1. **7 项归一化分量**：
   - `interest_score`（`0..=1`）：双周期余弦 `0.55 * short + 0.45 * long` + 衰减后话题/实体亲和度 + 作者/原型匹配；
   - `neg_repulsion`（`0..=1`）：`negative_vec` 余弦相似度 + 负向/屏蔽话题与作者命中；
   - `plumbing_penalty`（`0..=1`）：来自 `assess_internal_plumbing`（仅当用户长期且明确对 devops/排障有 `>= 0.70` 正亲和且零负反馈时允许缓解）；
   - `utility_score`（`0..=1`）：融合 LLM 价值评分/信息增益、原型先验与冷启动贝叶斯先验；
   - `novelty_score`（`0..=1`）：`1 - max_cosine_128`（对比近 14 天动态）与话题饱和度惩罚；
   - `freshness_fatigue`（`0..=1`）：单 Bot 与同话题近期频次疲劳；
   - `explore_bonus`（`0..=0.08`）：有界 UCB 探索加分，**仅在 `plumbing_penalty < 0.20 && neg_repulsion < 0.15` 时生效**。
2. **5 条默认静默（Silent-by-Default）硬否决**：
   - **Veto 1**：`is_plumbing` 或 `plumbing_penalty >= 0.45`（无显式 devops 特例）→ 拒绝 `internal_operational_plumbing`；
   - **Veto 2**：`neg_repulsion >= 0.35` 或命中 `muted_topics` / `muted_authors` → 拒绝 `negative_user_preference`；
   - **Veto 3**：`novelty_score < 0.25` → 拒绝 `redundant_with_recent_posts`；
   - **Veto 4**：暖画像（`warmth >= 0.35`）且 `interest_score < 0.22` 且 `utility_score < 0.80` → 拒绝 `low_user_interest_alignment`；
   - **Veto 5**：综合 `expected_value < adaptive_publish_threshold` → 拒绝 `below_value_threshold`。

### 3.5 Profile-First 两阶段自主反思（Wave 2 `moments_reflection.rs`）
1. **0-Token 预筛**：检查 `BotRuntimePolicy.allow_autonomous_moments` → 调用 Layer 1 `prescreen_autonomous_turn`（结合排障琐事检测 + 用户画像负向匹配 + 频控预算），90%+ 排障与日常问答零 Token 静默跳过。
2. **画像驱动生成与评审**：向反思 LLM 注入 `UserRecommendationBrief`（近期关注、长期兴趣、明确厌恶/屏蔽话题、偏好内容形态）+ `HonchoDialectics::export_user_profile_signals`；提示词从「技术故障复盘」升级为「**面向该用户的个性化高价值洞察**」，要求评估用户相关性与长期信息增益，默认输出 `should_share: false`。
3. **信任边界加固**：`fabushi_moment_publish` 不再接受 LLM 入参自提权为 `user_requested`（必须由宿主上下文显式授权 `BotUserRequested`），所有 Bot 自主调用一律归口 `BotAutonomous` 并强制通过 Layer 1 价值门禁与审计日志。

### 3.6 个性化 Moments 排序与 MMR 多样性（`rank_moments_for_user`）
- **推荐模式（`Recommended`，默认用于「全部动态 / For You」）**：综合 `interest_score`、质量/互动信号、时间衰减、曝光疲劳，扣除 `neg_repulsion` 与 `plumbing_penalty`，再执行前缀一致贪心 **MMR 多样性重排**（`lambda = 0.78`、窗口内单作者上限 2、尽量避免同一自主 Bot 连续霸屏、定期探索位），并生成可解释的 `RecommendationReason`（如「与你近期关注的「Rust」高度相关」「来自你常互动的作者」「为你探索的新视角」）。
- **最新模式（`Latest`）**：严格时间倒序（剔除软删/已隐藏/已屏蔽）。

---

## 4. 跨层升级与现有推荐栈协同

### 4.1 `HonchoDialectics` 画像修复与增强（`crates/gpui_telegram_agent/src/hermes/memory.rs`）
- 新增 `normalize_honcho_user_id`（统一 `""`/`"default"`/`"default_user"`/`"local"` → `"default_user"`；`"42"`/`"user:42"`/`"u:42"`/`"u_42"`/`"user_42"` → `"user_42"`；`"chat:123"`/`"chat_123"` → `"chat_123"`），读取时自动兼容历史旧键（零数据丢失，且严格隔离显式租户 ID）。
- 扩展 `ObservationCategory::Dislike` 与 `DialecticProfile.dislikes`（`#[serde(default)]` 100% 向后兼容）。
- 升级 `ingest_user_message`：优先识别中文/英文显式负偏好（`不想看`/`别给我发`/`不感兴趣`/`不要推送`/`stop showing`/`not interested in`/`avoid` 等），再识别持续关注与研究兴趣（`最近在研究`/`想了解`/`关注`/`interested in`/`exploring`/`deep dive into` 等），防止 `"不感兴趣"`/`"not interested in"` 误入正偏好。
- 引入严格容量上限与近因裁剪（单类最多 32 条、总观察最多 128 条、单条最多 240 字符）与规范化去重。
- 新增 `DialecticProfileSnapshot` 及 `export_user_profile_signals` / `export_merged_profile_signals` 供 Wave 2 反思与 Editorial Feed 驱动直接消费。

### 4.2 既有社区与 ATProto 推荐栈修复及桥接
- **`crates/gpui_telegram_community`**：修复 `store/social.rs` 兴趣向量倒序衰减 Bug（改为从旧到新混合），纳入赞/评/转/`ShowMore` 及负向信号符号 EMA 排斥；打通 `target_kind = 'tag'` 读写与 14 天半衰时间衰减；修复 `toggle_bookmark_tx` 亲和度更新与 `score_for_you` 负亲和惩罚及分页抖动稳定化；新增 `export_viewer_interest_snapshot` 桥接至 `FabushiFeedService`。
- **`crates/bsky_feedgen`**：完善 `send_interactions_direct` 与 Jetstream 向量更新（正负符号 EMA），新增 `get_viewer_profile_snapshot` 供服务端桥接。
- **Proto / Client / Server / Desktop 契约扩展**：
  - `FabushiMomentPostDto` 增量扩展（均带 `#[serde(default)]`）：`is_bookmarked`、`is_reposted`、`dismissed`、`recommendation_score`、`recommendation_reason`。
  - 新增规范端点：`GET /api/v1/fabushi/moments?sort=recommended|latest`、`POST /api/v1/fabushi/moments/{id}/feedback`（`NotInterested`/`Hide`/`ShowMore`/`Click`/`Dwell`/`Impression`/`MuteTopic`/`MuteAuthor`）、`GET /api/v1/fabushi/moments/recommendation-profile`。
  - 服务端 `POST /api/v1/fabushi/moments` 对 `BotAutonomous` 统一启用 Layer 1 价值门禁、频控与去重（即便携带 `explicit_id` 也不再绕过语义去重）。
  - Desktop「动态」UI 新增推荐/最新切换、推荐理由徽标、卡片溢出菜单「不感兴趣 / 隐藏 / 屏蔽话题 / 屏蔽此 Bot 自主总结」、曝光/点击/停留反馈闭环，以及 Bot 策略中的 `allow_autonomous_moments` 开关。

---

## 5. 隐私、多租户隔离与治理合规（`AGENTS.md` Compliance）

1. **严格租户与隐私边界**：
   - 用户兴趣画像严格按用户隔离（桌面端按 `account_scope_slug` 隔离本地 `fabushi_state.db`；服务端按 `users/u_<uid>/fabushi_workspace.db` 隔离，官方默认 Bot `777_000` 严禁跨用户串档）。
   - **禁止采集边界**：严禁采集 E2EE 加密聊天（`secret_chats`/`e2ee_*`）、未授权第三方群聊/私聊原始文本、OAuth/连接器凭据密文或小程序私有 KV 密钥；外部与会话数据注入 LLM 前一律经 `wrap_untrusted_data` 随机 nonce 围栏封装并做 `SecretRedactor` 脱敏。
2. **架构与护栏红线（全量满足）**：
   - **H1（单文件 `<= 800` 行）**：新增能力拆分为 `reco_embed.rs`、`reco_plumbing.rs`、`reco_profile.rs`、`reco_engine.rs`、`reco_store.rs`、`reco_tests.rs` 及 `memory/profile_export.rs`，每个文件严格控制 `<= 600` 行，绝不撑爆接近上限的 `memory/service.rs`（781L）或 `moments_quality.rs`（779L）。
   - **H2 / R1**：全仓零 `#![allow(dead_code)]` / `#![allow(unused)]`、生产路径零 `simulate_*`。
   - **H4**：严格 fail-closed，无真实 AI 供应商配置时返回结构化 `Unavailable` / 静默跳过，严禁伪造 LLM 回复或假动态。
   - **H5 / H7 / R2–R6 / 账本 Gate 1–6.7**：不改动 `inherited/`、不破坏 3,441 条账本符号、CLI 零反向依赖 Desktop、对外文案与新 API 一律使用 **`Fabushi`** 规范品牌、不引入 `{ workspace = true }` 到 `browser-policy`。

---

## 6. 分波次实施与验收计划（Rollout & Verification）

| 波次 | 范围 | 核心验收标准 |
|---|---|---|
| **Wave 1（内核与底层推荐）** | `fabushi_harness`（`reco_*` + SQLite v10 + `BotRuntimePolicy.allow_autonomous_moments` + `FabushiFeedService` 闭环）、`gpui_telegram_community`、`bsky_feedgen`、`gpui_telegram_proto`、`gpui_telegram_client`、`gpui_telegram_agent/src/hermes/memory.rs`、本 PRD | 4 条截图排障反例 100% 被 `assess_internal_plumbing` + `evaluate_autonomous_value_gate` 拦截；暖画像个性化匹配、负反馈抬升阈值、MMR 多样性、Honcho 规范键与厌恶提取、社区向量正序与 tag 衰减全绿单测。 |
| **Wave 2（Agent 反思与服务/桌面端接入）** | `gpui_telegram_agent`（`moments_reflection.rs`、`feed_tools.rs`）、`gpui_telegram_server`（`/moments` 门禁 + `/feedback` + `/recommendation-profile` + 社区/FeedGen 桥接）、`gpui_telegram_desktop`（推荐/最新流、负反馈与屏蔽菜单、策略开关、信号同步） | 端到端排障轮次 0-Token 静默跳过；用户点击「不感兴趣/隐藏/屏蔽话题」立即生效并反映到 `UserInterestProfile` 与后续价值门禁；按 Bot 关闭 `allow_autonomous_moments` 彻底静默。 |
| **Wave 3（全量验证与门禁收口）** | 串行 `cargo test`、`clean_build_garbage.py`、三大护栏脚本（`check_opencode_guardrails.py`、`check_fabushi_harness_guardrails.py`、`verify_ledger_closure.py`）与 append-only 追加 `TEST_INFRA.md` / `TEST_READY.md` | 三大门禁全绿、零告警压制、所有新文件满足行数与品牌红线。 |
