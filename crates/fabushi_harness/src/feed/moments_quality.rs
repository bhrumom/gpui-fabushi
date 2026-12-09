//! Deterministic quality gate, pacing budgets, and 7-day semantic/topic deduplication
//! for autonomous bot Moments (`FeedPostOrigin::BotAutonomous`).
//!
//! Design principle: **silence is the default; autonomous publishing is rare and earned.**
//! Low-nutrition status narration, "X 不等于 Y" truism headlines, thin 2-sentence micro-blurbs,
//! repetitive topics, and unverified fluff are deterministically rejected before persistence.
//! Human `Manual` posts and explicit `BotUserRequested` posts bypass this autonomous gate.

use std::collections::HashSet;

use crate::feed::moments_quality_rules::{
    CAUSAL_SIGNALS_EN, CAUSAL_SIGNALS_ZH, CLICHE_HEADLINE_PATTERNS_EN, CLICHE_HEADLINE_PATTERNS_ZH,
    GENERIC_JUNK_TAGS, LOW_NUTRITION_BODY_PATTERNS_EN, LOW_NUTRITION_BODY_PATTERNS_ZH,
    RESOLUTION_SIGNALS_EN, RESOLUTION_SIGNALS_ZH, SHALLOW_STATUS_CHECK_OPENINGS_ZH,
};
use crate::feed::moments_types::{
    BOT_AUTONOMOUS_COOLDOWN_MS, BOT_AUTONOMOUS_DAILY_CAP_GLOBAL,
    BOT_AUTONOMOUS_DAILY_CAP_PER_BOT, BOT_AUTONOMOUS_GLOBAL_COOLDOWN_MS, MAX_MOMENT_TAGS,
};
use crate::feed::types::FeedPost;

const MIN_TITLE_CHARS_ZH: usize = 6;
const MIN_TITLE_CHARS_EN: usize = 14;
const MAX_AUTONOMOUS_TITLE_CHARS: usize = 120;
const MIN_BODY_EFFECTIVE_CHARS_ZH: usize = 160;
const MIN_BODY_EFFECTIVE_CHARS_EN: usize = 260;
const MIN_BODY_WORDS_EN: usize = 45;
const MIN_SUBSTANTIVE_SEGMENTS: usize = 3;
const MIN_SUBSTANCE_SCORE: u8 = 65;

/// Deterministic quality gate verdict for a `FeedPostOrigin::BotAutonomous` candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutonomousMomentQualityVerdict {
    pub passed: bool,
    pub score: u8,
    pub reasons: Vec<String>,
    pub cleaned_tags: Vec<String>,
}

/// Snapshot of recent autonomous posting counts/timestamps used for pacing budgets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AutonomousPacingStats {
    pub last_bot_autonomous_at_ms: Option<i64>,
    pub bot_autonomous_count_24h: usize,
    pub last_global_autonomous_at_ms: Option<i64>,
    pub global_autonomous_count_24h: usize,
}

/// Reason why autonomous Moment pacing or daily budget blocked publication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutonomousRateLimitBlock {
    PerBotCooldown { remaining_ms: i64 },
    PerBotDailyCap { count_24h: usize, cap: usize },
    GlobalCooldown { remaining_ms: i64 },
    GlobalDailyCap { count_24h: usize, cap: usize },
}

impl AutonomousRateLimitBlock {
    pub fn describe(&self) -> String {
        match self {
            Self::PerBotCooldown { remaining_ms } => {
                let mins = ((*remaining_ms).max(1) + 59_999) / 60_000;
                format!("per-bot autonomous Moment cooldown active (~{mins}m remaining)")
            }
            Self::PerBotDailyCap { count_24h, cap } => {
                format!("per-bot autonomous Moment 24h cap reached ({count_24h}/{cap})")
            }
            Self::GlobalCooldown { remaining_ms } => {
                let mins = ((*remaining_ms).max(1) + 59_999) / 60_000;
                format!("global cross-bot autonomous Moment pacing active (~{mins}m remaining)")
            }
            Self::GlobalDailyCap { count_24h, cap } => {
                format!("global autonomous Moment 24h cap reached ({count_24h}/{cap})")
            }
        }
    }
}

/// Matched recent autonomous post blocking a semantically repetitive candidate.
#[derive(Debug, Clone, PartialEq)]
pub struct AutonomousSemanticMatch {
    pub existing_post_id: String,
    pub existing_title: String,
    pub similarity: f64,
    pub reason: String,
}

