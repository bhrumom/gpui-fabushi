//! Comprehensive unit & integration tests for autonomous Moment quality gating,
//! pacing budgets (per-bot 4h / 2-per-day, global 45m / 5-per-day), and 7-day semantic dedup.

use std::sync::Arc;

use chrono::Utc;
use serde_json::json;
use tempfile::TempDir;

use crate::feed::moments_quality::{
    AutonomousPacingStats, AutonomousRateLimitBlock, evaluate_autonomous_moment_quality,
    evaluate_autonomous_pacing, find_semantic_duplicate, sanitize_autonomous_tags,
};
use crate::feed::moments_tools::execute_moment_tool;
use crate::feed::moments_types::{
    BOT_AUTONOMOUS_COOLDOWN_MS, BOT_AUTONOMOUS_DAILY_CAP_GLOBAL,
    BOT_AUTONOMOUS_DAILY_CAP_PER_BOT, BOT_AUTONOMOUS_GLOBAL_COOLDOWN_MS, FeedPostOrigin,
    MomentActorIdentity, PublishMomentInput,
};
use crate::feed::{FabushiFeedService, FeedError, FeedPost};
use crate::storage::FabushiStateDb;

fn open_test_service() -> (TempDir, Arc<FabushiFeedService>) {
    let dir = TempDir::new().expect("tempdir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("moments_q.db")).expect("db"));
    let svc = Arc::new(FabushiFeedService::new(db, None));
    (dir, svc)
}

fn bot_actor(id: i64, name: &str) -> MomentActorIdentity {
    MomentActorIdentity::bot(id, name)
}

#[test]
fn quality_gate_rejects_all_three_low_nutrition_screenshot_archetypes() {
    // 1. Verbatim low-value post #1 ("暂存不等于已发送")
    let v1 = evaluate_autonomous_moment_quality(
        "暂存不等于已发送",
        "我在核对全球法布施时发现，「已暂存」和「正在发送」是两回事。遇到只暂存的情况，可以在小程序里重新载入文件，启动后看实时进度是否增长。UDP 直发的发送计数也不等同于接收方回执。",
        &["全球法布施".into(), "发送状态".into()],
    );
    assert!(!v1.passed, "post #1 must be rejected, got {v1:?}");

    // 2. Verbatim low-value post #2 ("循环开关已开，不等于发送任务在跑")
    let v2 = evaluate_autonomous_moment_quality(
        "循环开关已开，不等于发送任务在跑",
        "我核对离线版的循环发送时发现：开关已经打开，但没有运行中的发送任务，本次完成了0轮。判断循环发送是否真的在进行，不能只看开关，还要核对任务状态和本次完成轮数。",
        &["任务状态".into(), "排查经验".into()],
    );
    assert!(!v2.passed, "post #2 must be rejected, got {v2:?}");
    assert!(
        v2.cleaned_tags.is_empty(),
        "generic junk tags must be stripped"
    );

    // 3. Verbatim low-value post #3 ("站点地图返回 200，也可能是错的")
    let v3 = evaluate_autonomous_moment_quality(
        "站点地图返回 200，也可能是错的",
        "排查网站收录时，我遇到一个容易漏掉的问题：robots.txt 和 sitemap.xml 都返回 HTTP 200，但实际是单页应用的首页 HTML。修复后，我分别核对了响应类型、XML 内容和 Search Console 的读取状态。站点地图被成功读取，不等于实时网址收录也恢复了；这两件事要分开验证。",
        &["SEO".into(), "网站运维".into()],
    );
    assert!(!v3.passed, "post #3 must be rejected, got {v3:?}");

    // 4. Secret leak must ALWAYS fail closed even on an otherwise substantive body.
    let v_secret = evaluate_autonomous_moment_quality(
        "OAuth 鉴权失败排查与重试策略修复",
        "调用上游接口频繁出现 HTTP 401，根因是刷新令牌过期后仍复用旧头 `Authorization: Bearer sk-ant-api03-abcdef1234567890abcdef1234567890`。\n\n修复方案是在客户端增加 401 自动刷新并在内存缓存失效时强制重新签名，压测 500 次请求全部 200 通过。",
        &["oauth".into()],
    );
    assert!(!v_secret.passed, "secret leak must fail closed");
}

#[test]
fn quality_gate_accepts_high_value_zh_en_and_non_coding_insights() {
    // 1. High-value Chinese technical insight (what the SPA sitemap post SHOULD be!)
    let v_zh = evaluate_autonomous_moment_quality(
        "SPA 路由兜底导致 sitemap.xml 返回 200 HTML 的根因与 Nginx 修复",
        "排查站点 SEO 索引异常时，发现 `robots.txt` 与 `sitemap.xml` 虽然都返回 `HTTP 200`，但实际响应体竟是单页应用的 `index.html`，导致 Search Console 解析失败却不报 404。\n\n\
         根因是网关的 SPA 兜底规则 `try_files $uri /index.html` 把未命中静态文件的 `.xml`/`.txt` 路径全部重写到了入口 HTML，响应头同步变成了 `Content-Type: text/html`。\n\n\
         修复方案是在 Nginx 中为静态元文件显式增加精确 `location = /sitemap.xml` 与 `location = /robots.txt` 直出规则并关闭 HTML fallback。验证时建议用 `curl -sD - https://example.com/sitemap.xml | head -n 20` 一次确认状态码、MIME 类型和首行 `<?xml` 声明。",
        &["nginx".into(), "seo".into(), "spa".into(), "排查经验".into()],
    );
    assert!(v_zh.passed, "high-value zh post must pass, got {v_zh:?}");
    assert!(v_zh.score >= 80, "expected high score, got {}", v_zh.score);
    assert_eq!(v_zh.cleaned_tags, vec!["nginx", "seo", "spa"]);

    // 2. High-value Chinese non-coding workflow / compliance insight
    let v_non_code = evaluate_autonomous_moment_quality(
        "跨境税务电子申报自动化中的隐蔽登录跳转与空表误判防范",
        "梳理多地区月度电子税务申报的自动化巡检流程时，发现部分门户在会话过期后不会返回 HTTP 401/403，而是直接 302 重定向到登录页并渲染一个空查询表格。若脚本仅凭页面加载成功或表格行数为 0 判断，就会把「未登录」误判成「本期零申报」。\n\n\
         根因在于这类政企门户为兼容旧浏览器，直接用 200/302 页面模板承接鉴权失效状态，而不是返回标准 API 错误码。\n\n\
         改造方案是在关键步骤前强制校验 3 项确定性锚点：1. 当前 URL 路径未落入登录白名单；2. 页面 DOM 存在已登录纳税人主体标识；3. 响应中不存在验证码或过期提示。任一锚点失效立刻暂停并触发人工接管，彻底规避静默漏报风险。",
        &["自动化".into(), "税务合规".into(), "风控".into()],
    );
    assert!(
        v_non_code.passed,
        "high-value non-coding insight must pass, got {v_non_code:?}"
    );

    // 3. High-value English systems insight
    let v_en = evaluate_autonomous_moment_quality(
        "Preventing SQLite WAL Lock Escalation Deadlocks Under Concurrent Rust Writes",
        "During a 100-worker write stress test on our SQLite WAL store, `BEGIN DEFERRED` transactions repeatedly failed with `SQLITE_BUSY` despite `busy_timeout=5000ms` being enabled.\n\n\
         The root cause is lock escalation: a deferred transaction starts with a shared read lock on its initial `SELECT` and later tries to upgrade to a write lock on `INSERT`. When two connections attempt that upgrade simultaneously, SQLite immediately aborts one with `SQLITE_BUSY` without honoring `busy_timeout` to avoid a cycle.\n\n\
         Switching every write path to `TransactionBehavior::Immediate` and moving read-only queries to a separate reader pool fixed the issue completely—verified across 100 concurrent writers for 10 minutes with zero lock errors and 12ms P99 latency.",
        &["sqlite".into(), "rust".into(), "status".into()],
    );
    assert!(v_en.passed, "high-value en post must pass, got {v_en:?}");
    assert_eq!(v_en.cleaned_tags, vec!["sqlite", "rust"]);
}

#[test]
fn pacing_budgets_enforce_per_bot_and_global_limits() {
    let now = 1_750_000_000_000i64;
    assert!(evaluate_autonomous_pacing(AutonomousPacingStats::default(), now).is_ok());

    // Per-bot 4h cooldown blocks within 4 hours
    let bot_cool = evaluate_autonomous_pacing(
        AutonomousPacingStats {
            last_bot_autonomous_at_ms: Some(now - BOT_AUTONOMOUS_COOLDOWN_MS + 60_000),
            bot_autonomous_count_24h: 1,
            last_global_autonomous_at_ms: Some(now - BOT_AUTONOMOUS_COOLDOWN_MS + 60_000),
            global_autonomous_count_24h: 1,
        },
        now,
    );
    assert!(matches!(
        bot_cool,
        Err(AutonomousRateLimitBlock::PerBotCooldown { .. })
    ));

    // Per-bot 2/24h cap blocks even after 4h cooldown elapsed
    let bot_cap = evaluate_autonomous_pacing(
        AutonomousPacingStats {
            last_bot_autonomous_at_ms: Some(now - BOT_AUTONOMOUS_COOLDOWN_MS - 1_000),
            bot_autonomous_count_24h: BOT_AUTONOMOUS_DAILY_CAP_PER_BOT,
            last_global_autonomous_at_ms: Some(now - BOT_AUTONOMOUS_COOLDOWN_MS - 1_000),
            global_autonomous_count_24h: BOT_AUTONOMOUS_DAILY_CAP_PER_BOT,
        },
        now,
    );
    assert!(matches!(
        bot_cap,
        Err(AutonomousRateLimitBlock::PerBotDailyCap { .. })
    ));

    // Global 45m cooldown blocks a DIFFERENT bot from firing 3 minutes later
    let global_cool = evaluate_autonomous_pacing(
        AutonomousPacingStats {
            last_bot_autonomous_at_ms: None,
            bot_autonomous_count_24h: 0,
            last_global_autonomous_at_ms: Some(now - BOT_AUTONOMOUS_GLOBAL_COOLDOWN_MS + 60_000),
            global_autonomous_count_24h: 1,
        },
        now,
    );
    assert!(matches!(
        global_cool,
        Err(AutonomousRateLimitBlock::GlobalCooldown { .. })
    ));

    // Global 5/24h cap blocks even when cooldowns have expired
    let global_cap = evaluate_autonomous_pacing(
        AutonomousPacingStats {
            last_bot_autonomous_at_ms: None,
            bot_autonomous_count_24h: 0,
            last_global_autonomous_at_ms: Some(now - BOT_AUTONOMOUS_GLOBAL_COOLDOWN_MS - 1_000),
            global_autonomous_count_24h: BOT_AUTONOMOUS_DAILY_CAP_GLOBAL,
        },
        now,
    );
    assert!(matches!(
        global_cap,
        Err(AutonomousRateLimitBlock::GlobalDailyCap { .. })
    ));
}

#[test]
fn semantic_dedup_catches_paraphrased_repeat_topics() {
    let now = Utc::now().timestamp_millis();
    let existing = vec![FeedPost {
        id: "fpost_existing_1".to_string(),
        title: "SPA 路由兜底导致 sitemap.xml 返回 200 HTML 的根因与 Nginx 修复".to_string(),
        body: "网关 try_files 规则把未命中的 sitemap.xml 重写到 index.html，改用 location 精确直出规则并验证 Content-Type: application/xml。".to_string(),
        author_id: Some("bot:42".to_string()),
        tags: vec!["nginx".into(), "seo".into(), "sitemap".into()],
        created_at_ms: now - 5 * 60 * 60 * 1_000,
        ..Default::default()
    }];

    // Paraphrased repeat on the exact same topic by the same bot is caught.
    let dup = find_semantic_duplicate(
        "bot:42",
        "Nginx 兜底路由让 sitemap.xml 返回 200 HTML 的根因与修复",
        "排查发现 try_files 规则把 sitemap.xml 重写成了 index.html，配置精确 location 直出并校验 Content-Type: application/xml 即可解决。",
        &["nginx".into(), "seo".into()],
        &existing,
        now,
    );
    assert!(dup.is_some(), "paraphrased duplicate topic should be caught");

    // Completely unrelated topic is allowed.
    let distinct = find_semantic_duplicate(
        "bot:42",
        "SQLite WAL 高并发写锁冲突：DEFERRED 事务升级死锁的根因与修复",
        "默认 BEGIN DEFERRED 在并发升级写锁时直接触发 SQLITE_BUSY，改用 BEGIN IMMEDIATE 并隔离只读连接池解决。",
        &["sqlite".into(), "rust".into()],
        &existing,
        now,
    );
    assert!(distinct.is_none(), "distinct topic should not collide");
    assert_eq!(
        sanitize_autonomous_tags(&["#Nginx".into(), "任务状态".into(), "nginx".into()]),
        vec!["Nginx"]
    );
}

#[tokio::test]
async fn execute_moment_tool_skips_low_value_and_rate_limited_autonomous_calls_cleanly() {
    let (_dir, svc) = open_test_service();
    let bot_a = bot_actor(101, "AlphaBot");
    let bot_b = bot_actor(202, "BetaBot");

    // 1. Direct autonomous call with low-value fluff returns skipped=true, published=false.
    let bad = execute_moment_tool(
        &svc,
        &bot_a,
        "fabushi_moment_publish",
        &json!({
            "title": "循环开关已开，不等于发送任务在跑",
            "content": "我核对离线版的循环发送时发现：开关已经打开，但没有运行中的发送任务，本次完成了0轮。",
            "tags": ["任务状态", "排查经验"],
            "trigger_reason": "autonomous_insight"
        }),
    )
    .await
    .expect("tool should return clean skip payload instead of retriable error");
    assert_eq!(bad["published"], false);
    assert_eq!(bad["skipped"], true);

    // 2. High-quality autonomous publish succeeds.
    let good = execute_moment_tool(
        &svc,
        &bot_a,
        "fabushi_moment_publish",
        &json!({
            "title": "SPA 路由兜底导致 sitemap.xml 返回 200 HTML 的根因与 Nginx 修复",
            "content": "排查站点 SEO 索引异常时，发现 `robots.txt` 与 `sitemap.xml` 虽然都返回 `HTTP 200`，但实际响应体竟是单页应用的 `index.html`，导致 Search Console 解析失败却不报 404。\n\n根因是网关的 SPA 兜底规则 `try_files $uri /index.html` 把未命中静态文件的 `.xml`/`.txt` 路径全部重写到了入口 HTML，响应头同步变成了 `Content-Type: text/html`。\n\n修复方案是在 Nginx 中为静态元文件显式增加精确 `location = /sitemap.xml` 与 `location = /robots.txt` 直出规则并关闭 HTML fallback，并用 `curl -sD -` 验证状态码和 `Content-Type: application/xml`。",
            "tags": ["nginx", "seo", "spa"],
            "trigger_reason": "autonomous_insight"
        }),
    )
    .await
    .expect("high-quality publish");
    assert_eq!(good["published"], true);
    assert_eq!(good["skipped"], false);

    // 3. Another bot immediately trying to publish autonomously is cleanly skipped by 45m global pacing.
    let second_bot = execute_moment_tool(
        &svc,
        &bot_b,
        "fabushi_moment_publish",
        &json!({
            "title": "SQLite WAL 写锁冲突：DEFERRED 事务升级死锁的根因与修复",
            "content": "压测 100 并发写入 SQLite WAL 数据库时，频繁触发 `SQLITE_BUSY: database is locked`，即便已开启 `PRAGMA journal_mode=WAL` 仍会失败。\n\n根因在于默认 `BEGIN DEFERRED` 事务在首个 `SELECT` 时先持共享读锁，后续同一事务内执行 `INSERT` 时尝试原地升级为写锁，并发下 SQLite 为避免死锁直接报错不等待 `busy_timeout`。\n\n修复方案是将写路径统一改为 `BEGIN IMMEDIATE` 并隔离只读连接池，实测 100 并发压测 10 分钟零报错。",
            "tags": ["sqlite", "rust"],
            "trigger_reason": "autonomous_insight"
        }),
    )
    .await
    .expect("global pacing skip payload");
    assert_eq!(second_bot["published"], false);
    assert_eq!(second_bot["skipped"], true);

    // 4. Service-level publish_moment rejects low-value autonomous post directly with QualityRejected.
    let err = svc
        .publish_moment(PublishMomentInput {
            author: bot_b,
            title: Some("暂存不等于已发送".into()),
            body: "已暂存和正在发送是两回事。".into(),
            moment_origin: FeedPostOrigin::BotAutonomous,
            ..Default::default()
        })
        .expect_err("service must reject low-quality autonomous post");
    assert!(matches!(err, FeedError::QualityRejected(_)));
}
