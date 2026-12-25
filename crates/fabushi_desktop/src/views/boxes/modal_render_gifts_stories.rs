use crate::i18n::tr_str;
use crate::theme::assets::{IconName, tg_icon};
use crate::views::boxes::modal_theme::{
    modal_card, modal_error_banner, modal_field, modal_footer_cancel, modal_header, DialogClose,
    DialogMut,
};
use crate::views::boxes::modal_types::{ActiveTextField, ModalActionOutcome};
use crate::views::boxes::send_credits_box::SendCreditsBox;
use crate::views::boxes::star_gift_box::StarGiftBox;
use crate::views::modal_boxes_suite::ActiveModalDialog;
use gpui::prelude::FluentBuilder;
use gpui::*;

pub fn render_star_gifts<V: 'static>(
    dlg: &ActiveModalDialog,
    peer_name: String,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let catalog = StarGiftBox::default_catalog();

    modal_card(460.0, pal)
        .child(modal_header(
            IconName::WalletStars,
            &format!("{} {}", tr_str(lang, "赠送礼物给", "Send Gift to"), peer_name),
            pal,
            on_close,
            cx,
        ))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(10.0))
                .children(catalog.into_iter().map(|item| {
                    let emoji = item.icon_emoji.clone();
                    let title = item.title.clone();
                    let stars = item.stars_price;
                    div()
                        .cursor_pointer()
                        .w(px(130.0))
                        .p(px(12.0))
                        .rounded(px(10.0))
                        .bg(rgb(pal.input_bg))
                        .hover(move |s| s.bg(rgb(pal.dialogs_hover_bg)))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(6.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _e, _w, cx| {
                                access(this).pending_outcome = Some(ModalActionOutcome::SendStarGift {
                                    emoji: emoji.clone(),
                                    title: title.clone(),
                                    stars,
                                });
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(div().text_size(px(28.0)).child(item.icon_emoji))
                        .child(div().text_size(px(11.5)).font_weight(FontWeight::BOLD).text_color(rgb(pal.text_primary)).child(item.title))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .child(tg_icon(IconName::WalletStars, 12.0, pal.accent))
                                .child(div().text_size(px(11.5)).text_color(rgb(pal.accent)).child(stars.to_string())),
                        )
                })),
        )
        .into_any_element()
}

pub fn render_send_credits<V: 'static>(
    dlg: &ActiveModalDialog,
    invoice_title: String,
    stars_amount: u64,
    balance_stars: u64,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let box_state = SendCreditsBox::new(invoice_title.clone(), stars_amount, balance_stars, None);
    let can_pay = box_state.has_sufficient_balance();

    modal_card(390.0, pal)
        .child(modal_header(
            IconName::WalletStars,
            tr_str(lang, "确认额度支付", "Confirm Fabushi Credits"),
            pal,
            on_close,
            cx,
        ))
        .child(div().text_size(px(14.0)).font_weight(FontWeight::BOLD).text_color(rgb(pal.text_primary)).child(invoice_title.clone()))
        .child(
            div()
                .p(px(12.0))
                .rounded(px(8.0))
                .bg(rgb(pal.input_bg))
                .flex()
                .justify_between()
                .child(div().text_size(px(13.0)).text_color(rgb(pal.text_secondary)).child(tr_str(lang, "需支付 / 当前余额", "Amount / Balance")))
                .child(div().text_size(px(13.0)).font_weight(FontWeight::BOLD).text_color(rgb(pal.accent)).child(format!("{} / {}", stars_amount, balance_stars))),
        )
        .map(|el| {
            if !can_pay {
                let err = if lang.starts_with("zh") {
                    format!("Fabushi 额度不足（还差 {}）", box_state.missing_stars())
                } else {
                    format!("Insufficient Fabushi Credits (need {} more)", box_state.missing_stars())
                };
                el.child(modal_error_banner(Some(&err), pal))
            } else {
                el
            }
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(modal_footer_cancel(lang, pal, on_close, cx))
                .child(
                    div()
                        .cursor_pointer()
                        .px(px(16.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(if can_pay { pal.accent } else { pal.muted_badge_bg }))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _e, _w, cx| {
                                if can_pay {
                                    access(this).pending_outcome = Some(ModalActionOutcome::ConfirmSendCredits {
                                        invoice_title: invoice_title.clone(),
                                        stars_amount,
                                    });
                                    on_close(this);
                                    cx.notify();
                                }
                            }),
                        )
                        .child(format!("{} {}", tr_str(lang, "支付", "Pay"), stars_amount)),
                ),
        )
        .into_any_element()
}