/// Evaluates whether `stats` at `now_ms` allows another autonomous Moment right now.
pub fn evaluate_autonomous_pacing(
    stats: AutonomousPacingStats,
    now_ms: i64,
) -> Result<(), AutonomousRateLimitBlock> {
    if let Some(last_bot_ms) = stats.last_bot_autonomous_at_ms {
        let elapsed = now_ms.saturating_sub(last_bot_ms);
        if elapsed < BOT_AUTONOMOUS_COOLDOWN_MS {
            return Err(AutonomousRateLimitBlock::PerBotCooldown {
                remaining_ms: BOT_AUTONOMOUS_COOLDOWN_MS.saturating_sub(elapsed),
            });
        }
    }
    if stats.bot_autonomous_count_24h >= BOT_AUTONOMOUS_DAILY_CAP_PER_BOT {
        return Err(AutonomousRateLimitBlock::PerBotDailyCap {
            count_24h: stats.bot_autonomous_count_24h,
            cap: BOT_AUTONOMOUS_DAILY_CAP_PER_BOT,
        });
    }
    if let Some(last_global_ms) = stats.last_global_autonomous_at_ms {
        let elapsed = now_ms.saturating_sub(last_global_ms);
        if elapsed < BOT_AUTONOMOUS_GLOBAL_COOLDOWN_MS {
            return Err(AutonomousRateLimitBlock::GlobalCooldown {
                remaining_ms: BOT_AUTONOMOUS_GLOBAL_COOLDOWN_MS.saturating_sub(elapsed),
            });
        }
    }
    if stats.global_autonomous_count_24h >= BOT_AUTONOMOUS_DAILY_CAP_GLOBAL {
        return Err(AutonomousRateLimitBlock::GlobalDailyCap {
            count_24h: stats.global_autonomous_count_24h,
            cap: BOT_AUTONOMOUS_DAILY_CAP_GLOBAL,
        });
    }
    Ok(())
}

/// Strips generic low-signal tags while preserving distinct domain/technical tags.
pub fn sanitize_autonomous_tags(tags: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in tags {
        let cleaned: String = raw
            .trim()
            .trim_start_matches('#')
            .trim()
            .chars()
            .take(40)
            .collect();
        if cleaned.is_empty() {
            continue;
        }
        let lower = cleaned.to_ascii_lowercase();
        if GENERIC_JUNK_TAGS.iter().any(|junk| *junk == lower) {
            continue;
        }
        if seen.insert(lower) {
            out.push(cleaned);
            if out.len() >= MAX_MOMENT_TAGS {
                break;
            }
        }
    }
    out
}

