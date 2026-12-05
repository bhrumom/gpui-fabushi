//! Full UTF-16 Message Entities & Rich Text Parser for Telegram Desktop ConversationStage.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiffEntityKind {
    Insert,
    Delete,
    Replace,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EntityKind {
    Bold,
    Italic,
    Underline,
    Strikethrough,
    Code,
    Pre { language: String },
    Blockquote { collapsed: bool },
    Spoiler,
    Url,
    TextUrl { url: String },
    Mention,
    MentionName { user_id: u64 },
    Hashtag,
    BotCommand,
    Cashtag,
    CustomEmoji { document_id: u64 },
    Email,
    Phone,
    BankCard,
    FormattedDate { timestamp: i64, format: Option<String> },
    DiffInsert,
    DiffDelete,
    DiffReplace,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RichEntity {
    pub offset_utf16: usize,
    pub length_utf16: usize,
    pub kind: EntityKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineStyleFlags {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub code: bool,
    pub spoiler: bool,
    pub link_url: Option<String>,
    pub mention: Option<String>,
    pub mention_user_id: Option<u64>,
    pub hashtag: Option<String>,
    pub cashtag: Option<String>,
    pub bot_command: Option<String>,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub bank_card: Option<String>,
    pub custom_emoji_id: Option<u64>,
    pub formatted_date: Option<(i64, Option<String>)>,
    pub diff_kind: Option<DiffEntityKind>,
    /// OpenBot inline ReferenceChip `(kind, id, display_label)` for `@[Name](kind:id)` / `$skill:*` / `@everyone`.
    pub reference_chip: Option<(String, String, String)>,
}

impl Default for InlineStyleFlags {
    fn default() -> Self {
        Self {
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            code: false,
            spoiler: false,
            link_url: None,
            mention: None,
            mention_user_id: None,
            hashtag: None,
            cashtag: None,
            bot_command: None,
            email: None,
            phone: None,
            bank_card: None,
            custom_emoji_id: None,
            formatted_date: None,
            diff_kind: None,
            reference_chip: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyledSegment {
    pub text: String,
    pub flags: InlineStyleFlags,
    pub spoiler_id: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RichBlock {
    Paragraph(Vec<StyledSegment>),
    Heading {
        level: u8,
        segments: Vec<StyledSegment>,
    },
    Divider,
    ListItem {
        bullet: String,
        indent: u8,
        segments: Vec<StyledSegment>,
    },
    PreCode {
        language: String,
        code: String,
    },
    Blockquote {
        lines: Vec<Vec<StyledSegment>>,
        collapsed_default: bool,
        block_id: usize,
    },
    Table {
        headers: Vec<Vec<StyledSegment>>,
        rows: Vec<Vec<Vec<StyledSegment>>>,
    },
}

pub fn push_sanitized_no_breaks(out: &mut String, input: &str) {
    for ch in input.chars() {
        if ch != '\r' && ch != '\n' {
            out.push(ch);
        }
    }
}

pub fn plain_text_of_segments(segs: &[StyledSegment]) -> String {
    let mut out = String::new();
    for seg in segs {
        push_sanitized_no_breaks(&mut out, &seg.text);
    }
    out
}

pub fn utf16_to_byte_range(text: &str, offset_utf16: usize, length_utf16: usize) -> Option<(usize, usize)> {
    let target_end_u16 = offset_utf16.saturating_add(length_utf16);
    let mut cur_u16 = 0usize;
    let mut start_byte = if offset_utf16 == 0 { Some(0) } else { None };
    let mut end_byte = if target_end_u16 == 0 { Some(0) } else { None };
    for (byte_idx, ch) in text.char_indices() {
        if start_byte.is_none() && cur_u16 >= offset_utf16 {
            start_byte = Some(byte_idx);
        }
        cur_u16 = cur_u16.saturating_add(ch.len_utf16());
        if end_byte.is_none() && cur_u16 >= target_end_u16 {
            end_byte = Some(byte_idx + ch.len_utf8());
            break;
        }
    }
    if start_byte.is_none() && cur_u16 >= offset_utf16 {
        start_byte = Some(text.len());
    }
    if end_byte.is_none() {
        end_byte = Some(text.len());
    }
    let s = start_byte?;
    let e = end_byte?.max(s).min(text.len());
    Some((s, e))
}

pub fn byte_to_utf16_offset(text: &str, byte_idx: usize) -> usize {
    let mut safe = byte_idx.min(text.len());
    while safe > 0 && !text.is_char_boundary(safe) {
        safe -= 1;
    }
    text[..safe].encode_utf16().count()
}

pub fn parse_rich_blocks(text: &str, explicit: &[RichEntity]) -> Vec<RichBlock> {
    if !explicit.is_empty() {
        return build_blocks_from_explicit(text, explicit);
    }
    parse_markdown_and_tokens(text)
}

/// Bounded cache for [`parse_rich_blocks`] keyed by `(hash(text, explicit), text.len(), explicit.len())`
/// with exact content equality verification on hit. Prevents parsing the same message twice per frame
/// (bubble width measurement + body rendering) and across repeated repaints.
pub fn parse_rich_blocks_cached(
    text: &str,
    explicit: &[RichEntity],
) -> std::sync::Arc<Vec<RichBlock>> {
    use std::collections::hash_map::DefaultHasher;
    use std::collections::{HashMap, VecDeque};
    use std::hash::{Hash, Hasher};
    use std::sync::{Arc, OnceLock};

    const MAX_RICH_BLOCK_CACHE_ENTRIES: usize = 512;
    type RichCacheKey = (u64, usize, usize);

    struct CachedRichEntry {
        text: String,
        explicit: Vec<RichEntity>,
        blocks: Arc<Vec<RichBlock>>,
    }

    struct RichBlockLru {
        entries: HashMap<RichCacheKey, CachedRichEntry>,
        order: VecDeque<RichCacheKey>,
    }

    impl RichBlockLru {
        fn new() -> Self {
            Self {
                entries: HashMap::with_capacity(256),
                order: VecDeque::with_capacity(256),
            }
        }

        fn touch(&mut self, key: RichCacheKey) {
            if let Some(pos) = self.order.iter().rposition(|k| *k == key) {
                self.order.remove(pos);
            }
            self.order.push_back(key);
        }

        fn get(&mut self, key: RichCacheKey, text: &str, explicit: &[RichEntity]) -> Option<Arc<Vec<RichBlock>>> {
            let hit = self.entries.get(&key).and_then(|entry| {
                if entry.text == text && entry.explicit.as_slice() == explicit {
                    Some(Arc::clone(&entry.blocks))
                } else {
                    None
                }
            })?;
            self.touch(key);
            Some(hit)
        }

        fn insert(&mut self, key: RichCacheKey, entry: CachedRichEntry) {
            if self.entries.contains_key(&key) {
                self.entries.insert(key, entry);
                self.touch(key);
                return;
            }
            while self.entries.len() >= MAX_RICH_BLOCK_CACHE_ENTRIES {
                if let Some(oldest) = self.order.pop_front() {
                    self.entries.remove(&oldest);
                } else {
                    break;
                }
            }
            self.entries.insert(key, entry);
            self.order.push_back(key);
        }
    }

    static RICH_BLOCK_CACHE: OnceLock<parking_lot::Mutex<RichBlockLru>> = OnceLock::new();

    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    explicit.hash(&mut hasher);
    let key = (hasher.finish(), text.len(), explicit.len());

    let cache = RICH_BLOCK_CACHE.get_or_init(|| parking_lot::Mutex::new(RichBlockLru::new()));
    if let Some(hit) = cache.lock().get(key, text, explicit) {
        return hit;
    }

    let blocks = Arc::new(parse_rich_blocks(text, explicit));
    cache.lock().insert(
        key,
        CachedRichEntry {
            text: text.to_owned(),
            explicit: explicit.to_vec(),
            blocks: Arc::clone(&blocks),
        },
    );
    blocks
}

fn build_blocks_from_explicit(text: &str, explicit: &[RichEntity]) -> Vec<RichBlock> {
    let mut pre_ranges: Vec<(usize, usize, String)> = Vec::new();
    let mut quote_ranges: Vec<(usize, usize, bool)> = Vec::new();
    for ent in explicit {
        if let Some((s, e)) = utf16_to_byte_range(text, ent.offset_utf16, ent.length_utf16) {
            match &ent.kind {
                EntityKind::Pre { language } => pre_ranges.push((s, e, language.clone())),
                EntityKind::Blockquote { collapsed } => quote_ranges.push((s, e, *collapsed)),
                _ => {}
            }
        }
    }
    let mut special: Vec<(usize, usize, bool, String, bool)> = Vec::new();
    for (s, e, lang) in pre_ranges {
        special.push((s, e, true, lang, false));
    }
    for (s, e, collapsed) in quote_ranges {
        special.push((s, e, false, String::new(), collapsed));
    }
    special.sort_by_key(|item| item.0);
    let mut blocks = Vec::new();
    let mut cursor = 0usize;
    let mut quote_id = 0usize;
    let mut spoiler_id = 0usize;
    for (s, e, is_pre, lang, collapsed) in special {
        if s > cursor {
            push_explicit_paragraph_lines(
                text,
                cursor,
                s,
                explicit,
                &mut spoiler_id,
                &mut blocks,
            );
        }
        if is_pre {
            blocks.push(RichBlock::PreCode {
                language: lang,
                code: text[s..e].trim_matches('\n').to_string(),
            });
        } else {
            let mut q_lines = Vec::new();
            let trimmed_slice = text[s..e].trim_end_matches(|c| c == '\n' || c == '\r');
            let mut rel = 0usize;
            for raw_line in trimmed_slice.split('\n') {
                let line_byte_len = raw_line.len();
                let trimmed_line = raw_line.trim_end_matches('\r');
                let abs_start = s + rel;
                let abs_end = abs_start + trimmed_line.len();
                q_lines.push(slice_inline_with_entities(
                    text,
                    abs_start,
                    abs_end,
                    explicit,
                    &mut spoiler_id,
                ));
                rel += line_byte_len + 1;
            }
            if q_lines.is_empty() {
                q_lines.push(Vec::new());
            }
            blocks.push(RichBlock::Blockquote {
                lines: q_lines,
                collapsed_default: collapsed,
                block_id: quote_id,
            });
            quote_id += 1;
        }
        cursor = e;
    }
    if cursor < text.len() {
        push_explicit_paragraph_lines(
            text,
            cursor,
            text.len(),
            explicit,
            &mut spoiler_id,
            &mut blocks,
        );
    }
    if blocks.is_empty() {
        blocks.push(RichBlock::Paragraph(Vec::new()));
    }
    blocks
}

fn push_explicit_paragraph_lines(
    text: &str,
    range_start: usize,
    range_end: usize,
    explicit: &[RichEntity],
    spoiler_id: &mut usize,
    blocks: &mut Vec<RichBlock>,
) {
    if range_start >= range_end {
        return;
    }
    let slice = &text[range_start..range_end];
    let mut rel = 0usize;
    for raw_line in slice.split('\n') {
        let line_byte_len = raw_line.len();
        let trimmed_line = raw_line.trim_end_matches('\r');
        let abs_start = range_start + rel;
        let abs_end = abs_start + trimmed_line.len();
        if trimmed_line.is_empty() {
            if abs_start < range_end {
                let prev_is_empty =
                    matches!(blocks.last(), Some(RichBlock::Paragraph(s)) if s.is_empty());
                if !blocks.is_empty() && !prev_is_empty {
                    blocks.push(RichBlock::Paragraph(Vec::new()));
                }
            }
        } else {
            blocks.push(RichBlock::Paragraph(slice_inline_with_entities(
                text,
                abs_start,
                abs_end,
                explicit,
                spoiler_id,
            )));
        }
        rel += line_byte_len + 1;
    }
}

fn slice_inline_with_entities(
    text: &str,
    range_start: usize,
    range_end: usize,
    explicit: &[RichEntity],
    spoiler_counter: &mut usize,
) -> Vec<StyledSegment> {
    let slice_end = range_end.min(text.len());
    let slice_start = range_start.min(slice_end);
    if slice_start >= slice_end {
        return Vec::new();
    }
    let mut cuts = vec![slice_start, slice_end];
    let mut mapped: Vec<(usize, usize, &EntityKind, Option<usize>)> = Vec::new();
    for ent in explicit {
        if let Some((s, e)) = utf16_to_byte_range(text, ent.offset_utf16, ent.length_utf16) {
            let cs = s.max(slice_start);
            let ce = e.min(slice_end);
            if cs < ce && !matches!(ent.kind, EntityKind::Pre { .. } | EntityKind::Blockquote { .. }) {
                let sp_id = if matches!(ent.kind, EntityKind::Spoiler) {
                    let id = *spoiler_counter;
                    *spoiler_counter += 1;
                    Some(id)
                } else {
                    None
                };
                cuts.push(cs);
                cuts.push(ce);
                mapped.push((cs, ce, &ent.kind, sp_id));
            }
        }
    }
    cuts.sort_unstable();
    cuts.dedup();
    let mut out = Vec::new();
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        if a >= b {
            continue;
        }
        let chunk = &text[a..b];
        let mut flags = InlineStyleFlags::default();
        let mut sp_id = None;
        for (ms, me, kind, maybe_sp) in &mapped {
            if a >= *ms && b <= *me {
                match kind {
                    EntityKind::Bold => flags.bold = true,
                    EntityKind::Italic => flags.italic = true,
                    EntityKind::Underline => flags.underline = true,
                    EntityKind::Strikethrough => flags.strike = true,
                    EntityKind::Code => flags.code = true,
                    EntityKind::Spoiler => {
                        flags.spoiler = true;
                        sp_id = *maybe_sp;
                    }
                    EntityKind::Url => flags.link_url = Some(text[*ms..*me].to_string()),
                    EntityKind::TextUrl { url } => flags.link_url = Some(url.clone()),
                    EntityKind::Mention => {
                        flags.mention = Some(text[*ms..*me].to_string());
                    }
                    EntityKind::MentionName { user_id } => {
                        flags.mention = Some(text[*ms..*me].to_string());
                        flags.mention_user_id = Some(*user_id);
                    }
                    EntityKind::Hashtag => flags.hashtag = Some(text[*ms..*me].to_string()),
                    EntityKind::Cashtag => flags.cashtag = Some(text[*ms..*me].to_string()),
                    EntityKind::BotCommand => flags.bot_command = Some(text[*ms..*me].to_string()),
                    EntityKind::Email => flags.email = Some(text[*ms..*me].to_string()),
                    EntityKind::Phone => flags.phone = Some(text[*ms..*me].to_string()),
                    EntityKind::BankCard => flags.bank_card = Some(text[*ms..*me].to_string()),
                    EntityKind::CustomEmoji { document_id } => {
                        flags.custom_emoji_id = Some(*document_id);
                    }
                    EntityKind::FormattedDate { timestamp, format } => {
                        flags.formatted_date = Some((*timestamp, format.clone()));
                    }
                    EntityKind::DiffInsert => flags.diff_kind = Some(DiffEntityKind::Insert),
                    EntityKind::DiffDelete => flags.diff_kind = Some(DiffEntityKind::Delete),
                    EntityKind::DiffReplace => flags.diff_kind = Some(DiffEntityKind::Replace),
                    EntityKind::Pre { .. } | EntityKind::Blockquote { .. } => {}
                }
            }
        }
        out.push(StyledSegment {
            text: chunk.to_string(),
            flags,
            spoiler_id: sp_id,
        });
    }
    out
}

fn is_markdown_divider(trimmed: &str) -> bool {
    let mut marker: Option<char> = None;
    let mut count = 0usize;
    for ch in trimmed.chars() {
        if ch == ' ' || ch == '\t' {
            continue;
        }
        if matches!(ch, '-' | '*' | '_') {
            if let Some(m) = marker {
                if m != ch {
                    return false;
                }
            } else {
                marker = Some(ch);
            }
            count += 1;
        } else {
            return false;
        }
    }
    count >= 3
}

fn parse_markdown_heading(line: &str) -> Option<(u8, &str)> {
    let trimmed_start = line.trim_start();
    let hashes = trimmed_start.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed_start[hashes..];
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let mut body = rest.trim();
    let no_trailing = body.trim_end_matches('#');
    if no_trailing.len() < body.len()
        && (no_trailing.is_empty() || no_trailing.ends_with(char::is_whitespace))
    {
        body = no_trailing.trim_end();
    }
    if body.is_empty() {
        return None;
    }
    Some((hashes as u8, body))
}

fn parse_markdown_list_item(line: &str) -> Option<(String, u8, &str)> {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    let indent = (leading_spaces / 2).min(4) as u8;
    let trimmed_start = line.trim_start();
    if let Some(rest) = trimmed_start
        .strip_prefix("- ")
        .or_else(|| trimmed_start.strip_prefix("* "))
        .or_else(|| trimmed_start.strip_prefix("+ "))
        .or_else(|| trimmed_start.strip_prefix("• "))
    {
        return Some(("•".to_string(), indent, rest));
    }
    let digit_len = trimmed_start
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if (1..=3).contains(&digit_len) {
        let after_digits = &trimmed_start[digit_len..];
        if let Some(rest) = after_digits
            .strip_prefix(". ")
            .or_else(|| after_digits.strip_prefix(") "))
        {
            let bullet = format!("{}.", &trimmed_start[..digit_len]);
            return Some((bullet, indent, rest));
        }
    }
    None
}

fn split_gfm_table_cells(line: &str) -> Option<Vec<&str>> {
    let trimmed = line.trim();
    if !trimmed.contains('|') {
        return None;
    }
    let inner = trimmed
        .strip_prefix('|')
        .unwrap_or(trimmed);
    let inner = inner
        .strip_suffix('|')
        .unwrap_or(inner);
    let cells: Vec<&str> = inner.split('|').map(str::trim).collect();
    if cells.len() >= 2 {
        Some(cells)
    } else {
        None
    }
}

fn is_gfm_table_separator(line: &str) -> bool {
    let Some(cells) = split_gfm_table_cells(line) else {
        return false;
    };
    cells.iter().all(|cell| {
        let c = cell.trim();
        let dashes = c.bytes().filter(|&b| b == b'-').count();
        dashes >= 3 && c.bytes().all(|b| matches!(b, b'-' | b':' | b' '))
    })
}

fn parse_markdown_and_tokens(text: &str) -> Vec<RichBlock> {
    let mut blocks = Vec::new();
    let lines: Vec<&str> = text.split('\n').collect();
    let mut i = 0usize;
    let mut quote_id = 0usize;
    let mut spoiler_id = 0usize;

    while i < lines.len() {
        let line = lines[i].trim_end_matches('\r');
        let trimmed = line.trim();
        if let Some(rest) = line.trim_start().strip_prefix("```") {
            let language = rest.trim().to_string();
            let mut code_lines = Vec::new();
            i += 1;
            while i < lines.len()
                && !lines[i].trim_end_matches('\r').trim_start().starts_with("```")
            {
                code_lines.push(lines[i].trim_end_matches('\r'));
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            blocks.push(RichBlock::PreCode {
                language,
                code: code_lines.join("\n"),
            });
            continue;
        }
        if trimmed.is_empty() {
            let prev_is_empty =
                matches!(blocks.last(), Some(RichBlock::Paragraph(s)) if s.is_empty());
            if !blocks.is_empty() && !prev_is_empty {
                blocks.push(RichBlock::Paragraph(Vec::new()));
            }
            i += 1;
            continue;
        }
        if line.trim_start().starts_with('>') {
            let mut q_lines = Vec::new();
            while i < lines.len() {
                let raw_q = lines[i].trim_end_matches('\r');
                let trimmed_q = raw_q.trim_start();
                if !trimmed_q.starts_with('>') {
                    break;
                }
                let mut clean_q = trimmed_q;
                while let Some(after_gt) = clean_q.strip_prefix('>') {
                    clean_q = after_gt.strip_prefix(' ').unwrap_or(after_gt);
                }
                q_lines.push(parse_inline_markdown(clean_q, &mut spoiler_id));
                i += 1;
            }
            let collapsed_default = q_lines.len() > 4;
            blocks.push(RichBlock::Blockquote {
                lines: q_lines,
                collapsed_default,
                block_id: quote_id,
            });
            quote_id += 1;
            continue;
        }
        if is_markdown_divider(trimmed) {
            blocks.push(RichBlock::Divider);
            i += 1;
            continue;
        }
        if let Some((level, body)) = parse_markdown_heading(line) {
            blocks.push(RichBlock::Heading {
                level,
                segments: parse_inline_markdown(body, &mut spoiler_id),
            });
            i += 1;
            continue;
        }
        if i + 1 < lines.len() {
            let next_line = lines[i + 1].trim_end_matches('\r');
            if is_gfm_table_separator(next_line) {
                if let Some(header_cells) = split_gfm_table_cells(line) {
                    let headers: Vec<Vec<StyledSegment>> = header_cells
                        .into_iter()
                        .map(|c| parse_inline_markdown(c, &mut spoiler_id))
                        .collect();
                    let col_count = headers.len();
                    i += 2;
                    let mut rows: Vec<Vec<Vec<StyledSegment>>> = Vec::new();
                    while i < lines.len() {
                        let body_line = lines[i].trim_end_matches('\r');
                        if body_line.trim().is_empty() {
                            break;
                        }
                        let Some(body_cells) = split_gfm_table_cells(body_line) else {
                            break;
                        };
                        let mut parsed_row: Vec<Vec<StyledSegment>> = body_cells
                            .into_iter()
                            .take(col_count)
                            .map(|c| parse_inline_markdown(c, &mut spoiler_id))
                            .collect();
                        while parsed_row.len() < col_count {
                            parsed_row.push(Vec::new());
                        }
                        rows.push(parsed_row);
                        i += 1;
                    }
                    blocks.push(RichBlock::Table { headers, rows });
                    continue;
                }
            }
        }
        if let Some((bullet, indent, body)) = parse_markdown_list_item(line) {
            blocks.push(RichBlock::ListItem {
                bullet,
                indent,
                segments: parse_inline_markdown(body, &mut spoiler_id),
            });
            i += 1;
            continue;
        }
        blocks.push(RichBlock::Paragraph(parse_inline_markdown(
            line,
            &mut spoiler_id,
        )));
        i += 1;
    }
    if blocks.is_empty() {
        blocks.push(RichBlock::Paragraph(Vec::new()));
    }
    blocks
}

fn try_parse_markdown_link(rem: &str) -> Option<(&str, String, usize)> {
    let after_open = rem.strip_prefix('[')?;
    let close_bracket = after_open.find(']')?;
    let label = &after_open[..close_bracket];
    if label.is_empty() {
        return None;
    }
    let after_close = &after_open[close_bracket + 1..];
    let after_paren = after_close.strip_prefix('(')?;
    let mut depth = 1usize;
    let mut end_paren = None;
    for (idx, ch) in after_paren.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    end_paren = Some(idx);
                    break;
                }
            }
            c if c.is_whitespace() => return None,
            _ => {}
        }
    }
    let close_paren = end_paren?;
    let url = after_paren[..close_paren].trim();
    let is_tg_scheme = url
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("tg://"));
    let valid_tg = is_tg_scheme
        && url.len() > 5
        && url.as_bytes().get(5).is_some_and(u8::is_ascii_alphanumeric)
        && url.bytes().all(|b| b.is_ascii() && !b.is_ascii_control());
    if !(url.starts_with("http://")
        || url.starts_with("https://")
        || valid_tg
        || url.starts_with("mailto:"))
    {
        return None;
    }
    let consumed = 1 + close_bracket + 2 + close_paren + 1;
    Some((label, url.to_string(), consumed))
}

fn find_closing_single_asterisk(after: &str) -> Option<usize> {
    let first = after.chars().next()?;
    if first.is_whitespace() || first == '*' {
        return None;
    }
    let bytes = after.as_bytes();
    let mut idx = 0usize;
    let mut prev_ws = false;
    while idx < bytes.len() {
        if bytes[idx] == b'*' {
            if idx + 1 < bytes.len() && bytes[idx + 1] == b'*' {
                idx += 2;
                prev_ws = false;
                continue;
            }
            if idx > 0 && !prev_ws {
                return Some(idx);
            }
        }
        let ch = after[idx..].chars().next()?;
        prev_ws = ch.is_whitespace();
        idx += ch.len_utf8();
    }
    None
}

fn push_segment_coalesced(segs: &mut Vec<StyledSegment>, seg: StyledSegment) {
    if seg.text.is_empty() {
        return;
    }
    if seg.spoiler_id.is_none() {
        if let Some(last) = segs.last_mut() {
            if last.spoiler_id.is_none() && last.flags == seg.flags {
                last.text.push_str(&seg.text);
                return;
            }
        }
    }
    segs.push(seg);
}

pub(crate) fn extract_bare_url_prefix(rem: &str) -> Option<&str> {
    let is_tg_scheme = rem
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("tg://"));
    if !(rem.starts_with("https://") || rem.starts_with("http://") || is_tg_scheme) {
        return None;
    }
    let end = rem
        .find(|c: char| {
            c.is_whitespace()
                || (is_tg_scheme
                    && (!c.is_ascii()
                        || c.is_ascii_control()
                        || matches!(c, '"' | '\'' | '`' | '<' | '>')))
                || matches!(
                    c,
                    '"' | '`' | '<' | '>'
                        | '。' | '，' | '）' | '（' | '；' | '：' | '！' | '？'
                        | '、' | '》' | '《' | '」' | '「' | '】' | '【'
                )
        })
        .unwrap_or(rem.len());
    let raw_url = &rem[..end];
    let trimmed = raw_url.trim_end_matches(|c: char| {
        matches!(
            c,
            '.' | ',' | '!' | '?' | ')' | ']' | '}' | '>' | ';' | ':'
                | '"' | '\'' | '`'
                | '。' | '，' | '）' | '；' | '：' | '！' | '？'
                | '、' | '》' | '」' | '】'
        )
    });
    if is_tg_scheme {
        if trimmed.len() > 5
            && trimmed.as_bytes().get(5).is_some_and(u8::is_ascii_alphanumeric)
        {
            Some(trimmed)
        } else {
            None
        }
    } else {
        let clean = if trimmed.is_empty() { raw_url } else { trimmed };
        (!clean.is_empty()).then_some(clean)
    }
}

