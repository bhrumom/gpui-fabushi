//! Integrated Books (`图书`) tab inside Fabushi Moments (`动态`).
//!
//! Matches the minimalist Moments showcase aesthetic:
//! - Clean accent top action bar (`发表图书`, `全部作品` / `我的图书` filter, `刷新`)
//! - Inline `发表图书` form with full English + CJK IME inputs
//! - Clean vertical book shelf list with book cover thumbnail, chapter & word count,
//!   reading progress badge, active Global Floating Dock highlight, and one-click reader launch.

use gpui::prelude::FluentBuilder;
use gpui::*;

use fabushi_desktop_ui::i18n::tr_str;
use fabushi_desktop_ui::theme::{IconName, TdesktopThemePalette, tg_icon_rgba};
use fabushi_desktop_ui::shared_helpers::ImmersiveFeedFilter;
use fabushi_desktop_ui::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};

use super::editorial_feed_controls::EditorialFeedDisplayMode;
use super::moments_header::{
    render_moment_actor_avatar, render_moments_action_link, render_moments_form_actions,
    render_moments_form_header, render_moments_multiline_field, render_moments_refresh_chip,
    render_moments_single_line_field, resolve_moment_image_source,
};
use super::moments_state::{MomentsBookItem, MomentsWorksFilter};
use super::state::{ActiveCommunityInput, CommunityWorkspaceAction};
use super::workspace::CommunityWorkspace;

/// Renders the integrated Moments `图书` tab body directly below the underline tabs bar.
pub(super) fn render_moments_books_tab(
    ws: &CommunityWorkspace,
    mode: EditorialFeedDisplayMode,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.as_str();
    let is_zh = lang.starts_with("zh");
    let docked = mode == EditorialFeedDisplayMode::DockedSidebar;
    let side_pad = if docked { 12.0 } else { 16.0 };
    let moments = &ws.state.moments;

    let scoped_actor = moments.scoped_works_actor(is_zh);
    let can_author = moments.can_author_works_in_current_view(is_zh);
    let visible_books: Vec<&MomentsBookItem> = moments.visible_books(is_zh);

    let mut root = div()
        .id("moments-books-tab-root")
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .bg(ob.bg_canvas())
        .child(render_books_action_row(
            moments.book_publish_open,
            moments.books_filter,
            scoped_actor.is_some(),
            can_author,
            side_pad,
            &pal,
            lang,
            cx,
        ));

    if can_author && moments.book_publish_open {
        root = root.child(render_book_publish_form(ws, mode, side_pad, cx));
    }

    if visible_books.is_empty() {
        root = root.child(render_books_empty_state(
            moments.books_filter == MomentsWorksFilter::Mine,
            scoped_actor.as_ref().map(|a| a.display_name.as_str()),
            can_author,
            &pal,
            lang,
            cx,
        ));
    } else {
        let mut list = div().w_full().min_w(px(0.0)).flex().flex_col();
        for (idx, book) in visible_books.iter().copied().enumerate() {
            list = list.child(render_book_row(
                book,
                idx,
                moments.is_book_active(&book.creation_id),
                &ws.media_base_url,
                side_pad,
                &pal,
                lang,
                is_zh,
                cx,
            ));
        }
        root = root.child(list);
    }

    root.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_books_action_row(
    publish_open: bool,
    filter: MomentsWorksFilter,
    is_actor_scoped: bool,
    can_author: bool,
    side_pad: f32,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let is_mine = filter == MomentsWorksFilter::Mine;

    div()
        .w_full()
        .min_w(px(0.0))
        .px(px(side_pad))
        .py(px(10.0))
        .border_b_1()
        .border_color(ob.border_hairline())
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(14.0))
                .when(can_author, |row| {
                    row.child(render_moments_action_link(
                        "moments-books-publish-toggle",
                        tr_str(lang, "发表图书", "Publish Book"),
                        publish_open,
                        false,
                        pal,
                        Box::new(|this, cx| this.toggle_moments_book_publish_form(cx)),
                        cx,
                    ))
                })
                .child(
                    div()
                        .id("moments-books-immersive-btn")
                        .cursor_pointer()
                        .px(px(9.0))
                        .py(px(3.5))
                        .rounded_full()
                        .bg(ob.accent_soft())
                        .border_1()
                        .border_color(ob.accent())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.accent_text())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.emit_action(
                                    CommunityWorkspaceAction::OpenImmersiveBrowse {
                                        filter: ImmersiveFeedFilter::Books,
                                        focus_item_id: None,
                                    },
                                    cx,
                                );
                            }),
                        )
                        .child(tg_icon_rgba(IconName::HubScenes, 11.5, ob.accent_text()))
                        .child(tr_str(lang, "沉浸刷", "Swipe")),
                )
                .when(!is_actor_scoped, |row| {
                    row.child(render_moments_action_link(
                        "moments-books-filter-toggle",
                        if is_mine {
                            tr_str(lang, "全部作品", "All Books")
                        } else {
                            tr_str(lang, "我的图书", "My Books")
                        },
                        is_mine,
                        is_mine,
                        pal,
                        Box::new(|this, cx| {
                            this.state.moments.books_filter = match this.state.moments.books_filter
                            {
                                MomentsWorksFilter::All => MomentsWorksFilter::Mine,
                                MomentsWorksFilter::Mine => MomentsWorksFilter::All,
                            };
                            cx.notify();
                        }),
                        cx,
                    ))
                }),
        )
        .child(render_moments_refresh_chip(
            "moments-books-refresh-btn",
            CommunityWorkspaceAction::RefreshMomentsBooks,
            false,
            pal,
            lang,
            cx,
        ))
        .into_any_element()
}

