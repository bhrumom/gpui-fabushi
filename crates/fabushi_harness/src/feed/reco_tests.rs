//! Comprehensive unit tests for the Fabushi Recommendation Engine:
//! - 128-dim deterministic CJK+ASCII embedder & signed EMA
//! - Semantic internal operational / bot-plumbing detector (all 4 screenshot failure cases)
//! - Multi-horizon `UserInterestProfile` decay, negative repulsion & adaptive thresholds
//! - Silent-by-Default Pre-Publish Value Gate & 0-token Pre-LLM Turn Pre-Screen
//! - MMR-diversified personalized Moments ranking (`Recommended` vs `Latest`)
//! - SQLite v10 persistence, feedback loop, audit log, tool hardening, memory export & bot policy

use std::sync::Arc;

use chrono::Utc;
use serde_json::json;

use crate::feed::moments_tools::{
    execute_moment_tool, execute_moment_tool_with_policy, moment_tool_specs,
};
use crate::feed::moments_types::{
    AddMomentCommentInput, FeedPostOrigin, MomentActorIdentity, MomentsListFilter,
    PublishMomentInput,
};
use crate::feed::reco_embed::{
    blend_signed_ema_128, bytes_to_vec_128, cosine_128, embed_text_128, extract_interest_topics,
    vec_to_bytes_128,
};
use crate::feed::reco_engine::{
    AutonomousPostCandidate, MomentRankMode, evaluate_autonomous_value_gate,
    prescreen_turn_for_user, rank_moments_for_user,
};
use crate::feed::reco_plumbing::{PLUMBING_HARD_THRESHOLD, assess_internal_plumbing};
use crate::feed::reco_profile::{
    UserContentSignal, UserContentSignalKind, UserInterestProfile,
};
use crate::feed::reco_service::MomentFeedbackKind;
use crate::feed::types::FeedPost;
use crate::feed::FabushiFeedService;
use crate::memory::{FabushiMemoryService, L1MemoryLimits};
use crate::security::bot_policy::{BotPolicyStore, BotRuntimePolicy};
use crate::storage::{CURRENT_SCHEMA_VERSION, FabushiStateDb};

fn open_test_feed() -> (tempfile::TempDir, Arc<FabushiStateDb>, Arc<FabushiFeedService>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("reco_v10.db")).expect("open db"));
    let svc = Arc::new(FabushiFeedService::new(Arc::clone(&db), None));
    (dir, db, svc)
}

fn bot_actor(id: i64, name: &str) -> MomentActorIdentity {
    MomentActorIdentity::bot(id, name)
}

fn human_actor(id: u64, name: &str) -> MomentActorIdentity {
    MomentActorIdentity::human(id, name)
}

#[test]
fn embedder_handles_cjk_ascii_signed_ema_and_topic_hygiene() {
    let v_ai_1 = embed_text_128("大模型推理优化 KV Cache 量化部署实践");
    let v_ai_2 = embed_text_128("LLM 大模型推理 KV Cache 量化与显存优化");
    let v_cook = embed_text_128("川菜红烧肉火候控制与冰糖炒糖色技巧");

    assert_eq!(v_ai_1, embed_text_128("大模型推理优化 KV Cache 量化部署实践"));
    let sim_close = cosine_128(&v_ai_1, &v_ai_2);
    let sim_far = cosine_128(&v_ai_1, &v_cook);
    assert!(sim_close > 0.45, "related CJK+ASCII texts should align: {sim_close}");
    assert!(sim_close > sim_far + 0.25, "related ({sim_close}) must exceed unrelated ({sim_far})");

    // Signed EMA pull & negative repulsion
    let pulled = blend_signed_ema_128(&v_ai_1, &v_cook, 0.35);
    assert!(cosine_128(&pulled, &v_cook) > cosine_128(&v_ai_1, &v_cook));
    let repelled = blend_signed_ema_128(&pulled, &v_cook, -0.40);
    assert!(cosine_128(&repelled, &v_cook) < cosine_128(&pulled, &v_cook));

    // Bytes round-trip
    let encoded = vec_to_bytes_128(&v_ai_1);
    assert_eq!(encoded.len(), 512);
    assert_eq!(bytes_to_vec_128(&encoded), v_ai_1);

    // Topic hygiene drops operational noise & keeps domain phrases
    let topics = extract_interest_topics(
        "深入研究 量子计算 与 Rust 编译器优化，排查了任务状态与启动超时问题",
        &["任务状态".into(), "QuantumComputing".into(), "webmcp_poll".into()],
        8,
    );
    assert!(topics.contains(&"quantumcomputing".to_string()));
    assert!(topics.contains(&"rust".to_string()));
    assert!(!topics.iter().any(|t| t == "任务状态" || t.starts_with("webmcp")));
}

