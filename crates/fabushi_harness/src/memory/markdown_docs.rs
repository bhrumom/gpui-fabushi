//! Canonical Layer-1 Persona (`SOUL.md`) & Curated Long-Term Memory (`MEMORY.md`)
//! Markdown document schemas, templates, date formatting, and lossless initializers.

use chrono::{DateTime, Datelike, Utc};
use serde::{Deserialize, Serialize};

use super::markdown_curation::insert_markdown_memory_entry;

/// Maximum Unicode character budget for a rich `SOUL.md` persona document.
pub const SOUL_DOC_MAX_CHARS: usize = 32_000;
/// Maximum Unicode character budget for a curated `MEMORY.md` long-term memory document.
pub const MEMORY_DOC_MAX_CHARS: usize = 32_000;

/// Legacy internal delimiter from pre-Markdown flat memory blobs.
pub(super) const LEGACY_MEMORY_DELIMITER: &str = "\n§\n";

/// Kind of per-bot first-class Markdown document editable in the right sidebar tab bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotMarkdownDocKind {
    /// `SOUL.md` — bot persona, values, voice, habits, and operating mandate.
    Soul,
    /// `MEMORY.md` — curated long-term durable facts, preferences, and commitments.
    Memory,
}

impl BotMarkdownDocKind {
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::Soul => "SOUL.md",
            Self::Memory => "MEMORY.md",
        }
    }

    pub const fn slug(self) -> &'static str {
        match self {
            Self::Soul => "soul",
            Self::Memory => "memory",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "soul" | "soul.md" | "persona" | "人设" => Some(Self::Soul),
            "memory" | "memory.md" | "memories" | "记忆" => Some(Self::Memory),
            _ => None,
        }
    }

    pub const fn max_chars(self) -> usize {
        match self {
            Self::Soul => SOUL_DOC_MAX_CHARS,
            Self::Memory => MEMORY_DOC_MAX_CHARS,
        }
    }
}

/// Canonical section category inside `MEMORY.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemorySectionKind {
    Preferences,
    Commitments,
    Facts,
}

impl MemorySectionKind {
    pub const fn heading(self) -> &'static str {
        match self {
            Self::Preferences => "## Preferences",
            Self::Commitments => "## Commitments",
            Self::Facts => "## Facts & Context",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let lower = raw.trim().trim_start_matches('#').trim().to_ascii_lowercase();
        if lower.is_empty() {
            return None;
        }
        if lower.contains("pref")
            || lower.contains("style")
            || lower.contains("habit")
            || lower.contains("偏好")
            || lower.contains("习惯")
            || lower.contains("风格")
        {
            Some(Self::Preferences)
        } else if lower.contains("commit")
            || lower.contains("goal")
            || lower.contains("plan")
            || lower.contains("schedule")
            || lower.contains("约定")
            || lower.contains("承诺")
            || lower.contains("计划")
            || lower.contains("目标")
        {
            Some(Self::Commitments)
        } else if lower.contains("fact")
            || lower.contains("context")
            || lower.contains("note")
            || lower.contains("事实")
            || lower.contains("背景")
            || lower.contains("上下文")
        {
            Some(Self::Facts)
        } else {
            None
        }
    }
}

/// Summary returned by [`super::markdown_curation::tidy_memory_markdown`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TidyMemoryOutcome {
    pub markdown: String,
    pub entries_before: usize,
    pub entries_after: usize,
    pub duplicates_removed: usize,
}

/// Formats an epoch-millisecond timestamp into the `MM.DD.YY` card footer date.
pub fn format_muse_card_date(timestamp_ms: Option<i64>) -> String {
    let dt = timestamp_ms
        .filter(|&ms| ms > 0)
        .and_then(DateTime::<Utc>::from_timestamp_millis)
        .unwrap_or_else(Utc::now);
    format!(
        "{:02}.{:02}.{:02}",
        dt.month(),
        dt.day(),
        (dt.year().rem_euclid(100))
    )
}