fn render_book_publish_form(
    ws: &CommunityWorkspace,
    mode: EditorialFeedDisplayMode,
    side_pad: f32,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.as_str();
    let docked = mode == EditorialFeedDisplayMode::DockedSidebar;
    let draft = &ws.state.moments.book_publish_draft;
    let can_submit = !draft.submitting
        && !draft.title.trim().is_empty()
        && draft.chapter_content.trim().chars().count() >= 20;

    div()
        .id("moments-book-publish-form")
        .w_full()
        .min_w(px(0.0))
        .px(px(side_pad))
        .py(px(12.0))
        .border_b_1()
        .border_color(ob.border_hairline())
        .bg(ob.bg_surface())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .flex()
        .flex_col()
        .gap(px(9.0))
        .child(render_moments_form_header(
            "moments-book-form-close",
            tr_str(lang, "发表图书作品", "Publish Book"),
            None,
            &pal,
            Box::new(|this, cx| this.close_moments_book_publish_form(cx)),
            cx,
        ))
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .when(docked, |el| el.flex_col())
                .gap(px(8.0))
                .child(render_moments_single_line_field(
                    "moments-book-title-input",
                    tr_str(lang, "书名 *", "Book Title *"),
                    &draft.title,
                    tr_str(lang, "输入书名…", "Enter book title…"),
                    ActiveCommunityInput::MomentBookTitle,
                    draft.submitting,
                    ws,
                    mode,
                    cx,
                ))
                .child(render_moments_single_line_field(
                    "moments-book-author-input",
                    tr_str(lang, "作者", "Author"),
                    &draft.author,
                    tr_str(lang, "默认使用当前身份", "Defaults to active identity"),
                    ActiveCommunityInput::MomentBookAuthor,
                    draft.submitting,
                    ws,
                    mode,
                    cx,
                )),
        )
        .child(render_moments_multiline_field(
            "moments-book-summary-input",
            tr_str(lang, "内容简介（可选）", "Summary (Optional)"),
            &draft.summary,
            tr_str(lang, "一句话介绍本书主题…", "Brief book blurb…"),
            48.0,
            ActiveCommunityInput::MomentBookSummary,
            draft.submitting,
            ws,
            mode,
            cx,
        ))
        .child(render_moments_single_line_field(
            "moments-book-chapter-title-input",
            tr_str(lang, "首章标题", "Chapter Title"),
            &draft.chapter_title,
            tr_str(lang, "第一章", "Chapter 1"),
            ActiveCommunityInput::MomentBookChapterTitle,
            draft.submitting,
            ws,
            mode,
            cx,
        ))
        .child(render_moments_multiline_field(
            "moments-book-chapter-content-input",
            tr_str(
                lang,
                "章节正文 *（至少 20 字）",
                "Chapter Content * (min 20 chars)",
            ),
            &draft.chapter_content,
            tr_str(
                lang,
                "在这里写下章节内容（Shift+Enter 换行）…",
                "Write your chapter text here (Shift+Enter for newline)…",
            ),
            88.0,
            ActiveCommunityInput::MomentBookChapterContent,
            draft.submitting,
            ws,
            mode,
            cx,
        ))
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_secondary())
                                .child(tr_str(lang, "发布范围", "Visibility")),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.0))
                                .child(super::moments_header::render_moments_filter_pill(
                                    "moments-book-vis-public",
                                    tr_str(
                                        lang,
                                        "公开（官方 AI 审核通过即上架）",
                                        "Public (Official AI Auto-Publish)",
                                    ),
                                    draft.visibility.is_public(),
                                    &pal,
                                    Box::new(|this, cx| {
                                        this.state.moments.book_publish_draft.visibility =
                                            fabushi_proto::moderation_contracts::ContentVisibility::Public;
                                        cx.notify();
                                    }),
                                    cx,
                                ))
                                .child(super::moments_header::render_moments_filter_pill(
                                    "moments-book-vis-private",
                                    tr_str(
                                        lang,
                                        "仅自己可见（免审核）",
                                        "Private · Only Me (No Review)",
                                    ),
                                    draft.visibility.is_private(),
                                    &pal,
                                    Box::new(|this, cx| {
                                        this.state.moments.book_publish_draft.visibility =
                                            fabushi_proto::moderation_contracts::ContentVisibility::Private;
                                        cx.notify();
                                    }),
                                    cx,
                                )),
                        ),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(ob.text_muted())
                        .child(if draft.visibility.is_private() {
                            tr_str(
                                lang,
                                "仅自己可见：免审核、零额度消耗，不会展示在公开书城。",
                                "Private: no AI review required, zero quota spent, hidden from public feeds.",
                            )
                        } else {
                            tr_str(
                                lang,
                                "公开发布由 Fabushi 官方订阅模型 AI 审核，通过即自动上架（不支持本地/免费模型）。",
                                "Public publishing is audited by Fabushi official subscription models and auto-published upon pass.",
                            )
                        }),
                ),
        )
        .when_some(draft.error.clone(), |col, err| {
            col.child(div().text_size(px(11.5)).text_color(ob.danger()).child(err))
        })
        .child(
            div()
                .w_full()
                .pt(px(2.0))
                .flex()
                .justify_end()
                .child(render_moments_form_actions(
                    "moments-book-form-cancel",
                    "moments-book-form-submit",
                    if draft.submitting {
                        if draft.visibility.is_private() {
                            tr_str(lang, "私密保存中…", "Saving…")
                        } else {
                            tr_str(lang, "官方 AI 审核中…", "AI Reviewing…")
                        }
                    } else if draft.visibility.is_private() {
                        tr_str(lang, "私密发表（免审核）", "Publish Privately")
                    } else {
                        tr_str(lang, "立即发表", "Publish")
                    },
                    can_submit,
                    &pal,
                    lang,
                    Box::new(|this, cx| this.close_moments_book_publish_form(cx)),
                    Box::new(|this, cx| this.submit_moments_book_publish(cx)),
                    cx,
                )),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_book_row(
    book: &MomentsBookItem,
    idx: usize,
    is_active: bool,
    media_base_url: &str,
    side_pad: f32,
    pal: &TdesktopThemePalette,
    lang: &str,
    is_zh: bool,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let cover_src =
        resolve_moment_image_source(media_base_url, book.cover_image_url.as_deref(), None);
    let has_cover_src = cover_src.is_some();
    let accent_hex = if book.cover_accent_hex == 0 {
        0x1E3A5F
    } else {
        book.cover_accent_hex
    };
    let emoji = if book.cover_emoji.trim().is_empty() {
        "📖"
    } else {
        book.cover_emoji.as_str()
    };
    let words = format_word_count(book.word_count, is_zh);
    let stats_line = if is_zh {
        format!(
            "{} · {}章 · {}",
            book.author,
            book.chapter_count.max(1),
            words
        )
    } else {
        format!(
            "{} · {} ch · {}",
            book.author,
            book.chapter_count.max(1),
            words
        )
    };
    let progress_badge: Option<String> = if is_active {
        Some(tr_str(lang, "正在阅读", "Reading").to_string())
    } else if book.finished {
        Some(tr_str(lang, "已读完", "Finished").to_string())
    } else if book.progress_percent > 0 {
        Some(if is_zh {
            format!("已读 {}%", book.progress_percent.min(100))
        } else {
            format!("{}% read", book.progress_percent.min(100))
        })
    } else {
        None
    };

    let cid_row = book.creation_id.clone();
    let cid_cta = book.creation_id.clone();
    let cta_hover_bg = if is_active {
        ob.accent_hover()
    } else {
        ob.bg_control_hover()
    };

    let cover_tile = div()
        .w(px(52.0))
        .h(px(70.0))
        .flex_shrink_0()
        .rounded(px(6.0))
        .overflow_hidden()
        .bg(rgb(accent_hex))
        .border_1()
        .border_color(if is_active {
            ob.accent()
        } else {
            ob.border_hairline()
        })
        .flex()
        .items_center()
        .justify_center()
        .when_some(cover_src, |el, src| {
            el.child(img(src).size_full().object_fit(ObjectFit::Cover))
        })
        .when(!has_cover_src, |el| {
            el.child(div().text_size(px(22.0)).child(emoji.to_string()))
        });

    div()
        .id(SharedString::from(format!("moments-book-row-{idx}")))
        .w_full()
        .min_w(px(0.0))
        .px(px(side_pad))
        .py(px(12.0))
        .cursor_pointer()
        .border_b_1()
        .border_color(ob.border_hairline())
        .bg(if is_active {
            ob.accent_soft()
        } else {
            ob.bg_canvas()
        })
        .hover(|s| s.bg(ob.hover()))
        .flex()
        .items_center()
        .gap(px(12.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.emit_action(
                    CommunityWorkspaceAction::OpenMomentsBook {
                        creation_id: cid_row.clone(),
                        open_full_view: is_active,
                    },
                    cx,
                );
            }),
        )
        .child(cover_tile)
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(14.5))
                                .line_height(px(19.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(if is_active {
                                    ob.accent_text()
                                } else {
                                    ob.text_primary()
                                })
                                .child(book.title.clone()),
                        )
                        .when_some(book.status_label.clone(), |row, st| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(ob.bg_control())
                                    .text_size(px(10.0))
                                    .text_color(ob.text_muted())
                                    .child(st),
                            )
                        }),
                )
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(6.0))
                        .when_some(book.bot_id.filter(|&id| id > 0), |row, bid| {
                            let bname = book
                                .bot_display_name
                                .as_deref()
                                .filter(|s| !s.trim().is_empty())
                                .or(book.bot_username.as_deref().filter(|s| !s.trim().is_empty()))
                                .unwrap_or(book.author.as_str())
                                .to_string();
                            let bseed = book
                                .bot_avatar_seed
                                .as_deref()
                                .filter(|s| !s.trim().is_empty())
                                .map(str::to_string)
                                .unwrap_or_else(|| format!("bot-{bid}"));
                            let bot_av = render_moment_actor_avatar(
                                &format!("bot:{bid}"),
                                fabushi_harness::feed::FeedAuthorKind::Bot,
                                &bname,
                                &bseed,
                                book.bot_avatar_shape.as_deref(),
                                book.bot_avatar_color.as_deref(),
                                book.bot_avatar_url.as_deref(),
                                media_base_url,
                                16.0,
                                pal,
                            );
                            row.child(
                                div()
                                    .id(SharedString::from(format!("moments-book-bot-{idx}")))
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .hover(|s| s.opacity(0.82))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.emit_action(
                                                CommunityWorkspaceAction::OpenDmWithActor {
                                                    linked_user_id: bid,
                                                },
                                                cx,
                                            );
                                        }),
                                    )
                                    .child(bot_av)
                                    .child(
                                        div()
                                            .px(px(4.0))
                                            .py(px(0.5))
                                            .rounded(px(3.5))
                                            .bg(ob.accent_soft())
                                            .text_size(px(9.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(ob.accent_text())
                                            .child("BOT"),
                                    ),
                            )
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(12.0))
                                .text_color(ob.text_muted())
                                .child(stats_line),
                        ),
                )
                .when(!book.summary.trim().is_empty(), |col| {
                    col.child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(ob.text_secondary())
                            .child(book.summary.clone()),
                    )
                })
                .when_some(progress_badge, |col, badge| {
                    col.child(
                        div().pt(px(2.0)).flex().items_center().child(
                            div()
                                .px(px(6.5))
                                .py(px(1.5))
                                .rounded_full()
                                .bg(if is_active {
                                    ob.accent()
                                } else {
                                    ob.bg_control()
                                })
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if is_active {
                                    rgb(0xFFFFFF)
                                } else {
                                    ob.text_secondary()
                                })
                                .child(badge),
                        ),
                    )
                }),
        )
        .when(!book.is_mine, |row| {
            let cid_rep = book.creation_id.clone();
            let title_rep = book.title.clone();
            row.child(
                div()
                    .id(SharedString::from(format!("moments-book-report-{idx}")))
                    .flex_shrink_0()
                    .cursor_pointer()
                    .px(px(7.5))
                    .py(px(4.0))
                    .rounded_full()
                    .bg(ob.bg_control())
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.text_muted())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.emit_action(
                                CommunityWorkspaceAction::OpenContentReportModal {
                                    domain: fabushi_proto::moderation_contracts::ModerationContentDomain::Book,
                                    target_id: cid_rep.clone(),
                                    target_title: title_rep.clone(),
                                },
                                cx,
                            );
                        }),
                    )
                    .child(tr_str(lang, "举报", "Report")),
            )
        })
        .child(
            div()
                .id(SharedString::from(format!("moments-book-open-cta-{idx}")))
                .flex_shrink_0()
                .cursor_pointer()
                .px(px(11.0))
                .py(px(5.0))
                .rounded_full()
                .bg(if is_active {
                    ob.accent()
                } else {
                    ob.bg_surface()
                })
                .border_1()
                .border_color(if is_active {
                    ob.accent()
                } else {
                    ob.border_strong_hairline()
                })
                .hover(move |s| s.bg(cta_hover_bg))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if is_active {
                    rgb(0xFFFFFF)
                } else {
                    ob.text_primary()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.emit_action(
                            CommunityWorkspaceAction::OpenMomentsBook {
                                creation_id: cid_cta.clone(),
                                open_full_view: is_active,
                            },
                            cx,
                        );
                    }),
                )
                .child(if is_active || book.progress_percent > 0 {
                    tr_str(lang, "继续", "Continue")
                } else {
                    tr_str(lang, "阅读", "Read")
                }),
        )
        .into_any_element()
}

