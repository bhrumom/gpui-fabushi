//! Cinema info panel, Comments slide-out drawer, and `+ 上架场景` (Publish Scene) modal
//! renderers for `ScenesWorkspace`.

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::fabushi_scenes_contracts::{CodeSceneDto, CodeSceneRuntimeKind};

use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette};

use super::state::SceneInputField;
use super::workspace::ScenesWorkspace;

pub(super) fn format_scene_count(n: i64) -> String {
    if n >= 10_000 {
        format!("{:.1}w", n as f64 / 10_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

pub(super) fn parse_avatar_hex(raw: Option<&str>) -> u32 {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0xFF6B35;
    };
    let clean = s.trim_start_matches('#');
    u32::from_str_radix(clean, 16).unwrap_or(0xFF6B35)
}

pub(super) fn render_left_cinema_info_panel(
    ws: &ScenesWorkspace,
    scene: &CodeSceneDto,
    cx: &mut Context<ScenesWorkspace>,
) -> AnyElement {
    let lang = &ws.language_id;
    let accent_hex = parse_avatar_hex(scene.author_avatar_color.as_deref());
    let visible = ws.state.visible_scenes();
    let queue_items: Vec<(usize, String, String, bool)> = visible
        .iter()
        .enumerate()
        .map(|(idx, s)| {
            (
                idx,
                s.title.clone(),
                s.runtime_kind.badge_label().to_string(),
                idx == ws.state.active_index,
            )
        })
        .collect();
    let repo_url = scene.source_repo_url.clone();

    div()
        .id("scenes-left-info-panel")
        .w(px(308.0))
        .h_full()
        .flex_shrink_0()
        .px(px(16.0))
        .py(px(14.0))
        .border_r_1()
        .border_color(rgba(0xFFFFFF14))
        .bg(rgba(0x0D0F18EE))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .overflow_y_scroll()
        .child(
            // Creator identity block
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .w(px(38.0))
                        .h(px(38.0))
                        .rounded_full()
                        .bg(rgb(accent_hex))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(15.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0xFFFFFF))
                        .child(
                            scene
                                .author_name
                                .chars()
                                .next()
                                .unwrap_or('F')
                                .to_string(),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xF8FAFC))
                                .truncate()
                                .child(scene.author_name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(rgb(0x94A3B8))
                                .truncate()
                                .child(format!(
                                    "{} · {} {}",
                                    scene.author_handle,
                                    format_scene_count(scene.views_count),
                                    tr_str(lang, "次浏览", "views")
                                )),
                        ),
                ),
        )
        .child(
            // Title + Subtitle
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(18.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0xFFFFFF))
                        .child(scene.title.clone()),
                )
                .when(!scene.subtitle.trim().is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xCBD5E1))
                            .child(scene.subtitle.clone()),
                    )
                }),
        )
        .child(
            // Tech stack & runtime badges
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(999.0))
                        .bg(rgba(0xFE2C5528))
                        .border_1()
                        .border_color(rgba(0xFE2C5566))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFF7B93))
                        .child(scene.runtime_kind.badge_label()),
                )
                .when(scene.duration_secs > 0, |el| {
                    el.child(
                        div()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(999.0))
                            .bg(rgba(0xFFFFFF12))
                            .text_size(px(11.0))
                            .text_color(rgb(0xCBD5E1))
                            .child(format!("{}s Loop · {}", scene.duration_secs, scene.aspect_ratio)),
                    )
                })
                .children(scene.tech_stack.iter().take(4).map(|tech| {
                    div()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(999.0))
                        .bg(rgba(0x38BDF81C))
                        .text_size(px(10.5))
                        .text_color(rgb(0x7DD3FC))
                        .child(tech.clone())
                })),
        )
        .when(!scene.description.trim().is_empty(), |el| {
            el.child(
                div()
                    .p(px(11.0))
                    .rounded(px(12.0))
                    .bg(rgba(0xFFFFFF08))
                    .border_1()
                    .border_color(rgba(0xFFFFFF12))
                    .text_size(px(12.0))
                    .line_height(px(18.5))
                    .text_color(rgb(0xCBD5E1))
                    .child(scene.description.clone()),
            )
        })
        .when(!scene.controls_hint.trim().is_empty(), |el| {
            el.child(
                div()
                    .p(px(10.0))
                    .rounded(px(12.0))
                    .bg(rgba(0x25F4EE12))
                    .border_1()
                    .border_color(rgba(0x25F4EE33))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0x5EEAD4))
                            .child(tr_str(lang, "场景交互指南", "Interactive Controls")),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .line_height(px(17.0))
                            .text_color(rgb(0xCCFBF1))
                            .child(scene.controls_hint.clone()),
                    ),
            )
        })
        .when_some(repo_url, |el, url| {
            el.child(
                div()
                    .id("scenes-open-repo-btn")
                    .px(px(11.0))
                    .py(px(8.0))
                    .rounded(px(10.0))
                    .bg(rgba(0xFFFFFF0D))
                    .hover(|s| s.bg(rgba(0xFFFFFF1A)))
                    .border_1()
                    .border_color(rgba(0xFFFFFF1A))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_external_url(url.clone(), cx);
                    }))
                    .child(
                        svg()
                            .path(IconName::BrandGitHub.path())
                            .size(px(15.0))
                            .text_color(rgb(0xE2E8F0)),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xE2E8F0))
                            .child(tr_str(lang, "查看 GitHub 源码仓库", "Open GitHub Source")),
                    ),
            )
        })
        .child(
            // Up Next / Scene Stack switcher
            div()
                .pt(px(6.0))
                .border_t_1()
                .border_color(rgba(0xFFFFFF14))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0x94A3B8))
                        .child(tr_str(lang, "场景播放列表（上下滚轮切换）", "Scene Stack (Scroll Up/Down)")),
                )
                .children(queue_items.into_iter().map(|(idx, title, badge, is_active)| {
                    div()
                        .id(SharedString::from(format!("scenes-queue-row-{idx}")))
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(10.0))
                        .cursor_pointer()
                        .bg(if is_active {
                            rgba(0xFE2C5526)
                        } else {
                            rgba(0xFFFFFF08)
                        })
                        .border_1()
                        .border_color(if is_active {
                            rgba(0xFE2C5588)
                        } else {
                            rgba(0xFFFFFF10)
                        })
                        .hover(|s| s.bg(rgba(0xFFFFFF18)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_scene_index(idx, cx);
                        }))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(if is_active {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(rgb(0xF8FAFC))
                                        .truncate()
                                        .child(format!("{}. {}", idx + 1, title)),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(rgb(0x94A3B8))
                                        .truncate()
                                        .child(badge),
                                ),
                        )
                        .when(is_active, |el| {
                            el.child(
                                div()
                                    .w(px(7.0))
                                    .h(px(7.0))
                                    .rounded_full()
                                    .bg(rgb(0xFE2C55)),
                            )
                        })
                })),
        )
        .into_any_element()
}

