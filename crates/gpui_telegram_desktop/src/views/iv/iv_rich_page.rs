//! Target Symbol: IvRichPage
//! Module 13: Instant View Rich Page Hierarchical Document AST Model

use gpui::*;

pub const COLLAGE_MAX_ITEMS: usize = 10;
pub const MAX_PARSED_BLOCK_DEPTH: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OrderedMarkerType {
    #[default]
    Numbers,
    LettersLower,
    LettersUpper,
    RomanLower,
    RomanUpper,
}

pub fn to_roman_numeral(mut num: usize, uppercase: bool) -> String {
    if num == 0 || num > 3999 {
        return num.to_string();
    }
    let table = [
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];

    let mut result = String::new();
    for (val, symbol) in table {
        while num >= val {
            result.push_str(symbol);
            num -= val;
        }
    }

    if uppercase {
        result
    } else {
        result.to_lowercase()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RichBlock {
    Heading { level: u8, text: String, anchor: Option<String> },
    Paragraph { text: String },
    Blockquote { text: String },
    Code { lang: Option<String>, text: String },
    List { marker: OrderedMarkerType, items: Vec<String> },
    Table { headers: Vec<String>, rows: Vec<Vec<String>> },
    Divider,
    Image { url: String, caption: Option<String> },
    UnorderedList { items: Vec<String> },
}

/// Maps a server `InstantViewPageDto` covering all 8 server block kinds
/// (`heading`, `paragraph`, `blockquote`, `code`, `list`, `table`, `image`, `divider`) into `IvRichPage`.
pub fn iv_page_dto_to_rich_page(
    dto: &gpui_telegram_client::net::m2_dtos::InstantViewPageDto,
) -> IvRichPage {
    let title = if !dto.title.trim().is_empty() {
        dto.title.trim().to_string()
    } else {
        super::iv_data::site_name_from_url(&dto.url)
    };
    let author = dto
        .author
        .as_deref()
        .or(dto.site_name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_string();
    let date = dto.published_at.clone().unwrap_or_default();

    let mut blocks: Vec<RichBlock> = Vec::new();
    if let Some(cover) = dto
        .cover_image_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        blocks.push(RichBlock::Image {
            url: cover.to_string(),
            caption: dto
                .subtitle
                .as_deref()
                .or(dto.description.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
        });
    }

    for blk in &dto.blocks {
        match blk.kind.trim().to_ascii_lowercase().as_str() {
            "heading" => {
                let text = blk.text.clone().unwrap_or_default();
                if !text.trim().is_empty() {
                    blocks.push(RichBlock::Heading {
                        level: blk.level.unwrap_or(2).clamp(1, 6),
                        text,
                        anchor: None,
                    });
                }
            }
            "paragraph" => {
                let text = blk.text.clone().unwrap_or_default();
                if !text.trim().is_empty() {
                    blocks.push(RichBlock::Paragraph { text });
                }
            }
            "blockquote" => {
                let text = blk.text.clone().unwrap_or_default();
                if !text.trim().is_empty() {
                    blocks.push(RichBlock::Blockquote { text });
                }
            }
            "code" => {
                let text = blk.text.clone().unwrap_or_default();
                if !text.is_empty() {
                    blocks.push(RichBlock::Code {
                        lang: blk.language.clone(),
                        text,
                    });
                }
            }
            "list" => {
                if !blk.items.is_empty() {
                    if blk.ordered == Some(true) {
                        blocks.push(RichBlock::List {
                            marker: OrderedMarkerType::Numbers,
                            items: blk.items.clone(),
                        });
                    } else {
                        blocks.push(RichBlock::UnorderedList {
                            items: blk.items.clone(),
                        });
                    }
                }
            }
            "table" => {
                if !blk.rows.is_empty() {
                    let headers = blk.rows[0].clone();
                    let rows = blk.rows[1..].to_vec();
                    blocks.push(RichBlock::Table { headers, rows });
                }
            }
            "image" => {
                if let Some(url) = blk.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    blocks.push(RichBlock::Image {
                        url: url.to_string(),
                        caption: blk
                            .caption
                            .as_deref()
                            .or(blk.text.as_deref())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string),
                    });
                }
            }
            "divider" => {
                blocks.push(RichBlock::Divider);
            }
            _ => {
                if let Some(text) = blk.text.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    blocks.push(RichBlock::Paragraph {
                        text: text.to_string(),
                    });
                }
            }
        }
    }

    if blocks.is_empty() {
        if let Some(desc) = dto
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            blocks.push(RichBlock::Paragraph {
                text: desc.to_string(),
            });
        } else if let Some(md) = dto
            .markdown
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            blocks.push(RichBlock::Paragraph {
                text: md.to_string(),
            });
        }
    }

    IvRichPage {
        page_id: 1,
        title,
        author,
        date,
        blocks,
    }
}

#[derive(Debug, Clone)]
pub struct IvRichPage {
    pub page_id: u64,
    pub title: String,
    pub author: String,
    pub date: String,
    pub blocks: Vec<RichBlock>,
}

