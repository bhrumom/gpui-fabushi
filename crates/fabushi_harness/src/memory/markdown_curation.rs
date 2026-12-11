//! Curated Markdown manipulation for `MEMORY.md`: automatic section classification,
//! lossless bullet insertion/replacement/removal, prompt HTML-comment stripping,
//! and deduplicated document tidying.

use std::collections::HashSet;

use super::markdown_docs::{
    LEGACY_MEMORY_DELIMITER, MemorySectionKind, TidyMemoryOutcome, ensure_memory_markdown_doc,
};

/// Classifies a single memory entry into `Preferences`, `Commitments`, or `Facts`.
pub fn classify_memory_section(entry: &str) -> MemorySectionKind {
    let clean = entry.trim();
    let lower = clean.to_ascii_lowercase();

    // Dated commitments (e.g. `2026-10-12: ...`) or ongoing rules/schedules/tasks
    let starts_with_iso_date = clean.len() >= 10
        && clean.as_bytes()[0..4].iter().all(|b| b.is_ascii_digit())
        && (clean.as_bytes()[4] == b'-' || clean.as_bytes()[4] == b'/')
        && clean.as_bytes()[5..7].iter().all(|b| b.is_ascii_digit());
    if starts_with_iso_date
        || clean.contains("每天")
        || clean.contains("每周")
        || clean.contains("每月")
        || clean.contains("定时")
        || clean.contains("约定")
        || clean.contains("承诺")
        || clean.contains("待办")
        || clean.contains("持续跟进")
        || lower.contains("daily ")
        || lower.contains("every day")
        || lower.contains("weekly ")
        || lower.contains("commitment")
        || lower.contains("deadline")
        || lower.contains("must always")
        || lower.contains("todo:")
    {
        return MemorySectionKind::Commitments;
    }

    if clean.contains("偏好")
        || clean.contains("喜欢")
        || clean.contains("不喜欢")
        || clean.contains("习惯")
        || clean.contains("不要给")
        || clean.contains("风格")
        || clean.contains("语气")
        || clean.contains("直接丢给")
        || lower.contains("prefer")
        || lower.contains("dislike")
        || lower.contains("avoid ")
        || lower.contains("tone")
        || lower.contains("concise")
        || lower.contains("response style")
    {
        return MemorySectionKind::Preferences;
    }

    MemorySectionKind::Facts
}

/// Strips HTML comments (`<!-- ... -->`) from a Markdown document and collapses excess
/// blank lines so prompt injection never wastes context tokens on editor instructions.
pub fn strip_html_comments_for_prompt(raw_md: &str) -> String {
    let mut out = String::with_capacity(raw_md.len());
    let mut rest = raw_md;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 4..];
        if let Some(end) = after_open.find("-->") {
            rest = &after_open[end + 3..];
        } else {
            rest = "";
            break;
        }
    }
    out.push_str(rest);

    let mut cleaned_lines: Vec<&str> = Vec::new();
    let mut blank_run = 0usize;
    for line in out.lines() {
        if line.trim().is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !cleaned_lines.is_empty() {
                cleaned_lines.push("");
            }
        } else {
            blank_run = 0;
            cleaned_lines.push(line.trim_end());
        }
    }
    while cleaned_lines.last().is_some_and(|l| l.is_empty()) {
        cleaned_lines.pop();
    }
    cleaned_lines.join("\n")
}

fn strip_bullet_prefix(line: &str) -> Option<&str> {
    let l = line.trim_start();
    for prefix in ["- ", "* ", "• ", "· "] {
        if let Some(rest) = l.strip_prefix(prefix) {
            return Some(rest.trim());
        }
    }
    // Numbered bullet `1. foo`
    let digit_len = l.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digit_len > 0 && l[digit_len..].starts_with(". ") {
        return Some(l[digit_len + 2..].trim());
    }
    None
}