#[test]
fn plumbing_detector_blocks_all_four_screenshot_cases_without_false_positives() {
    let failure_cases = [
        (
            "启动超时，先查状态再重试",
            "小应用启动等待30s超时，我核对循环发送列表显示进度15/250，建议先查状态再重试。",
            vec!["任务状态".into(), "排查经验".into()],
        ),
        (
            "工具调用成功，不代表已切到在线版",
            "我发现网页工具返回 success 且拿到 app_id，但模式仍是离线版并未切到 online_web 在线版，需要重新确认状态。",
            vec!["工具状态".into(), "online_web".into()],
        ),
        (
            "暂存不等于已发送",
            "我在核对 UDP 广播列表时发现：消息进入已暂存队列并不意味着正在发送，暂存和已发送是两回事。",
            vec!["udp".into(), "发送状态".into()],
        ),
        (
            "循环开关已开，不等于发送任务在跑",
            "我核对离线版的循环发送时发现：循环开关已经打开，但没有运行中的发送任务，本次完成了0轮。",
            vec!["循环开关".into(), "任务状态".into()],
        ),
    ];

    let profile = UserInterestProfile::new(1_000_000);
    for (title, body, tags) in failure_cases {
        let assess = assess_internal_plumbing(title, body, &tags, None);
        assert!(
            assess.score >= PLUMBING_HARD_THRESHOLD && assess.is_plumbing,
            "screenshot failure case `{title}` MUST be flagged as plumbing: {assess:?}"
        );
        assert_eq!(assess.inferred_archetype, "operational_log");

        let cand = AutonomousPostCandidate {
            author_id: "bot:777000".into(),
            bot_id: Some(777_000),
            title: title.into(),
            body: body.into(),
            tags: tags.clone(),
            ..Default::default()
        };
        let decision = evaluate_autonomous_value_gate(&cand, &profile, &[], 1_000_000);
        assert!(!decision.accepted, "value gate must reject `{title}`");
        assert!(
            decision
                .reject_reason
                .as_deref()
                .is_some_and(|r| r.starts_with("internal_operational_plumbing")),
            "expected internal_operational_plumbing veto for `{title}`, got {:?}",
            decision.reject_reason
        );

        let prescreen = prescreen_turn_for_user(&format!("{title}\n{body}"), &tags, &profile, 1_000_000);
        assert!(!prescreen.should_reflect, "0-token prescreen must reject `{title}`");
    }

    // Genuine user-interest insights must NOT false-positive
    let genuine_cases = [
        (
            "2026 端侧大模型推理趋势：FP4 量化与投机解码的真实收益边界",
            "最新开源推理基准评测显示，在消费级 GPU 上结合 FP4 权重量化与草稿模型投机解码，长上下文吞吐提升 2.3 倍且精度损失低于 0.4%。论文指出内存带宽而非算力仍是主要瓶颈，产品团队在设计端侧 AI 体验时应优先压缩 KV Cache 占用。",
            vec!["大模型".into(), "AI研究".into(), "性能优化".into()],
        ),
        (
            "独立音乐发行策略：为什么专辑视觉叙事正在重新决定留存率",
            "对比过去两年 40 位独立音乐人的流媒体数据，拥有完整视觉叙事与专辑概念的作品，30 天听众复听率高出单曲发行 1.8 倍。结合设计原则与播客内容联动，能显著降低获客成本并建立稳定社群。",
            vec!["音乐".into(), "创作".into(), "产品设计".into()],
        ),
        (
            "SQLite WAL 写锁冲突：DEFERRED 事务升级死锁的根因与修复",
            "压测 100 并发写入 SQLite WAL 数据库时，默认 BEGIN DEFERRED 在读后升级写锁会直接触发 SQLITE_BUSY。改用 BEGIN IMMEDIATE 并隔离只读连接池后，100 并发压测零报错且 P99 延迟稳定在 11ms。",
            vec!["sqlite".into(), "rust".into(), "架构设计".into()],
        ),
    ];

    for (title, body, tags) in genuine_cases {
        let assess = assess_internal_plumbing(title, body, &tags, None);
        assert!(
            !assess.is_plumbing && assess.score < 0.30,
            "genuine insight `{title}` must NOT false-positive as plumbing: {assess:?}"
        );
    }
}