pub(super) fn render_comments_drawer(
    ws: &ScenesWorkspace,
    scene: &CodeSceneDto,
    cx: &mut Context<ScenesWorkspace>,
) -> AnyElement {
    let lang = &ws.language_id;
    let draft_focused = ws.state.active_input == SceneInputField::CommentDraft;
    let draft_text = ws.state.comment_draft.clone();

    div()
        .id("scenes-comments-drawer-backdrop")
        .absolute()
        .inset_0()
        .bg(rgba(0x00000088))
        .flex()
        .justify_end()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.close_comments_drawer(cx);
            }),
        )
        .child(
            div()
                .id("scenes-comments-drawer-card")
                .w(px(360.0))
                .h_full()
                .bg(rgb(0x11131E))
                .border_l_1()
                .border_color(rgba(0xFFFFFF1C))
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    // Header
                    div()
                        .h(px(52.0))
                        .px(px(16.0))
                        .border_b_1()
                        .border_color(rgba(0xFFFFFF14))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xF8FAFC))
                                .child(format!(
                                    "{} ({})",
                                    tr_str(lang, "场景评论", "Scene Comments"),
                                    scene.comments_count.max(ws.state.comments.len() as i64)
                                )),
                        )
                        .child(
                            div()
                                .id("scenes-comments-close-btn")
                                .w(px(28.0))
                                .h(px(28.0))
                                .rounded(px(8.0))
                                .hover(|s| s.bg(rgba(0xFFFFFF18)))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_comments_drawer(cx);
                                }))
                                .child(
                                    svg()
                                        .path(IconName::Close.path())
                                        .size(px(14.0))
                                        .text_color(rgb(0xCBD5E1)),
                                ),
                        ),
                )
                .child(
                    // Comments list
                    div()
                        .id("scenes-comments-scroll")
                        .flex_1()
                        .min_h(px(0.0))
                        .overflow_y_scroll()
                        .p(px(14.0))
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .when(ws.state.comments_loading, |el| {
                            el.child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(rgb(0x94A3B8))
                                    .child(tr_str(lang, "正在加载评论...", "Loading comments...")),
                            )
                        })
                        .when(!ws.state.comments_loading && ws.state.comments.is_empty(), |el| {
                            el.child(
                                div()
                                    .py(px(32.0))
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap(px(6.0))
                                    .text_size(px(12.5))
                                    .text_color(rgb(0x64748B))
                                    .child(tr_str(
                                        lang,
                                        "还没有评论，来写下第一条体验感受吧",
                                        "No comments yet. Share your thoughts on this code scene!",
                                    )),
                            )
                        })
                        .children(ws.state.comments.iter().map(|c| {
                            div()
                                .p(px(10.0))
                                .rounded(px(10.0))
                                .bg(rgba(0xFFFFFF0A))
                                .border_1()
                                .border_color(rgba(0xFFFFFF10))
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(0xF1F5F9))
                                                .child(c.author_name.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(rgb(0x64748B))
                                                .child(c.author_handle.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .line_height(px(18.0))
                                        .text_color(rgb(0xCBD5E1))
                                        .child(c.body.clone()),
                                )
                        })),
                )
                .child(
                    // Comment input footer
                    div()
                        .p(px(12.0))
                        .border_t_1()
                        .border_color(rgba(0xFFFFFF14))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("scenes-comment-input-box")
                                .flex_1()
                                .min_w(px(0.0))
                                .min_h(px(36.0))
                                .px(px(10.0))
                                .py(px(8.0))
                                .rounded(px(10.0))
                                .bg(rgba(0xFFFFFF0D))
                                .border_1()
                                .border_color(if draft_focused {
                                    rgb(0xFE2C55)
                                } else {
                                    rgba(0xFFFFFF1A)
                                })
                                .cursor_text()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        this.focus_input(SceneInputField::CommentDraft, window, cx);
                                    }),
                                )
                                .text_size(px(12.5))
                                .text_color(if draft_text.is_empty() {
                                    rgb(0x64748B)
                                } else {
                                    rgb(0xF8FAFC)
                                })
                                .child(if draft_text.is_empty() {
                                    tr_str(lang, "写评论，按 Enter 发送...", "Write a comment, press Enter...")
                                        .to_string()
                                } else {
                                    draft_text
                                }),
                        )
                        .child(
                            div()
                                .id("scenes-comment-send-btn")
                                .px(px(12.0))
                                .h(px(36.0))
                                .rounded(px(10.0))
                                .bg(rgb(0xFE2C55))
                                .hover(|s| s.bg(rgb(0xE11D48)))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFFFFFF))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.submit_comment_draft(cx);
                                }))
                                .child(tr_str(lang, "发送", "Send")),
                        ),
                ),
        )
        .into_any_element()
}