fn parse_inline_markdown(text: &str, spoiler_id: &mut usize) -> Vec<StyledSegment> {
    let mut segs = Vec::new();
    let mut pos = 0usize;
    let bytes = text.as_bytes();
    while pos < bytes.len() {
        let rem = &text[pos..];
        if rem.starts_with('[') {
            if let Some((label, url, consumed)) = try_parse_markdown_link(rem) {
                for mut inner_seg in parse_inline_markdown(label, spoiler_id) {
                    inner_seg.flags.link_url = Some(url.clone());
                    push_segment_coalesced(&mut segs, inner_seg);
                }
                pos += consumed;
                continue;
            }
        }
        if let Some(after_u) = rem.strip_prefix("<u>") {
            if let Some(close_u) = after_u.find("</u>") {
                if close_u > 0 {
                    let inner = &after_u[..close_u];
                    for mut inner_seg in parse_inline_markdown(inner, spoiler_id) {
                        inner_seg.flags.underline = true;
                        push_segment_coalesced(&mut segs, inner_seg);
                    }
                    pos += 3 + close_u + 4;
                    continue;
                }
            }
        }
        let matched = [("**", 0), ("__", 1), ("~~", 2), ("||", 3), ("`", 4)]
            .into_iter()
            .find_map(|(delim, kind)| {
                rem.strip_prefix(delim).and_then(|after| {
                    after.find(delim).filter(|&end| end > 0).map(|end| {
                        (delim.len(), end, kind)
                    })
                })
            });
        if let Some((dlen, inner_len, kind)) = matched {
            let inner = &rem[dlen..dlen + inner_len];
            match kind {
                0 | 1 | 2 => {
                    for mut inner_seg in parse_inline_markdown(inner, spoiler_id) {
                        match kind {
                            0 => inner_seg.flags.bold = true,
                            1 => inner_seg.flags.italic = true,
                            _ => inner_seg.flags.strike = true,
                        }
                        push_segment_coalesced(&mut segs, inner_seg);
                    }
                }
                3 => {
                    let mut flags = InlineStyleFlags::default();
                    flags.spoiler = true;
                    let sp = Some(*spoiler_id);
                    *spoiler_id += 1;
                    segs.push(StyledSegment {
                        text: inner.to_string(),
                        flags,
                        spoiler_id: sp,
                    });
                }
                _ => {
                    let mut flags = InlineStyleFlags::default();
                    flags.code = true;
                    push_segment_coalesced(
                        &mut segs,
                        StyledSegment {
                            text: inner.to_string(),
                            flags,
                            spoiler_id: None,
                        },
                    );
                }
            }
            pos += dlen * 2 + inner_len;
            continue;
        }
        if rem.starts_with('*') && !rem.starts_with("**") {
            if let Some(inner_len) = find_closing_single_asterisk(&rem[1..]) {
                let inner = &rem[1..1 + inner_len];
                for mut inner_seg in parse_inline_markdown(inner, spoiler_id) {
                    inner_seg.flags.italic = true;
                    push_segment_coalesced(&mut segs, inner_seg);
                }
                pos += 2 + inner_len;
                continue;
            }
        }
        if let Some(url) = extract_bare_url_prefix(rem) {
            let clean_len = url.len();
            let mut flags = InlineStyleFlags::default();
            flags.link_url = Some(url.to_string());
            push_segment_coalesced(
                &mut segs,
                StyledSegment {
                    text: url.to_string(),
                    flags,
                    spoiler_id: None,
                },
            );
            pos += clean_len;
            continue;
        }
        // OpenBot structured @[Name](kind:id) reference token
        if rem.starts_with("@[") {
            if let Some(close_br) = rem[2..].find("](") {
                let label = &rem[2..2 + close_br];
                let after_lp = &rem[2 + close_br + 2..];
                if let Some(close_p) = after_lp.find(')') {
                    let target = &after_lp[..close_p];
                    if !label.is_empty() && !target.is_empty() {
                        let (kind, id) = target
                            .split_once(':')
                            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                            .unwrap_or_else(|| ("agent".to_string(), target.trim().to_string()));
                        let consumed = 2 + close_br + 2 + close_p + 1;
                        let mut flags = InlineStyleFlags::default();
                        flags.mention = Some(format!("@{}", label));
                        flags.reference_chip = Some((kind, id, label.to_string()));
                        segs.push(StyledSegment {
                            text: label.to_string(),
                            flags,
                            spoiler_id: None,
                        });
                        pos += consumed;
                        continue;
                    }
                }
            }
        }
        // OpenBot $skill:slug / $workflow:slug / $routine:slug / $mcp:slug reference token
        if rem.starts_with('$')
            && (pos == 0
                || text[..pos].ends_with(|c: char| c.is_whitespace() || c == '(' || c == '（'))
            && rem.len() > 2
        {
            let token_len = 1 + rem[1..]
                .find(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '-' | ':' | '.'))
                .unwrap_or(rem.len() - 1);
            if token_len > 2 {
                let tok = &rem[..token_len];
                if let Some((kind_raw, slug)) = tok[1..].split_once(':') {
                    let kind_lc = kind_raw.to_ascii_lowercase();
                    if matches!(kind_lc.as_str(), "skill" | "workflow" | "routine" | "mcp")
                        && !slug.is_empty()
                    {
                        let mut flags = InlineStyleFlags::default();
                        flags.bot_command = Some(tok.to_string());
                        flags.reference_chip = Some((kind_lc, slug.to_string(), tok.to_string()));
                        segs.push(StyledSegment {
                            text: tok.to_string(),
                            flags,
                            spoiler_id: None,
                        });
                        pos += token_len;
                        continue;
                    }
                }
            }
        }
        let leading_ok = pos == 0
            || text[..pos]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_whitespace() || c == '(' || c == '（');
        if (rem.starts_with('#')
            || (rem.starts_with('@') && leading_ok)
            || (rem.starts_with('/') && leading_ok))
            && rem.len() > 1
        {
            let prefix = rem.chars().next().unwrap();
            let token_len = 1 + rem[1..]
                .find(|c: char| !c.is_alphanumeric() && c != '_')
                .unwrap_or(rem.len() - 1);
            if token_len > 1 {
                let tok = rem[..token_len].to_string();
                let mut flags = InlineStyleFlags::default();
                match prefix {
                    '@' => {
                        flags.mention = Some(tok.clone());
                        let handle = tok.trim_start_matches('@');
                        if handle.eq_ignore_ascii_case("everyone") {
                            flags.reference_chip = Some((
                                "everyone".to_string(),
                                "everyone".to_string(),
                                "@everyone".to_string(),
                            ));
                        }
                    }
                    '#' => flags.hashtag = Some(tok.clone()),
                    _ => flags.bot_command = Some(tok.clone()),
                }
                push_segment_coalesced(
                    &mut segs,
                    StyledSegment {
                        text: tok,
                        flags,
                        spoiler_id: None,
                    },
                );
                pos += token_len;
                continue;
            }
        }
        let ch = rem.chars().next().unwrap();
        let next = pos + ch.len_utf8();
        push_segment_coalesced(
            &mut segs,
            StyledSegment {
                text: ch.to_string(),
                flags: InlineStyleFlags::default(),
                spoiler_id: None,
            },
        );
        pos = next;
    }
    segs
}

