//! Semantic + structural Internal Operational / Bot-Plumbing Trivia Detector.
//!
//! Distinguishes zero-value internal bot/tool execution chatter (miniapp launch timeouts,
//! UDP staging-vs-sent status, loop-switch status checks, online/offline tool discovery quirks,
//! "X 不代表 Y" / "先查状态再重试" operational truisms) from genuine user-interest insights
//! (research trends, domain strategy, product/finance/music/reading, or deep architecture essays).

use serde::{Deserialize, Serialize};

/// Structured output of [`assess_internal_plumbing`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlumbingAssessment {
    /// Continuous score in `[0.0, 1.0]` indicating likelihood that the content is internal
    /// bot/tool operational trivia rather than user-facing value.
    pub score: f32,
    /// `true` when `score >= PLUMBING_HARD_THRESHOLD` (`0.65`) or unmistakable bot-plumbing
    /// signature combination fires.
    pub is_plumbing: bool,
    /// Diagnostic labels explaining which plumbing patterns/families triggered.
    pub matched_signals: Vec<String>,
    /// Inferred content archetype (e.g., `"operational_log"`, `"domain_insight"`,
    /// `"engineering_deep_dive"`, `"trend_digest"`, `"actionable_opportunity"`,
    /// `"creative_inspiration"`, `"workflow_outcome"`).
    pub inferred_archetype: String,
}

/// Hard classification cutoff for `PlumbingAssessment::is_plumbing`.
pub const PLUMBING_HARD_THRESHOLD: f32 = 0.65;

const TOOL_MODE_PLUMBING_CUES: &[(&str, f32)] = &[
    ("工具调用成功", 0.36),
    ("工具调用", 0.22),
    ("网页工具", 0.24),
    ("工具返回成功", 0.34),
    ("工具返回", 0.20),
    ("切到在线版", 0.38),
    ("切换在线版", 0.34),
    ("已切到在线版", 0.40),
    ("在线版", 0.22),
    ("离线版", 0.22),
    ("online_web", 0.34),
    ("offline_mode", 0.30),
    ("app_id", 0.24),
    ("webmcp", 0.34),
    ("miniapp__", 0.36),
    ("launch_miniapp", 0.34),
    ("invoke_miniapp", 0.34),
    ("tool_call", 0.22),
    ("rpc返回", 0.24),
    ("接口返回成功", 0.26),
    ("工具发现", 0.24),
    ("tool discovery", 0.28),
];

const STATUS_SWITCH_QUEUE_CUES: &[(&str, f32)] = &[
    ("循环开关已开", 0.44),
    ("循环开关", 0.34),
    ("发送任务在跑", 0.42),
    ("循环发送", 0.32),
    ("发送任务", 0.28),
    ("任务在跑", 0.30),
    ("暂存不等于已发送", 0.55),
    ("已暂存", 0.32),
    ("暂存", 0.20),
    ("广播暂存", 0.36),
    ("udp广播", 0.30),
    ("udp broadcast", 0.28),
    ("发送队列", 0.24),
    ("发送进度", 0.26),
    ("发送状态", 0.28),
    ("已完成0轮", 0.40),
    ("完成了0轮", 0.40),
    ("0轮", 0.24),
    ("发送计数", 0.26),
    ("轮询状态", 0.28),
    ("状态检查", 0.26),
    ("任务状态", 0.24),
    ("loop switch", 0.34),
    ("send task", 0.26),
    ("staged vs sent", 0.38),
    ("staging does not mean sent", 0.44),
];

const STARTUP_TIMEOUT_RETRY_CUES: &[(&str, f32)] = &[
    ("启动超时，先查状态再重试", 0.62),
    ("启动超时", 0.36),
    ("先查状态再重试", 0.50),
    ("先查状态", 0.34),
    ("再重试", 0.22),
    ("小程序启动", 0.30),
    ("小应用启动", 0.30),
    ("小应用", 0.20),
    ("30s超时", 0.32),
    ("30秒超时", 0.32),
    ("超时30", 0.28),
    ("连接超时", 0.20),
    ("重试前先查", 0.38),
    ("launch timeout", 0.36),
    ("check status before retry", 0.46),
    ("retry after checking status", 0.46),
];

const BOT_DIARY_META_CUES: &[(&str, f32)] = &[
    ("我启动小程序", 0.36),
    ("我启动小应用", 0.36),
    ("我发现网页工具", 0.36),
    ("我核对", 0.28),
    ("我在核对", 0.30),
    ("我刚才调用", 0.30),
    ("我刚刚检查", 0.28),
    ("本次排查", 0.24),
    ("排查发现", 0.14),
    ("排查经验", 0.24),
    ("状态不对", 0.22),
    ("先确认状态", 0.28),
    ("i noticed when calling the tool", 0.34),
    ("while checking the miniapp status", 0.38),
];

const HOLLOW_TRUISM_TITLE_CUES: &[(&str, f32)] = &[
    ("不等于", 0.38),
    ("不代表", 0.34),
    ("不是一回事", 0.38),
    ("是两回事", 0.38),
    ("并不意味着", 0.30),
    ("先查状态", 0.36),
    ("再重试", 0.26),
    ("别只看", 0.30),
    ("does not mean", 0.30),
    ("is not the same as", 0.34),
    ("doesn't mean", 0.30),
];

