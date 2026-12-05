//! Lexical mention matching, CJK tokenization, and similarity helpers for [`super::reply_gate`].

use std::collections::HashSet;

use super::reply_gate::GroupWakeBotCandidate;

pub(super) fn collect_normalized_mentions(explicit: &[String], text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in explicit {
        let norm = raw.trim().trim_start_matches('@').to_lowercase();
        if !norm.is_empty() && seen.insert(norm.clone()) {
            out.push(norm);
        }
    }

    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i].1 == '@' {
            let prev_is_slash_cmd = i > 0 && {
                let mut k = i;
                while k > 0 && (chars[k - 1].1.is_ascii_alphanumeric() || chars[k - 1].1 == '_') {
                    k -= 1;
                }
                k < i
                    && k > 0
                    && chars[k - 1].1 == '/'
                    && (k == 1 || chars[k - 2].1.is_whitespace())
            };
            let prev_ident = i > 0
                && !prev_is_slash_cmd
                && (chars[i - 1].1.is_ascii_alphanumeric() || chars[i - 1].1 == '_');
            if !prev_ident {
                let start_idx = i + 1;
                if start_idx < chars.len() {
                    let rest = &text[chars[start_idx].0..];
                    if rest.starts_with("所有人") && seen.insert("所有人".to_string()) {
                        out.push("所有人".to_string());
                    }
                    let first_is_ascii_ident = chars[start_idx].1.is_ascii_alphanumeric()
                        || chars[start_idx].1 == '_'
                        || chars[start_idx].1 == '-';
                    let mut end_idx = start_idx;
                    if first_is_ascii_ident {
                        while end_idx < chars.len()
                            && (chars[end_idx].1.is_ascii_alphanumeric()
                                || chars[end_idx].1 == '_'
                                || chars[end_idx].1 == '-')
                        {
                            end_idx += 1;
                        }
                    } else {
                        while end_idx < chars.len()
                            && (chars[end_idx].1.is_alphanumeric()
                                || chars[end_idx].1 == '_'
                                || chars[end_idx].1 == '-')
                        {
                            end_idx += 1;
                        }
                    }
                    if end_idx > start_idx {
                        let byte_start = chars[start_idx].0;
                        let byte_end = if end_idx < chars.len() {
                            chars[end_idx].0
                        } else {
                            text.len()
                        };
                        let norm = text[byte_start..byte_end].to_lowercase();
                        if !norm.is_empty() && seen.insert(norm.clone()) {
                            out.push(norm);
                        }
                    }
                    i = end_idx;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

pub(super) fn text_has_at_mention_label(text: &str, label_lower: &str) -> bool {
    if label_lower.is_empty() || !text.contains('@') {
        return false;
    }
    let text_lower = text.to_lowercase();
    let bytes = text_lower.as_bytes();
    let label_ends_ascii = label_lower
        .chars()
        .last()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    let mut search_from = 0usize;
    while let Some(rel) = text_lower[search_from..].find('@') {
        let at_idx = search_from + rel;
        let prev_ident = at_idx > 0
            && (bytes[at_idx - 1].is_ascii_alphanumeric() || bytes[at_idx - 1] == b'_');
        if !prev_ident {
            let after = &text_lower[at_idx + 1..];
            if let Some(rem) = after.strip_prefix(label_lower) {
                if !label_ends_ascii
                    || rem
                        .chars()
                        .next()
                        .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_')
                {
                    return true;
                }
            }
        }
        search_from = at_idx + 1;
    }
    false
}

pub(super) fn candidate_matches_mentions(
    cand: &GroupWakeBotCandidate,
    mentions: &[String],
    message_text: &str,
) -> bool {
    let username = cand.username.trim().trim_start_matches('@').to_lowercase();
    let agent_id = cand.agent_id.trim().to_lowercase();
    let name = cand.name.trim().to_lowercase();
    let id_str = cand.bot_user_id.to_string();

    mentions.iter().any(|m| {
        (!username.is_empty() && *m == username)
            || (!agent_id.is_empty() && *m == agent_id)
            || (!name.is_empty() && *m == name)
            || *m == id_str
    }) || (!name.is_empty() && text_has_at_mention_label(message_text, &name))
}

pub(super) fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}

pub(super) fn is_stopword(tok: &str) -> bool {
    matches!(
        tok,
        "the"
            | "and"
            | "for"
            | "with"
            | "that"
            | "this"
            | "from"
            | "have"
            | "are"
            | "was"
            | "were"
            | "you"
            | "your"
            | "can"
            | "could"
            | "would"
            | "should"
            | "please"
            | "help"
            | "about"
            | "into"
            | "just"
            | "what"
            | "when"
            | "where"
            | "which"
            | "who"
            | "how"
            | "why"
            | "的"
            | "了"
            | "是"
            | "在"
            | "我"
            | "你"
            | "他"
            | "我们"
            | "你们"
            | "一下"
            | "一个"
            | "这个"
            | "那个"
            | "可以"
            | "帮忙"
            | "请问"
    )
}

pub(super) fn extract_keywords(lower: &str) -> HashSet<String> {
    let mut set = HashSet::new();
    let mut ascii_buf = String::new();
    let mut cjk_buf: Vec<char> = Vec::new();

    let flush_ascii = |buf: &mut String, out: &mut HashSet<String>| {
        if buf.len() >= 2 && !is_stopword(buf.as_str()) {
            out.insert(buf.clone());
        }
        buf.clear();
    };
    let flush_cjk = |buf: &mut Vec<char>, out: &mut HashSet<String>| {
        if buf.len() >= 2 {
            for win in buf.windows(2) {
                let s: String = win.iter().collect();
                if !is_stopword(&s) {
                    out.insert(s);
                }
            }
        }
        buf.clear();
    };

    for ch in lower.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            flush_cjk(&mut cjk_buf, &mut set);
            ascii_buf.push(ch);
        } else if is_cjk(ch) {
            flush_ascii(&mut ascii_buf, &mut set);
            cjk_buf.push(ch);
        } else {
            flush_ascii(&mut ascii_buf, &mut set);
            flush_cjk(&mut cjk_buf, &mut set);
        }
    }
    flush_ascii(&mut ascii_buf, &mut set);
    flush_cjk(&mut cjk_buf, &mut set);
    set
}

