//! Distilled editorial Taste Profile ("口味总结") learning from post reactions,
//! dismissals, and strictly MAIN chat turns (never side chats, threads, or group rooms).
//!
//! Taste Hygiene v2 guarantees:
//! - Casual chat filler, debugging check-ins ("现在呢", "可以了吗", "重新发了链接", "排查",
//!   "改写"), and conversational discourse words are strictly filtered out and never pollute
//!   `preferred_topics` or `main_chat_signals`.
//! - Substantive domain/project tokens are prioritized from `thread_title` and domain terms.
//! - Previously polluted legacy taste profiles are automatically purified via
//!   [`sanitize_taste_profile`].

use std::collections::HashSet;

use crate::feed::types::{FeedEngagementKind, FeedMainChatTurn, FeedPost, FeedTasteProfile};

const MAX_PREFERRED_TOPICS: usize = 16;
const MAX_AVOID_TOPICS: usize = 12;
const MAX_REACTION_SIGNALS: usize = 24;
const MAX_MAIN_CHAT_SIGNALS: usize = 24;
const MAX_SUMMARY_CHARS: usize = 600;

const EN_STOPWORDS: &[&str] = &[
    "the", "and", "for", "that", "this", "with", "from", "have", "what", "when", "where", "which",
    "about", "into", "your", "just", "some", "make", "more", "very", "here", "there", "they",
    "them", "then", "than", "will", "would", "could", "should", "can", "are", "was", "were",
    "been", "being", "also", "only", "want", "need", "like", "help", "please", "thanks", "thank",
    "hello", "okay", "sure", "good", "feed", "post", "posts", "brief", "chat", "http", "https",
    // Casual debugging & chat filler
    "now", "test", "testing", "check", "checking", "link", "links", "open", "opened", "click",
    "retry", "again", "still", "broken", "fixed", "done", "wait", "working", "works", "issue",
    "issues", "problem", "error", "rewrite", "message", "messages", "reply", "screen", "button",
    "page", "step", "change", "changed", "update", "updated", "thing", "stuff", "really",
    "actually", "maybe", "already", "their", "today", "tomorrow", "yesterday", "right", "well",
    "fine", "cool", "great", "look", "looks", "send", "sent", "try", "trying", "tried",
];

const ZH_STOPWORDS: &[&str] = &[
    "我们", "你们", "他们", "她们", "它们", "这个", "那个", "这些", "那些", "什么", "怎么",
    "怎么样", "为什么", "可以", "可以了", "可以吗", "一下", "一下吧", "帮我", "请问", "谢谢",
    "麻烦", "你好", "哈喽", "在吗", "今天", "明天", "昨天", "现在", "现在呢", "现在能", "已经",
    "还没", "如果", "因为", "所以", "但是", "不过", "其实", "然后", "应该", "可能", "需要",
    "想要", "希望", "知道", "看看", "看到", "看到吗", "关于", "动态", "好的", "好吧", "收到",
    "明白", "没有", "不是", "就是", "都是", "还是", "进行", "使用", "试试", "试一下", "测一下",
    "测试", "重新", "打开", "打开吗", "能打开", "发了", "发送", "回复", "消息", "语音消息",
    "图片", "截图", "界面", "按钮", "点击", "页面", "这里", "那里", "刚才", "刚刚", "刚改",
    "排查", "改写", "试着改写", "链接", "问题", "报错", "修复", "修改", "调整", "更新", "检查",
    "确认", "直接", "继续", "等等", "搞定", "行不行", "能不能", "有没有", "觉得", "感觉",
    "不错", "太差", "不行", "对方", "一步", "那一步", "问问", "说话", "聊天", "沟通",
];

/// CJK conversational particles/pronouns that mark casual chat fragments rather than domain nouns.
const ZH_CONVERSATIONAL_MARKERS: &[char] = &[
    '呢', '吗', '吧', '呀', '啊', '哦', '嘛', '了', '的', '我', '你', '他', '她', '这', '那',
];