/// Parses individual durable memory entries from a `MEMORY.md` Markdown document
/// (ignoring `#` headings and `<!-- ... -->` comments, and merging multi-line bullet continuations).
pub fn parse_markdown_memory_entries(raw_md: &str) -> Vec<String> {
    let without_comments = strip_html_comments_for_prompt(raw_md);
    if without_comments.trim().is_empty() {
        return Vec::new();
    }
    if without_comments.contains('§') {
        return without_comments
            .split(LEGACY_MEMORY_DELIMITER)
            .flat_map(|c| c.split('§'))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
    }

    let mut entries: Vec<String> = Vec::new();
    let mut active_bullet: Option<String> = None;

    let flush_active = |active: &mut Option<String>, out: &mut Vec<String>| {
        if let Some(item) = active.take() {
            let trimmed = item.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
    };

    for line in without_comments.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            flush_active(&mut active_bullet, &mut entries);
            continue;
        }
        if trimmed.starts_with('#') || trimmed == "---" {
            flush_active(&mut active_bullet, &mut entries);
            continue;
        }
        if let Some(bullet_body) = strip_bullet_prefix(line) {
            flush_active(&mut active_bullet, &mut entries);
            if !bullet_body.is_empty() {
                active_bullet = Some(bullet_body.to_string());
            }
        } else if let Some(ref mut cur) = active_bullet {
            cur.push(' ');
            cur.push_str(trimmed);
        } else {
            entries.push(trimmed.to_string());
        }
    }
    flush_active(&mut active_bullet, &mut entries);
    entries
}

/// Normalizes a memory entry string for case-insensitive / whitespace-insensitive deduplication.
pub fn normalize_memory_entry_key(raw: &str) -> String {
    let body = strip_bullet_prefix(raw).unwrap_or(raw.trim());
    let mut key = String::with_capacity(body.len());
    let mut prev_space = false;
    for ch in body.chars() {
        if ch.is_whitespace() {
            if !prev_space && !key.is_empty() {
                key.push(' ');
                prev_space = true;
            }
        } else {
            prev_space = false;
            for lower in ch.to_lowercase() {
                key.push(lower);
            }
        }
    }
    key.trim().to_string()
}

fn clean_single_entry_text(entry: &str) -> String {
    let without_bullet = strip_bullet_prefix(entry).unwrap_or(entry.trim());
    without_bullet
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Inserts a new bullet entry into the matching `## Section` of `MEMORY.md` without altering
/// existing user prose, comments, or custom headings. Returns `(updated_doc, changed)`.
pub fn insert_markdown_memory_entry(
    raw_md: &str,
    entry: &str,
    explicit_section: Option<MemorySectionKind>,
    is_zh: bool,
) -> (String, bool) {
    let cleaned = clean_single_entry_text(entry);
    if cleaned.is_empty() {
        return (ensure_memory_markdown_doc(raw_md, is_zh), false);
    }
    let base_doc = ensure_memory_markdown_doc(raw_md, is_zh);
    let target_norm = normalize_memory_entry_key(&cleaned);
    let existing_entries = parse_markdown_memory_entries(&base_doc);
    if existing_entries
        .iter()
        .any(|e| normalize_memory_entry_key(e) == target_norm)
    {
        return (base_doc, false);
    }

    let section = explicit_section.unwrap_or_else(|| classify_memory_section(&cleaned));
    let bullet_line = format!("- {cleaned}");

    let mut lines: Vec<String> = base_doc.lines().map(ToString::to_string).collect();
    let mut section_header_idx: Option<usize> = None;
    for (idx, line) in lines.iter().enumerate() {
        let t = line.trim();
        if let Some(h2) = t.strip_prefix("## ") {
            if MemorySectionKind::parse(h2) == Some(section) {
                section_header_idx = Some(idx);
                break;
            }
        }
    }

    if let Some(h_idx) = section_header_idx {
        let mut next_heading_idx = lines.len();
        for (idx, line) in lines.iter().enumerate().skip(h_idx + 1) {
            let t = line.trim();
            if t.starts_with("# ") || t.starts_with("## ") {
                next_heading_idx = idx;
                break;
            }
        }
        let mut insert_at = next_heading_idx;
        while insert_at > h_idx + 1 && lines[insert_at - 1].trim().is_empty() {
            insert_at -= 1;
        }
        if insert_at == h_idx + 1 {
            lines.insert(insert_at, bullet_line);
            if insert_at + 1 < lines.len() && !lines[insert_at + 1].trim().is_empty() {
                lines.insert(insert_at + 1, String::new());
            }
        } else {
            lines.insert(insert_at, bullet_line);
        }
    } else {
        while lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.pop();
        }
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push(section.heading().to_string());
        lines.push(bullet_line);
    }

    let mut out = lines.join("\n");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    (out, true)
}

