//! Apple Books macOS section (`BooksHubView`): Reading Now, Library, Book Store, My Books,
//! 2:3 cover grid, Continue Reading progress shelf, and Book Detail sheet launching `BookReaderView`.

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::creations::{
    BookPayload, CatalogSortMode, CreationPayload, CreationReviewStatus, PublicCatalogItemDto,
    UpsertCreationStateRequest, UserCreationDto,
};

use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette};
use crate::views::content_hub::apple_primitives::{
    apple_grouped_card, apple_progress_bar, apple_shelf_header, cover_artwork_box,
    empty_state_card_shell, filter_pill, hero_banner, openbot_marketplace_nav_item,
    openbot_marketplace_shell, openbot_page_header, openbot_primary_cta_btn, openbot_secondary_btn,
    rating_pill, render_editable_field_box, review_status_badge,
    OPENBOT_MARKETPLACE_CONTENT_MAX_WIDTH,
};
use crate::views::content_hub::book_reader::BookReaderState;
use crate::views::content_hub::{
    render_community_reviews_panel, ContentHubEvent, ContentHubInputTarget, ContentHubSection,
    ContentHubWorkspace,
};

const BOOKS_COVER_FALLBACK: u32 = 0x52463A;

/// Canonical sub-tabs inside Apple Books (`BooksHubView`).
pub const BOOKS_SUB_TABS: &[(&str, &str, &str)] = &[
    ("reading_now", "正在阅读", "Reading Now"),
    ("library", "书库", "Library"),
    ("book_store", "书城", "Book Store"),
];

pub fn normalize_books_sub_tab(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "reading_now" | "reading" | "now" | "my_books" | "my_creations" | "mine" => "reading_now",
        "library" | "saved" => "library",
        "book_store" | "store" | "discover" => "book_store",
        _ => "reading_now",
    }
}

fn extract_book_payload(creation: &UserCreationDto) -> BookPayload {
    match &creation.payload {
        CreationPayload::Book(bp) => bp.clone(),
        _ => BookPayload {
            author: creation.author_display_name.clone(),
            series_name: None,
            series_index: None,
            blurb: creation.summary.clone(),
            estimated_read_mins: 5,
            word_count: creation.summary.chars().count() as u32,
            chapters: Vec::new(),
        },
    }
}

fn render_book_cover_card_2_3(
    item: &PublicCatalogItemDto,
    progress_opt: Option<f32>,
    in_library: bool,
    is_selected: bool,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Stateful<Div> {
    let ob = pal.openbot_palette();
    let card_hover = ob.bg_control_hover();
    let cid = item.creation_id.clone();
    let item_clone = item.clone();
    let genre_tag = item.genres.first().cloned().unwrap_or_default();
    div()
        .id(SharedString::from(format!("books-card-{cid}")))
        .cursor_pointer()
        .w(px(156.0))
        .rounded(px(14.0))
        .bg(ob.bg_surface())
        .hover(move |s| s.bg(card_hover))
        .border_1()
        .border_color(if is_selected {
            ob.border_strong_hairline()
        } else {
            ob.frame_card_border()
        })
        .p(px(10.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.selected_creation_id = Some(cid.clone());
                this.selected_catalog_item = Some(item_clone.clone());
                if this
                    .selected_detail_creation
                    .as_ref()
                    .is_some_and(|d| d.creation_id != cid)
                {
                    this.selected_detail_creation = this.find_my_creation(&cid).cloned();
                }
                cx.emit(ContentHubEvent::OpenCreationDetail {
                    section: ContentHubSection::Books,
                    creation_id: cid.clone(),
                    action: Some("open".to_string()),
                });
                cx.notify();
            }),
        )
        // 2:3 cover artwork (136x204) with subtle spine highlight
        .child(
            div()
                .relative()
                .w(px(136.0))
                .h(px(204.0))
                .child(cover_artwork_box(
                    &item.cover,
                    136.0,
                    204.0,
                    8.0,
                    BOOKS_COVER_FALLBACK,
                ))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left(px(5.0))
                        .w(px(2.0))
                        .h_full()
                        .bg(TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.22)),
                )
                .when(in_library, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top(px(6.0))
                            .right(px(6.0))
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(999.0))
                            .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.62))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .child(tr_str(lang, "在库", "Saved")),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .truncate()
                        .child(item.title.clone()),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .truncate()
                        .child(item.author_display_name.clone()),
                )
                .child(
                    div()
                        .pt(px(2.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(4.0))
                        .child(rating_pill(item.rating_avg, item.rating_count, pal))
                        .when(!genre_tag.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(ob.text_muted())
                                    .truncate()
                                    .child(genre_tag),
                            )
                        }),
                ),
        )
        .when_some(progress_opt, |el, pct| {
            el.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(apple_progress_bar(pct / 100.0, BOOKS_COVER_FALLBACK, pal))
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(ob.text_muted())
                            .child(format!("{:.0}%", pct.clamp(0.0, 100.0))),
                    ),
            )
        })
}