fn format_word_count(word_count: u32, is_zh: bool) -> String {
    if is_zh {
        if word_count >= 10_000 {
            format!("{:.1}万字", word_count as f64 / 10_000.0)
        } else {
            format!("{word_count}字")
        }
    } else if word_count >= 1_000 {
        format!("{:.1}k words", word_count as f64 / 1_000.0)
    } else {
        format!("{word_count} words")
    }
}

fn render_books_empty_state(
    mine_only: bool,
    scoped_actor_name: Option<&str>,
    can_author: bool,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let is_zh = lang.starts_with("zh");
    let title = match scoped_actor_name {
        Some(name) if !name.trim().is_empty() => {
            if is_zh {
                format!("{name} 还没有图书作品")
            } else {
                format!("No books from {name} yet")
            }
        }
        _ => if mine_only {
            tr_str(lang, "还没有发表过图书", "No books published yet")
        } else {
            tr_str(lang, "暂无图书作品", "No books yet")
        }
        .to_string(),
    };
    let subtitle = if scoped_actor_name.is_some() && !can_author {
        tr_str(
            lang,
            "TA 发布的图书作品会展示在这里。",
            "Books published by this account will appear here.",
        )
    } else {
        tr_str(
            lang,
            "点击上方「发表图书」创作并发布电子书，也可以在对话中让 AI Bot 帮你撰写连载章节。",
            "Click Publish Book above to write your first book, or ask an AI Bot to author chapters.",
        )
    };
    div()
        .w_full()
        .py(px(48.0))
        .px(px(20.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(10.0))
        .child(openbot_stage_icon(OpenBotStageIcon::BookMarked, 28.0, ob.text_dim()))
        .child(
            div()
                .text_size(px(14.5))
                .font_weight(FontWeight::BOLD)
                .text_color(ob.text_primary())
                .child(title),
        )
        .child(
            div()
                .max_w(px(320.0))
                .text_center()
                .text_size(px(12.5))
                .line_height(px(18.5))
                .text_color(ob.text_muted())
                .child(subtitle),
        )
        .when(can_author, |col| {
            col.child(
                div()
                    .id("moments-books-empty-publish-btn")
                    .cursor_pointer()
                    .mt(px(4.0))
                    .px(px(16.0))
                    .py(px(6.5))
                    .rounded_full()
                    .bg(ob.accent())
                    .hover(|s| s.bg(ob.accent_hover()))
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xFFFFFF))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_moments_book_publish_form(cx);
                        }),
                    )
                    .child(tr_str(lang, "发表图书", "Publish Book")),
            )
        })
        .into_any_element()
}
