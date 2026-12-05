//! Cloud Creations workspace (`MyCreationsView`) and collapsible sidebar-adjacent
//! Quick Creations Drawer (`render_quick_creations_drawer`).

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::creations::{CreationKind, CreationReviewStatus, UserCreationDto};

use crate::i18n::tr_str;
use crate::theme::{tg_icon_rgba, IconName, TdesktopThemePalette};
use crate::views::content_hub::apple_primitives::{
    apple_grouped_card, cover_artwork_box, creation_kind_accent, creation_kind_label,
    empty_state_card_shell, filter_pill, openbot_page_header, openbot_primary_cta_btn,
    openbot_secondary_btn, render_editable_field_box, review_status_badge,
    OPENBOT_MARKETPLACE_CONTENT_MAX_WIDTH,
};
use crate::views::content_hub::publish_review_modal::ReviewerAccessState;
use crate::views::content_hub::{
    ContentHubEvent, ContentHubInputTarget, ContentHubSection, ContentHubWorkspace,
};

/// Width of the collapsible sidebar-adjacent Quick Creations Drawer in logical pixels.
pub const QUICK_DRAWER_WIDTH: f32 = 268.0;

fn render_creation_card(
    item: &UserCreationDto,
    selected: bool,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Stateful<Div> {
    let ob = pal.openbot_palette();
    let cid = item.creation_id.clone();
    let kind = item.kind;
    let status = item.review_status;
    let accent = creation_kind_accent(kind);
    let cid_open = cid.clone();
    let cid_publish = cid.clone();
    let cid_withdraw = cid.clone();
    let cid_unpublish = cid.clone();
    let cid_bot = cid.clone();
    let cid_del = cid.clone();
    let item_for_modal = item.clone();
    let card_id = SharedString::from(format!("creation-card-{cid}"));
    let border_col = if selected {
        ob.border_strong_hairline()
    } else {
        ob.frame_card_border()
    };
    let danger_soft = gpui::Rgba { a: 0.14, ..ob.danger() };
    let warn_soft = gpui::Rgba { a: 0.14, ..ob.warning() };

    div()
        .id(card_id)
        .w_full()
        .rounded(px(14.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(border_col)
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .items_start()
                .gap(px(12.0))
                .child(cover_artwork_box(&item.cover, 56.0, 68.0, 10.0, accent))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .text_size(px(15.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(if item.title.trim().is_empty() {
                                            tr_str(lang, "未命名作品", "Untitled Creation")
                                                .to_string()
                                        } else {
                                            item.title.clone()
                                        }),
                                )
                                .child(review_status_badge(status, lang, pal)),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(px(12.0))
                                .text_color(ob.text_muted())
                                .child(creation_kind_label(kind, lang))
                                .child("·")
                                .child(format!("Rev #{}", item.cloud_revision))
                                .when_some(item.published_version, |el, pv| {
                                    el.child("·").child(format!("Live v{pv}"))
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(ob.text_secondary())
                                .child(if item.summary.trim().is_empty() {
                                    tr_str(
                                        lang,
                                        "暂无简介，点击编辑完善作品信息。",
                                        "No summary yet. Edit metadata before submitting.",
                                    )
                                    .to_string()
                                } else {
                                    item.summary.clone()
                                }),
                        )
                        .when_some(
                            item.rejection_reason
                                .as_deref()
                                .filter(|r| !r.trim().is_empty()),
                            |el, reason| {
                                el.child(
                                    div()
                                        .mt(px(2.0))
                                        .px(px(8.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(danger_soft)
                                        .text_size(px(11.0))
                                        .text_color(ob.danger())
                                        .child(format!(
                                            "{}: {}",
                                            tr_str(lang, "退回原因", "Rejection reason"),
                                            reason
                                        )),
                                )
                            },
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(
                    openbot_secondary_btn(
                        SharedString::from(format!("creation-open-{cid_open}")),
                        tr_str(lang, "预览", "Preview"),
                        pal,
                    )
                    .px(px(10.0))
                    .py(px(5.0))
                    .text_size(px(12.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.selected_creation_id = Some(cid_open.clone());
                            this.selected_catalog_item =
                                this.find_catalog_item(&cid_open).cloned();
                            this.selected_detail_creation =
                                this.find_my_creation(&cid_open).cloned();
                            cx.emit(ContentHubEvent::OpenCreationDetail {
                                section: ContentHubSection::from_creation_kind(kind),
                                creation_id: cid_open.clone(),
                                action: Some("open".to_string()),
                            });
                            cx.notify();
                        }),
                    ),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("creation-publish-{cid_publish}")))
                        .cursor_pointer()
                        .px(px(11.0))
                        .py(px(5.0))
                        .rounded(px(8.0))
                        .bg(ob.surface_light())
                        .hover(|s| s.opacity(0.84))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_on_light())
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.open_publish_modal_for_creation(item_for_modal.clone(), cx);
                            }),
                        )
                        .child(tg_icon_rgba(IconName::HubPublish, 13.0, ob.text_on_light()))
                        .child(tr_str(lang, "推送审核上架", "Submit for Review")),
                )
                .when(status == CreationReviewStatus::PendingReview, |el| {
                    el.child(
                        div()
                            .id(SharedString::from(format!("creation-withdraw-{cid_withdraw}")))
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(8.0))
                            .bg(warn_soft)
                            .text_size(px(12.0))
                            .text_color(ob.warning())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_this, _, _, cx| {
                                    cx.emit(ContentHubEvent::WithdrawCreationReview {
                                        creation_id: cid_withdraw.clone(),
                                    });
                                }),
                            )
                            .child(tr_str(lang, "撤回审核", "Withdraw")),
                    )
                })
                .when(status == CreationReviewStatus::Published, |el| {
                    el.child(
                        openbot_secondary_btn(
                            SharedString::from(format!("creation-unpublish-{cid_unpublish}")),
                            tr_str(lang, "下架", "Unpublish"),
                            pal,
                        )
                        .px(px(10.0))
                        .py(px(5.0))
                        .text_size(px(12.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |_this, _, _, cx| {
                                cx.emit(ContentHubEvent::UnpublishCreation {
                                    creation_id: cid_unpublish.clone(),
                                });
                            }),
                        ),
                    )
                })
                .child(
                    openbot_secondary_btn(
                        SharedString::from(format!("creation-bot-edit-{cid_bot}")),
                        tr_str(lang, "Bot 编辑", "Edit via Bot"),
                        pal,
                    )
                    .px(px(10.0))
                    .py(px(5.0))
                    .text_size(px(12.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_this, _, _, cx| {
                            cx.emit(ContentHubEvent::OpenCreatorBotWithCommand(format!(
                                "/editwork {} title=",
                                cid_bot
                            )));
                        }),
                    ),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("creation-delete-{cid_del}")))
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(8.0))
                        .bg(danger_soft)
                        .text_size(px(12.0))
                        .text_color(ob.danger())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |_this, _, _, cx| {
                                cx.emit(ContentHubEvent::DeleteCreation {
                                    creation_id: cid_del.clone(),
                                });
                            }),
                        )
                        .child(tr_str(lang, "删除", "Delete")),
                ),
        )
}

pub fn render_my_creations_view(
    hub: &mut ContentHubWorkspace,
    _cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let pal = hub.palette;
    div()
        .id("fabushi-my-creations")
        .flex_1()
        .p(px(20.0))
        .child(
            div()
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_primary))
                .child(tr_str(&hub.language_id, "我的创作", "My Creations")),
        )
        .into_any_element()
}

pub fn render_quick_creations_drawer(
    hub: Entity<ContentHubWorkspace>,
    cx: &App,
) -> AnyElement {
    let pal = hub.read(cx).palette;
    div()
        .id("fabushi-quick-creations-drawer")
        .p(px(12.0))
        .bg(rgb(pal.card_bg))
        .into_any_element()
}