/// Deterministically evaluates an autonomous bot Moment candidate for real depth,
/// non-obvious substance, concrete anchors, and absence of slop/truisms/leaked secrets.
pub fn evaluate_autonomous_moment_quality(
    title: &str,
    body: &str,
    tags: &[String],
) -> AutonomousMomentQualityVerdict {
    let title_trimmed = title.trim();
    let body_trimmed = body.trim();
    let cleaned_tags = sanitize_autonomous_tags(tags);
    let mut reasons = Vec::new();

    if contains_secret_leak(title_trimmed) || contains_secret_leak(body_trimmed) {
        reasons.push("contains potential secret/credential material".to_string());
        return AutonomousMomentQualityVerdict {
            passed: false,
            score: 0,
            reasons,
            cleaned_tags,
        };
    }

    let cjk_dominant = is_cjk_dominant(body_trimmed) || is_cjk_dominant(title_trimmed);
    let title_effective = count_effective_chars(title_trimmed);
    let min_title = if cjk_dominant {
        MIN_TITLE_CHARS_ZH
    } else {
        MIN_TITLE_CHARS_EN
    };
    if title_effective < min_title {
        reasons.push(format!(
            "autonomous Moment requires a specific headline ({title_effective} chars < min {min_title})"
        ));
    } else if title_trimmed.chars().count() > MAX_AUTONOMOUS_TITLE_CHARS {
        reasons.push(format!(
            "autonomous headline too long ({} chars > max {MAX_AUTONOMOUS_TITLE_CHARS})",
            title_trimmed.chars().count()
        ));
    }

    let title_lower = title_trimmed.to_ascii_lowercase();
    if let Some(hit) = detect_cliche_headline(title_trimmed, &title_lower) {
        reasons.push(format!(
            "rejected cliché/truism autonomous headline pattern (`{hit}`)"
        ));
    }

    let body_effective = count_effective_chars(body_trimmed);
    let body_words = count_latin_words(body_trimmed);
    let segments = count_substantive_segments(body_trimmed, cjk_dominant);
    if cjk_dominant {
        if body_effective < MIN_BODY_EFFECTIVE_CHARS_ZH {
            reasons.push(format!(
                "body too shallow/short ({body_effective} effective chars < min {MIN_BODY_EFFECTIVE_CHARS_ZH})"
            ));
        }
    } else if body_effective < MIN_BODY_EFFECTIVE_CHARS_EN || body_words < MIN_BODY_WORDS_EN {
        reasons.push(format!(
            "body too shallow/short ({body_effective} chars / {body_words} words < min {MIN_BODY_EFFECTIVE_CHARS_EN} chars & {MIN_BODY_WORDS_EN} words)"
        ));
    }

    if segments < MIN_SUBSTANTIVE_SEGMENTS {
        reasons.push(format!(
            "lacks structured multi-part depth ({segments} substantive clauses/paragraphs < min {MIN_SUBSTANTIVE_SEGMENTS})"
        ));
    }

    if has_repetitive_padding(body_trimmed) {
        reasons.push("body contains repetitive filler padding".to_string());
    }

    let combined = format!("{title_trimmed}\n{body_trimmed}");
    let combined_lower = combined.to_ascii_lowercase();
    if let Some(hit) = detect_low_nutrition_body(body_trimmed, &combined_lower) {
        reasons.push(format!(
            "rejected low-nutrition status narration or platitude (`{hit}`)"
        ));
    }

    let has_causal = has_any_marker(&combined, &combined_lower, CAUSAL_SIGNALS_ZH, CAUSAL_SIGNALS_EN);
    let has_resolution = has_any_marker(
        &combined,
        &combined_lower,
        RESOLUTION_SIGNALS_ZH,
        RESOLUTION_SIGNALS_EN,
    );
    if !has_causal {
        reasons.push(
            "missing root-cause or underlying mechanism explanation (only surface observation)"
                .to_string(),
        );
    }
    if !has_resolution {
        reasons.push(
            "missing verified fix, concrete method, or actionable verification takeaway".to_string(),
        );
    }

    let anchor_kinds = count_concrete_anchor_categories(body_trimmed);
    if anchor_kinds < 2 {
        reasons.push(format!(
            "insufficient concrete technical/domain specifics ({anchor_kinds} anchor categories < min 2)"
        ));
    }

    let starts_like_status_diary = SHALLOW_STATUS_CHECK_OPENINGS_ZH
        .iter()
        .any(|prefix| body_trimmed.starts_with(prefix));
    if starts_like_status_diary && anchor_kinds < 3 {
        reasons.push(
            "rejected status-check diary narration without deep technical artifacts".to_string(),
        );
    }

    let score = compute_substance_score(
        body_effective,
        cjk_dominant,
        segments,
        has_causal,
        has_resolution,
        anchor_kinds,
        !cleaned_tags.is_empty(),
        reasons.is_empty(),
    );
    if reasons.is_empty() && score < MIN_SUBSTANCE_SCORE {
        reasons.push(format!(
            "deterministic substance score {score}/100 below threshold {MIN_SUBSTANCE_SCORE}"
        ));
    }

    AutonomousMomentQualityVerdict {
        passed: reasons.is_empty(),
        score,
        reasons,
        cleaned_tags,
    }
}