/// Casual temporal/status/request prefixes indicating conversational clauses rather than domain topics.
const ZH_CONVERSATIONAL_PREFIXES: &[&str] = &[
    "现在", "刚才", "刚刚", "刚改", "重新", "还能", "能不能", "能打开", "打不开", "能看到",
    "看不到", "怎么", "为什么", "是不是", "有没有", "可以", "已经", "还没", "再试", "试着",
    "试试", "帮我", "麻烦", "请问", "下次", "如果", "因为", "所以", "但是", "不过", "其实",
    "然后", "应该", "可能", "需要", "想要", "希望", "知道", "看看", "觉得", "感觉", "直接",
    "继续", "等等", "好了", "行了",
];

/// Unambiguous casual debugging/chat fragments that should never become preferred topics.
const ZH_CONVERSATIONAL_SUBSTRINGS: &[&str] = &[
    "重新发", "能打开", "打不开", "能看到", "看不到", "发链接", "打开链接", "试着改", "改写",
    "排查", "行不行", "好不好", "对不对", "搞定", "语音消息", "刚改",
];

/// Returns `true` when `token` is casual chat noise, filler, or too weak to serve as a taste topic.
pub fn is_low_signal_token(token: &str) -> bool {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.eq_ignore_ascii_case("general")
        || lower.eq_ignore_ascii_case("insight")
        || lower.eq_ignore_ascii_case("manual")
    {
        return true;
    }
    if EN_STOPWORDS.contains(&lower.as_str()) || ZH_STOPWORDS.contains(&trimmed) {
        return true;
    }
    if trimmed.chars().all(|c| c.is_ascii_digit() || c.is_ascii_punctuation()) {
        return true;
    }
    if trimmed.chars().all(|c| c.is_ascii()) {
        return lower.len() < 3 || lower.len() > 28;
    }
    // For CJK tokens, reject 1-char tokens and casual conversational clauses containing
    // discourse particles, pronouns, or status/debugging prefixes/fragments.
    let char_count = trimmed.chars().count();
    if char_count < 2 {
        return true;
    }
    if trimmed.chars().any(|c| ZH_CONVERSATIONAL_MARKERS.contains(&c)) {
        return true;
    }
    if ZH_CONVERSATIONAL_PREFIXES
        .iter()
        .any(|p| trimmed.starts_with(p))
    {
        return true;
    }
    if ZH_CONVERSATIONAL_SUBSTRINGS
        .iter()
        .any(|sub| trimmed.contains(sub))
    {
        return true;
    }
    false
}

/// Purifies previously persisted taste profiles by stripping casual chat filler tokens and
/// stale low-signal entries. Returns `true` if any field was cleaned.
pub fn sanitize_taste_profile(profile: &mut FeedTasteProfile) -> bool {
    let orig_pref = profile.preferred_topics.len();
    let orig_avoid = profile.avoid_topics.len();
    let orig_main = profile.main_chat_signals.len();

    profile.preferred_topics.retain(|t| !is_low_signal_token(t));
    profile.avoid_topics.retain(|t| !is_low_signal_token(t));
    profile.main_chat_signals.retain(|sig| {
        let rest = sig
            .strip_prefix("main-chat focus:")
            .unwrap_or(sig)
            .trim();
        let kept: Vec<&str> = rest
            .split(',')
            .map(str::trim)
            .filter(|t| !is_low_signal_token(t))
            .collect();
        !kept.is_empty()
    });

    let changed = profile.preferred_topics.len() != orig_pref
        || profile.avoid_topics.len() != orig_avoid
        || profile.main_chat_signals.len() != orig_main;
    if changed {
        profile.summary_text = synthesize_taste_summary(profile);
    }
    changed
}