fn render_publish_field(
    id: &'static str,
    label: &str,
    placeholder: &str,
    value: &str,
    field: SceneInputField,
    active_field: SceneInputField,
    multiline: bool,
    cx: &mut Context<ScenesWorkspace>,
) -> AnyElement {
    let focused = active_field == field;
    let display = if value.is_empty() {
        placeholder.to_string()
    } else if multiline && value.chars().count() > 420 {
        let head: String = value.chars().take(420).collect();
        format!("{head}… ({} chars)", value.chars().count())
    } else {
        value.to_string()
    };

    div()
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0xCBD5E1))
                .child(label.to_string()),
        )
        .child(
            div()
                .id(id)
                .w_full()
                .min_h(px(if multiline { 88.0 } else { 36.0 }))
                .max_h(px(if multiline { 132.0 } else { 44.0 }))
                .overflow_y_scroll()
                .px(px(11.0))
                .py(px(8.0))
                .rounded(px(10.0))
                .bg(rgba(0xFFFFFF0A))
                .border_1()
                .border_color(if focused {
                    rgb(0xFE2C55)
                } else {
                    rgba(0xFFFFFF1A)
                })
                .cursor_text()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.focus_input(field, window, cx);
                    }),
                )
                .text_size(px(12.0))
                .text_color(if value.is_empty() {
                    rgb(0x64748B)
                } else {
                    rgb(0xF8FAFC)
                })
                .child(display),
        )
        .into_any_element()
}