/// Converts a wire/protocol `MessageEntity` (UTF-16 offsets) to desktop `RichEntity`.
pub fn proto_entity_to_rich(e: &gpui_telegram_proto::message::MessageEntity) -> RichEntity {
    use gpui_telegram_proto::message::MessageEntityType as P;
    let kind = match &e.entity_type {
        P::Bold => EntityKind::Bold,
        P::Italic => EntityKind::Italic,
        P::Underline => EntityKind::Underline,
        P::Strikethrough => EntityKind::Strikethrough,
        P::Spoiler => EntityKind::Spoiler,
        P::Code => EntityKind::Code,
        P::Pre { language } => EntityKind::Pre {
            language: language.clone().unwrap_or_default(),
        },
        P::Url => EntityKind::Url,
        P::TextUrl { url } => EntityKind::TextUrl { url: url.clone() },
        P::Mention => EntityKind::Mention,
        P::MentionName { user_id } => EntityKind::MentionName {
            user_id: (*user_id).max(0) as u64,
        },
        P::Hashtag => EntityKind::Hashtag,
        P::BotCommand => EntityKind::BotCommand,
        P::Cashtag => EntityKind::Cashtag,
        P::CustomEmoji { document_id } => EntityKind::CustomEmoji {
            document_id: *document_id,
        },
        P::Blockquote { collapsed } => EntityKind::Blockquote {
            collapsed: *collapsed,
        },
        P::Email => EntityKind::Email,
        P::Phone => EntityKind::Phone,
        P::BankCard => EntityKind::BankCard,
        P::FormattedDate { timestamp, format } => EntityKind::FormattedDate {
            timestamp: *timestamp,
            format: format.clone(),
        },
        P::DiffInsert => EntityKind::DiffInsert,
        P::DiffDelete => EntityKind::DiffDelete,
        P::DiffReplace => EntityKind::DiffReplace,
    };
    RichEntity {
        offset_utf16: e.offset as usize,
        length_utf16: e.length as usize,
        kind,
    }
}