pub(super) fn contains_term(haystack_lower: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return false;
    }
    if needle_lower.chars().any(is_cjk) {
        return haystack_lower.contains(needle_lower);
    }
    let bytes = haystack_lower.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = haystack_lower[start..].find(needle_lower) {
        let idx = start + rel;
        let end = idx + needle_lower.len();
        let left_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        let step = haystack_lower[idx..]
            .chars()
            .next()
            .map_or(1, char::len_utf8);
        start = idx + step;
    }
    false
}

pub(super) fn is_low_signal_acknowledgement(trimmed: &str) -> bool {
    let lower = trimmed
        .to_lowercase()
        .trim_matches(|c: char| matches!(c, '!' | '.' | '。' | '！' | '~' | '～' | ',' | '，' | ' '))
        .to_string();
    if matches!(
        lower.as_str(),
        "ok" | "okay"
            | "k"
            | "kk"
            | "yes"
            | "yep"
            | "yup"
            | "no"
            | "nope"
            | "lol"
            | "haha"
            | "thanks"
            | "thank you"
            | "thx"
            | "ty"
            | "nice"
            | "cool"
            | "got it"
            | "sounds good"
            | "ok thanks"
            | "okay thanks"
            | "好的"
            | "好"
            | "收到"
            | "嗯"
            | "嗯嗯"
            | "谢谢"
            | "感谢"
            | "多谢"
            | "哈哈"
            | "哈哈哈"
            | "了解"
            | "明白了"
            | "知道了"
            | "👍"
            | "👌"
            | "🙏"
    ) {
        return true;
    }

    let parts: Vec<&str> = lower
        .split(|c: char| {
            c.is_whitespace() || matches!(c, ',' | '，' | '!' | '！' | '.' | '。' | '~' | '～')
        })
        .filter(|p| !p.is_empty())
        .collect();
    !parts.is_empty()
        && parts.len() <= 3
        && parts.iter().all(|p| {
            matches!(
                *p,
                "ok" | "okay"
                    | "k"
                    | "kk"
                    | "yes"
                    | "yep"
                    | "yup"
                    | "sure"
                    | "thanks"
                    | "thank"
                    | "you"
                    | "thx"
                    | "ty"
                    | "nice"
                    | "cool"
                    | "lol"
                    | "haha"
                    | "好的"
                    | "好"
                    | "收到"
                    | "嗯"
                    | "嗯嗯"
                    | "谢谢"
                    | "感谢"
                    | "多谢"
                    | "哈哈"
                    | "哈哈哈"
                    | "了解"
                    | "明白"
                    | "明白了"
                    | "知道了"
                    | "👍"
                    | "👌"
                    | "🙏"
            )
        })
}

pub(super) fn is_followup_cue(lower: &str, raw: &str) -> bool {
    raw.contains('?')
        || raw.contains('？')
        || [
            "why",
            "how",
            "what about",
            "more",
            "continue",
            "go on",
            "explain",
            "details",
            "继续",
            "详细",
            "为什么",
            "怎么",
            "然后",
            "那",
            "还有",
            "展开",
        ]
        .iter()
        .any(|cue| lower.contains(cue))
}

pub(super) fn normalize_for_similarity(raw: &str) -> String {
    raw.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || is_cjk(*c) || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn char_ngrams(text: &str, n: usize) -> HashSet<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut set = HashSet::new();
    if chars.len() < n {
        if !text.is_empty() {
            set.insert(text.to_string());
        }
        return set;
    }
    for win in chars.windows(n) {
        set.insert(win.iter().collect());
    }
    set
}

pub(super) fn text_similarity(a: &str, b: &str) -> f32 {
    let na = normalize_for_similarity(a);
    let nb = normalize_for_similarity(b);
    if na.is_empty() || nb.is_empty() {
        return 0.0;
    }
    if na == nb {
        return 1.0;
    }
    let ga = char_ngrams(&na, 3);
    let gb = char_ngrams(&nb, 3);
    let inter = ga.intersection(&gb).count() as f32;
    let union = ga.union(&gb).count() as f32;
    if union <= 0.0 {
        0.0
    } else {
        inter / union
    }
}