pub(super) fn render_publish_scene_modal(
    ws: &ScenesWorkspace,
    _pal: &TdesktopThemePalette,
    cx: &mut Context<ScenesWorkspace>,
) -> AnyElement {
    let lang = &ws.language_id;
    let draft = &ws.state.publish_draft;
    let active_field = ws.state.active_input;
    let current_kind = draft.runtime_kind;

    div()
        .id("scenes-publish-modal-backdrop")
        .absolute()
        .inset_0()
        .bg(rgba(0x000000AA))
        .flex()
        .items_center()
        .justify_center()
        .p(px(24.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.close_publish_modal(cx);
            }),
        )
        .child(
            div()
                .id("scenes-publish-modal-card")
                .w(px(620.0))
                .max_h(px(680.0))
                .rounded(px(18.0))
                .bg(rgb(0x121420))
                .border_1()
                .border_color(rgba(0xFFFFFF20))
                .flex()
                .flex_col()
                .overflow_hidden()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    // Modal header
                    div()
                        .h(px(56.0))
                        .px(px(20.0))
                        .border_b_1()
                        .border_color(rgba(0xFFFFFF14))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.0))
                                .child(
                                    svg()
                                        .path(IconName::HubScenes.path())
                                        .size(px(18.0))
                                        .text_color(rgb(0xFE2C55)),
                                )
                                .child(
                                    div()
                                        .text_size(px(15.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(0xFFFFFF))
                                        .child(tr_str(
                                            lang,
                                            "上架代码场景到视界",
                                            "Publish Code Scene to Feed",
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .id("scenes-publish-template-btn")
                                        .px(px(10.0))
                                        .py(px(5.0))
                                        .rounded(px(8.0))
                                        .bg(rgba(0x25F4EE1E))
                                        .hover(|s| s.bg(rgba(0x25F4EE30)))
                                        .cursor_pointer()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(0x5EEAD4))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.state.publish_draft.load_starter_template();
                                            cx.notify();
                                        }))
                                        .child(tr_str(lang, "填入 3D 模板", "Load 3D Starter")),
                                )
                                .child(
                                    div()
                                        .id("scenes-publish-close-btn")
                                        .w(px(28.0))
                                        .h(px(28.0))
                                        .rounded(px(8.0))
                                        .hover(|s| s.bg(rgba(0xFFFFFF18)))
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.close_publish_modal(cx);
                                        }))
                                        .child(
                                            svg()
                                                .path(IconName::Close.path())
                                                .size(px(14.0))
                                                .text_color(rgb(0xCBD5E1)),
                                        ),
                                ),
                        ),
                )
                .child(
                    // Scrollable form body
                    div()
                        .id("scenes-publish-form-scroll")
                        .flex_1()
                        .min_h(px(0.0))
                        .overflow_y_scroll()
                        .p(px(20.0))
                        .flex()
                        .flex_col()
                        .gap(px(12.0))
                        .when_some(draft.error_message.clone(), |el, err| {
                            el.child(
                                div()
                                    .px(px(12.0))
                                    .py(px(8.0))
                                    .rounded(px(10.0))
                                    .bg(rgba(0xEF444424))
                                    .border_1()
                                    .border_color(rgba(0xEF444488))
                                    .text_size(px(12.0))
                                    .text_color(rgb(0xFCA5A5))
                                    .child(err),
                            )
                        })
                        .child(render_publish_field(
                            "scenes-pub-title",
                            tr_str(lang, "场景标题 *", "Scene Title *"),
                            tr_str(lang, "例如：The Pilot · 机甲驾驶员", "e.g. The Pilot"),
                            &draft.title,
                            SceneInputField::PublishTitle,
                            active_field,
                            false,
                            cx,
                        ))
                        .child(render_publish_field(
                            "scenes-pub-subtitle",
                            tr_str(lang, "副标题 / 一句话亮点", "Subtitle / Hook"),
                            tr_str(lang, "例如：40 秒一镜到底五级尺度循环短片", "e.g. 40s seamless looping 3D scene"),
                            &draft.subtitle,
                            SceneInputField::PublishSubtitle,
                            active_field,
                            false,
                            cx,
                        ))
                        .child(
                            // Runtime kind pills
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xCBD5E1))
                                        .child(tr_str(lang, "代码渲染引擎", "Runtime Engine")),
                                )
                                .child(div().flex().flex_wrap().gap(px(8.0)).children(
                                    [
                                        CodeSceneRuntimeKind::ThreeJsWebgl2,
                                        CodeSceneRuntimeKind::RawWebgl2,
                                        CodeSceneRuntimeKind::Canvas2d,
                                        CodeSceneRuntimeKind::InteractiveHtml,
                                    ]
                                    .into_iter()
                                    .map(|kind| {
                                        let selected = current_kind == kind;
                                        div()
                                            .id(SharedString::from(format!(
                                                "scenes-pub-kind-{}",
                                                kind.as_str()
                                            )))
                                            .px(px(10.0))
                                            .py(px(5.0))
                                            .rounded(px(999.0))
                                            .cursor_pointer()
                                            .bg(if selected {
                                                rgb(0xFE2C55)
                                            } else {
                                                rgba(0xFFFFFF10)
                                            })
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(0xFFFFFF))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.state.publish_draft.runtime_kind = kind;
                                                cx.notify();
                                            }))
                                            .child(kind.badge_label())
                                    }),
                                )),
                        )
                        .child(render_publish_field(
                            "scenes-pub-html",
                            tr_str(
                                lang,
                                "单文件 HTML / Three.js 代码场景源码 *（支持 Cmd/Ctrl+V 粘贴，内置 three@0.180.0）",
                                "Single-file HTML / Three.js Code Bundle * (Paste via Cmd/Ctrl+V; local three@0.180.0 built-in)",
                            ),
                            tr_str(
                                lang,
                                "<!doctype html>...（或点击右上角「填入 3D 模板」）",
                                "<!doctype html>... (or click Load 3D Starter above)",
                            ),
                            &draft.html_bundle,
                            SceneInputField::PublishHtml,
                            active_field,
                            true,
                            cx,
                        ))
                        .child(render_publish_field(
                            "scenes-pub-desc",
                            tr_str(lang, "场景简介", "Description"),
                            tr_str(lang, "介绍代码构建原理、视觉亮点与交互玩法...", "Describe the code craft & interactions..."),
                            &draft.description,
                            SceneInputField::PublishDescription,
                            active_field,
                            false,
                            cx,
                        ))
                        .child(render_publish_field(
                            "scenes-pub-tags",
                            tr_str(lang, "标签（逗号分隔）", "Tags (comma-separated)"),
                            "ThreeJS, WebGL2, Shader, Loop",
                            &draft.tags_csv,
                            SceneInputField::PublishTags,
                            active_field,
                            false,
                            cx,
                        ))
                        .child(render_publish_field(
                            "scenes-pub-video",
                            tr_str(lang, "配套视频直链（可选，公开 HTTPS MP4）", "Companion Video URL (optional public HTTPS MP4)"),
                            "https://.../showcase.mp4",
                            &draft.video_url,
                            SceneInputField::PublishVideoUrl,
                            active_field,
                            false,
                            cx,
                        ))
                        .child(render_publish_field(
                            "scenes-pub-repo",
                            tr_str(lang, "开源仓库链接（可选）", "Source Repository URL (optional)"),
                            "https://github.com/...",
                            &draft.source_repo_url,
                            SceneInputField::PublishRepoUrl,
                            active_field,
                            false,
                            cx,
                        ))
                        .child({
                            let vis = draft.visibility;
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xCBD5E1))
                                        .child(tr_str(lang, "发布可见性", "Visibility")),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .id("scenes-pub-vis-public")
                                                .px(px(10.0))
                                                .py(px(5.0))
                                                .rounded(px(999.0))
                                                .cursor_pointer()
                                                .bg(if vis.is_public() {
                                                    rgb(0xFE2C55)
                                                } else {
                                                    rgba(0xFFFFFF10)
                                                })
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(0xFFFFFF))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.state.publish_draft.visibility =
                                                        gpui_telegram_proto::moderation_contracts::ContentVisibility::Public;
                                                    cx.notify();
                                                }))
                                                .child(tr_str(
                                                    lang,
                                                    "公开（官方 AI 审核通过即上架）",
                                                    "Public (Official AI Auto-Publish)",
                                                )),
                                        )
                                        .child(
                                            div()
                                                .id("scenes-pub-vis-private")
                                                .px(px(10.0))
                                                .py(px(5.0))
                                                .rounded(px(999.0))
                                                .cursor_pointer()
                                                .bg(if vis.is_private() {
                                                    rgb(0xFE2C55)
                                                } else {
                                                    rgba(0xFFFFFF10)
                                                })
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(0xFFFFFF))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.state.publish_draft.visibility =
                                                        gpui_telegram_proto::moderation_contracts::ContentVisibility::Private;
                                                    cx.notify();
                                                }))
                                                .child(tr_str(
                                                    lang,
                                                    "仅自己可见（免审核）",
                                                    "Private · Only Me (No Review)",
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(rgb(0x94A3B8))
                                        .child(if vis.is_private() {
                                            tr_str(
                                                lang,
                                                "私密场景仅自己可见，免审核且不消耗官方订阅 AI 额度。",
                                                "Private scenes bypass AI review and stay visible only to you.",
                                            )
                                        } else {
                                            tr_str(
                                                lang,
                                                "公开代码场景由 Fabushi 官方订阅模型 AI 审核，通过即自动上架视界。",
                                                "Public code scenes are audited by Fabushi official subscription models and go live automatically.",
                                            )
                                        }),
                                )
                        }),
                )
                .child(
                    // Modal footer
                    div()
                        .h(px(60.0))
                        .px(px(20.0))
                        .border_t_1()
                        .border_color(rgba(0xFFFFFF14))
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(10.0))
                        .child(
                            div()
                                .id("scenes-publish-cancel-btn")
                                .px(px(14.0))
                                .h(px(36.0))
                                .rounded(px(10.0))
                                .bg(rgba(0xFFFFFF10))
                                .hover(|s| s.bg(rgba(0xFFFFFF1C)))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(13.0))
                                .text_color(rgb(0xE2E8F0))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_publish_modal(cx);
                                }))
                                .child(tr_str(lang, "取消", "Cancel")),
                        )
                        .child(
                            div()
                                .id("scenes-publish-submit-btn")
                                .px(px(18.0))
                                .h(px(36.0))
                                .rounded(px(10.0))
                                .bg(rgb(0xFE2C55))
                                .hover(|s| s.bg(rgb(0xE11D48)))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFFFFFF))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.submit_publish_draft(cx);
                                }))
                                .child(if draft.submitting {
                                    tr_str(lang, "正在上架...", "Publishing...")
                                } else if draft.visibility.is_private() {
                                    tr_str(lang, "私密保存（免审核）", "Save Privately")
                                } else {
                                    tr_str(lang, "立即上架到视界", "Publish to Feed")
                                }),
                        ),
                ),
        )
        .into_any_element()
}