/// Converts a desktop `RichEntity` back to a wire/protocol `MessageEntity`.
pub fn rich_entity_to_proto(e: &RichEntity) -> gpui_telegram_proto::message::MessageEntity {
    use gpui_telegram_proto::message::{MessageEntity, MessageEntityType as P};
    let entity_type = match &e.kind {
        EntityKind::Bold => P::Bold,
        EntityKind::Italic => P::Italic,
        EntityKind::Underline => P::Underline,
        EntityKind::Strikethrough => P::Strikethrough,
        EntityKind::Spoiler => P::Spoiler,
        EntityKind::Code => P::Code,
        EntityKind::Pre { language } => P::Pre {
            language: (!language.is_empty()).then(|| language.clone()),
        },
        EntityKind::Url => P::Url,
        EntityKind::TextUrl { url } => P::TextUrl { url: url.clone() },
        EntityKind::Mention => P::Mention,
        EntityKind::MentionName { user_id } => P::MentionName {
            user_id: *user_id as i64,
        },
        EntityKind::Hashtag => P::Hashtag,
        EntityKind::BotCommand => P::BotCommand,
        EntityKind::Cashtag => P::Cashtag,
        EntityKind::CustomEmoji { document_id } => P::CustomEmoji {
            document_id: *document_id,
        },
        EntityKind::Blockquote { collapsed } => P::Blockquote {
            collapsed: *collapsed,
        },
        EntityKind::Email => P::Email,
        EntityKind::Phone => P::Phone,
        EntityKind::BankCard => P::BankCard,
        EntityKind::FormattedDate { timestamp, format } => P::FormattedDate {
            timestamp: *timestamp,
            format: format.clone(),
        },
        EntityKind::DiffInsert => P::DiffInsert,
        EntityKind::DiffDelete => P::DiffDelete,
        EntityKind::DiffReplace => P::DiffReplace,
    };
    MessageEntity::new(e.offset_utf16 as u32, e.length_utf16 as u32, entity_type)
}