pub fn render_stories_viewer<V: 'static>(
    dlg: &ActiveModalDialog,
    peer_name: String,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    if dlg.stories.is_empty() {
        return modal_card(400.0, pal)
            .child(modal_header(IconName::Camera, &peer_name, pal, on_close, cx))
            .child(
                div()
                    .py(px(36.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.0))
                    .child(tg_icon(IconName::Camera, 36.0, pal.text_secondary))
                    .child(div().text_size(px(13.0)).text_color(rgb(pal.text_secondary)).child(format!("{} {}", peer_name, tr_str(lang, "暂无动态", "has no active stories"))))
                    .child(
                        div()
                            .id("stories-empty-create-btn")
                            .cursor_pointer()
                            .px(px(14.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(rgb(pal.accent))
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.active_button_fg))
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _e, _w, cx| {
                                access(this).pending_outcome = Some(ModalActionOutcome::OpenCreateStoryModal);
                                cx.notify();
                            }))
                            .child(tr_str(lang, "+ 发布新动态", "+ Post New Story")),
                    ),
            )
            .into_any_element();
    }

    let total = dlg.stories.len();
    let idx = dlg.story_slide_idx % total;
    let slide = dlg.stories[idx].clone();
    let peer_for_send = peer_name.clone();
    let story_id_for_del = slide.story_id.clone();
    let story_id_for_react = slide.story_id.clone();
    let privacy_label = match slide.privacy.as_str() {
        s if s.contains("everyone") => tr_str(lang, "所有人可见", "Everyone"),
        s if s.contains("close_friends") => tr_str(lang, "密友可见", "Close Friends"),
        s if s.contains("selected") => tr_str(lang, "指定联系人", "Selected"),
        s if s.contains("nobody") => tr_str(lang, "仅自己可见", "Only Me"),
        _ => tr_str(lang, "联系人可见", "Contacts"),
    };

    let progress_bar = div()
        .w_full()
        .flex()
        .gap(px(4.0))
        .children((0..total).map(|i| {
            div()
                .flex_1()
                .h(px(3.0))
                .rounded(px(2.0))
                .bg(if i <= idx {
                    rgb(pal.active_button_fg)
                } else {
                    rgba(0xFFFFFF44)
                })
        }));

    let has_local_photo = slide.media_type == "photo"
        && slide
            .local_media_path
            .as_deref()
            .is_some_and(|p| std::path::Path::new(p).exists());

    let media_stage: AnyElement = if has_local_photo {
        let img_path = std::path::PathBuf::from(slide.local_media_path.as_deref().unwrap_or(""));
        div()
            .flex_1()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .overflow_hidden()
            .child(
                img(img_path)
                    .max_w_full()
                    .max_h(px(310.0))
                    .rounded(px(10.0))
                    .object_fit(ObjectFit::Contain),
            )
            .when(!slide.caption.trim().is_empty(), |el| {
                el.child(
                    div()
                        .w_full()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(rgba(0x00000066))
                        .text_size(px(13.5))
                        .text_color(rgb(0xFFFFFF))
                        .child(slide.caption.clone()),
                )
            })
            .into_any_element()
    } else {
        div()
            .flex_1()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.0))
            .px(px(12.0))
            .when(slide.media_type == "video", |el| {
                el.child(
                    div()
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(999.0))
                        .bg(rgba(0x00000055))
                        .text_size(px(11.5))
                        .text_color(rgb(0xFFFFFF))
                        .child(if slide.local_media_path.is_some() {
                            tr_str(lang, "🎬 视频动态（已缓存）", "🎬 Video Story (Cached)")
                        } else {
                            tr_str(lang, "🎬 视频动态", "🎬 Video Story")
                        }),
                )
            })
            .child(
                div()
                    .text_size(px(16.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(pal.active_button_fg))
                    .child(if slide.caption.trim().is_empty() {
                        tr_str(lang, "无文字说明", "Story").to_string()
                    } else {
                        slide.caption.clone()
                    }),
            )
            .into_any_element()
    };

    let reaction_bar = div()
        .w_full()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .children(["❤️", "🔥", "👍", "😂", "😮"].into_iter().map(|emoji| {
            let em = emoji.to_string();
            let sid = story_id_for_react.clone();
            let selected = slide.my_reaction.as_deref() == Some(emoji);
            div()
                .cursor_pointer()
                .px(px(9.0))
                .py(px(4.0))
                .rounded(px(999.0))
                .bg(if selected {
                    rgb(pal.accent)
                } else {
                    rgba(0x00000044)
                })
                .text_size(px(14.0))
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _e, _w, cx| {
                    let d = access(this);
                    if let Some(cur) = d.stories.get_mut(idx) {
                        cur.my_reaction = Some(em.clone());
                    }
                    d.pending_outcome = Some(ModalActionOutcome::ReactStory {
                        story_id: sid.clone(),
                        emoji: em.clone(),
                    });
                    cx.notify();
                }))
                .child(emoji)
        }));

    div()
        .w(px(420.0))
        .h(px(620.0))
        .rounded(px(16.0))
        .bg(rgb(slide.bg_color))
        .border_1()
        .border_color(rgb(pal.border_fg))
        .p(px(16.0))
        .flex()
        .flex_col()
        .justify_between()
        .gap(px(10.0))
        .on_mouse_down(MouseButton::Left, |_e, _w, cx| cx.stop_propagation())
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(progress_bar)
                .child(modal_header(
                    IconName::Camera,
                    &format!("{} ({}/{})", peer_name, idx + 1, total),
                    pal,
                    on_close,
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .px(px(7.0))
                                        .py(px(2.0))
                                        .rounded(px(6.0))
                                        .bg(rgba(0x00000044))
                                        .text_size(px(11.0))
                                        .text_color(rgb(0xFFFFFF))
                                        .child(privacy_label),
                                )
                                .child(
                                    div()
                                        .px(px(7.0))
                                        .py(px(2.0))
                                        .rounded(px(6.0))
                                        .bg(rgba(0x00000044))
                                        .text_size(px(11.0))
                                        .text_color(rgb(0xFFFFFF))
                                        .child(format!("👁 {}", slide.views_count)),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .id("story-viewer-new-btn")
                                        .cursor_pointer()
                                        .px(px(8.0))
                                        .py(px(3.0))
                                        .rounded(px(6.0))
                                        .bg(rgba(0x00000055))
                                        .text_size(px(11.0))
                                        .text_color(rgb(0xFFFFFF))
                                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _e, _w, cx| {
                                            access(this).pending_outcome =
                                                Some(ModalActionOutcome::OpenCreateStoryModal);
                                            cx.notify();
                                        }))
                                        .child(tr_str(lang, "+ 发动态", "+ New")),
                                )
                                .when(slide.is_mine, |el| {
                                    el.child(
                                        div()
                                            .id("story-viewer-delete-btn")
                                            .cursor_pointer()
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(6.0))
                                            .bg(rgb(pal.danger))
                                            .text_size(px(11.0))
                                            .text_color(rgb(0xFFFFFF))
                                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _e, _w, cx| {
                                                access(this).pending_outcome =
                                                    Some(ModalActionOutcome::DeleteStory {
                                                        story_id: story_id_for_del.clone(),
                                                    });
                                                cx.notify();
                                            }))
                                            .child(tr_str(lang, "删除", "Delete")),
                                    )
                                }),
                        ),
                ),
        )
        .child(media_stage)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(reaction_bar)
                .child(modal_field(
                    tr_str(lang, "回复动态", "Reply"),
                    &dlg.primary_input,
                    tr_str(lang, "发送私信回复...", "Send a reply..."),
                    ActiveTextField::Primary,
                    dlg.active_field == ActiveTextField::Primary,
                    pal,
                    access,
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .cursor_pointer()
                                        .px(px(10.0))
                                        .py(px(6.0))
                                        .rounded(px(6.0))
                                        .bg(rgb(pal.input_bg))
                                        .text_size(px(12.0))
                                        .text_color(rgb(pal.text_primary))
                                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _e, _w, cx| {
                                            let d = access(this);
                                            if !d.stories.is_empty() {
                                                d.story_slide_idx = if d.story_slide_idx == 0 {
                                                    d.stories.len() - 1
                                                } else {
                                                    d.story_slide_idx - 1
                                                };
                                                let next = &d.stories[d.story_slide_idx % d.stories.len()];
                                                if !next.is_viewed {
                                                    d.pending_outcome = Some(ModalActionOutcome::ViewStory {
                                                        story_id: next.story_id.clone(),
                                                    });
                                                }
                                            }
                                            cx.notify();
                                        }))
                                        .child(tr_str(lang, "上一条", "Prev")),
                                )
                                .child(
                                    div()
                                        .cursor_pointer()
                                        .px(px(10.0))
                                        .py(px(6.0))
                                        .rounded(px(6.0))
                                        .bg(rgb(pal.input_bg))
                                        .text_size(px(12.0))
                                        .text_color(rgb(pal.text_primary))
                                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _e, _w, cx| {
                                            let d = access(this);
                                            if !d.stories.is_empty() {
                                                d.story_slide_idx = (d.story_slide_idx + 1) % d.stories.len();
                                                let next = &d.stories[d.story_slide_idx];
                                                if !next.is_viewed {
                                                    d.pending_outcome = Some(ModalActionOutcome::ViewStory {
                                                        story_id: next.story_id.clone(),
                                                    });
                                                }
                                            }
                                            cx.notify();
                                        }))
                                        .child(tr_str(lang, "下一条", "Next")),
                                ),
                        )
                        .child(
                            div()
                                .cursor_pointer()
                                .px(px(14.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .bg(rgb(pal.accent))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(pal.active_button_fg))
                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _e, _w, cx| {
                                    let d = access(this);
                                    let text = d.primary_input.trim().to_string();
                                    if !text.is_empty() {
                                        d.pending_outcome = Some(ModalActionOutcome::SendStoryReply {
                                            peer_name: peer_for_send.clone(),
                                            text,
                                        });
                                        d.primary_input.clear();
                                    }
                                    cx.notify();
                                }))
                                .child(tr_str(lang, "发送", "Send").to_string()),
                        ),
                ),
        )
        .into_any_element()
}