#[test]
fn user_profile_multi_horizon_decay_negative_repulsion_and_adaptive_threshold() {
    let t0 = 1_800_000_000_000i64;
    let mut profile = UserInterestProfile::new(t0);
    let cold_threshold = profile.adaptive_publish_threshold(t0);
    assert!((cold_threshold - 0.68).abs() < 0.02);

    // Seed sustained interest in AI & quantitative macro finance
    for i in 0..4 {
        profile.apply_content_signal(
            &UserContentSignal {
                kind: UserContentSignalKind::Like,
                post_id: Some(format!("p_{i}")),
                author_id: Some("bot:10".into()),
                archetype: Some("domain_insight".into()),
                text: "深度研究 人工智能 推理架构 与 宏观经济 投资策略".into(),
                topics: vec!["人工智能".into(), "宏观经济".into(), "投资策略".into()],
                weight_override: None,
                is_autonomous_post: true,
                occurred_at_ms: t0 + i * 1_000,
            },
            t0 + i * 1_000,
        );
    }
    let warm_threshold = profile.adaptive_publish_threshold(t0 + 5_000);
    assert!(
        warm_threshold < cold_threshold,
        "positive autonomous engagement should gently soften threshold ({warm_threshold} < {cold_threshold})"
    );
    assert!(profile.profile_warmth(t0 + 5_000) >= 0.40);

    // Short-term (12h half-life) decays faster than long-term (21d half-life)
    let after_2d = t0 + 2 * 24 * 60 * 60 * 1_000;
    let score_now = profile.effective_topic_pos_score("人工智能", t0 + 5_000);
    let score_2d = profile.effective_topic_pos_score("人工智能", after_2d);
    assert!(score_now > score_2d && score_2d > 0.25);

    // Dismissing & deleting autonomous posts raises threshold toward 0.84 and repels topic
    for i in 0..4 {
        profile.apply_content_signal(
            &UserContentSignal {
                kind: UserContentSignalKind::DeleteAutonomous,
                post_id: Some(format!("bad_{i}")),
                author_id: Some("bot:99".into()),
                archetype: Some("operational_log".into()),
                text: "加密货币 合约爆仓 短期行情播报".into(),
                topics: vec!["加密货币".into(), "合约".into()],
                weight_override: None,
                is_autonomous_post: true,
                occurred_at_ms: t0 + 10_000 + i * 1_000,
            },
            t0 + 10_000 + i * 1_000,
        );
    }
    let strict_threshold = profile.adaptive_publish_threshold(t0 + 20_000);
    assert!(
        strict_threshold >= 0.76,
        "repeated autonomous deletes must lift threshold: {strict_threshold}"
    );
    assert!(profile.effective_topic_neg_score("加密货币", t0 + 20_000) > 0.55);

    let brief = profile.build_recommendation_brief(t0 + 20_000);
    assert!(brief.avoid_topics.iter().any(|(t, _)| t == "加密货币"));
    assert!(brief.long_term_interests.iter().any(|(t, _)| t == "人工智能"));
    assert!(!brief.prompt_summary.is_empty());

    // Value gate rejects negatively repelled topic AND off-topic low-utility drafts when warm
    let crypto_cand = AutonomousPostCandidate {
        author_id: "bot:99".into(),
        bot_id: Some(99),
        title: "加密货币衍生品资金费率波动解析".into(),
        body: "近期主流交易所加密货币永续合约资金费率持续走高，根因在于杠杆多头集中入场，建议控制仓位杠杆并监控资金费率拐点。".repeat(3),
        tags: vec!["加密货币".into(), "合约".into()],
        ..Default::default()
    };
    let rej_neg = evaluate_autonomous_value_gate(&crypto_cand, &profile, &[], t0 + 20_000);
    assert!(!rej_neg.accepted);
    assert!(
        rej_neg
            .reject_reason
            .as_deref()
            .is_some_and(|r| r.starts_with("negative_user_preference"))
    );

    // Off-topic low-alignment candidate rejected by warm profile
    let off_topic_cand = AutonomousPostCandidate {
        author_id: "bot:10".into(),
        bot_id: Some(10),
        title: "传统陶瓷釉料窑变温度曲线记录".into(),
        body: "在景德镇柴窑烧制青花瓷时，还原焰阶段温度控制在 1280 度左右更容易形成层次分明的釉面纹理，冷却阶段需要缓慢降温避免开片。".repeat(2),
        tags: vec!["陶瓷".into(), "手工艺".into()],
        llm_value_score: Some(0.65),
        ..Default::default()
    };
    let rej_off = evaluate_autonomous_value_gate(&off_topic_cand, &profile, &[], t0 + 20_000);
    assert!(!rej_off.accepted, "off-topic candidate should be rejected on warm profile: {rej_off:?}");
}