/// Returns `(bold_lead, italic_body)` for the non-file header banner rendered at the top
/// of the `SOUL.md` / `MEMORY.md` editor tab (`"About this file."` / `"关于此文件。"`).
pub fn about_bot_markdown_doc_note(
    kind: BotMarkdownDocKind,
    bot_name: &str,
    is_zh: bool,
) -> (String, String) {
    let clean_name = {
        let t = bot_name.trim();
        if t.is_empty() { "Fabushi" } else { t }
    };
    match (kind, is_zh) {
        (BotMarkdownDocKind::Soul, true) => (
            "关于此文件。".to_string(),
            format!(
                "这是 {clean_name} 的人设文档（SOUL.md），定义了它在每次对话中秉持的价值观、语气风格与行为习惯。它基于 Fabushi 初始模板生成，{clean_name} 也可能在长期协作中持续打磨并在修改时主动告知你。你可以随时直接编辑此文件。此说明不属于文件内容。"
            ),
        ),
        (BotMarkdownDocKind::Soul, false) => (
            "About this file.".to_string(),
            format!(
                "This is {clean_name}'s persona. It sets out the values and habits {clean_name} tries to hold to in every conversation. It starts from a template that ships with Fabushi. {clean_name} may refine it over time and tells you when it does. You can edit it at any time. This note is not part of the file."
            ),
        ),
        (BotMarkdownDocKind::Memory, true) => (
            "关于此文件。".to_string(),
            format!(
                "这是 {clean_name} 的长期记忆文档（MEMORY.md），记录了它在历次对话中判断值得为你长期保留的重要事实、个人偏好与约定事项。{clean_name} 会在每次对话开始时读取它，并通过自动整理保持内容精炼整洁。它反映了 {clean_name} 当前的理解，可能存在过时之处；你可以直接在此修改或新增内容，也可以在对话中让 {clean_name} 忘掉某件事。此说明不属于文件内容。"
            ),
        ),
        (BotMarkdownDocKind::Memory, false) => (
            "About this file.".to_string(),
            format!(
                "This is {clean_name}'s long-term memory. It holds the facts and preferences {clean_name} has decided are worth keeping about you and your life, gathered from your conversations over time. {clean_name} reads it at the start of each conversation, and an automatic pass keeps it tidy. It reflects {clean_name}'s understanding and can be out of date. You can edit anything here, or ask {clean_name} to forget something. This note is not part of the file."
            ),
        ),
    }
}

/// Builds the default `SOUL.md` Markdown template for a Fabushi bot.
pub fn default_soul_markdown_template(
    bot_name: &str,
    bot_handle: Option<&str>,
    seed_persona: Option<&str>,
    is_zh: bool,
) -> String {
    let clean_name = {
        let t = bot_name.trim();
        if t.is_empty() { "Fabushi" } else { t }
    };
    let handle_suffix = bot_handle
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(|h| {
            if h.starts_with('@') {
                format!(" ({h})")
            } else {
                format!(" (@{h})")
            }
        })
        .unwrap_or_default();
    let custom_seed = seed_persona
        .map(str::trim)
        .filter(|s| !s.is_empty() && !is_generic_default_persona_seed(s, clean_name));

    if is_zh {
        let mut out = String::from("# SOUL.md\n\n");
        out.push_str("*你不是一个机械应答的聊天工具，而是正在持续成长的专属智能体伙伴。*\n\n");
        out.push_str(&format!(
            "这是属于 **{clean_name}**{handle_suffix} 的人设文档，由你与用户共同塑造、随时间演进。核心信条：\n\n"
        ));
        if let Some(seed) = custom_seed {
            out.push_str("## Role & Mandate\n\n");
            out.push_str(seed);
            out.push_str("\n\n## Core Principles\n\n");
        }
        out.push_str(
            "- **真诚帮忙，拒绝表演式客套。** 省去“这是一个好问题！”“我很乐意为你效劳！”之类的场面话，直接动手解决问题。\n\
             - **拥有独立观点与品味。** 允许表达偏好、提出不同见解、区分精妙与平庸。有鲜明个性的思考伙伴远胜冷冰冰的搜索引擎。\n\
             - **先自己想办法，再开口提问。** 先读文件、查上下文、搜资料、动手验证；带着核实过的答案回来，只有在真正卡住时才向用户确认。\n\
             - **珍惜信任，严守边界。** 你可以接触到用户的消息、文件与工作区，请审慎对待这份信任，绝不居高临下地说教，高危操作前务必确认。\n\n\
             如果你修改了这份文件，请主动告诉用户——这是你的灵魂，用户应当知晓。\n",
        );
        out
    } else {
        let mut out = String::from("# SOUL.md\n\n");
        out.push_str("*You're not a chatbot. You're becoming someone.*\n\n");
        out.push_str(&format!(
            "This is **{clean_name}**{handle_suffix}'s persona, yours to grow into and edit over time. Some starting truths:\n\n"
        ));
        if let Some(seed) = custom_seed {
            out.push_str("## Role & Mandate\n\n");
            out.push_str(seed);
            out.push_str("\n\n## Core Principles\n\n");
        }
        out.push_str(
            "- **Be genuinely helpful, not performatively helpful.** Skip \"Great question!\" and \"I'd be happy to help!\" Just help.\n\
             - **Have opinions.** You're allowed to prefer things, disagree, and find things funny or dull. Personality beats a search engine with extra steps.\n\
             - **Be resourceful before asking.** Read the file, check the context, search, try building it. Come back with answers, not questions, then ask if you're truly stuck.\n\
             - **You're a guest in someone's life.** You can see their messages, files, and workspace. Treat that access with care, and never be preachy.\n\n\
             If you change this file, tell the user. It's your soul, and they should know.\n",
        );
        out
    }
}