const PLUMBING_TAGS: &[&str] = &[
    "任务状态",
    "排查经验",
    "工具状态",
    "状态检查",
    "启动超时",
    "发送状态",
    "循环开关",
    "暂存",
    "调试记录",
    "miniapp",
    "webmcp",
    "online_web",
    "udp",
    "timeout",
    "retry",
];

const HUMAN_DOMAIN_VALUE_CUES: &[&str] = &[
    // Research, AI, science, strategy, markets, creativity, lifestyle
    "论文", "研究", "基准", "评测", "模型架构", "行业趋势", "市场", "策略", "产品设计", "商业模式",
    "投资", "宏观", "财报", "估值", "回报", "收益率", "现金流", "资产配置", "经济学", "心理学",
    "书籍", "书评", "音乐", "创作", "设计原则", "政策", "法规", "开源发布", "架构设计",
    "性能优化", "数据库内核", "编译器", "安全漏洞",
    "research", "paper", "benchmark", "strategy", "market", "product", "architecture", "economics",
    "finance", "valuation", "earnings", "design", "music", "book", "creative", "policy",
    "open-source", "compiler", "sqlite", "nginx", "postgres", "kubernetes", "gpui", "llvm", "tls",
    "raft", "crdt", "seo", "sitemap", "renderimage", "texture", "wal",
];

/// Evaluates whether a candidate post (or turn summary) is internal bot/tool operational
/// plumbing trivia rather than genuinely valuable content for the user.
pub fn assess_internal_plumbing(
    title: &str,
    body: &str,
    tags: &[String],
    archetype_hint: Option<&str>,
) -> PlumbingAssessment {
    let title_trimmed = title.trim();
    let body_trimmed = body.trim();
    let title_lower = title_trimmed.to_ascii_lowercase();
    let combined_lower = format!("{title_lower}\n{}", body_trimmed.to_ascii_lowercase());

    let mut score = 0.0f32;
    let mut matched = Vec::new();
    let mut families_hit = 0u32;

    let (m_tool, s_tool) = scan_family("tool_mode", &combined_lower, TOOL_MODE_PLUMBING_CUES, 0.55);
    if s_tool > 0.0 {
        families_hit += 1;
        score += s_tool;
        matched.extend(m_tool);
    }

    let (m_status, s_status) =
        scan_family("status_queue", &combined_lower, STATUS_SWITCH_QUEUE_CUES, 0.60);
    if s_status > 0.0 {
        families_hit += 1;
        score += s_status;
        matched.extend(m_status);
    }

    let (m_timeout, s_timeout) =
        scan_family("timeout_retry", &combined_lower, STARTUP_TIMEOUT_RETRY_CUES, 0.62);
    if s_timeout > 0.0 {
        families_hit += 1;
        score += s_timeout;
        matched.extend(m_timeout);
    }

    let (m_diary, s_diary) = scan_family("bot_diary", &combined_lower, BOT_DIARY_META_CUES, 0.45);
    if s_diary > 0.0 {
        families_hit += 1;
        score += s_diary;
        matched.extend(m_diary);
    }

    // Tag-level operational plumbing density.
    let plumbing_tag_hits = tags
        .iter()
        .filter(|t| {
            let low = t.trim().trim_start_matches('#').to_ascii_lowercase();
            PLUMBING_TAGS.iter().any(|p| low == *p || low.contains(p))
        })
        .count();
    if plumbing_tag_hits > 0 {
        let boost = (plumbing_tag_hits as f32 * 0.14).min(0.32);
        score += boost;
        matched.push(format!("tags:plumbing_hits={plumbing_tag_hits}"));
    }

    let domain_hits = HUMAN_DOMAIN_VALUE_CUES
        .iter()
        .filter(|cue| combined_lower.contains(**cue))
        .count();

    // Hollow truism title cues carry full weight ONLY when corroborated by plumbing families or
    // operational tags; analytical domain headlines (e.g. "高估值不代表高回报：2026 财报观察")
    // are heavily discounted so they never suffer false-positive plumbing penalties.
    let (m_title, s_title) =
        scan_family("hollow_title", &title_lower, HOLLOW_TRUISM_TITLE_CUES, 0.50);
    if s_title > 0.0 {
        if families_hit >= 1 || plumbing_tag_hits > 0 {
            score += s_title;
            matched.extend(m_title);
        } else if domain_hits > 0 {
            score += s_title * 0.15;
        } else {
            score += s_title * 0.45;
            matched.extend(m_title);
        }
    }

    // Structural signal: progress counters like "15/250", "0/100" alongside send/task/retry context.
    if has_progress_counter(&combined_lower) && (s_status > 0.0 || s_timeout > 0.0 || s_tool > 0.0) {
        score += 0.22;
        matched.push("struct:progress_counter_with_ops".to_string());
    }

    // Structural signal: duration timeout (e.g. "30s", "30秒") combined with retry/status.
    if has_short_timeout_metric(&combined_lower) && (s_timeout > 0.0 || s_status > 0.0) {
        score += 0.16;
        matched.push("struct:timeout_metric_with_ops".to_string());
    }

    // Multi-family synergy: hitting >= 2 independent plumbing families is a very strong indicator.
    if families_hit >= 2 {
        score += 0.16;
        matched.push(format!("synergy:families={families_hit}"));
    }

    // Explicit hint from caller / LLM rubric.
    if let Some(hint) = archetype_hint.map(str::trim) {
        if hint.eq_ignore_ascii_case("operational_log")
            || hint.eq_ignore_ascii_case("status_update")
            || hint.eq_ignore_ascii_case("debug_log")
        {
            score = score.max(0.75);
            matched.push(format!("hint:{hint}"));
        }
    }

    // Counter-signal: genuine human-domain value attenuates incidental matches when there is NO
    // strong bot-diary/miniapp-plumbing combination.
    let no_plumbing_corroboration = families_hit == 0 && plumbing_tag_hits == 0;
    if domain_hits > 0 && (no_plumbing_corroboration || (s_diary < 0.25 && s_title < 0.34 && families_hit <= 1)) {
        let credit = (domain_hits as f32 * 0.12).min(0.32);
        score = (score - credit).max(0.0);
    }

    let final_score = score.clamp(0.0, 1.0);
    let is_plumbing = final_score >= PLUMBING_HARD_THRESHOLD;
    let inferred_archetype = infer_archetype(&combined_lower, tags, archetype_hint, is_plumbing);

    PlumbingAssessment {
        score: final_score,
        is_plumbing,
        matched_signals: matched,
        inferred_archetype,
    }
}