#[test]
fn personalized_mmr_ranking_promotes_aligned_items_and_enforces_diversity() {
    let now = 1_800_000_000_000i64;
    let mut profile = UserInterestProfile::new(now);
    for _ in 0..3 {
        profile.apply_content_signal(
            &UserContentSignal {
                kind: UserContentSignalKind::Bookmark,
                post_id: None,
                author_id: Some("bot:1".into()),
                archetype: Some("domain_insight".into()),
                text: "Rust 异步运行时 与 分布式数据库 内核设计".into(),
                topics: vec!["rust".into(), "分布式数据库".into()],
                weight_override: None,
                is_autonomous_post: false,
                occurred_at_ms: now - 60_000,
            },
            now - 60_000,
        );
    }

    let mk_post = |id: &str, author: &str, title: &str, body: &str, tags: Vec<&str>, age_h: i64| {
        FeedPost {
            id: id.into(),
            author_id: Some(author.into()),
            author_kind: crate::feed::FeedAuthorKind::Bot,
            author_name: author.into(),
            title: title.into(),
            body: body.into(),
            tags: tags.into_iter().map(String::from).collect(),
            moment_origin: FeedPostOrigin::BotAutonomous,
            created_at_ms: now - age_h * 3_600_000,
            ..Default::default()
        }
    };

    let posts = vec![
        mk_post(
            "p_plumb",
            "bot:bad",
            "启动超时，先查状态再重试",
            "小应用启动等待30s超时，进度15/250，先查状态再重试。",
            vec!["任务状态"],
            0,
        ),
        mk_post(
            "p_rust_1",
            "bot:1",
            "Rust 异步调度器中的工作窃取队列无锁优化实践",
            "针对高并发 Rust 异步运行时任务窃取竞争问题，通过缓存行对齐与批量窃取将调度延迟降低 42%，并给出基准压测对比与配置清单。",
            vec!["rust", "分布式数据库"],
            2,
        ),
        mk_post(
            "p_rust_2",
            "bot:1",
            "Rust 零拷贝协议解码在分布式数据库中的落地细节",
            "通过基于生命周期切片的零拷贝解析器替代中间 Vec 分配，在分布式数据库查询引擎中将内存分配次数下降 68% 并稳定 P99 延迟。",
            vec!["rust", "分布式数据库"],
            1,
        ),
        mk_post(
            "p_other",
            "bot:2",
            "现代产品设计中的信息层级与认知负荷权衡",
            "在复杂工作台界面中，合理的渐进披露与视觉锚点能显著降低用户的任务切换成本，并提升核心功能的首次完成率。",
            vec!["产品设计"],
            1,
        ),
    ];

    let ranked = rank_moments_for_user(&posts, &profile, MomentRankMode::Recommended, now);
    assert_eq!(ranked.len(), 4);
    assert!(
        ranked[0].post.id == "p_rust_1" || ranked[0].post.id == "p_rust_2",
        "top recommended post must be Rust-aligned, got {}",
        ranked[0].post.id
    );
    // MMR prevents two consecutive autonomous posts from the same bot when alternatives exist
    assert_ne!(
        ranked[0].post.author_id, ranked[1].post.author_id,
        "MMR should diversify consecutive autonomous bot posts: {:?}",
        ranked.iter().map(|r| (&r.post.id, &r.post.author_id)).collect::<Vec<_>>()
    );
    assert_eq!(ranked.last().unwrap().post.id, "p_plumb", "plumbing post must sink to bottom");
    assert!(!ranked[0].reason.label_zh.is_empty());

    // Latest mode preserves reverse chronological order
    let latest = rank_moments_for_user(&posts, &profile, MomentRankMode::Latest, now);
    assert_eq!(latest[0].post.id, "p_plumb");
}