/// Distills a main-chat turn into compact topic/activity signals on `profile`.
///
/// Returns `false` (leaving `profile` untouched) when `turn` originates from a side chat,
/// thread, forum topic, group room, or empty prompt.
pub fn apply_main_chat_signal(profile: &mut FeedTasteProfile, turn: &FeedMainChatTurn) -> bool {
    if !turn.is_eligible_main_chat() {
        return false;
    }

    sanitize_taste_profile(profile);

    let mut topics = Vec::new();
    // 1. Prefer substantive domain tokens from `thread_title` when present.
    if let Some(ref title) = turn.thread_title {
        for tok in extract_topic_tokens(title, 3) {
            if !topics.iter().any(|e: &String| e.eq_ignore_ascii_case(&tok)) {
                topics.push(tok);
            }
        }
    }

    // 2. Extract substantive domain/entity tokens from user message only when it is not a
    //    tiny casual check-in (e.g. "现在呢？", "好了吗", "ok").
    let msg_trimmed = turn.user_message.trim();
    if msg_trimmed.chars().count() >= 8 {
        for tok in extract_topic_tokens(msg_trimmed, 4) {
            if topics.len() >= 4 {
                break;
            }
            if !topics.iter().any(|e| e.eq_ignore_ascii_case(&tok)) {
                topics.push(tok);
            }
        }
    }

    // 3. Fallback to assistant reply only when user message had substantive length.
    if topics.is_empty() && msg_trimmed.chars().count() >= 10 {
        if let Some(ref reply) = turn.assistant_reply {
            topics = extract_topic_tokens(reply, 3);
        }
    }

    if !topics.is_empty() {
        for topic in &topics {
            promote_preferred_topic(profile, topic);
        }
        let compact = format!("main-chat focus: {}", topics.join(", "));
        push_bounded_unique(&mut profile.main_chat_signals, compact, MAX_MAIN_CHAT_SIGNALS);
    }

    // Gentle upward nudge on user activity without letting a burst pin score forever.
    profile.activity_score = (profile.activity_score * 0.85 + 0.22).clamp(0.05, 1.0);
    profile.updated_at_ms = turn.occurred_at_ms;
    profile.summary_text = synthesize_taste_summary(profile);
    true
}

/// Updates `profile` from a user engagement event on a specific feed post.
pub fn apply_engagement_signal(
    profile: &mut FeedTasteProfile,
    post: &FeedPost,
    kind: FeedEngagementKind,
    note: Option<&str>,
    now_ms: i64,
) {
    sanitize_taste_profile(profile);

    let category = clean_topic_label(&post.category);
    let title_topics = extract_topic_tokens(&post.title, 3);
    let note_topics = note
        .map(|n| extract_topic_tokens(n, 3))
        .unwrap_or_default();
    let short_title = truncate_chars(post.title.trim(), 36);

    match kind {
        FeedEngagementKind::Like => {
            if let Some(ref cat) = category {
                promote_preferred_topic(profile, cat);
            }
            for topic in &title_topics {
                promote_preferred_topic(profile, topic);
            }
            push_bounded_unique(
                &mut profile.reaction_signals,
                format!("liked: {short_title}"),
                MAX_REACTION_SIGNALS,
            );
            profile.activity_score = (profile.activity_score + 0.08).clamp(0.05, 1.0);
        }
        FeedEngagementKind::Unlike => {
            let liked_marker = format!("liked: {short_title}");
            profile.reaction_signals.retain(|s| s != &liked_marker);
        }
        FeedEngagementKind::Delete | FeedEngagementKind::Dismiss => {
            if let Some(ref cat) = category {
                record_avoid_topic(profile, cat);
            }
            for topic in title_topics.iter().take(3) {
                record_avoid_topic(profile, topic);
            }
            push_bounded_unique(
                &mut profile.reaction_signals,
                format!("dismissed: {short_title}"),
                MAX_REACTION_SIGNALS,
            );
            if kind == FeedEngagementKind::Delete {
                profile.activity_score = (profile.activity_score + 0.02).clamp(0.05, 1.0);
            }
        }
        FeedEngagementKind::Discuss | FeedEngagementKind::Act => {
            if let Some(ref cat) = category {
                promote_preferred_topic(profile, cat);
            }
            for topic in title_topics.iter().chain(note_topics.iter()) {
                promote_preferred_topic(profile, topic);
            }
            let verb = if kind == FeedEngagementKind::Act {
                "acted"
            } else {
                "discussed"
            };
            let entry = if note_topics.is_empty() {
                format!("{verb}: {short_title}")
            } else {
                format!("{verb}: {short_title} ({})", note_topics.join(", "))
            };
            push_bounded_unique(&mut profile.reaction_signals, entry, MAX_REACTION_SIGNALS);
            profile.activity_score = (profile.activity_score + 0.12).clamp(0.05, 1.0);
        }
        FeedEngagementKind::Bookmark => {
            if let Some(ref cat) = category {
                promote_preferred_topic(profile, cat);
            }
            for topic in &title_topics {
                promote_preferred_topic(profile, topic);
            }
            push_bounded_unique(
                &mut profile.reaction_signals,
                format!("bookmarked: {short_title}"),
                MAX_REACTION_SIGNALS,
            );
            profile.activity_score = (profile.activity_score + 0.08).clamp(0.05, 1.0);
        }
        FeedEngagementKind::Unbookmark => {
            let marker = format!("bookmarked: {short_title}");
            profile.reaction_signals.retain(|s| s != &marker);
        }
        FeedEngagementKind::Repost => {
            if let Some(ref cat) = category {
                promote_preferred_topic(profile, cat);
            }
            for topic in &title_topics {
                promote_preferred_topic(profile, topic);
            }
            push_bounded_unique(
                &mut profile.reaction_signals,
                format!("reposted: {short_title}"),
                MAX_REACTION_SIGNALS,
            );
            profile.activity_score = (profile.activity_score + 0.10).clamp(0.05, 1.0);
        }
        FeedEngagementKind::Unrepost => {
            let marker = format!("reposted: {short_title}");
            profile.reaction_signals.retain(|s| s != &marker);
        }
        FeedEngagementKind::Read => {
            profile.activity_score = (profile.activity_score + 0.02).clamp(0.05, 1.0);
        }
        FeedEngagementKind::Unread => {}
    }

    profile.updated_at_ms = now_ms;
    profile.summary_text = synthesize_taste_summary(profile);
}