pub fn render_create_story<V: 'static>(
    dlg: &ActiveModalDialog,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let media_label = dlg
        .story_media_path
        .as_deref()
        .and_then(|p| std::path::Path::new(p).file_name().and_then(|n| n.to_str()))
        .map(|n| format!("{} ({})", n, dlg.story_media_type))
        .unwrap_or_else(|| {
            tr_str(lang, "未选择媒体（将发布纯文字动态卡片）", "No media selected (text story card)")
                .to_string()
        });

    let privacy_opts: [(&str, &str, &str); 5] = [
        ("everyone", "所有人", "Everyone"),
        ("contacts", "联系人", "Contacts"),
        ("close_friends", "密友", "Close Friends"),
        ("selected_users", "指定联系人", "Selected Users"),
        ("nobody", "仅自己", "Only Me"),
    ];
    let ttl_opts: [u32; 4] = [6, 12, 24, 48];
    let contacts = dlg.contacts_meta.clone();
    let selected_allows = dlg.story_allow_user_ids.clone();
    let show_contact_picker = dlg.story_privacy_mode == "selected_users"
        || dlg.story_privacy_mode == "close_friends";

    modal_card(460.0, pal)
        .child(modal_header(
            IconName::Camera,
            tr_str(lang, "发布新动态", "Create Story"),
            pal,
            on_close,
            cx,
        ))
        .child(modal_error_banner(dlg.validation_error.as_ref(), pal))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .p(px(10.0))
                .rounded(px(8.0))
                .bg(rgb(pal.input_bg))
                .border_1()
                .border_color(rgb(pal.border_fg))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(12.0))
                        .text_color(rgb(pal.text_primary))
                        .child(media_label),
                )
                .child(
                    div()
                        .id("create-story-pick-media-btn")
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .bg(rgb(pal.accent))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _e, _w, cx| {
                            access(this).pending_outcome = Some(ModalActionOutcome::PickStoryMedia);
                            cx.notify();
                        }))
                        .child(tr_str(lang, "选择图片/视频", "Choose Media")),
                )
                .when(dlg.story_media_path.is_some(), |el| {
                    el.child(
                        div()
                            .cursor_pointer()
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(rgb(pal.hover_bg))
                            .text_size(px(11.5))
                            .text_color(rgb(pal.text_secondary))
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _e, _w, cx| {
                                let d = access(this);
                                d.story_media_path = None;
                                d.story_media_type = "photo".to_string();
                                cx.notify();
                            }))
                            .child(tr_str(lang, "清除", "Clear")),
                    )
                }),
        )
        .child(modal_field(
            tr_str(lang, "文字说明", "Caption"),
            &dlg.primary_input,
            tr_str(lang, "写点什么分享此刻...", "Add a caption..."),
            ActiveTextField::Primary,
            dlg.active_field == ActiveTextField::Primary,
            pal,
            access,
            cx,
        ))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(pal.text_secondary))
                        .child(tr_str(lang, "谁可以看", "Who can view this story")),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children(privacy_opts.into_iter().map(|(mode, zh, en)| {
                            let active = dlg.story_privacy_mode == mode;
                            let mode_s = mode.to_string();
                            div()
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(px(999.0))
                                .bg(if active { rgb(pal.accent) } else { rgb(pal.input_bg) })
                                .text_size(px(12.0))
                                .text_color(if active {
                                    rgb(pal.active_button_fg)
                                } else {
                                    rgb(pal.text_primary)
                                })
                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _e, _w, cx| {
                                    access(this).story_privacy_mode = mode_s.clone();
                                    cx.notify();
                                }))
                                .child(tr_str(lang, zh, en))
                        })),
                ),
        )
        .when(show_contact_picker && !contacts.is_empty(), |el| {
            el.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .max_h(px(110.0))
                    .overflow_hidden()
                    .p(px(8.0))
                    .rounded(px(8.0))
                    .bg(rgb(pal.input_bg))
                    .children(contacts.into_iter().take(6).map(|c| {
                        let uid = c.user_id;
                        let checked = selected_allows.contains(&uid);
                        let display = if c.last_name.is_empty() {
                            c.first_name
                        } else {
                            format!("{} {}", c.first_name, c.last_name)
                        };
                        div()
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px(px(6.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .hover(move |s| s.bg(rgb(pal.hover_bg)))
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _e, _w, cx| {
                                let ids = &mut access(this).story_allow_user_ids;
                                if let Some(pos) = ids.iter().position(|&x| x == uid) {
                                    ids.remove(pos);
                                } else {
                                    ids.push(uid);
                                }
                                cx.notify();
                            }))
                            .child(div().text_size(px(12.0)).text_color(rgb(pal.text_primary)).child(display))
                            .child(div().text_size(px(12.0)).text_color(rgb(pal.accent)).child(if checked { "✓" } else { "○" }))
                    })),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(pal.text_secondary))
                        .child(tr_str(lang, "展示时长", "Duration")),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(6.0))
                        .children(ttl_opts.into_iter().map(|h| {
                            let active = dlg.story_ttl_hours == h;
                            div()
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(8.0))
                                .bg(if active { rgb(pal.accent) } else { rgb(pal.input_bg) })
                                .text_size(px(12.0))
                                .text_color(if active {
                                    rgb(pal.active_button_fg)
                                } else {
                                    rgb(pal.text_primary)
                                })
                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _e, _w, cx| {
                                    access(this).story_ttl_hours = h;
                                    cx.notify();
                                }))
                                .child(format!("{}h", h))
                        })),
                ),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(modal_footer_cancel(lang, pal, on_close, cx))
                .child(
                    div()
                        .id("create-story-submit-btn")
                        .cursor_pointer()
                        .px(px(16.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.accent))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _e, _w, cx| {
                            let d = access(this);
                            let caption = d.primary_input.trim().to_string();
                            if d.story_media_path.is_none() && caption.is_empty() {
                                d.validation_error = Some(
                                    tr_str(
                                        &d.language_id,
                                        "请选择图片/视频或输入文字内容",
                                        "Choose media or enter a caption",
                                    )
                                    .to_string(),
                                );
                                cx.notify();
                                return;
                            }
                            d.pending_outcome = Some(ModalActionOutcome::CreateStorySubmitted {
                                media_path: d.story_media_path.clone(),
                                media_type: d.story_media_type.clone(),
                                caption,
                                privacy: d.story_privacy_mode.clone(),
                                ttl_hours: d.story_ttl_hours,
                                allow_user_ids: d.story_allow_user_ids.clone(),
                            });
                            on_close(this);
                            cx.notify();
                        }))
                        .child(tr_str(lang, "发布动态", "Publish Story")),
                ),
        )
        .into_any_element()
}