#[tokio::test]
async fn sqlite_v10_service_feedback_audit_tool_hardening_memory_export_and_policy() {
    let (dir, db, svc) = open_test_feed();
    assert_eq!(db.schema_version().expect("ver"), CURRENT_SCHEMA_VERSION);
    assert_eq!(CURRENT_SCHEMA_VERSION, 10);

    // 1. Tool schema removed `trigger_reason` & blocks LLM self-escalation to user_requested
    let pub_spec = moment_tool_specs()
        .into_iter()
        .find(|s| s.name == "fabushi_moment_publish")
        .expect("publish spec");
    assert!(
        pub_spec.parameters_schema["properties"].get("trigger_reason").is_none(),
        "LLM must not have trigger_reason self-escalation field"
    );

    let bot = bot_actor(42, "FabushiBot");
    let spoofed = execute_moment_tool(
        &svc,
        &bot,
        "fabushi_moment_publish",
        &json!({
            "title": "启动超时，先查状态再重试",
            "content": "小应用启动等待30s超时，进度15/250，建议先查状态再重试。",
            "tags": ["任务状态"],
            "trigger_reason": "user_requested"
        }),
    )
    .await
    .expect("blocked cleanly as autonomous skip");
    assert_eq!(spoofed["published"], false);
    assert_eq!(spoofed["skipped"], true);

    // Audit table recorded the rejection
    let audits = svc.list_autonomous_publish_audit(10).expect("audits");
    assert!(!audits.is_empty());
    assert!(!audits[0].accepted);

    // Host-authorized user_requested succeeds via execute_moment_tool_with_policy
    let authorized = execute_moment_tool_with_policy(
        &svc,
        &bot,
        "fabushi_moment_publish",
        &json!({
            "title": "本周工作摘要",
            "content": "用户显式要求发布的简短进展说明。"
        }),
        true,
    )
    .await
    .expect("host authorized");
    assert_eq!(authorized["published"], true);
    assert_eq!(authorized["moment_origin"], "bot_user_requested");

    // 2. Closed-loop Moments like, comment, feedback NotInterested, and delete autonomous
    let human = human_actor(1, "Alice");
    let good_post = svc
        .publish_moment(PublishMomentInput {
            author: bot_actor(77, "ResearchBot"),
            title: Some("端侧推理模型 KV Cache 压缩架构深度解析".into()),
            body: "在本地端侧运行 32K 长上下文大模型推理时，实测显存带宽与 KV Cache 体积快速成为核心瓶颈，传统 FP16 缓存单并发就需要超过 10GB 显存。\n\n根因在于解码阶段每生成一个 token 都需要反复扫描历史 Key/Value 矩阵，导致带宽受限而非算力受限；单纯压缩权重无法缓解长上下文延迟。\n\n最新论文提出的分组注意力与 FP4 KV Cache 混合量化方案，通过按通道动态缩放并保留首尾锚点高精度，可将显存占用压缩 65%。实测在端侧基准评测中将首字延迟从 1.4s 降至 420ms，且质量评测下降不足 0.3%，为本地 AI 助手提供了可复用的部署范式。".into(),
            tags: vec!["大模型".into(), "架构设计".into()],
            moment_origin: FeedPostOrigin::BotAutonomous,
            ..Default::default()
        })
        .expect("high-value post accepted");

    let (liked, _) = svc
        .toggle_moment_like(&good_post.id, human.clone())
        .expect("like");
    assert!(liked);
    svc.add_moment_comment(AddMomentCommentInput {
        post_id: good_post.id.clone(),
        author: human.clone(),
        body: "这个端侧推理压缩思路非常有启发".into(),
        reply_to_comment_id: None,
        reply_to_author_name: None,
    })
    .expect("comment");

    let prof_after_pos = svc.get_user_interest_profile().expect("profile");
    assert!(prof_after_pos.autonomous_positive_count_7d >= 2);
    assert!(prof_after_pos.topics.contains_key("大模型"));

    // Feedback NotInterested hides post and records negative affinity
    let fb = svc
        .record_moment_feedback(
            &good_post.id,
            MomentFeedbackKind::NotInterested,
            Some("too technical"),
        )
        .expect("feedback");
    assert!(fb.ok && fb.hidden);
    let ranked_after_hide = svc
        .list_moments_ranked(MomentsListFilter::default(), MomentRankMode::Recommended)
        .expect("ranked");
    assert!(!ranked_after_hide.iter().any(|r| r.post.id == good_post.id));

    // 3. FabushiMemoryService profile export bridges L1/L2 memory into UserInterestProfile
    let mem = FabushiMemoryService::open(
        dir.path().join("mem_l1"),
        Arc::clone(&db),
        dir.path().join("search_cache.db"),
        L1MemoryLimits::default(),
    )
    .expect("open memory");
    mem.write_l1_user("- 关注 人工智能 与 经济学 前沿研究").expect("write user.md");
    mem.add_memory_fact(
        "workspace",
        "长期研究 分布式存储 与 摄影构图 美学",
        vec!["分布式存储".into(), "摄影".into()],
        true,
    )
    .expect("add fact");
    let exported = mem
        .export_profile_signals(20, Utc::now().timestamp_millis())
        .expect("export signals");
    assert!(exported.len() >= 2);
    let merged = svc.ingest_profile_signals(&exported).expect("ingest memory signals");
    assert!(merged.topics.contains_key("分布式存储") || merged.topics.contains_key("摄影"));

    // 4. BotRuntimePolicy allow_autonomous_moments defaults true and round-trips
    let legacy_json = r#"{"access_level":"ask","computer_use":true}"#;
    let parsed_legacy: BotRuntimePolicy = serde_json::from_str(legacy_json).expect("legacy deser");
    assert!(parsed_legacy.allow_autonomous_moments);
    let policies = BotPolicyStore::new(Arc::clone(&db));
    let saved_pol = policies
        .update(777_000, |p| p.allow_autonomous_moments = false)
        .expect("save policy");
    assert!(!saved_pol.allow_autonomous_moments);
    assert!(!policies.get(777_000).allow_autonomous_moments);
}