fn push_entity_if_nonempty(
    out_entities: &mut Vec<gpui_telegram_proto::message::MessageEntity>,
    start_u16: usize,
    end_u16: usize,
    entity_type: gpui_telegram_proto::message::MessageEntityType,
) {
    if end_u16 > start_u16 {
        out_entities.push(gpui_telegram_proto::message::MessageEntity::new(
            start_u16 as u32,
            (end_u16 - start_u16) as u32,
            entity_type,
        ));
    }
}

fn extract_email_prefix(rem: &str) -> Option<&str> {
    let bytes = rem.as_bytes();
    let mut i = 0usize;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'_' | b'%' | b'+' | b'-'))
    {
        i += 1;
    }
    if i == 0 || i >= bytes.len() || bytes[i] != b'@' {
        return None;
    }
    let at_pos = i;
    i += 1;
    let domain_start = i;
    let mut dot_count = 0usize;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'-'))
    {
        if bytes[i] == b'.' {
            dot_count += 1;
        }
        i += 1;
    }
    let raw = rem[..i].trim_end_matches('.');
    let domain = raw.get(domain_start..)?;
    if at_pos >= 1
        && dot_count >= 1
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && domain.split('.').last().is_some_and(|tld| tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic()))
    {
        Some(raw)
    } else {
        None
    }
}