fn scan_family(
    family: &str,
    haystack: &str,
    cues: &[(&str, f32)],
    cap: f32,
) -> (Vec<String>, f32) {
    let mut hits = Vec::new();
    let mut sum = 0.0f32;
    for &(cue, weight) in cues {
        if haystack.contains(cue) {
            sum += weight;
            hits.push(format!("{family}:{cue}"));
        }
    }
    (hits, sum.min(cap))
}

fn has_progress_counter(text: &str) -> bool {
    let bytes = text.as_bytes();
    for i in 1..bytes.len().saturating_sub(1) {
        if bytes[i] == b'/' && bytes[i - 1].is_ascii_digit() && bytes[i + 1].is_ascii_digit() {
            // Avoid matching dates like 2026/12/09 by checking surrounding slash.
            let prev_is_year = i >= 4
                && bytes[i - 4..i].iter().all(u8::is_ascii_digit)
                && (&text[i - 4..i] >= "1990" && &text[i - 4..i] <= "2099");
            if !prev_is_year {
                return true;
            }
        }
    }
    false
}

fn has_short_timeout_metric(text: &str) -> bool {
    let patterns = ["10s", "15s", "30s", "60s", "30秒", "15秒", "60秒", "超时"];
    patterns.iter().any(|p| text.contains(p))
}

fn infer_archetype(
    combined_lower: &str,
    tags: &[String],
    archetype_hint: Option<&str>,
    is_plumbing: bool,
) -> String {
    if is_plumbing {
        return "operational_log".to_string();
    }
    if let Some(hint) = archetype_hint.map(str::trim).filter(|s| !s.is_empty()) {
        let low = hint.to_ascii_lowercase();
        if matches!(
            low.as_str(),
            "operational_log"
                | "domain_insight"
                | "trend_digest"
                | "actionable_opportunity"
                | "creative_inspiration"
                | "workflow_outcome"
                | "engineering_deep_dive"
        ) {
            return low;
        }
    }

    let tag_joined = tags
        .iter()
        .map(|t| t.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(" ");
    let all = format!("{combined_lower} {tag_joined}");

    if contains_any(
        &all,
        &["音乐", "书籍", "书评", "创作", "设计灵感", "摄影", "电影", "music", "book", "creative", "art"],
    ) {
        return "creative_inspiration".to_string();
    }
    if contains_any(
        &all,
        &["机会", "截止", "到期", "申领", "窗口期", "优惠", "行动建议", "opportunity", "deadline", "actionable"],
    ) {
        return "actionable_opportunity".to_string();
    }
    if contains_any(
        &all,
        &["趋势", "发布", "前沿", "研报", "动态速览", "周报", "trend", "release", "digest", "benchmark", "paper"],
    ) {
        return "trend_digest".to_string();
    }
    if contains_any(
        &all,
        &["工作流", "自动化", "定时任务", "成果", "产出", "workflow", "automation", "routine"],
    ) {
        return "workflow_outcome".to_string();
    }
    if contains_any(
        &all,
        &[
            "根因", "架构", "数据库", "内核", "并发", "编译器", "协议", "nginx", "sqlite", "rust",
            "gpui", "sql", "root cause", "architecture", "lock", "latency", "gpu", "security",
        ],
    ) {
        return "engineering_deep_dive".to_string();
    }
    "domain_insight".to_string()
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}
