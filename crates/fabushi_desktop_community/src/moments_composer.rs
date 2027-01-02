//! X/Twitter-style inline `"有什么新鲜事？"` Composer with circular active-identity avatar,
//! CJK IME support (`MomentComposerBody` / `MomentComposerTags`), 1–9 image picker,
//! and `"✨ 让该 Bot 总结发动态"` trigger.

use fabushi_harness::feed::MAX_MOMENT_MEDIA_ITEMS;
use gpui::prelude::FluentBuilder;
use gpui::*;

use fabushi_desktop_ui::components::ui::{
    notify_caret_activity, render_unified_multiline_input, render_unified_single_line_input,
};
use fabushi_desktop_ui::i18n::tr_str;
use fabushi_desktop_ui::theme::{IconName, TdesktopThemePalette, tg_icon_rgba};
use fabushi_desktop_ui::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};
use fabushi_desktop_ui::rich_meta::resolve_image_source;

use super::editorial_feed_controls::{EditorialFeedDisplayMode, editorial_ime_anchor};
use super::moments_header::render_moment_actor_avatar;
use super::moments_state::MomentsEntryContext;
use super::state::ActiveCommunityInput;
use super::workspace::CommunityWorkspace;

/// Renders the X/Twitter inline composer section:
/// - When closed and `show_compact_prompt` is true: a sleek 1-row `"有什么新鲜事？"` bar that
///   expands on click (with 1-click `✨ 总结发动态` for Bots).
/// - When open (`moments.composer_open`): flat hairline-bordered X compose box with left circular
///   avatar, multiline IME input, optional `#标签`, 1–9 image strip, and rounded-full `发布` button.
pub(super) fn render_moments_composer(
    ws: &CommunityWorkspace,
    mode: EditorialFeedDisplayMode,
    show_compact_prompt: bool,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.as_str();
    let is_zh = lang.starts_with("zh");
    let docked = mode == EditorialFeedDisplayMode::DockedSidebar;
    let moments = &ws.state.moments;
    let active_identity = moments.active_identity(is_zh);
    let side_pad = if docked { 12.0 } else { 16.0 };
    let avatar_sz = if docked { 34.0 } else { 40.0 };

    let actor_avatar = render_moment_actor_avatar(
        &active_identity.actor_id,
        active_identity.actor_kind,
        &active_identity.display_name,
        &active_identity.avatar_seed,
        active_identity.avatar_shape.as_deref(),
        active_identity.avatar_color.as_deref(),
        active_identity.avatar_url.as_deref(),
        &ws.media_base_url,
        avatar_sz,
        &pal,
    );

    if !moments.composer_open {
        if !show_compact_prompt {
            return div().into_any_element();
        }
        let avatar_aid = active_identity.actor_id.clone();
        return div()
            .id("moments-x-composer-compact")
            .w_full()
            .min_w(px(0.0))
            .px(px(side_pad))
            .py(px(11.0))
            .border_b_1()
            .border_color(ob.border_hairline())
            .bg(ob.bg_canvas())
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .id("moments-x-composer-compact-avatar")
                    .cursor_pointer()
                    .flex_shrink_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_moment_profile_album(avatar_aid.clone(), cx);
                        }),
                    )
                    .child(actor_avatar),
            )
            .child(
                div()
                    .id("moments-x-composer-compact-trigger")
                    .flex_1()
                    .min_w(px(0.0))
                    .cursor_text()
                    .py(px(6.0))
                    .truncate()
                    .text_size(px(if docked { 13.5 } else { 14.5 }))
                    .text_color(ob.text_muted())
                    .hover(|s| s.text_color(ob.text_secondary()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_moment_composer(cx);
                        }),
                    )
                    .child(tr_str(
                        lang,
                        "有什么新鲜事？分享你的工作经验或动态…",
                        "What's happening? Share a work insight or update…",
                    )),
            )
            .when(active_identity.is_bot(), |row| {
                row.child(
                    div()
                        .id("moments-x-compact-ask-bot-btn")
                        .cursor_pointer()
                        .flex_shrink_0()
                        .px(px(9.0))
                        .py(px(5.0))
                        .rounded_full()
                        .bg(ob.accent_soft())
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
                        .child(if docked {
                            tr_str(lang, "AI 总结", "AI Post")
                        } else {
                            tr_str(lang, "让该 Bot 总结发动态", "Ask Bot to Post")
                        }),
                )
            })
            .child(
                div()
                    .id("moments-x-compact-post-btn")
                    .cursor_pointer()
                    .flex_shrink_0()
                    .px(px(14.0))
                    .py(px(5.5))
                    .rounded_full()
                    .bg(ob.accent())
                    .hover(|s| s.bg(ob.accent_hover()))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xFFFFFF))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_moment_composer(cx);
                        }),
                    )
                    .child(tr_str(lang, "发布", "Post")),
            )
            .into_any_element();
    }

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

    let mut right_col = div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        // Audience / active identity pill + optional Global switcher + collapse button
        .child(
            div()
                .w_full()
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
                        .flex_wrap()
                        .gap(px(6.0))
                        .child(
                            div()
                                .px(px(9.0))
                                .py(px(2.0))
                                .rounded_full()
                                .bg(ob.accent_soft())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .max_w(px(if docked { 190.0 } else { 280.0 }))
                                .truncate()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.accent_text())
                                .child(format!(
                                    "{} {}",
                                    active_identity.display_name,
                                    active_identity.display_handle()
                                )),
                        )
                        .when(can_switch_here, |row| {
                            row.child(
                                div()
                                    .id("moments-composer-switch-ident-btn")
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(2.0))
                                    .rounded_full()
                                    .bg(ob.bg_control())
                                    .hover(|s| s.bg(ob.bg_control_hover()))
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_secondary())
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
                        .w(px(24.0))
                        .h(px(24.0))
                        .rounded_full()
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(13.5))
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
        // Multiline CJK IME body input (X-style clean canvas)
        .child(
            div()
                .id("moments-composer-body-box")
                .w_full()
                .min_h(px(if docked { 68.0 } else { 84.0 }))
                .px(px(10.0))
                .py(px(8.0))
                .rounded(px(10.0))
                .bg(ob.bg_surface())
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
                        "有什么新鲜事？分享你的工作经验、收获或动态…（Shift+Enter 换行）",
                        "What's happening? Share a milestone or takeaway… (Shift+Enter for newline)",
                    ),
                    body_focused,
                    false,
                    14.0,
                    anchor,
                    &pal,
                )),
        )
        // Optional #tags single-line IME input
        .child(
            div()
                .id("moments-composer-tags-box")
                .w_full()
                .px(px(10.0))
                .py(px(5.5))
                .rounded(px(8.0))
                .bg(ob.bg_surface())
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
                        "#话题标签（空格或逗号分隔，可选）",
                        "#hashtags (space or comma separated, optional)",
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
                    .rounded(px(10.0))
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
                            .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.72))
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
        right_col = right_col.child(strip);
    }

    if let Some(ref err) = moments.composer_error {
        right_col = right_col.child(
            div()
                .text_size(px(11.5))
                .text_color(ob.danger())
                .child(err.clone()),
        );
    }

    // Bottom X toolbar: Photo icon (1–9), ✨ Ask Bot to Post, Cancel & rounded-full Post
    right_col = right_col.child(
        div()
            .w_full()
            .pt(px(8.0))
            .border_t_1()
            .border_color(ob.border_hairline())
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
                            .rounded_full()
                            .hover(|s| s.bg(ob.hover()))
                            .when(can_add_more_images, |el| {
                                el.cursor_pointer().on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.pick_moment_composer_images(cx);
                                    }),
                                )
                            })
                            .when(!can_add_more_images, |el| el.opacity(0.42))
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.accent_text())
                            .child(tg_icon_rgba(IconName::Camera, 14.5, ob.accent_text()))
                            .child(if media_count > 0 {
                                format!("{media_count}/{MAX_MOMENT_MEDIA_ITEMS}")
                            } else {
                                tr_str(lang, "图片", "Photo").to_string()
                            }),
                    )
                    .when(active_identity.is_bot(), |row| {
                        row.child(
                            div()
                                .id("moments-composer-ask-bot-btn")
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded_full()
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
                    })
                    .child(super::moments_header::render_moments_filter_pill(
                        "moments-composer-vis-public",
                        tr_str(lang, "公开 · AI 审核", "Public · AI"),
                        moments.composer_visibility.is_public(),
                        &pal,
                        Box::new(|this, cx| {
                            this.state.moments.composer_visibility =
                                fabushi_proto::moderation_contracts::ContentVisibility::Public;
                            cx.notify();
                        }),
                        cx,
                    ))
                    .child(super::moments_header::render_moments_filter_pill(
                        "moments-composer-vis-private",
                        tr_str(lang, "仅自己可见 · 免审核", "Private · No Review"),
                        moments.composer_visibility.is_private(),
                        &pal,
                        Box::new(|this, cx| {
                            this.state.moments.composer_visibility =
                                fabushi_proto::moderation_contracts::ContentVisibility::Private;
                            cx.notify();
                        }),
                        cx,
                    )),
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
                            .rounded_full()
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
                            .px(px(16.0))
                            .py(px(5.5))
                            .rounded_full()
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
                            .text_size(px(12.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(if can_submit {
                                rgb(0xFFFFFF)
                            } else {
                                ob.text_dim()
                            })
                            .child(if moments.composer_visibility.is_private() {
                                tr_str(lang, "私密发布", "Post Private")
                            } else {
                                tr_str(lang, "发布", "Post")
                            }),
                    ),
            ),
    );

    div()
        .id("moments-composer-card")
        .w_full()
        .min_w(px(0.0))
        .px(px(side_pad))
        .py(px(12.0))
        .border_b_1()
        .border_color(ob.border_hairline())
        .bg(ob.bg_canvas())
        .flex()
        .items_start()
        .gap(px(10.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(actor_avatar)
        .child(right_col)
        .into_any_element()
}