fn extract_phone_prefix(rem: &str) -> Option<&str> {
    if !rem.starts_with('+') {
        return None;
    }
    let bytes = rem.as_bytes();
    let mut i = 1usize;
    let mut digits = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'0'..=b'9' => {
                digits += 1;
                i += 1;
            }
            b'-' | b' ' | b'(' | b')' => {
                i += 1;
            }
            _ => break,
        }
    }
    let trimmed = rem[..i].trim_end_matches(|c: char| matches!(c, '-' | ' ' | '('));
    if (7..=15).contains(&digits) && trimmed.len() >= 8 {
        Some(trimmed)
    } else {
        None
    }
}

fn extract_cashtag_prefix(rem: &str) -> Option<&str> {
    if !rem.starts_with('$') || rem.len() < 3 {
        return None;
    }
    let after = &rem[1..];
    let len = after
        .bytes()
        .take_while(|b| b.is_ascii_uppercase())
        .count();
    if !(2..=8).contains(&len) {
        return None;
    }
    if after.as_bytes().get(len).is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_')) {
        return None;
    }
    Some(&rem[..1 + len])
}

fn parse_inline_composer_markup(
    input: &str,
    out_text: &mut String,
    out_u16: &mut usize,
    out_entities: &mut Vec<gpui_telegram_proto::message::MessageEntity>,
) {
    use gpui_telegram_proto::message::MessageEntityType as P;
    let mut pos = 0usize;
    let bytes = input.as_bytes();
    while pos < bytes.len() {
        let rem = &input[pos..];
        // Preserve OpenBot @[Name](kind:id) tokens verbatim
        if rem.starts_with("@[") {
            if let Some(close_br) = rem[2..].find("](") {
                let after_lp = &rem[2 + close_br + 2..];
                if let Some(close_p) = after_lp.find(')') {
                    let consumed = 2 + close_br + 2 + close_p + 1;
                    let tok = &rem[..consumed];
                    out_text.push_str(tok);
                    *out_u16 += tok.encode_utf16().count();
                    pos += consumed;
                    continue;
                }
            }
        }
        // Preserve OpenBot $skill:slug / $workflow:slug / $routine:slug / $mcp:slug verbatim
        if rem.starts_with('$')
            && (pos == 0 || input[..pos].ends_with(|c: char| c.is_whitespace() || c == '(' || c == '（'))
            && rem.len() > 2
        {
            let token_len = 1 + rem[1..]
                .find(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '-' | ':' | '.'))
                .unwrap_or(rem.len() - 1);
            if token_len > 2 {
                let tok = &rem[..token_len];
                if let Some((kind_raw, slug)) = tok[1..].split_once(':') {
                    let kind_lc = kind_raw.to_ascii_lowercase();
                    if matches!(kind_lc.as_str(), "skill" | "workflow" | "routine" | "mcp") && !slug.is_empty() {
                        out_text.push_str(tok);
                        *out_u16 += tok.encode_utf16().count();
                        pos += token_len;
                        continue;
                    }
                }
            }
        }
        // [label](url) -> TextUrl
        if rem.starts_with('[') {
            if let Some((label, url, consumed)) = try_parse_markdown_link(rem) {
                let start_u16 = *out_u16;
                parse_inline_composer_markup(label, out_text, out_u16, out_entities);
                push_entity_if_nonempty(out_entities, start_u16, *out_u16, P::TextUrl { url });
                pos += consumed;
                continue;
            }
        }
        // <u>underline</u> -> Underline
        if let Some(after_u) = rem.strip_prefix("<u>") {
            if let Some(close_u) = after_u.find("</u>") {
                if close_u > 0 {
                    let start_u16 = *out_u16;
                    parse_inline_composer_markup(&after_u[..close_u], out_text, out_u16, out_entities);
                    push_entity_if_nonempty(out_entities, start_u16, *out_u16, P::Underline);
                    pos += 3 + close_u + 4;
                    continue;
                }
            }
        }
        // **bold**, __italic__, ~~strike~~, ||spoiler||, `code`
        let matched = [("**", 0), ("__", 1), ("~~", 2), ("||", 3), ("`", 4)]
            .into_iter()
            .find_map(|(delim, kind)| {
                rem.strip_prefix(delim).and_then(|after| {
                    after.find(delim).filter(|&end| end > 0).map(|end| (delim.len(), end, kind))
                })
            });
        if let Some((dlen, inner_len, kind)) = matched {
            let inner = &rem[dlen..dlen + inner_len];
            let start_u16 = *out_u16;
            if kind == 4 {
                out_text.push_str(inner);
                *out_u16 += inner.encode_utf16().count();
                push_entity_if_nonempty(out_entities, start_u16, *out_u16, P::Code);
            } else {
                parse_inline_composer_markup(inner, out_text, out_u16, out_entities);
                let et = match kind {
                    0 => P::Bold,
                    1 => P::Italic,
                    2 => P::Strikethrough,
                    _ => P::Spoiler,
                };
                push_entity_if_nonempty(out_entities, start_u16, *out_u16, et);
            }
            pos += dlen * 2 + inner_len;
            continue;
        }
        // *italic*
        if rem.starts_with('*') && !rem.starts_with("**") {
            if let Some(inner_len) = find_closing_single_asterisk(&rem[1..]) {
                let inner = &rem[1..1 + inner_len];
                let start_u16 = *out_u16;
                parse_inline_composer_markup(inner, out_text, out_u16, out_entities);
                push_entity_if_nonempty(out_entities, start_u16, *out_u16, P::Italic);
                pos += 2 + inner_len;
                continue;
            }
        }
        // Bare URL
        if let Some(url) = extract_bare_url_prefix(rem) {
            let start_u16 = *out_u16;
            out_text.push_str(url);
            *out_u16 += url.encode_utf16().count();
            push_entity_if_nonempty(out_entities, start_u16, *out_u16, P::Url);
            pos += url.len();
            continue;
        }
        let leading_ok = pos == 0
            || input[..pos]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_whitespace() || matches!(c, '(' | '（' | '[' | '<' | ',' | ';'));
        if leading_ok {
            if let Some(email) = extract_email_prefix(rem) {
                let start_u16 = *out_u16;
                out_text.push_str(email);
                *out_u16 += email.encode_utf16().count();
                push_entity_if_nonempty(out_entities, start_u16, *out_u16, P::Email);
                pos += email.len();
                continue;
            }
            if let Some(phone) = extract_phone_prefix(rem) {
                let start_u16 = *out_u16;
                out_text.push_str(phone);
                *out_u16 += phone.encode_utf16().count();
                push_entity_if_nonempty(out_entities, start_u16, *out_u16, P::Phone);
                pos += phone.len();
                continue;
            }
            if let Some(cash) = extract_cashtag_prefix(rem) {
                let start_u16 = *out_u16;
                out_text.push_str(cash);
                *out_u16 += cash.encode_utf16().count();
                push_entity_if_nonempty(out_entities, start_u16, *out_u16, P::Cashtag);
                pos += cash.len();
                continue;
            }
        }
        if (rem.starts_with('#')
            || (rem.starts_with('@') && leading_ok)
            || (rem.starts_with('/') && leading_ok))
            && rem.len() > 1
        {
            let prefix = rem.chars().next().unwrap();
            let token_len = 1 + rem[1..]
                .find(|c: char| !c.is_alphanumeric() && c != '_')
                .unwrap_or(rem.len() - 1);
            if token_len > 1 {
                let tok = &rem[..token_len];
                let start_u16 = *out_u16;
                out_text.push_str(tok);
                *out_u16 += tok.encode_utf16().count();
                let et = match prefix {
                    '@' => P::Mention,
                    '#' => P::Hashtag,
                    _ => P::BotCommand,
                };
                push_entity_if_nonempty(out_entities, start_u16, *out_u16, et);
                pos += token_len;
                continue;
            }
        }
        let ch = rem.chars().next().unwrap();
        out_text.push(ch);
        *out_u16 += ch.len_utf16();
        pos += ch.len_utf8();
    }
}