/// Applies gentle exponential activity decay based on elapsed quiet hours so adaptive
/// scheduling slows down automatically when the user has not interacted recently.
pub fn decayed_activity_score(current: f64, last_updated_ms: i64, now_ms: i64) -> f64 {
    let clamped = current.clamp(0.05, 1.0);
    if now_ms <= last_updated_ms {
        return clamped;
    }
    let elapsed_hours = (now_ms - last_updated_ms) as f64 / 3_600_000.0;
    let factor = 0.5f64.powf(elapsed_hours / 72.0);
    (clamped * factor).clamp(0.05, 1.0)
}

/// Renders a concise, generator-ready summary of the user's distilled editorial taste.
pub fn synthesize_taste_summary(profile: &FeedTasteProfile) -> String {
    let mut parts = Vec::new();
    if !profile.preferred_topics.is_empty() {
        let top: Vec<&str> = profile
            .preferred_topics
            .iter()
            .take(8)
            .map(String::as_str)
            .collect();
        parts.push(format!("Preferred topics: {}", top.join(", ")));
    }
    if !profile.avoid_topics.is_empty() {
        let avoid: Vec<&str> = profile
            .avoid_topics
            .iter()
            .take(6)
            .map(String::as_str)
            .collect();
        parts.push(format!("Avoid or minimize: {}", avoid.join(", ")));
    }
    if !profile.reaction_signals.is_empty() {
        let recent: Vec<&str> = profile
            .reaction_signals
            .iter()
            .rev()
            .take(4)
            .map(String::as_str)
            .collect();
        parts.push(format!("Recent feed signals: {}", recent.join("; ")));
    }
    if !profile.main_chat_signals.is_empty() {
        let recent: Vec<&str> = profile
            .main_chat_signals
            .iter()
            .rev()
            .take(3)
            .map(String::as_str)
            .collect();
        parts.push(format!("Recent main-chat themes: {}", recent.join("; ")));
    }
    let pace = if profile.activity_score >= 0.65 {
        "high"
    } else if profile.activity_score >= 0.30 {
        "moderate"
    } else {
        "quiet"
    };
    parts.push(format!("Engagement cadence: {pace}"));
    truncate_chars(&parts.join(" | "), MAX_SUMMARY_CHARS)
}