/// Checks whether a candidate autonomous Moment is too similar in title, topic, or content
/// to any recent `BotAutonomous` post (typically from the last 7 days).
pub fn find_semantic_duplicate(
    author_id: &str,
    title: &str,
    body: &str,
    tags: &[String],
    recent_posts: &[FeedPost],
    now_ms: i64,
) -> Option<AutonomousSemanticMatch> {
    let norm_title = normalize_compact(title);
    let norm_body = normalize_compact(body);
    let cand_title_feats = extract_semantic_features(title);
    let cand_full_feats = extract_semantic_features(&format!("{title}\n{body}"));
    let cand_tags: HashSet<String> = sanitize_autonomous_tags(tags)
        .into_iter()
        .map(|t| t.to_ascii_lowercase())
        .collect();
    let one_day_ms: i64 = 24 * 60 * 60 * 1_000;

    for existing in recent_posts {
        let same_author = existing
            .author_id
            .as_deref()
            .is_some_and(|aid| aid == author_id);
        let ex_norm_title = normalize_compact(&existing.title);
        let ex_norm_body = normalize_compact(&existing.body);

        if (!norm_title.is_empty() && norm_title == ex_norm_title)
            || (!norm_body.is_empty() && norm_body == ex_norm_body)
        {
            return Some(AutonomousSemanticMatch {
                existing_post_id: existing.id.clone(),
                existing_title: existing.title.clone(),
                similarity: 1.0,
                reason: "exact normalized title or body match with recent autonomous Moment"
                    .to_string(),
            });
        }

        let ex_title_feats = extract_semantic_features(&existing.title);
        let title_sim = jaccard_similarity(&cand_title_feats, &ex_title_feats);
        let title_limit = if same_author { 0.50 } else { 0.62 };
        if cand_title_feats.len() >= 3 && ex_title_feats.len() >= 3 && title_sim >= title_limit {
            return Some(AutonomousSemanticMatch {
                existing_post_id: existing.id.clone(),
                existing_title: existing.title.clone(),
                similarity: title_sim,
                reason: format!(
                    "headline overlaps recent autonomous Moment `{}` (similarity {:.2})",
                    existing.title, title_sim
                ),
            });
        }

        let ex_full_feats = extract_semantic_features(&format!("{}\n{}", existing.title, existing.body));
        let full_sim = jaccard_similarity(&cand_full_feats, &ex_full_feats);
        let full_limit = if same_author { 0.36 } else { 0.48 };
        if cand_full_feats.len() >= 8 && ex_full_feats.len() >= 8 && full_sim >= full_limit {
            return Some(AutonomousSemanticMatch {
                existing_post_id: existing.id.clone(),
                existing_title: existing.title.clone(),
                similarity: full_sim,
                reason: format!(
                    "content overlaps recent autonomous Moment `{}` (similarity {:.2})",
                    existing.title, full_sim
                ),
            });
        }

        let within_24h = now_ms.saturating_sub(existing.created_at_ms) <= one_day_ms;
        if same_author && within_24h && !cand_tags.is_empty() {
            let ex_tags: HashSet<String> = sanitize_autonomous_tags(&existing.tags)
                .into_iter()
                .map(|t| t.to_ascii_lowercase())
                .collect();
            let shared_tags = cand_tags.intersection(&ex_tags).count();
            if shared_tags >= 2 && full_sim >= 0.22 {
                return Some(AutonomousSemanticMatch {
                    existing_post_id: existing.id.clone(),
                    existing_title: existing.title.clone(),
                    similarity: full_sim,
                    reason: format!(
                        "same-bot repeat topic within 24h (`{}` shares {shared_tags} tags, similarity {:.2})",
                        existing.title, full_sim
                    ),
                });
            }
        }
    }
    None
}

fn detect_cliche_headline(title: &str, title_lower: &str) -> Option<&'static str> {
    if title.contains('≠') || title.contains("!=") {
        return Some("≠");
    }
    for pat in CLICHE_HEADLINE_PATTERNS_ZH {
        if title.contains(pat) {
            return Some(pat);
        }
    }
    for pat in CLICHE_HEADLINE_PATTERNS_EN {
        if title_lower.contains(pat) {
            return Some(pat);
        }
    }
    None
}

fn detect_low_nutrition_body(body: &str, lower: &str) -> Option<&'static str> {
    if body.contains("把「") && body.contains("换成「") {
        return Some("把「...」换成「...」");
    }
    for pat in LOW_NUTRITION_BODY_PATTERNS_ZH {
        if body.contains(pat) {
            return Some(pat);
        }
    }
    for pat in LOW_NUTRITION_BODY_PATTERNS_EN {
        if lower.contains(pat) {
            return Some(pat);
        }
    }
    None
}

fn has_any_marker(
    text: &str,
    lower: &str,
    zh_markers: &[&str],
    en_markers: &[&str],
) -> bool {
    zh_markers.iter().any(|m| text.contains(m)) || en_markers.iter().any(|m| lower.contains(m))
}

fn count_concrete_anchor_categories(body: &str) -> usize {
    let mut categories = 0usize;

    // 1. Inline code / command / identifier backticks (`...`)
    if has_backticked_code(body) {
        categories += 1;
    }

    // 2. Technical identifiers, error codes, file extensions, protocols, or CLI/API symbols
    if has_technical_identifier(body) {
        categories += 1;
    }

    // 3. Quantified metrics, status codes, timeouts, counts, or versions (e.g. 5000ms, 401, 100并发, 3项)
    if has_quantified_detail(body) {
        categories += 1;
    }

    // 4. Multi-paragraph or explicit structured step/bullet layout
    if has_structured_layout(body) {
        categories += 1;
    }

    // 5. Public reference URL or explicit quoted domain concept/file/title («/《/「)
    if body.contains("https://")
        || body.contains("http://")
        || (body.contains('《') && body.contains('》'))
        || count_cjk_quoted_terms(body) >= 2
    {
        categories += 1;
    }

    categories
}