impl Default for IvRichPage {
    fn default() -> Self {
        Self {
            page_id: 1,
            title: "Instant View Article".to_string(),
            author: "Telegram".to_string(),
            date: "November 2026".to_string(),
            blocks: vec![
                RichBlock::Heading {
                    level: 1,
                    text: "Introduction to Instant View".to_string(),
                    anchor: Some("intro".to_string()),
                },
                RichBlock::Paragraph {
                    text: "Instant View pages load instantly with zero data waste.".to_string(),
                },
                RichBlock::List {
                    marker: OrderedMarkerType::Numbers,
                    items: vec![
                        "High performance rendering".to_string(),
                        "Distraction-free reading".to_string(),
                        "Offline archive export".to_string(),
                    ],
                },
            ],
        }
    }
}

impl IvRichPage {
    pub fn new(page_id: u64, title: impl Into<String>) -> Self {
        Self {
            page_id,
            title: title.into(),
            author: String::new(),
            date: String::new(),
            blocks: Vec::new(),
        }
    }

    pub fn add_block(&mut self, block: RichBlock) {
        self.blocks.push(block);
    }

    pub fn total_blocks(&self) -> usize {
        self.blocks.len()
    }
}

impl Render for IvRichPage {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let mut article = div()
            .flex()
            .flex_col()
            .w_full()
            .max_w(px(680.0))
            .p(px(24.0))
            .bg(rgb(0x191D24))
            .rounded(px(12.0))
            .gap(px(14.0))
            .shadow_lg();

        // Title and Byline
        article = article.child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(26.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0xFFFFFF))
                        .child(self.title.clone()),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(rgb(0x7F8796))
                        .child(format!("{} • {}", self.author, self.date)),
                ),
        );

        // Blocks
        for block in &self.blocks {
            let el = match block {
                RichBlock::Heading { level, text, .. } => {
                    let size = match level {
                        1 => px(20.0),
                        2 => px(17.0),
                        _ => px(15.0),
                    };
                    div()
                        .text_size(size)
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0xEEF1F6))
                        .child(text.clone())
                }
                RichBlock::Paragraph { text } => div()
                    .text_size(px(14.0))
                    .text_color(rgb(0xD1D5DF))
                    .line_height(relative(1.5))
                    .child(text.clone()),
                RichBlock::Blockquote { text } => div()
                    .pl(px(12.0))
                    .border_l_2()
                    .border_color(rgb(0x2AABEE))
                    .text_size(px(14.0))
                    .text_color(rgb(0x88C0D0))
                    .child(text.clone()),
                RichBlock::Code { text, .. } => div()
                    .p(px(10.0))
                    .rounded(px(6.0))
                    .bg(rgb(0x13161C))
                    .text_size(px(12.0))
                    .text_color(rgb(0xA3BE8C))
                    .child(text.clone()),
                RichBlock::List { marker, items } => {
                    let mut col = div().flex().flex_col().gap(px(4.0));
                    for (i, item) in items.iter().enumerate() {
                        let bullet = match marker {
                            OrderedMarkerType::Numbers => format!("{}. ", i + 1),
                            OrderedMarkerType::RomanLower => {
                                format!("{}. ", to_roman_numeral(i + 1, false))
                            }
                            OrderedMarkerType::RomanUpper => {
                                format!("{}. ", to_roman_numeral(i + 1, true))
                            }
                            OrderedMarkerType::LettersLower => {
                                format!("{}. ", (b'a' + (i as u8 % 26)) as char)
                            }
                            OrderedMarkerType::LettersUpper => {
                                format!("{}. ", (b'A' + (i as u8 % 26)) as char)
                            }
                        };
                        col = col.child(
                            div()
                                .text_size(px(14.0))
                                .text_color(rgb(0xD1D5DF))
                                .child(format!("{}{}", bullet, item)),
                        );
                    }
                    col
                }
                RichBlock::Table { headers, rows } => div()
                    .text_size(px(13.0))
                    .text_color(rgb(0x81A1C1))
                    .child(format!("Table: {} cols, {} rows", headers.len(), rows.len())),
                RichBlock::Divider => div().h(px(1.0)).bg(rgb(0x2C323E)),
                RichBlock::Image { url, caption } => {
                    let mut box_el = div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .p(px(8.0))
                        .rounded(px(8.0))
                        .bg(rgb(0x13161C))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(rgb(0x88C0D0))
                                .child(url.clone()),
                        );
                    if let Some(cap) = caption {
                        box_el = box_el.child(
                            div()
                                .text_size(px(12.0))
                                .text_color(rgb(0x7F8796))
                                .child(cap.clone()),
                        );
                    }
                    box_el
                }
                RichBlock::UnorderedList { items } => {
                    let mut col = div().flex().flex_col().gap(px(4.0));
                    for item in items {
                        col = col.child(
                            div()
                                .text_size(px(14.0))
                                .text_color(rgb(0xD1D5DF))
                                .child(format!("• {}", item)),
                        );
                    }
                    col
                }
            };
            article = article.child(el);
        }

        article
    }
}