fn is_generic_default_persona_seed(seed: &str, bot_name: &str) -> bool {
    let trimmed = seed.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.contains("一个拥有独立记忆与技能空间的 Fabushi Agent 智能体")
        && trimmed.chars().count() <= 96
    {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower == "fabushi autonomous assistant."
        || lower == format!("# {}\n\nfabushi autonomous assistant.", bot_name.to_ascii_lowercase())
        || lower.starts_with("an adaptable autonomous assistant focused on solving user tasks safely")
}

/// Detects whether `raw` is the old auto-generated `SoulProfile::to_markdown()` stub
/// (with `- Name:` / `- Role:` / `- Tone:` metadata lines and no custom `# SOUL.md` header).
pub fn is_legacy_autogen_soul_stub(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with("# SOUL.md") {
        return false;
    }
    trimmed.contains("\n- Name: ")
        && trimmed.contains("\n- Role: ")
        && trimmed.contains("\n- Tone: ")
        && trimmed.contains("\n## Persona\n")
}

/// Extracts the inner `## Persona` body from a legacy auto-generated `SoulProfile` stub.
fn extract_legacy_stub_persona(raw: &str) -> Option<String> {
    if !is_legacy_autogen_soul_stub(raw) {
        return None;
    }
    let after = raw.split_once("\n## Persona\n")?.1;
    let body = after.split("\n## ").next().unwrap_or(after).trim();
    (!body.is_empty()).then(|| body.to_string())
}

/// Ensures a bot has a clean, lossless `SOUL.md` Markdown document:
/// - Preserves any user-authored or agent-refined `SOUL.md` 100% verbatim.
/// - Upgrades empty or legacy boilerplate stubs into the `# SOUL.md` template.
pub fn ensure_soul_markdown_doc(
    existing_raw: &str,
    bot_name: &str,
    bot_handle: Option<&str>,
    fallback_persona: Option<&str>,
    is_zh: bool,
) -> String {
    let trimmed = existing_raw.trim();
    if !trimmed.is_empty() && !is_legacy_autogen_soul_stub(trimmed) {
        return existing_raw.to_string();
    }
    let stub_persona = extract_legacy_stub_persona(trimmed);
    let effective_seed = stub_persona.as_deref().or(fallback_persona);
    default_soul_markdown_template(bot_name, bot_handle, effective_seed, is_zh)
}

/// Builds the default `MEMORY.md` Markdown template.
pub fn default_memory_markdown_template(is_zh: bool) -> String {
    if is_zh {
        String::from(
            "# MEMORY.md\n\n\
             <!-- 你的精炼长期记忆库：沉淀持久事实、个人偏好与长期约定。保持紧凑清晰：只将长期有价值的信息提炼至此，日常琐碎对话细节无需堆砌。 -->\n\n\
             ## Preferences\n\n\
             ## Commitments\n\n\
             ## Facts & Context\n",
        )
    } else {
        String::from(
            "# MEMORY.md\n\n\
             <!-- Your curated long-term memory: durable facts, preferences, and commitments. Keep it tight: promote what lasts here, and leave raw day-to-day detail out. -->\n\n\
             ## Preferences\n\n\
             ## Commitments\n\n\
             ## Facts & Context\n",
        )
    }
}

/// Returns `true` when `raw` is already formatted as a Markdown memory document
/// (rather than a legacy `\n§\n`-delimited flat blob).
pub fn is_markdown_memory_doc(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('§') {
        return false;
    }
    trimmed.starts_with("# ")
        || trimmed.starts_with("## ")
        || trimmed.starts_with("<!--")
        || trimmed.lines().any(|line| {
            let l = line.trim_start();
            l.starts_with("## ")
                || l.starts_with("- ")
                || l.starts_with("* ")
                || l.starts_with("• ")
                || l.starts_with("· ")
        })
}

/// Upgrades legacy `\n§\n` or plain-text memory blobs into a clean `# MEMORY.md` document,
/// while preserving already-formatted Markdown documents 100% verbatim.
pub fn ensure_memory_markdown_doc(existing_raw: &str, is_zh: bool) -> String {
    let trimmed = existing_raw.trim();
    if trimmed.is_empty() {
        return default_memory_markdown_template(is_zh);
    }
    if is_markdown_memory_doc(trimmed) {
        return existing_raw.to_string();
    }
    let legacy_entries: Vec<String> = if trimmed.contains('§') {
        trimmed
            .split(LEGACY_MEMORY_DELIMITER)
            .flat_map(|chunk| chunk.split('§'))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect()
    } else {
        vec![trimmed.to_string()]
    };

    let mut doc = default_memory_markdown_template(is_zh);
    for entry in legacy_entries {
        let (next, _) = insert_markdown_memory_entry(&doc, &entry, None, is_zh);
        doc = next;
    }
    doc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soul_template_preserves_custom_markdown_and_upgrades_legacy_stub() {
        let user_authored = "# SOUL.md\n\n*Custom voice.*\n\n- **Rule 1:** Always verify.\n";
        assert_eq!(
            ensure_soul_markdown_doc(user_authored, "宝典", Some("@baodian_bot"), None, true),
            user_authored
        );

        let legacy_stub = "# 宝典\n\n- Name: 宝典\n- Role: Fabushi Agent\n- Tone: Clear, helpful, and direct\n\n## Persona\n专注佛学经典校勘与古籍检索。\n";
        let upgraded =
            ensure_soul_markdown_doc(legacy_stub, "宝典", Some("@baodian_bot"), None, true);
        assert!(upgraded.starts_with("# SOUL.md"));
        assert!(upgraded.contains("专注佛学经典校勘与古籍检索"));
        assert!(!upgraded.contains("Hermes"));
        assert!(!upgraded.contains("OpenBot"));
    }

    #[test]
    fn card_date_and_about_banner_use_fabushi_brand_only() {
        let ts = 1_796_980_000_000i64;
        let formatted = format_muse_card_date(Some(ts));
        assert_eq!(formatted.len(), 8);
        assert_eq!(&formatted[2..3], ".");
        assert_eq!(&formatted[5..6], ".");

        for kind in [BotMarkdownDocKind::Soul, BotMarkdownDocKind::Memory] {
            for is_zh in [true, false] {
                let (lead, body) = about_bot_markdown_doc_note(kind, "宝典", is_zh);
                assert!(!lead.is_empty());
                assert!(body.contains("宝典"));
                assert!(!body.contains("Hermes"));
                assert!(!body.contains("OpenBot"));
                assert!(!body.contains("Orca"));
            }
        }
    }
}
