//! Distilled editorial Taste Profile ("口味总结") learning from post reactions,
//! discussions, and strictly MAIN chat turns (never side chats, threads, or group rooms).
//!
//! Raw chat transcripts are NEVER stored or forwarded to the post generator; only
//! compact topic/interest signals and a concise taste summary are persisted.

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
];

const ZH_STOPWORDS: &[&str] = &[
    "我们", "你们", "他们", "这个", "那个", "什么", "怎么", "可以", "一下", "帮我", "请问", "谢谢",
    "今天", "明天", "现在", "已经", "如果", "因为", "所以", "需要", "想要", "知道", "看看", "关于",
    "动态", "一下吧", "好的", "没有", "不是", "还是", "进行", "使用",
];

/// Distills a main-chat turn into compact topic/activity signals on `profile`.
///
/// Returns `false` (leaving `profile` untouched) when `turn` originates from a side chat,
/// thread, forum topic, group room, or empty prompt.
pub fn apply_main_chat_signal(profile: &mut FeedTasteProfile, turn: &FeedMainChatTurn) -> bool {
    if !turn.is_eligible_main_chat() {
        return false;
    }

    let mut topics = extract_topic_tokens(&turn.user_message, 4);
    if topics.is_empty() {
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
        FeedEngagementKind::Delete => {
            if let Some(ref cat) = category {
                record_avoid_topic(profile, cat);
            }
            for topic in title_topics.iter().take(2) {
                record_avoid_topic(profile, topic);
            }
            push_bounded_unique(
                &mut profile.reaction_signals,
                format!("dismissed: {short_title}"),
                MAX_REACTION_SIGNALS,
            );
            profile.activity_score = (profile.activity_score + 0.02).clamp(0.05, 1.0);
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
    // Half-life ~72 hours of complete inactivity.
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

/// Extracts concise, normalized topic tokens (ASCII identifiers & CJK phrases) without
/// copying raw sentences or URLs.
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
        if lower.len() < 3
            || lower.len() > 28
            || lower.chars().all(|c| c.is_ascii_digit())
            || EN_STOPWORDS.contains(&lower.as_str())
        {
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
        if ZH_STOPWORDS.contains(&phrase.as_str()) {
            return;
        }
        if seen.insert(phrase.clone()) && out.len() < max_tokens {
            out.push(phrase);
        }
    };

    for token in text.split_whitespace() {
        // Skip raw URLs completely so domains/query strings don't pollute taste tags.
        if token.starts_with("http://") || token.starts_with("https://") {
            continue;
        }
        for ch in token.chars() {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                flush_cjk(&mut cjk_buf, &mut out, &mut seen);
                ascii_buf.push(ch);
            } else if is_cjk(ch) {
                flush_ascii(&mut ascii_buf, &mut out, &mut seen);
                cjk_buf.push(ch);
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
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("general") {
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
