//! Inline Moments ("动态") Composer with active identity attribution, CJK IME support,
//! multi-image picker (up to 9 photos), and "✨ 让该 Bot 总结发动态" trigger.

use fabushi_harness::feed::MAX_MOMENT_MEDIA_ITEMS;
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::components::ui::{
    notify_caret_activity, render_unified_multiline_input, render_unified_single_line_input,
};
use crate::i18n::tr_str;
use crate::views::stage::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};
use crate::views::stage::rich_meta::resolve_image_source;

use super::editorial_feed_controls::{EditorialFeedDisplayMode, editorial_ime_anchor};
use super::moments_header::render_moment_actor_avatar;
use super::moments_state::MomentsEntryContext;
use super::state::ActiveCommunityInput;
use super::workspace::CommunityWorkspace;

/// Renders the inline WeChat Moments composer card right beneath the cover banner.
pub(super) fn render_moments_composer(
    ws: &CommunityWorkspace,
    mode: EditorialFeedDisplayMode,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.as_str();
    let is_zh = lang.starts_with("zh");
    let docked = mode == EditorialFeedDisplayMode::DockedSidebar;
    let moments = &ws.state.moments;
    let active_identity = moments.active_identity(is_zh);
    let can_switch_here = matches!(moments.entry_context, MomentsEntryContext::Global)
        && moments.identities.len() > 1;

    let active_input = ws.state.active_input;
    let preedit = ws.state.ime_preedit.as_deref();
    let anchor = editorial_ime_anchor(mode);
    let body_focused = active_input == ActiveCommunityInput::MomentComposerBody;
    let tags_focused = active_input == ActiveCommunityInput::MomentComposerTags;
    let media_count = moments.composer_media.len();
    let can_add_more_images = media_count < MAX_MOMENT_MEDIA_ITEMS;
    let can_submit = !moments.composer_body_draft.trim().is_empty();

    let actor_avatar = render_moment_actor_avatar(
        &active_identity.actor_id,
        active_identity.actor_kind,
        &active_identity.display_name,
        &active_identity.avatar_seed,
        active_identity.avatar_shape.as_deref(),
        active_identity.avatar_color.as_deref(),
        active_identity.avatar_url.as_deref(),
        &ws.media_base_url,
        28.0,
        6.0,
        &pal,
    );

    let posting_as_label = if is_zh {
        format!("以「{}」身份发布动态", active_identity.display_name)
    } else {
        format!("Posting as {}", active_identity.display_name)
    };

    let mut card = div()
        .id("moments-composer-card")
        .w_full()
        .mb(px(14.0))
        .p(px(if docked { 12.0 } else { 14.0 }))
        .rounded(px(12.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(ob.border_strong_hairline())
        .flex()
        .flex_col()
        .gap(px(10.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        // Composer header: active identity avatar + name + optional quick switch + close
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(actor_avatar)
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(posting_as_label),
                        )
                        .when(can_switch_here, |row| {
                            row.child(
                                div()
                                    .id("moments-composer-switch-ident-btn")
                                    .cursor_pointer()
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(6.0))
                                    .bg(ob.bg_control())
                                    .hover(|s| s.bg(ob.bg_control_hover()))
                                    .text_size(px(11.0))
                                    .text_color(ob.accent_text())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.toggle_moment_identity_switcher(cx);
                                        }),
                                    )
                                    .child(tr_str(lang, "切换身份 ▾", "Switch ▾")),
                            )
                        }),
                )
                .child(
                    div()
                        .id("moments-composer-close-btn")
                        .cursor_pointer()
                        .w(px(22.0))
                        .h(px(22.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(13.0))
                        .text_color(ob.text_muted())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.close_moment_composer(cx);
                            }),
                        )
                        .child("×"),
                ),
        )
        // Multiline IME-safe body input
        .child(
            div()
                .id("moments-composer-body-box")
                .w_full()
                .min_h(px(if docked { 68.0 } else { 82.0 }))
                .px(px(10.0))
                .py(px(8.0))
                .rounded(px(9.0))
                .bg(ob.bg_canvas())
                .border_1()
                .border_color(if body_focused {
                    ob.accent()
                } else {
                    ob.border_hairline()
                })
                .cursor_text()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        notify_caret_activity();
                        this.focus_editorial_input(ActiveCommunityInput::MomentComposerBody, cx);
                    }),
                )
                .child(render_unified_multiline_input(
                    &moments.composer_body_draft,
                    if body_focused { preedit } else { None },
                    tr_str(
                        lang,
                        "记录此刻的想法、工作收获或踩坑经验…（Shift+Enter 换行）",
                        "Share a thought, milestone, or takeaway… (Shift+Enter for newline)",
                    ),
                    body_focused,
                    false,
                    13.0,
                    anchor,
                    &pal,
                )),
        )
        // Optional #tags input
        .child(
            div()
                .id("moments-composer-tags-box")
                .w_full()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .bg(ob.bg_canvas())
                .border_1()
                .border_color(if tags_focused {
                    ob.accent()
                } else {
                    ob.border_hairline()
                })
                .cursor_text()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        notify_caret_activity();
                        this.focus_editorial_input(ActiveCommunityInput::MomentComposerTags, cx);
                    }),
                )
                .child(render_unified_single_line_input(
                    &moments.composer_tags_draft,
                    if tags_focused { preedit } else { None },
                    tr_str(
                        lang,
                        "#标签（空格或逗号分隔，可选）",
                        "#tags (space or comma separated, optional)",
                    ),
                    tags_focused,
                    false,
                    false,
                    12.0,
                    anchor,
                    &pal,
                )),
        );

    // Attached local image thumbnail previews (up to 9)
    if !moments.composer_media.is_empty() {
        let mut strip = div().w_full().flex().flex_wrap().items_center().gap(px(6.0));
        for (idx, item) in moments.composer_media.iter().enumerate() {
            let thumb_src = resolve_image_source("", Some(&item.local_path));
            strip = strip.child(
                div()
                    .id(SharedString::from(format!("moments-draft-img-{idx}")))
                    .relative()
                    .w(px(64.0))
                    .h(px(64.0))
                    .rounded(px(7.0))
                    .overflow_hidden()
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .when_some(thumb_src, |el, src| {
                        el.child(img(src).size_full().object_fit(ObjectFit::Cover))
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("moments-draft-img-rm-{idx}")))
                            .cursor_pointer()
                            .absolute()
                            .top(px(3.0))
                            .right(px(3.0))
                            .w(px(18.0))
                            .h(px(18.0))
                            .rounded_full()
                            .bg(crate::theme::TdesktopThemePalette::rgba_with_alpha(
                                0x000000, 0.68,
                            ))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.remove_moment_composer_image(idx, cx);
                                }),
                            )
                            .child("×"),
                    ),
            );
        }
        card = card.child(strip);
    }

    if let Some(ref err) = moments.composer_error {
        card = card.child(
            div()
                .text_size(px(11.5))
                .text_color(ob.danger())
                .child(err.clone()),
        );
    }

    // Bottom action row: + 添加图片, optional ✨ 让该 Bot 总结发动态, Cancel & Publish
    card = card.child(
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id("moments-composer-add-images")
                            .px(px(9.0))
                            .py(px(5.0))
                            .rounded(px(7.0))
                            .bg(ob.bg_control())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .when(can_add_more_images, |el| {
                                el.cursor_pointer()
                                    .hover(|s| s.bg(ob.bg_control_hover()))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.pick_moment_composer_images(cx);
                                        }),
                                    )
                            })
                            .when(!can_add_more_images, |el| el.opacity(0.45))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(11.5))
                            .text_color(ob.text_secondary())
                            .child(if media_count > 0 {
                                format!(
                                    "{} ({media_count}/{MAX_MOMENT_MEDIA_ITEMS})",
                                    tr_str(lang, "+ 添加图片", "+ Photos")
                                )
                            } else {
                                tr_str(lang, "+ 添加图片", "+ Photos").to_string()
                            }),
                    )
                    .when(active_identity.is_bot(), |row| {
                        row.child(
                            div()
                                .id("moments-composer-ask-bot-btn")
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(px(7.0))
                                .bg(ob.accent_soft())
                                .border_1()
                                .border_color(ob.accent())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.accent_text())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.ask_active_bot_publish_moment(cx);
                                    }),
                                )
                                .child(openbot_stage_icon(
                                    OpenBotStageIcon::Sparkles,
                                    12.0,
                                    ob.accent_text(),
                                ))
                                .child(tr_str(
                                    lang,
                                    "让该 Bot 总结发动态",
                                    "Ask Bot to Post Insight",
                                )),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id("moments-composer-cancel-btn")
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(7.0))
                            .hover(|s| s.bg(ob.hover()))
                            .text_size(px(12.0))
                            .text_color(ob.text_muted())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.close_moment_composer(cx);
                                }),
                            )
                            .child(tr_str(lang, "取消", "Cancel")),
                    )
                    .child(
                        div()
                            .id("moments-composer-submit-btn")
                            .px(px(13.0))
                            .py(px(5.0))
                            .rounded(px(7.0))
                            .bg(if can_submit {
                                ob.accent()
                            } else {
                                ob.bg_control()
                            })
                            .when(can_submit, |el| {
                                el.cursor_pointer()
                                    .hover(|s| s.bg(ob.accent_hover()))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.submit_moment_post(cx);
                                        }),
                                    )
                            })
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if can_submit {
                                rgb(0xFFFFFF).into()
                            } else {
                                ob.text_dim()
                            })
                            .child(tr_str(lang, "发布", "Post")),
                    ),
            ),
    );

    card.into_any_element()
}
