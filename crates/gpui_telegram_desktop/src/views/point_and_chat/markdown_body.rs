//! Compact GPUI markdown renderer tailored for the Fabushi Point and Chat floating popover.
//!
//! Renders headings, paragraphs, bold/italic/inline-code/link spans (native `StyledText` wrapping),
//! bullet & numbered lists, blockquotes, horizontal rules, fenced code blocks with one-click
//! Copy buttons, and pipe tables.

use std::ops::Range;

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::i18n::tr_str;
use crate::theme::palette::TdesktopThemePalette;

/// Parsed top-level markdown block element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdBlock {
    Heading { level: u8, text: String },
    FencedCode { lang: String, code: String },
    BulletList(Vec<String>),
    OrderedList(Vec<(String, String)>),
    Table { headers: Vec<String>, rows: Vec<Vec<String>> },
    Blockquote(String),
    HorizontalRule,
    Paragraph(String),
}

/// Inline span flavor parsed from a single line or paragraph of markdown text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineKind {
    Bold,
    Italic,
    Code,
    Link,
}

/// Flattened text and UTF-8 byte-range highlight spans ready for GPUI [`StyledText`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedInlineText {
    pub plain: String,
    pub spans: Vec<(Range<usize>, InlineKind)>,
}

/// Parses a streaming or complete markdown string into structured [`MdBlock`]s.
pub fn parse_markdown_blocks(input: &str) -> Vec<MdBlock> {
    let lines: Vec<&str> = input.lines().collect();
    let mut blocks = Vec::new();
    let mut i = 0usize;

    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("```") {
            let lang = rest.trim().to_string();
            i += 1;
            let mut code_lines = Vec::new();
            while i < lines.len() {
                if lines[i].trim().starts_with("```") {
                    i += 1;
                    break;
                }
                code_lines.push(lines[i]);
                i += 1;
            }
            blocks.push(MdBlock::FencedCode { lang, code: code_lines.join("\n") });
            continue;
        }
        if is_horizontal_rule(trimmed) {
            blocks.push(MdBlock::HorizontalRule);
            i += 1;
            continue;
        }
        if let Some((level, text)) = parse_heading_line(trimmed) {
            blocks.push(MdBlock::Heading { level, text: text.to_string() });
            i += 1;
            continue;
        }
        if i + 1 < lines.len()
            && looks_like_table_row(lines[i])
            && is_table_separator(lines[i + 1])
        {
            let headers = split_table_cells(lines[i]);
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() && looks_like_table_row(lines[i]) {
                rows.push(split_table_cells(lines[i]));
                i += 1;
            }
            blocks.push(MdBlock::Table { headers, rows });
            continue;
        }
        if trimmed.starts_with("> ") || trimmed == ">" {
            let mut q = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim();
                if let Some(after) = t.strip_prefix("> ") {
                    q.push(after);
                    i += 1;
                } else if t == ">" {
                    q.push("");
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(MdBlock::Blockquote(q.join("\n")));
            continue;
        }
        if parse_bullet_item(trimmed).is_some() {
            let mut items = Vec::new();
            while i < lines.len() {
                if let Some(item) = parse_bullet_item(lines[i].trim()) {
                    items.push(item.to_string());
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(MdBlock::BulletList(items));
            continue;
        }
        if parse_ordered_item(trimmed).is_some() {
            let mut items = Vec::new();
            while i < lines.len() {
                if let Some((num, text)) = parse_ordered_item(lines[i].trim()) {
                    items.push((num.to_string(), text.to_string()));
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(MdBlock::OrderedList(items));
            continue;
        }

        let mut para = Vec::new();
        while i < lines.len() {
            let t = lines[i].trim();
            if t.is_empty()
                || t.starts_with("```")
                || is_horizontal_rule(t)
                || parse_heading_line(t).is_some()
                || t.starts_with("> ")
                || parse_bullet_item(t).is_some()
                || parse_ordered_item(t).is_some()
                || (i + 1 < lines.len()
                    && looks_like_table_row(lines[i])
                    && is_table_separator(lines[i + 1]))
            {
                break;
            }
            para.push(t);
            i += 1;
        }
        if !para.is_empty() {
            blocks.push(MdBlock::Paragraph(para.join(" ")));
        }
    }
    blocks
}

/// Parses inline markdown (`**bold**`, `*italic*`, `` `code` ``, `[label](url)`) into plain text
/// paired with UTF-8 byte ranges for GPUI [`StyledText`].
pub fn parse_inline_spans(input: &str) -> ParsedInlineText {
    let mut plain = String::with_capacity(input.len());
    let mut spans = Vec::new();
    let bytes = input.as_bytes();
    let mut idx = 0usize;

    while idx < bytes.len() {
        if bytes[idx] == b'`' {
            if let Some(end_rel) = input[idx + 1..].find('`') {
                let inner = &input[idx + 1..idx + 1 + end_rel];
                if !inner.is_empty() {
                    let start = plain.len();
                    plain.push_str(inner);
                    spans.push((start..plain.len(), InlineKind::Code));
                    idx += end_rel + 2;
                    continue;
                }
            }
        }
        if bytes[idx] == b'*' && idx + 1 < bytes.len() && bytes[idx + 1] == b'*' {
            if let Some(end_rel) = input[idx + 2..].find("**") {
                let inner = &input[idx + 2..idx + 2 + end_rel];
                if !inner.is_empty() {
                    let start = plain.len();
                    plain.push_str(inner);
                    spans.push((start..plain.len(), InlineKind::Bold));
                    idx += end_rel + 4;
                    continue;
                }
            }
        }
        if bytes[idx] == b'*' {
            if let Some(end_rel) = input[idx + 1..].find('*') {
                let inner = &input[idx + 1..idx + 1 + end_rel];
                if !inner.is_empty() && !inner.starts_with(' ') && !inner.ends_with(' ') {
                    let start = plain.len();
                    plain.push_str(inner);
                    spans.push((start..plain.len(), InlineKind::Italic));
                    idx += end_rel + 2;
                    continue;
                }
            }
        }
        if bytes[idx] == b'[' {
            if let Some(cb) = input[idx + 1..].find("](") {
                let label_end = idx + 1 + cb;
                let url_start = label_end + 2;
                if let Some(cp) = input[url_start..].find(')') {
                    let label = &input[idx + 1..label_end];
                    if !label.is_empty() {
                        let start = plain.len();
                        plain.push_str(label);
                        spans.push((start..plain.len(), InlineKind::Link));
                        idx = url_start + cp + 1;
                        continue;
                    }
                }
            }
        }
        let ch = input[idx..].chars().next().unwrap();
        plain.push(ch);
        idx += ch.len_utf8();
    }
    ParsedInlineText { plain, spans }
}

fn is_horizontal_rule(s: &str) -> bool {
    let compact: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    compact.len() >= 3
        && (compact.chars().all(|c| c == '-')
            || compact.chars().all(|c| c == '*')
            || compact.chars().all(|c| c == '_'))
}

fn parse_heading_line(line: &str) -> Option<(u8, &str)> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    if (1..=4).contains(&hashes) {
        Some((hashes as u8, line[hashes..].strip_prefix(' ')?.trim()))
    } else {
        None
    }
}

fn parse_bullet_item(line: &str) -> Option<&str> {
    line.strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .or_else(|| line.strip_prefix("• "))
        .map(str::trim)
}

fn parse_ordered_item(line: &str) -> Option<(&str, &str)> {
    let digits = line.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || digits > 3 {
        return None;
    }
    let after = &line[digits..];
    let rest = after.strip_prefix(". ").or_else(|| after.strip_prefix(") "))?;
    Some((&line[..digits], rest.trim()))
}

fn looks_like_table_row(line: &str) -> bool {
    let t = line.trim();
    t.contains('|') && t.len() >= 3
}

fn is_table_separator(line: &str) -> bool {
    let t = line.trim();
    t.contains('|') && t.contains('-') && t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
}

fn split_table_cells(line: &str) -> Vec<String> {
    line.trim().trim_matches('|').split('|').map(|c| c.trim().to_string()).collect()
}

fn render_inline_styled_text(text: &str, palette: &TdesktopThemePalette) -> StyledText {
    let parsed = parse_inline_spans(text);
    let code_bg: Hsla = if palette.mode.is_dark() {
        TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.11).into()
    } else {
        TdesktopThemePalette::rgba_with_alpha(0x1C1C1C, 0.08).into()
    };
    let code_fg: Hsla = rgb(palette.code_fg).into();
    let link_fg: Hsla = rgb(palette.accent).into();
    let highlights: Vec<(Range<usize>, HighlightStyle)> = parsed
        .spans
        .into_iter()
        .map(|(range, kind)| {
            let style = match kind {
                InlineKind::Bold => HighlightStyle { font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() },
                InlineKind::Italic => HighlightStyle { font_style: Some(FontStyle::Italic), ..Default::default() },
                InlineKind::Code => HighlightStyle { color: Some(code_fg), background_color: Some(code_bg), ..Default::default() },
                InlineKind::Link => HighlightStyle {
                    color: Some(link_fg),
                    underline: Some(UnderlineStyle { thickness: px(1.0), color: Some(link_fg), wavy: false }),
                    ..Default::default()
                },
            };
            (range, style)
        })
        .collect();
    StyledText::new(parsed.plain).with_highlights(highlights)
}

/// Renders a Bot markdown reply inside the floating popover, including fenced code copy buttons
/// and cleanly styled pipe tables.
#[allow(clippy::too_many_arguments)]
pub fn render_popover_markdown<V: 'static>(
    text: &str,
    turn_id: &str,
    is_streaming: bool,
    palette: &TdesktopThemePalette,
    is_zh: bool,
    copied_key: Option<&str>,
    on_copy_code: impl Fn(String, String, &mut V, &mut Context<V>) + Clone + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    let lang = if is_zh { "zh-CN" } else { "en" };
    let is_dark = palette.mode.is_dark();
    let blocks = parse_markdown_blocks(text);
    let text_pri = rgb(palette.text_primary);
    let text_sec = rgb(palette.text_secondary);
    let border_col = palette.hairline_border_rgba();

    if blocks.is_empty() {
        return div()
            .text_size(px(12.5)).line_height(px(18.0)).text_color(text_sec)
            .child(if is_streaming { tr_str(lang, "思考中…", "Thinking…") } else { "" })
            .into_any_element();
    }

    let mut stack = div().w_full().flex().flex_col().gap(px(6.0));
    for (block_idx, block) in blocks.into_iter().enumerate() {
        let block_el: AnyElement = match block {
            MdBlock::Heading { level, text } => {
                let sz = match level { 1 => 14.5, 2 => 13.5, _ => 12.8 };
                div()
                    .w_full().pt(px(2.0)).text_size(px(sz)).line_height(px(sz + 5.0))
                    .font_weight(FontWeight::SEMIBOLD).text_color(text_pri)
                    .child(render_inline_styled_text(&text, palette))
                    .into_any_element()
            }
            MdBlock::Paragraph(body) => div()
                .w_full().text_size(px(12.5)).line_height(px(18.5)).text_color(text_pri)
                .child(render_inline_styled_text(&body, palette))
                .into_any_element(),
            MdBlock::Blockquote(quote) => div()
                .w_full().pl(px(9.0)).py(px(2.0)).border_l_2().border_color(rgb(palette.accent))
                .text_size(px(12.0)).line_height(px(17.5)).text_color(text_sec)
                .child(render_inline_styled_text(&quote, palette))
                .into_any_element(),
            MdBlock::HorizontalRule => div()
                .w_full().h(px(1.0)).my(px(2.0)).bg(border_col)
                .into_any_element(),
            MdBlock::BulletList(items) => {
                let mut list = div().w_full().flex().flex_col().gap(px(3.5));
                for item in items {
                    list = list.child(
                        div().w_full().flex().items_start().gap(px(6.0))
                            .child(div().flex_shrink_0().text_size(px(12.5)).line_height(px(18.0)).text_color(rgb(palette.accent)).child("•"))
                            .child(div().flex_1().min_w(px(0.0)).text_size(px(12.5)).line_height(px(18.0)).text_color(text_pri).child(render_inline_styled_text(&item, palette))),
                    );
                }
                list.into_any_element()
            }
            MdBlock::OrderedList(items) => {
                let mut list = div().w_full().flex().flex_col().gap(px(3.5));
                for (num, item) in items {
                    list = list.child(
                        div().w_full().flex().items_start().gap(px(6.0))
                            .child(div().flex_shrink_0().min_w(px(16.0)).text_size(px(12.0)).line_height(px(18.0)).font_weight(FontWeight::MEDIUM).text_color(text_sec).child(format!("{num}.")))
                            .child(div().flex_1().min_w(px(0.0)).text_size(px(12.5)).line_height(px(18.0)).text_color(text_pri).child(render_inline_styled_text(&item, palette))),
                    );
                }
                list.into_any_element()
            }
            MdBlock::FencedCode { lang: code_lang, code } => {
                let copy_key = format!("code:{turn_id}:{block_idx}");
                let is_copied = copied_key == Some(copy_key.as_str());
                let code_copy = code.clone();
                let key_copy = copy_key.clone();
                let on_copy = on_copy_code.clone();
                let code_bg = if is_dark { rgba(0x0B0F17CC) } else { rgba(0xF3F5F9F0) };
                let hdr_bg = if is_dark { rgba(0xFFFFFF0A) } else { rgba(0x1C1C1C08) };
                div()
                    .w_full().rounded(px(8.0)).border_1().border_color(border_col)
                    .bg(code_bg).overflow_hidden().flex().flex_col()
                    .child(
                        div().w_full().px(px(8.0)).py(px(4.0)).bg(hdr_bg)
                            .border_b_1().border_color(border_col)
                            .flex().items_center().justify_between()
                            .child(div().text_size(px(10.0)).font_weight(FontWeight::MEDIUM).text_color(text_sec).child(if code_lang.is_empty() { "code".to_string() } else { code_lang }))
                            .child(
                                div()
                                    .id(SharedString::from(format!("pt-md-copy-{turn_id}-{block_idx}")))
                                    .cursor_pointer().px(px(6.0)).py(px(1.5)).rounded(px(5.0))
                                    .bg(if is_copied { TdesktopThemePalette::rgba_with_alpha(palette.success, 0.18) } else { palette.row_hover_rgba() })
                                    .hover(|s| s.bg(palette.row_active_rgba()))
                                    .text_size(px(10.0)).font_weight(FontWeight::MEDIUM)
                                    .text_color(if is_copied { rgb(palette.success) } else { text_sec })
                                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        on_copy(key_copy.clone(), code_copy.clone(), this, cx);
                                    }))
                                    .child(if is_copied { tr_str(lang, "已复制 ✓", "Copied ✓") } else { tr_str(lang, "复制", "Copy") }),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("pt-md-code-scroll-{turn_id}-{block_idx}")))
                            .w_full().max_h(px(160.0)).overflow_scroll().p(px(8.0))
                            .font_family("monospace").text_size(px(11.0)).line_height(px(15.5))
                            .text_color(rgb(palette.code_fg)).child(code),
                    )
                    .into_any_element()
            }
            MdBlock::Table { headers, rows } => {
                let hdr_bg = if is_dark { rgba(0xFFFFFF0D) } else { rgba(0x1C1C1C0A) };
                let alt_bg = if is_dark { rgba(0xFFFFFF05) } else { rgba(0x1C1C1C04) };
                let cols = headers.len().max(rows.iter().map(Vec::len).max().unwrap_or(0)).max(1);
                let mut tbl = div().w_full().rounded(px(8.0)).border_1().border_color(border_col).overflow_hidden().flex().flex_col();
                let mut hdr_row = div().w_full().bg(hdr_bg).border_b_1().border_color(border_col).flex();
                for c in 0..cols {
                    let cell = headers.get(c).cloned().unwrap_or_default();
                    hdr_row = hdr_row.child(
                        div().flex_1().min_w(px(0.0)).px(px(6.0)).py(px(4.5))
                            .when(c > 0, |el| el.border_l_1().border_color(border_col))
                            .text_size(px(11.0)).font_weight(FontWeight::SEMIBOLD).text_color(text_pri)
                            .child(render_inline_styled_text(&cell, palette)),
                    );
                }
                tbl = tbl.child(hdr_row);
                for (r_idx, r_cells) in rows.into_iter().enumerate() {
                    let mut d_row = div().w_full().when(r_idx % 2 == 1, |el| el.bg(alt_bg))
                        .when(r_idx > 0, |el| el.border_t_1().border_color(border_col)).flex();
                    for c in 0..cols {
                        let cell = r_cells.get(c).cloned().unwrap_or_default();
                        d_row = d_row.child(
                            div().flex_1().min_w(px(0.0)).px(px(6.0)).py(px(4.0))
                                .when(c > 0, |el| el.border_l_1().border_color(border_col))
                                .text_size(px(11.0)).text_color(text_pri)
                                .child(render_inline_styled_text(&cell, palette)),
                        );
                    }
                    tbl = tbl.child(d_row);
                }
                tbl.into_any_element()
            }
        };
        stack = stack.child(block_el);
    }
    stack.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn parses_headings_lists_code_and_tables() {
        let md = "## Summary\n\nHere is **key** context with `inline()` and [docs](https://fabushi.ai).\n\n- First item\n- Second item\n\n| Metric | Value |\n| --- | --- |\n| Latency | 42ms |\n\n```rust\nfn hello() {}\n```";
        let blocks = parse_markdown_blocks(md);
        assert_eq!(blocks.len(), 5);
        assert_eq!(blocks[0], MdBlock::Heading { level: 2, text: "Summary".to_string() });
        assert!(matches!(blocks[1], MdBlock::Paragraph(_)));
        assert_eq!(blocks[2], MdBlock::BulletList(vec!["First item".to_string(), "Second item".to_string()]));
        assert_eq!(blocks[3], MdBlock::Table { headers: vec!["Metric".to_string(), "Value".to_string()], rows: vec![vec!["Latency".to_string(), "42ms".to_string()]] });
        assert_eq!(blocks[4], MdBlock::FencedCode { lang: "rust".to_string(), code: "fn hello() {}".to_string() });
    }

    #[std::prelude::v1::test]
    fn parses_inline_spans_with_cjk_and_utf8_boundaries() {
        let parsed = parse_inline_spans("查看 **状态** 和 `cfg_a` 链接 [这里](https://example.com)");
        assert_eq!(parsed.plain, "查看 状态 和 cfg_a 链接 这里");
        assert_eq!(parsed.spans.len(), 3);
        assert_eq!(&parsed.plain[parsed.spans[0].0.clone()], "状态");
        assert_eq!(parsed.spans[0].1, InlineKind::Bold);
        assert_eq!(&parsed.plain[parsed.spans[1].0.clone()], "cfg_a");
        assert_eq!(parsed.spans[1].1, InlineKind::Code);
        assert_eq!(&parsed.plain[parsed.spans[2].0.clone()], "这里");
        assert_eq!(parsed.spans[2].1, InlineKind::Link);
    }

    #[std::prelude::v1::test]
    fn handles_unclosed_streaming_code_fence_gracefully() {
        let blocks = parse_markdown_blocks("```sql\nSELECT * FROM events");
        assert_eq!(blocks, vec![MdBlock::FencedCode { lang: "sql".to_string(), code: "SELECT * FROM events".to_string() }]);
    }
}