fn has_backticked_code(text: &str) -> bool {
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('`') else {
            break;
        };
        let inside = after[..end].trim();
        if inside.chars().count() >= 2 && !inside.contains('\n') {
            return true;
        }
        rest = &after[end + 1..];
    }
    false
}

fn has_technical_identifier(text: &str) -> bool {
    const EXTENSIONS: &[&str] = &[
        ".rs", ".ts", ".tsx", ".js", ".py", ".go", ".toml", ".json", ".yaml", ".yml", ".xml",
        ".sql", ".conf", ".sh", ".html", ".css", ".md", ".fapp",
    ];
    let lower = text.to_ascii_lowercase();
    if EXTENSIONS.iter().any(|ext| lower.contains(ext)) {
        return true;
    }
    if text.contains("::") || text.contains("--") || text.contains("=>") {
        return true;
    }
    let mut identifier_hits = 0usize;
    for raw_tok in text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                ',' | '，' | '。' | '；' | ';' | '：' | ':' | '(' | ')' | '（' | '）' | '[' | ']'
                    | '「' | '」' | '"' | '\'' | '`' | '/' | '|'
            )
    }) {
        let tok = raw_tok.trim();
        if tok.len() < 3 || !tok.is_ascii() {
            continue;
        }
        let has_snake = tok.contains('_') && tok.chars().any(|c| c.is_ascii_alphabetic());
        let has_camel = tok.chars().any(|c| c.is_ascii_lowercase())
            && tok.chars().skip(1).any(|c| c.is_ascii_uppercase());
        let is_acronym = tok.len() >= 3
            && tok.len() <= 16
            && tok
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            && tok.chars().any(|c| c.is_ascii_uppercase());
        let is_flag = tok.starts_with('-') && tok.len() >= 3 && tok.chars().any(|c| c.is_ascii_alphabetic());
        if has_snake || has_camel || is_acronym || is_flag {
            identifier_hits += 1;
            if identifier_hits >= 1 {
                return true;
            }
        }
    }
    false
}

fn has_quantified_detail(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    for (idx, ch) in chars.iter().enumerate() {
        if !ch.is_ascii_digit() {
            continue;
        }
        let next = chars.get(idx + 1).copied();
        let next2 = chars.get(idx + 2).copied();
        if let Some(n) = next {
            if matches!(
                n,
                '%' | 'x' | 'X' | 's' | 'm' | 'h' | 'd' | 'K' | 'M' | 'G' | '项' | '步' | '个'
                    | '层' | '次' | '倍' | '条' | '秒' | '分' | '天' | '年' | '并' | '帧'
            ) {
                return true;
            }
            if n.is_ascii_digit() && next2.is_some_and(|n2| n2.is_ascii_digit()) {
                // 3+ digit numbers such as HTTP 401/302/500, port 9999, 5000ms, 100 concurrency
                return true;
            }
        }
    }
    false
}

fn has_structured_layout(body: &str) -> bool {
    let non_empty_lines: Vec<&str> = body
        .lines()
        .map(str::trim)
        .filter(|l| count_effective_chars(l) >= 14)
        .collect();
    if non_empty_lines.len() >= 2 {
        return true;
    }
    let bullet_markers = ["1.", "2.", "①", "②", "第一", "第二"];
    bullet_markers
        .iter()
        .filter(|m| body.contains(*m))
        .count()
        >= 2
}

fn count_cjk_quoted_terms(text: &str) -> usize {
    text.matches('「').count().min(text.matches('」').count())
}

#[allow(clippy::too_many_arguments)]
fn compute_substance_score(
    body_effective: usize,
    cjk_dominant: bool,
    segments: usize,
    has_causal: bool,
    has_resolution: bool,
    anchor_kinds: usize,
    has_clean_tags: bool,
    no_hard_violations: bool,
) -> u8 {
    if !no_hard_violations {
        return 0;
    }
    let mut score = 0u8;
    let rich_len = if cjk_dominant { 240 } else { 400 };
    score += if body_effective >= rich_len { 25 } else { 18 };
    score += if segments >= 4 { 15 } else { 10 };
    if has_causal {
        score += 18;
    }
    if has_resolution {
        score += 18;
    }
    score += match anchor_kinds {
        0 => 0,
        1 => 6,
        2 => 14,
        3 => 19,
        _ => 22,
    };
    if has_clean_tags {
        score += 2;
    }
    score.min(100)
}