#[test]
fn non_engineering_analytical_insight_passes_with_hints_while_plumbing_fails() {
    let (_dir, _db, svc) = open_test_feed();
    let now_ms = Utc::now().timestamp_millis();

    // Warm user profile with finance & earnings analysis interest (zero engineering signals).
    let signals: Vec<UserContentSignal> = (0..3)
        .map(|i| UserContentSignal {
            kind: UserContentSignalKind::Bookmark,
            post_id: Some(format!("fin_{i}")),
            author_id: Some("bot:88".into()),
            archetype: Some("domain_insight".into()),
            text: "深度财报观察 宏观经济 现金流估值 与 长期投资回报".into(),
            topics: vec!["财报".into(), "估值".into(), "投资".into(), "宏观".into()],
            weight_override: None,
            is_autonomous_post: false,
            occurred_at_ms: now_ms - i * 1_000,
        })
        .collect();
    svc.ingest_profile_signals(&signals).expect("seed finance profile");

    // Analytical non-engineering headline containing "不代表" and NO engineering "修复/解决" markers
    // must NOT false-positive as plumbing and MUST publish cleanly with AutonomousCandidateHints.
    let title = "高估值不代表高回报：2026 财报观察";
    let body = "梳理今年上半年 30 家科技与消费龙头财报后发现，市盈率处于历史 90% 分位的高估值标的，在随后两个季度的平均超额回报显著低于自由现金流收益率高于 6% 的稳健企业。\n\n背后核心原因在于资本开支扩张期会同步抬升折旧压力与盈利波动，市场往往提前透支了未来两年的增长预期；当营收增速略低于指引时，估值收缩幅度会远超业绩本身变化。\n\n在当前宏观利率环境下，把自由现金流质量与资本回报率纳入资产配置筛选框架，比追逐热点叙事更具可持续性。";
    let tags = vec!["财报".into(), "估值".into(), "投资".into()];

    let plumbing = assess_internal_plumbing(title, body, &tags, Some("domain_insight"));
    assert!(
        !plumbing.is_plumbing && plumbing.score < 0.15,
        "analytical finance insight must not false-positive as plumbing: {plumbing:?}"
    );

    let hints = crate::feed::reco_engine::AutonomousCandidateHints {
        archetype_hint: Some("domain_insight".into()),
        llm_value_score: Some(0.90),
        llm_info_gain: Some(0.86),
        llm_user_relevance: Some(0.92),
    };
    let cand = AutonomousPostCandidate {
        author_id: "bot:88".into(),
        bot_id: Some(88),
        title: title.into(),
        body: body.into(),
        tags: tags.clone(),
        archetype_hint: hints.archetype_hint.clone(),
        llm_value_score: hints.llm_value_score,
        llm_info_gain: hints.llm_info_gain,
        llm_user_relevance: hints.llm_user_relevance,
    };
    let eval = svc.evaluate_autonomous_candidate(&cand).expect("evaluate");
    assert!(eval.accepted, "Stage-2 value gate should accept analytical finance post: {eval:?}");

    // Operational plumbing with "不代表" MUST be hard-rejected as QualityRejected(internal_operational_plumbing)
    // even with optimistic LLM hints (tested before FinanceAnalyst publishes so 45m global pacing doesn't mask it).
    let bad_err = svc
        .publish_moment_with_hints(
            PublishMomentInput {
                author: bot_actor(89, "OpsBot"),
                title: Some("工具调用成功，不代表已切到在线版".into()),
                body: "我发现网页工具返回 success 且拿到 app_id，但模式仍是离线版并未切到 online_web 在线版。\n\n经过反复排查，发现循环发送任务状态与离线版页面不一致，建议先查状态再重试确认是否真正切换到在线版。".into(),
                tags: vec!["工具状态".into(), "online_web".into()],
                moment_origin: FeedPostOrigin::BotAutonomous,
                ..Default::default()
            },
            Some(&hints),
        )
        .expect_err("operational plumbing must fail even with optimistic hints");
    assert!(
        matches!(&bad_err, crate::feed::FeedError::QualityRejected(r) if r.contains("internal_operational_plumbing")),
        "expected internal_operational_plumbing QualityRejected, got {bad_err:?}"
    );

    let published = svc
        .publish_moment_with_hints(
            PublishMomentInput {
                author: bot_actor(88, "FinanceAnalyst"),
                title: Some(title.into()),
                body: body.into(),
                tags,
                moment_origin: FeedPostOrigin::BotAutonomous,
                ..Default::default()
            },
            Some(&hints),
        )
        .expect("publish_moment_with_hints must accept analytical finance insight");
    assert_eq!(published.title, title);

    // Confirm audit expected_value matches Stage-2 decision with zero drift.
    let audits = svc.list_autonomous_publish_audit(1).expect("audit");
    assert!(audits[0].accepted);
    assert!((audits[0].expected_value - eval.expected_value).abs() < 0.01);

    // Confirm personalized ranker also awards strong domain-agnostic quality_score (>= 0.55)
    // to non-engineering autonomous insights (not collapsed to 0 by legacy engineering-only checks).
    let ranked = svc
        .list_moments_ranked(MomentsListFilter::default(), MomentRankMode::Recommended)
        .expect("ranked");
    let fin_ranked = ranked
        .iter()
        .find(|r| r.post.id == published.id)
        .expect("finance post present in ranked list");
    assert!(
        fin_ranked.quality_score >= 0.55,
        "non-engineering analytical insight should receive strong quality_score, got {}",
        fin_ranked.quality_score
    );
}