/// Replaces a uniquely matching bullet/line inside `MEMORY.md` in-place.
pub fn replace_markdown_memory_entry(
    raw_md: &str,
    old_match: &str,
    new_entry: &str,
    is_zh: bool,
) -> Result<String, String> {
    let needle = old_match.trim();
    if needle.is_empty() {
        return Err("Replacement match pattern cannot be empty".to_string());
    }
    let cleaned_new = clean_single_entry_text(new_entry);
    if cleaned_new.is_empty() {
        return Err("Replacement entry content cannot be empty".to_string());
    }
    let base_doc = ensure_memory_markdown_doc(raw_md, is_zh);
    let mut lines: Vec<String> = base_doc.lines().map(ToString::to_string).collect();

    let mut exact_line_idx: Option<usize> = None;
    let mut substr_indices: Vec<usize> = Vec::new();

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("<!--") {
            continue;
        }
        let body = strip_bullet_prefix(line).unwrap_or(trimmed);
        if body == needle || trimmed == needle {
            exact_line_idx = Some(idx);
            break;
        }
        if body.contains(needle) || trimmed.contains(needle) {
            substr_indices.push(idx);
        }
    }

    let target_idx = if let Some(exact) = exact_line_idx {
        exact
    } else {
        match substr_indices.as_slice() {
            [] => return Err(format!("No entry matching '{needle}' found in MEMORY.md")),
            [only] => *only,
            many => {
                return Err(format!(
                    "Ambiguous match '{needle}' matched {} entries in MEMORY.md; provide a more specific substring",
                    many.len()
                ))
            }
        }
    };

    lines[target_idx] = format!("- {cleaned_new}");
    let mut out = lines.join("\n");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

/// Removes matching bullet/fact lines from `MEMORY.md` while keeping section headings intact.
/// Returns `(updated_markdown, removed_entries)`.
pub fn remove_markdown_memory_entry(raw_md: &str, needle: &str) -> (String, Vec<String>) {
    let clean_needle = needle.trim();
    if clean_needle.is_empty() || raw_md.trim().is_empty() {
        return (raw_md.to_string(), Vec::new());
    }
    let norm_needle = normalize_memory_entry_key(clean_needle);
    let lines: Vec<&str> = raw_md.lines().collect();
    let mut kept: Vec<String> = Vec::with_capacity(lines.len());
    let mut removed: Vec<String> = Vec::new();

    let has_exact = lines.iter().any(|line| {
        let t = line.trim();
        !t.is_empty()
            && !t.starts_with('#')
            && !t.starts_with("<!--")
            && (strip_bullet_prefix(line).unwrap_or(t) == clean_needle
                || normalize_memory_entry_key(line) == norm_needle)
    });

    let mut skip_continuation = false;
    for line in lines {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with("<!--") {
            skip_continuation = false;
            kept.push(line.to_string());
            continue;
        }
        let is_bullet = strip_bullet_prefix(line).is_some();
        if !is_bullet && skip_continuation {
            if let Some(last) = removed.last_mut() {
                last.push(' ');
                last.push_str(t);
            }
            continue;
        }
        skip_continuation = false;
        let body = strip_bullet_prefix(line).unwrap_or(t);
        let matched = if has_exact {
            body == clean_needle || normalize_memory_entry_key(body) == norm_needle
        } else {
            body.contains(clean_needle) || t.contains(clean_needle)
        };
        if matched {
            removed.push(body.to_string());
            if is_bullet {
                skip_continuation = true;
            }
        } else {
            kept.push(line.to_string());
        }
    }

    let mut out = kept.join("\n");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    (out, removed)
}