/// Extracts concise, normalized domain/entity topic tokens (ASCII identifiers & clean CJK terms)
/// without copying raw sentences, URLs, or casual conversational filler.
pub fn extract_topic_tokens(text: &str, max_tokens: usize) -> Vec<String> {
    if max_tokens == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut ascii_buf = String::new();
    let mut cjk_buf = String::new();

    let flush_ascii = |buf: &mut String, out: &mut Vec<String>, seen: &mut HashSet<String>| {
        if buf.is_empty() {
            return;
        }
        let lower = buf.to_ascii_lowercase();
        buf.clear();
        if is_low_signal_token(&lower) {
            return;
        }
        if seen.insert(lower.clone()) && out.len() < max_tokens {
            out.push(lower);
        }
    };

    let flush_cjk = |buf: &mut String, out: &mut Vec<String>, seen: &mut HashSet<String>| {
        if buf.is_empty() {
            return;
        }
        let chars: Vec<char> = buf.chars().collect();
        buf.clear();
        if chars.len() < 2 {
            return;
        }
        let phrase: String = chars.iter().take(6).collect();
        if is_low_signal_token(&phrase) {
            return;
        }
        if seen.insert(phrase.clone()) && out.len() < max_tokens {
            out.push(phrase);
        }
    };

    for token in text.split_whitespace() {
        if token.starts_with("http://")
            || token.starts_with("https://")
            || token.starts_with("fabushi://")
        {
            continue;
        }
        for ch in token.chars() {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                flush_cjk(&mut cjk_buf, &mut out, &mut seen);
                ascii_buf.push(ch);
            } else if is_cjk(ch) {
                flush_ascii(&mut ascii_buf, &mut out, &mut seen);
                if ZH_CONVERSATIONAL_MARKERS.contains(&ch) {
                    flush_cjk(&mut cjk_buf, &mut out, &mut seen);
                } else {
                    cjk_buf.push(ch);
                }
            } else {
                flush_ascii(&mut ascii_buf, &mut out, &mut seen);
                flush_cjk(&mut cjk_buf, &mut out, &mut seen);
            }
            if out.len() >= max_tokens {
                return out;
            }
        }
        flush_ascii(&mut ascii_buf, &mut out, &mut seen);
        flush_cjk(&mut cjk_buf, &mut out, &mut seen);
        if out.len() >= max_tokens {
            return out;
        }
    }
    flush_ascii(&mut ascii_buf, &mut out, &mut seen);
    flush_cjk(&mut cjk_buf, &mut out, &mut seen);
    out
}

fn promote_preferred_topic(profile: &mut FeedTasteProfile, raw: &str) {
    let Some(clean) = clean_topic_label(raw) else {
        return;
    };
    profile
        .avoid_topics
        .retain(|t| !t.eq_ignore_ascii_case(&clean));
    profile
        .preferred_topics
        .retain(|t| !t.eq_ignore_ascii_case(&clean));
    profile.preferred_topics.insert(0, clean);
    profile.preferred_topics.truncate(MAX_PREFERRED_TOPICS);
}

fn record_avoid_topic(profile: &mut FeedTasteProfile, raw: &str) {
    let Some(clean) = clean_topic_label(raw) else {
        return;
    };
    profile
        .preferred_topics
        .retain(|t| !t.eq_ignore_ascii_case(&clean));
    profile
        .avoid_topics
        .retain(|t| !t.eq_ignore_ascii_case(&clean));
    profile.avoid_topics.insert(0, clean);
    profile.avoid_topics.truncate(MAX_AVOID_TOPICS);
}

fn push_bounded_unique(list: &mut Vec<String>, item: String, cap: usize) {
    list.retain(|existing| existing != &item);
    list.push(item);
    if list.len() > cap {
        let drop_n = list.len() - cap;
        list.drain(0..drop_n);
    }
}

fn clean_topic_label(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if is_low_signal_token(trimmed) {
        return None;
    }
    let cleaned = truncate_chars(trimmed, 32);
    if cleaned.chars().count() < 2 {
        None
    } else {
        Some(cleaned)
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[inline]
fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}