fn render_book_detail_card(
    ws: &mut ContentHubWorkspace,
    detail: UserCreationDto,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.clone();
    let payload = extract_book_payload(&detail);
    let cid = detail.creation_id.clone();
    let saved_state = ws.my_creation_states.get(&cid).cloned();
    let in_library = saved_state.as_ref().is_some_and(|s| s.in_library);
    let favorite = saved_state.as_ref().is_some_and(|s| s.favorite);
    let progress = saved_state.as_ref().map(|s| s.progress_percent).unwrap_or(0.0);
    let is_published_public = detail.review_status == CreationReviewStatus::Published;
    let is_own = ws.find_my_creation(&cid).is_some();

    let detail_for_read = detail.clone();
    let payload_for_read = payload.clone();
    let cid_for_lib = cid.clone();
    let cid_for_fav = cid.clone();

    div()
        .id("apple-books-detail-panel")
        .flex()
        .flex_col()
        .gap(px(16.0))
        // Back bar
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    openbot_secondary_btn(
                        "books-detail-back-btn",
                        tr_str(&lang, "← 返回图书", "← Back to Books"),
                        pal,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.selected_creation_id = None;
                            this.selected_catalog_item = None;
                            this.selected_detail_creation = None;
                            cx.notify();
                        }),
                    ),
                )
                .when(is_own, |el| {
                    el.child(review_status_badge(detail.review_status, &lang, pal))
                }),
        )
        // Book Hero Card (OpenBot monochrome editorial product header)
        .child(
            apple_grouped_card(pal)
                .p(px(20.0))
                .flex()
                .flex_wrap()
                .items_start()
                .gap(px(20.0))
                .child(cover_artwork_box(
                    &detail.cover,
                    140.0,
                    210.0,
                    10.0,
                    BOOKS_COVER_FALLBACK,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(240.0))
                        .max_w_full()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .when_some(payload.series_name.clone(), |el, series| {
                            let label = match payload.series_index {
                                Some(idx) => format!("{series} · #{idx}"),
                                None => series,
                            };
                            el.child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_muted())
                                    .child(label),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(22.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(detail.title.clone()),
                        )
                        .when(!detail.subtitle.trim().is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(px(14.0))
                                    .text_color(ob.text_secondary())
                                    .child(detail.subtitle.clone()),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_secondary())
                                .child(if payload.author.trim().is_empty() {
                                    detail.author_display_name.clone()
                                } else {
                                    payload.author.clone()
                                }),
                        )
                        // Metadata strip
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0))
                                .child(rating_pill(detail.rating_avg, detail.rating_count, pal))
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(ob.text_muted())
                                        .child(format!(
                                            "{} {} · ~{} {} · {} {}",
                                            payload.chapters.len().max(1),
                                            tr_str(&lang, "章", "ch"),
                                            payload.estimated_read_mins.max(1),
                                            tr_str(&lang, "分钟", "min"),
                                            payload.word_count,
                                            tr_str(&lang, "字", "words")
                                        )),
                                )
                                .child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(1.0))
                                        .rounded(px(5.0))
                                        .border_1()
                                        .border_color(ob.border_hairline())
                                        .text_size(px(10.0))
                                        .text_color(ob.text_muted())
                                        .child(detail.age_rating.clone()),
                                ),
                        )
                        .when(progress > 0.0, |el| {
                            el.child(
                                div()
                                    .w(px(240.0))
                                    .max_w_full()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .child(apple_progress_bar(
                                        progress / 100.0,
                                        BOOKS_COVER_FALLBACK,
                                        pal,
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(ob.text_muted())
                                            .child(format!(
                                                "{} {:.0}%",
                                                tr_str(&lang, "阅读进度", "Reading progress"),
                                                progress
                                            )),
                                    ),
                            )
                        })
                        // Primary & secondary CTA buttons
                        .child(
                            div()
                                .pt(px(6.0))
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    openbot_primary_cta_btn(
                                        "books-detail-open-reader-btn",
                                        if progress > 0.0 {
                                            tr_str(&lang, "继续阅读", "Continue Reading")
                                        } else {
                                            tr_str(&lang, "开始阅读", "Read Now")
                                        },
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            let saved = this
                                                .my_creation_states
                                                .get(&detail_for_read.creation_id);
                                            let reader = BookReaderState::open(
                                                &detail_for_read,
                                                payload_for_read.clone(),
                                                saved,
                                                this.palette,
                                            );
                                            let req = reader.to_upsert_state_request();
                                            let id = reader.creation_id.clone();
                                            this.book_reader = Some(reader);
                                            cx.emit(ContentHubEvent::UpsertCreationState {
                                                creation_id: id,
                                                req,
                                            });
                                            cx.notify();
                                        }),
                                    ),
                                )
                                .child(
                                    openbot_secondary_btn(
                                        "books-detail-toggle-library-btn",
                                        if in_library {
                                            tr_str(&lang, "✓ 已在书库", "✓ In Library")
                                        } else {
                                            tr_str(&lang, "+ 加入书库", "+ Want to Read")
                                        },
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |_this, _, _, cx| {
                                            cx.emit(ContentHubEvent::UpsertCreationState {
                                                creation_id: cid_for_lib.clone(),
                                                req: UpsertCreationStateRequest {
                                                    in_library: Some(!in_library),
                                                    ..Default::default()
                                                },
                                            });
                                        }),
                                    ),
                                )
                                .child(
                                    openbot_secondary_btn(
                                        "books-detail-toggle-fav-btn",
                                        if favorite {
                                            tr_str(&lang, "♥ 已收藏", "♥ Loved")
                                        } else {
                                            tr_str(&lang, "♡ 收藏", "♡ Love")
                                        },
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |_this, _, _, cx| {
                                            cx.emit(ContentHubEvent::UpsertCreationState {
                                                creation_id: cid_for_fav.clone(),
                                                req: UpsertCreationStateRequest {
                                                    favorite: Some(!favorite),
                                                    ..Default::default()
                                                },
                                            });
                                        }),
                                    ),
                                ),
                        )
                        // Blurb
                        .child(
                            div()
                                .pt(px(8.0))
                                .text_size(px(13.0))
                                .line_height(px(20.0))
                                .text_color(ob.text_secondary())
                                .child(if !payload.blurb.trim().is_empty() {
                                    payload.blurb.clone()
                                } else {
                                    detail.summary.clone()
                                }),
                        ),
                ),
        )
        // Table of Contents preview (clickable chapters jumping straight into BookReader)
        .when(!payload.chapters.is_empty(), |el| {
            let detail_toc = detail.clone();
            let payload_toc = payload.clone();
            el.child(
                apple_grouped_card(pal)
                    .p(px(16.0))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(apple_shelf_header(
                        tr_str(&lang, "章节目录", "Table of Contents"),
                        Some(format!(
                            "{} {}",
                            payload.chapters.len(),
                            tr_str(&lang, "章", "chapters")
                        )),
                        pal,
                    ))
                    .children(payload.chapters.iter().enumerate().map(|(idx, ch)| {
                        let d = detail_toc.clone();
                        let p = payload_toc.clone();
                        let hover_bg = ob.bg_control_hover();
                        div()
                            .id(SharedString::from(format!("books-detail-ch-{idx}")))
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(px(8.0))
                            .hover(move |s| s.bg(hover_bg))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    let saved = this.my_creation_states.get(&d.creation_id);
                                    let mut reader = BookReaderState::open(
                                        &d,
                                        p.clone(),
                                        saved,
                                        this.palette,
                                    );
                                    reader.jump_to_chapter(idx);
                                    let req = reader.to_upsert_state_request();
                                    let id = reader.creation_id.clone();
                                    this.book_reader = Some(reader);
                                    cx.emit(ContentHubEvent::UpsertCreationState {
                                        creation_id: id,
                                        req,
                                    });
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .child(format!("{}. {}", ch.chapter_number, ch.title)),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.0))
                                    .text_color(ob.text_muted())
                                    .child(format!(
                                        "{} {}",
                                        ch.pages.len().max(1),
                                        tr_str(&lang, "页", "pg")
                                    )),
                            )
                    })),
            )
        })
        // Community Ratings & Reviews
        .child(render_community_reviews_panel(
            ws,
            &cid,
            is_published_public,
            BOOKS_COVER_FALLBACK,
            cx,
        ))
        .into_any_element()
}

pub fn render_books_hub_view(
    ws: &mut ContentHubWorkspace,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    render_books_embedded_body(ws, cx)
}

pub fn render_books_embedded_body(
    ws: &mut ContentHubWorkspace,
    _cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    div()
        .id("fabushi-books-store")
        .flex_1()
        .p(px(16.0))
        .child(
            div()
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_primary))
                .child(tr_str(&ws.language_id, "Fabushi 图书库", "Fabushi Books")),
        )
        .into_any_element()
}