/// Parses composer rich-text markup into plain wire text + validated UTF-16 `MessageEntity` spans.
/// Leaves plain text without explicit markup delimiters 100% untouched while detecting bare
/// URLs, `@mentions`, `#hashtags`, `$CASHTAGS`, `/commands`, emails, and international phones.
pub fn parse_composer_markup_to_entities(
    raw: &str,
) -> (String, Vec<gpui_telegram_proto::message::MessageEntity>) {
    use gpui_telegram_proto::message::{validate_message_entities, MessageEntityType as P};
    if raw.is_empty() {
        return (String::new(), Vec::new());
    }
    let lines: Vec<&str> = raw.split('\n').collect();
    let mut out_text = String::with_capacity(raw.len());
    let mut out_u16 = 0usize;
    let mut entities = Vec::new();
    let mut i = 0usize;
    let mut emitted_any = false;

    while i < lines.len() {
        let line = lines[i].trim_end_matches('\r');
        // Fenced code block ```lang\n...\n```
        if let Some(rest) = line.trim_start().strip_prefix("```") {
            let lang = rest.trim().to_string();
            let mut j = i + 1;
            let mut found_close = false;
            let mut code_lines = Vec::new();
            while j < lines.len() {
                let candidate = lines[j].trim_end_matches('\r');
                if candidate.trim_start().starts_with("```") {
                    found_close = true;
                    break;
                }
                code_lines.push(candidate);
                j += 1;
            }
            if found_close {
                if emitted_any {
                    out_text.push('\n');
                    out_u16 += 1;
                }
                let start_u16 = out_u16;
                let code_body = code_lines.join("\n");
                out_text.push_str(&code_body);
                out_u16 += code_body.encode_utf16().count();
                push_entity_if_nonempty(
                    &mut entities,
                    start_u16,
                    out_u16,
                    P::Pre {
                        language: (!lang.is_empty()).then_some(lang),
                    },
                );
                emitted_any = true;
                i = j + 1;
                continue;
            }
        }
        // Blockquote lines (> ...)
        if line.trim_start().starts_with("> ") || line.trim_start() == ">" {
            if emitted_any {
                out_text.push('\n');
                out_u16 += 1;
            }
            let start_u16 = out_u16;
            let mut quote_lines = 0usize;
            while i < lines.len() {
                let raw_q = lines[i].trim_end_matches('\r');
                let trimmed_q = raw_q.trim_start();
                let Some(after_gt) = trimmed_q.strip_prefix('>') else {
                    break;
                };
                let clean_q = after_gt.strip_prefix(' ').unwrap_or(after_gt);
                if quote_lines > 0 {
                    out_text.push('\n');
                    out_u16 += 1;
                }
                parse_inline_composer_markup(clean_q, &mut out_text, &mut out_u16, &mut entities);
                quote_lines += 1;
                i += 1;
            }
            push_entity_if_nonempty(
                &mut entities,
                start_u16,
                out_u16,
                P::Blockquote {
                    collapsed: quote_lines > 4,
                },
            );
            emitted_any = true;
            continue;
        }

        if emitted_any {
            out_text.push('\n');
            out_u16 += 1;
        }
        parse_inline_composer_markup(line, &mut out_text, &mut out_u16, &mut entities);
        emitted_any = true;
        i += 1;
    }

    let utf16_units: Vec<u16> = out_text.encode_utf16().collect();
    entities.retain(|e| e.validate_utf16_units(&utf16_units).is_ok());
    debug_assert!(validate_message_entities(&out_text, &entities).is_ok());
    (out_text, entities)
}

/// Strips inline/block markdown formatting markers for composer Clear Formatting action.
pub fn strip_composer_formatting(raw: &str) -> String {
    parse_composer_markup_to_entities(raw).0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_rich_blocks_cached_reuses_arc_on_repeated_input_and_differentiates_inputs() {
        let text = "**Bold** and `code` with [link](https://example.com)";
        let first = parse_rich_blocks_cached(text, &[]);
        let second = parse_rich_blocks_cached(text, &[]);
        assert!(
            std::sync::Arc::ptr_eq(&first, &second),
            "repeated calls with identical input must hit the bounded cache"
        );
        assert_eq!(&*first, &parse_rich_blocks(text, &[]));

        let other = parse_rich_blocks_cached("Different message", &[]);
        assert!(!std::sync::Arc::ptr_eq(&first, &other));
        assert_ne!(&*first, &*other);
    }
}