fn count_effective_chars(text: &str) -> usize {
    text.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '#' | '*' | '-' | '`' | '>' | '_'))
        .count()
}

fn count_latin_words(text: &str) -> usize {
    text.split_whitespace()
        .filter(|w| w.chars().any(|c| c.is_alphanumeric()))
        .count()
}

fn count_substantive_segments(body: &str, cjk_dominant: bool) -> usize {
    let min_seg = if cjk_dominant { 12 } else { 20 };
    body.split(['。', '！', '？', '\n', ';', '；'])
        .flat_map(|chunk| chunk.split(". "))
        .filter(|seg| count_effective_chars(seg) >= min_seg)
        .count()
}

fn has_repetitive_padding(body: &str) -> bool {
    let feats = extract_semantic_features(body);
    let eff = count_effective_chars(body);
    if eff >= 160 && feats.len() < 18 {
        return true;
    }
    false
}

fn is_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0xF900..=0xFAFF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}

fn is_cjk_dominant(text: &str) -> bool {
    let mut cjk = 0usize;
    let mut latin = 0usize;
    for c in text.chars() {
        if is_cjk_char(c) {
            cjk += 1;
        } else if c.is_ascii_alphabetic() {
            latin += 1;
        }
    }
    cjk > 0 && cjk * 3 >= latin
}

fn contains_secret_leak(text: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "sk-ant-",
        "sk-proj-",
        "ghp_",
        "gho_",
        "github_pat_",
        "AIzaSy",
        "-----BEGIN RSA PRIVATE KEY-----",
        "-----BEGIN OPENSSH PRIVATE KEY-----",
        "-----BEGIN PRIVATE KEY-----",
        "xoxb-",
        "xoxp-",
    ];
    if PREFIXES.iter().any(|p| text.contains(p)) {
        return true;
    }
    for tok in text.split_whitespace() {
        let clean = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_');
        if let Some(rest) = clean.strip_prefix("sk-") {
            if rest.len() >= 24 && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                return true;
            }
        }
        if let Some(rest) = clean.strip_prefix("AKIA") {
            if rest.len() == 16 && rest.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
                return true;
            }
        }
    }
    false
}

fn normalize_compact(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Extracts mixed CJK character bigrams and normalized Latin/code tokens for semantic dedup.
pub fn extract_semantic_features(text: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut cjk_run: Vec<char> = Vec::new();
    let mut ascii_run = String::new();

    let flush_cjk = |run: &mut Vec<char>, set: &mut HashSet<String>| {
        if run.len() >= 2 {
            for w in run.windows(2) {
                let bg: String = w.iter().collect();
                set.insert(bg);
            }
        }
        run.clear();
    };
    let flush_ascii = |run: &mut String, set: &mut HashSet<String>| {
        if run.len() >= 3 {
            let lower = run.to_ascii_lowercase();
            if !is_common_ascii_stopword(&lower) {
                set.insert(lower);
            }
        }
        run.clear();
    };

    for ch in text.chars() {
        if is_cjk_char(ch) {
            flush_ascii(&mut ascii_run, &mut out);
            cjk_run.push(ch);
        } else if ch.is_ascii_alphanumeric() || ch == '_' {
            flush_cjk(&mut cjk_run, &mut out);
            ascii_run.push(ch);
        } else {
            flush_cjk(&mut cjk_run, &mut out);
            flush_ascii(&mut ascii_run, &mut out);
        }
    }
    flush_cjk(&mut cjk_run, &mut out);
    flush_ascii(&mut ascii_run, &mut out);
    out
}

fn is_common_ascii_stopword(word: &str) -> bool {
    matches!(
        word,
        "the"
            | "and"
            | "for"
            | "with"
            | "that"
            | "this"
            | "from"
            | "into"
            | "when"
            | "then"
            | "have"
            | "has"
            | "was"
            | "were"
            | "are"
            | "not"
            | "but"
            | "can"
            | "will"
            | "just"
            | "only"
            | "also"
            | "after"
            | "before"
    )
}

fn jaccard_similarity(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    let union = (a.len() + b.len()) as f64 - inter;
    if union <= 0.0 {
        0.0
    } else {
        inter / union
    }
}