/// Curates and tidies `MEMORY.md`:
/// - Upgrades legacy `\n§\n` blobs into `# MEMORY.md` sections
/// - Normalizes bullet prefixes (`• ` / `· ` / `* ` -> `- `)
/// - Deduplicates normalized duplicate bullets across the document while preserving user headings & comments
/// - Collapses excessive blank lines.
pub fn tidy_memory_markdown(raw_md: &str, is_zh: bool) -> TidyMemoryOutcome {
    let entries_before = parse_markdown_memory_entries(raw_md).len();
    let base = ensure_memory_markdown_doc(raw_md, is_zh);

    let mut seen: HashSet<String> = HashSet::new();
    let mut duplicates_removed = 0usize;
    let mut out_lines: Vec<String> = Vec::new();
    let mut in_comment = false;
    let mut skip_dup_continuation = false;
    let mut blank_run = 0usize;

    for line in base.lines() {
        let trimmed = line.trim();
        if in_comment {
            out_lines.push(line.to_string());
            if trimmed.contains("-->") {
                in_comment = false;
            }
            continue;
        }
        if trimmed.starts_with("<!--") {
            skip_dup_continuation = false;
            blank_run = 0;
            out_lines.push(line.to_string());
            if !trimmed.contains("-->") {
                in_comment = true;
            }
            continue;
        }
        if trimmed.is_empty() {
            skip_dup_continuation = false;
            blank_run += 1;
            if blank_run <= 1 {
                out_lines.push(String::new());
            }
            continue;
        }
        blank_run = 0;
        if trimmed.starts_with('#') || trimmed == "---" {
            skip_dup_continuation = false;
            out_lines.push(trimmed.to_string());
            continue;
        }
        if let Some(body) = strip_bullet_prefix(line) {
            if body.is_empty() {
                skip_dup_continuation = true;
                duplicates_removed += 1;
                continue;
            }
            let key = normalize_memory_entry_key(body);
            if key.is_empty() || !seen.insert(key) {
                skip_dup_continuation = true;
                duplicates_removed += 1;
                continue;
            }
            skip_dup_continuation = false;
            out_lines.push(format!("- {body}"));
        } else if skip_dup_continuation {
            continue;
        } else {
            let key = normalize_memory_entry_key(trimmed);
            if !key.is_empty() && !seen.insert(key) {
                duplicates_removed += 1;
                continue;
            }
            out_lines.push(line.trim_end().to_string());
        }
    }

    while out_lines.last().is_some_and(|l| l.trim().is_empty()) {
        out_lines.pop();
    }
    let mut markdown = out_lines.join("\n");
    if !markdown.ends_with('\n') {
        markdown.push('\n');
    }
    let entries_after = parse_markdown_memory_entries(&markdown).len();
    TidyMemoryOutcome {
        markdown,
        entries_before,
        entries_after,
        duplicates_removed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_markdown_insert_replace_remove_tidy_and_comment_strip_roundtrip() {
        let legacy = "用户喜欢简洁直接的 Rust 代码\n§\n2026-10-12: 每天早上备原创文章草稿\n§\n工作区位于 ~/workspace/wechat-publisher/";
        let upgraded = ensure_memory_markdown_doc(legacy, true);
        assert!(upgraded.starts_with("# MEMORY.md"));
        assert!(upgraded.contains("## Preferences"));
        assert!(upgraded.contains("## Commitments"));
        assert!(upgraded.contains("## Facts & Context"));
        assert_eq!(parse_markdown_memory_entries(&upgraded).len(), 3);

        // Duplicate insert is a no-op
        let (dup_doc, changed) =
            insert_markdown_memory_entry(&upgraded, "用户喜欢简洁直接的 Rust 代码", None, true);
        assert!(!changed);
        assert_eq!(dup_doc, upgraded);

        // New preference lands under `## Preferences`
        let (with_pref, changed) =
            insert_markdown_memory_entry(&upgraded, "偏好深色主题与键盘快捷键", None, true);
        assert!(changed);
        assert_eq!(parse_markdown_memory_entries(&with_pref).len(), 4);

        // Replace in-place
        let replaced = replace_markdown_memory_entry(
            &with_pref,
            "偏好深色主题",
            "偏好 Apple 深色极简主题与 Vim 风格导航",
            true,
        )
        .expect("replace entry");
        assert!(replaced.contains("Apple 深色极简主题"));

        // Remove entry
        let (after_rm, removed) = remove_markdown_memory_entry(&replaced, "Apple 深色极简主题");
        assert_eq!(removed.len(), 1);
        assert_eq!(parse_markdown_memory_entries(&after_rm).len(), 3);

        // Prompt stripping removes HTML comment while keeping Markdown headings & bullets
        let prompt_clean = strip_html_comments_for_prompt(&after_rm);
        assert!(!prompt_clean.contains("<!--"));
        assert!(prompt_clean.contains("## Preferences"));
        assert!(prompt_clean.contains("2026-10-12: 每天早上备原创文章草稿"));

        // Tidy deduplicates bullets with bullet-marker variations
        let messy = format!(
            "{after_rm}\n• 用户喜欢简洁直接的   rust 代码\n* 额外长期事实：使用 SQLite WAL\n"
        );
        let tidied = tidy_memory_markdown(&messy, true);
        assert_eq!(tidied.duplicates_removed, 1);
        assert_eq!(tidied.entries_after, 4);
        assert!(tidied.markdown.contains("- 额外长期事实：使用 SQLite WAL"));
    }
}