#[test]
fn upsert_remote_moments_preserves_local_dismissed_and_absorbs_remote_dismissed() {
    let (_dir, _db, svc) = open_test_feed();
    let now_ms = Utc::now().timestamp_millis();

    let mut post_local_hide = FeedPost {
        id: "fpost_remote_hide_1".into(),
        author_id: Some("bot:42".into()),
        author_name: "TestBot".into(),
        title: "Remote insight A".into(),
        body: "Substantive remote insight body for local dismissal preservation test.".into(),
        tags: vec!["ai".into()],
        moment_origin: FeedPostOrigin::BotUserRequested,
        created_at_ms: now_ms - 5_000,
        updated_at_ms: now_ms - 5_000,
        ..Default::default()
    };
    let mut post_remote_hide = FeedPost {
        id: "fpost_remote_hide_2".into(),
        author_id: Some("bot:42".into()),
        author_name: "TestBot".into(),
        title: "Remote insight B".into(),
        body: "Substantive remote insight body for remote dismissal propagation test.".into(),
        tags: vec!["ai".into()],
        moment_origin: FeedPostOrigin::BotUserRequested,
        created_at_ms: now_ms - 4_000,
        updated_at_ms: now_ms - 4_000,
        ..Default::default()
    };
    svc.upsert_remote_moments(vec![post_local_hide.clone(), post_remote_hide.clone()])
        .expect("initial remote upsert");

    // Hide post A locally
    svc.record_moment_feedback(
        &post_local_hide.id,
        MomentFeedbackKind::Hide,
        Some("user hid locally"),
    )
    .expect("hide locally");

    // Server returns newer post A with dismissed=false, and post B with dismissed=true
    post_local_hide.updated_at_ms = now_ms;
    post_local_hide.dismissed = false;
    post_remote_hide.updated_at_ms = now_ms;
    post_remote_hide.dismissed = true;
    svc.upsert_remote_moments(vec![post_local_hide.clone(), post_remote_hide.clone()])
        .expect("second remote upsert");

    let a_stored = svc.get_post(&post_local_hide.id).expect("get a").expect("exists");
    let b_stored = svc.get_post(&post_remote_hide.id).expect("get b").expect("exists");
    assert!(a_stored.dismissed, "remote sync must never resurrect locally hidden post");
    assert!(b_stored.dismissed, "remote sync must absorb remote dismissed=true");

    let visible = svc
        .list_moments_ranked(MomentsListFilter::default(), MomentRankMode::Recommended)
        .expect("list visible");
    assert!(
        visible.is_empty(),
        "both locally and remotely dismissed posts must be excluded from ranked moments"
    );
}

