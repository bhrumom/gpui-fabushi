//! Canonical Bot avatar renderer, Comments slide-over drawer, and Bot-bound
//! `+ 发布代码场景` modal for `ScenesWorkspace`.

use fabushi_ui_specs::contracts::avatar::AvatarMood;
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::fabushi_scenes_contracts::CodeSceneRuntimeKind;
use gpui_telegram_proto::moderation_contracts::ContentVisibility;

use crate::components::avatar::{parse_fabushi_hex_color, render_canonical_bot_avatar};
use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette};

use super::render_stage::resolve_stage_image_source;
use super::state::{ImmersiveAuthorInfo, ImmersiveFeedItem, SceneInputField};
use super::workspace::{ScenesWorkspace, ScenesWorkspaceEvent};

pub(super) fn format_scene_count(n: i64) -> String {
    if n >= 10_000 {
        format!("{:.1}w", n as f64 / 10_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// Renders an immersive item's publishing Bot (or human) avatar using the exact canonical
/// `render_canonical_bot_avatar` pipeline for 1:1 visual parity with `ChatSidebar` & `Moments`.
pub(super) fn render_immersive_author_avatar(
    author: &ImmersiveAuthorInfo,
    size_px: f32,
) -> AnyElement {
    if let Some(src) = author
        .avatar_url
        .as_deref()
        .and_then(resolve_stage_image_source)
    {
        return div()
            .w(px(size_px))
            .h(px(size_px))
            .flex_shrink_0()
            .rounded_full()
            .overflow_hidden()
            .bg(rgb(0x161925))
            .child(img(src).size_full().object_fit(ObjectFit::Cover))
            .into_any_element();
    }

    if author.is_bot {
        let seed = if !author.avatar_seed.trim().is_empty() {
            author.avatar_seed.as_str()
        } else if !author.actor_id.trim().is_empty() {
            author.actor_id.as_str()
        } else {
            author.display_name.as_str()
        };
        let color_opt = (!author.avatar_color.trim().is_empty())
            .then_some(author.avatar_color.as_str());
        let bot_div = render_canonical_bot_avatar(
            seed,
            author.avatar_shape.as_deref(),
            color_opt,
            size_px,
            AvatarMood::Idle,
            None,
            true,
        );
        return div()
            .w(px(size_px))
            .h(px(size_px))
            .flex_shrink_0()
            .rounded_full()
            .overflow_hidden()
            .bg(rgb(0x161925))
            .flex()
            .items_center()
            .justify_center()
            .child(bot_div)
            .into_any_element();
    }

    let bg_hex = parse_fabushi_hex_color(&author.avatar_color).unwrap_or(0x6366F1);
    let initial = author
        .display_name
        .chars()
        .next()
        .or_else(|| author.handle.trim_start_matches('@').chars().next())
        .unwrap_or('F')
        .to_string();
    div()
        .w(px(size_px))
        .h(px(size_px))
        .flex_shrink_0()
        .rounded_full()
        .bg(rgb(bg_hex))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px((size_px * 0.38).clamp(11.0, 22.0)))
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(0xFFFFFF))
        .child(initial)
        .into_any_element()
}

pub(super) fn render_comments_drawer(
    ws: &ScenesWorkspace,
    item: &ImmersiveFeedItem,
    cx: &mut Context<ScenesWorkspace>,
) -> AnyElement {
    let lang = &ws.language_id;
    let draft_focused = ws.state.active_input == SceneInputField::CommentDraft;
    let draft_text = ws.state.comment_draft.clone();
    let supports_scene_comments = item.code_scene().is_some();

    let is_game = item.is_playable_game();
    let controls_hint = item.controls_hint().map(str::to_string);
    let keycaps = super::pool::extract_keycap_chips(controls_hint.as_deref(), is_game, lang);
    let drawer_heading = if supports_scene_comments {
        format!(
            "{} ({})",
            tr_str(lang, "评论", "Comments"),
            (item.comments_count as i64).max(ws.state.comments.len() as i64)
        )
    } else {
        tr_str(lang, "操作与作品详情", "Controls & Details").to_string()
    };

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
                                .child(drawer_heading),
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
                    div()
                        .id("scenes-comments-scroll")
                        .flex_1()
                        .min_h(px(0.0))
                        .overflow_y_scroll()
                        .p(px(14.0))
                        .flex()
                        .flex_col()
                        .gap(px(12.0))
                        .when(!supports_scene_comments, |el| {
                            el.child(
                                div()
                                    .p(px(12.0))
                                    .rounded(px(12.0))
                                    .bg(rgba(0xFFFFFF0A))
                                    .border_1()
                                    .border_color(rgba(0xFFFFFF14))
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .text_size(px(18.0))
                                                    .child(item.icon_emoji().to_string()),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .text_size(px(14.0))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(rgb(0xFFFFFF))
                                                    .child(item.title.clone()),
                                            ),
                                    )
                                    .when(!item.description.trim().is_empty(), |card| {
                                        card.child(
                                            div()
                                                .text_size(px(12.0))
                                                .line_height(px(18.5))
                                                .text_color(rgb(0xCBD5E1))
                                                .child(item.description.clone()),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .p(px(12.0))
                                    .rounded(px(12.0))
                                    .bg(rgba(0x38BDF812))
                                    .border_1()
                                    .border_color(rgba(0x38BDF838))
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0x7DD3FC))
                                            .child(tr_str(lang, "🎮 游玩与操作按键", "🎮 Controls & Keybindings")),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .gap(px(6.0))
                                            .children(keycaps.into_iter().map(|cap| {
                                                div()
                                                    .px(px(8.0))
                                                    .py(px(3.0))
                                                    .rounded(px(6.0))
                                                    .bg(rgba(0xFFFFFF14))
                                                    .border_1()
                                                    .border_color(rgba(0xFFFFFF24))
                                                    .text_size(px(11.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(0xF8FAFC))
                                                    .child(cap)
                                            })),
                                    )
                                    .when_some(controls_hint.clone(), |card, hint| {
                                        card.child(
                                            div()
                                                .text_size(px(11.5))
                                                .line_height(px(17.5))
                                                .text_color(rgb(0xE2E8F0))
                                                .child(hint),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .p(px(12.0))
                                    .rounded(px(12.0))
                                    .bg(rgba(0xFFFFFF08))
                                    .border_1()
                                    .border_color(rgba(0xFFFFFF12))
                                    .flex()
                                    .flex_col()
                                    .gap(px(5.0))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xE2E8F0))
                                            .child(tr_str(lang, "⚡ 刷一刷无冲突切屏捷径", "⚡ Conflict-Free Feed Switching")),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .line_height(px(17.0))
                                            .text_color(rgb(0x94A3B8))
                                            .child(tr_str(
                                                lang,
                                                "• 方向键 / WASD / Space 始终直通当前游戏\n• PageUp / PageDown 或 [ / ] 或 ⌘/Ctrl + ↑/↓ 随时秒切上下屏\n• 在右侧操作栏或底部栏滑动滚轮也可在游玩时快速切屏",
                                                "• Arrow keys / WASD / Space go directly to the live game\n• Use PageUp / PageDown, [ / ], or Cmd/Ctrl + ↑/↓ to switch slides anytime\n• Scroll over the right rail or bottom dock to swipe even while playing",
                                            )),
                                    ),
                            )
                        })
                        .when(supports_scene_comments && ws.state.comments_loading, |el| {
                            el.child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(rgb(0x94A3B8))
                                    .child(tr_str(lang, "正在加载评论...", "Loading comments...")),
                            )
                        })
                        .when(
                            supports_scene_comments
                                && !ws.state.comments_loading
                                && ws.state.comments.is_empty(),
                            |el| {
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
                                            "No comments yet. Share your thoughts!",
                                        )),
                                )
                            },
                        )
                        .when(supports_scene_comments, |el| {
                            el.children(ws.state.comments.iter().map(|c| {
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
                            }))
                        }),
                )
                .when(supports_scene_comments, |el| {
                    el.child(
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
                                            this.focus_input(
                                                SceneInputField::CommentDraft,
                                                window,
                                                cx,
                                            );
                                        }),
                                    )
                                    .text_size(px(12.5))
                                    .text_color(if draft_text.is_empty() {
                                        rgb(0x64748B)
                                    } else {
                                        rgb(0xF8FAFC)
                                    })
                                    .child(if draft_text.is_empty() {
                                        tr_str(
                                            lang,
                                            "写评论，按 Enter 发送...",
                                            "Write a comment, press Enter...",
                                        )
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
                    )
                }),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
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
    use super::state::PublishTargetMode;
    use gpui_telegram_proto::miniapp_package_contracts::InteractiveAssetKind;

    let lang = &ws.language_id;
    let draft = &ws.state.publish_draft;
    let active_field = ws.state.active_input;
    let target_mode = draft.target_mode;
    let current_asset_kind = draft.asset_kind;
    let current_kind = draft.runtime_kind;
    let also_publish = draft.also_publish_to_market;
    let identities = ws.state.available_publish_identities.clone();
    let selected_actor_id = draft.selected_actor_id.clone();
    let connected_sites = ws.state.connected_federated_sites.clone();
    let is_external_site = target_mode == PublishTargetMode::ExternalSiteBot;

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
                .w(px(640.0))
                .max_h(px(700.0))
                .rounded(px(18.0))
                .bg(rgb(0x121420))
                .border_1()
                .border_color(rgba(0xFFFFFF20))
                .flex()
                .flex_col()
                .overflow_hidden()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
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
                                            "发布作品 / 接入去中心化外部网站",
                                            "Publish Asset / Connect Decentralized Site",
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .when(
                                    target_mode != PublishTargetMode::OnlineWebGame
                                        && !is_external_site,
                                    |el| {
                                        el.child(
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
                                                    this.state
                                                        .publish_draft
                                                        .load_starter_template();
                                                    cx.notify();
                                                }))
                                                .child(tr_str(
                                                    lang,
                                                    "填入 3D 模板",
                                                    "Load 3D Starter",
                                                )),
                                        )
                                    },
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
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xCBD5E1))
                                        .child(tr_str(lang, "发布 / 接入形态", "Publish / Connect Format")),
                                )
                                .child(div().flex().flex_wrap().gap(px(8.0)).children(
                                    PublishTargetMode::ALL.into_iter().map(|mode| {
                                        let selected = target_mode == mode;
                                        let lbl = match mode {
                                            PublishTargetMode::InteractivePlugin => tr_str(
                                                lang,
                                                "标准插件包 (.fapp)",
                                                "Plugin Package (.fapp)",
                                            ),
                                            PublishTargetMode::OnlineWebGame => tr_str(
                                                lang,
                                                "在线 Web 游戏 (HTTPS)",
                                                "Online Web Game (HTTPS)",
                                            ),
                                            PublishTargetMode::ExternalSiteBot => tr_str(
                                                lang,
                                                "外部网站 / Bot 接入 (开放协议)",
                                                "Connect Site-as-a-Bot (Open Feed)",
                                            ),
                                            PublishTargetMode::CodeScene => tr_str(
                                                lang,
                                                "轻量代码场景",
                                                "Live Code Scene",
                                            ),
                                        };
                                        div()
                                            .id(SharedString::from(format!(
                                                "scenes-pub-mode-{}",
                                                mode.as_str()
                                            )))
                                            .px(px(11.0))
                                            .py(px(6.0))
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
                                                this.state.publish_draft.target_mode = mode;
                                                this.state.publish_draft.error_message = None;
                                                cx.notify();
                                            }))
                                            .child(lbl)
                                    }),
                                )),
                        )
                        .when(is_external_site, |el| {
                            el.child(
                                div()
                                    .p(px(12.0))
                                    .rounded(px(12.0))
                                    .bg(rgba(0x0EA5E918))
                                    .border_1()
                                    .border_color(rgba(0x38BDF840))
                                    .text_size(px(12.0))
                                    .text_color(rgb(0xE0F2FE))
                                    .child(tr_str(
                                        lang,
                                        "一个网站 = 一个机器人 Bot + Skills + 全生态内容源。输入任意域名或 API 链接（自动兼容 /.well-known/fabushi.json、AI Knowledge/OpenAPI、Shopify/WooCommerce 独立站、UCP、RSS/Atom 与在线小游戏），一键入驻「刷一刷」。",
                                        "1 Website = 1 Fabushi Bot + Skills + Open Ecosystem Feed. Enter any domain or API URL (supports /.well-known/fabushi.json, AI Knowledge/OpenAPI, Shopify/WooCommerce, UCP, RSS/Atom & Web Games) to onboard directly into Swipe.",
                                    )),
                            )
                            .child(render_publish_field(
                                "scenes-pub-site-url",
                                tr_str(
                                    lang,
                                    "外部网站域名或开放接口 URL *",
                                    "External Website Domain or Open Feed URL *",
                                ),
                                "https://sarvakosa.com",
                                &draft.site_url,
                                SceneInputField::PublishSiteUrl,
                                active_field,
                                false,
                                cx,
                            ))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .id("scenes-fed-quick-sarvakosa")
                                            .px(px(11.0))
                                            .py(px(6.0))
                                            .rounded(px(999.0))
                                            .bg(rgba(0x10B98126))
                                            .hover(|s| s.bg(rgba(0x10B9813C)))
                                            .border_1()
                                            .border_color(rgba(0x34D39966))
                                            .cursor_pointer()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(0xA7F3D0))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.state.publish_draft.site_url =
                                                    "https://sarvakosa.com".to_string();
                                                this.state.publish_draft.error_message = None;
                                                cx.notify();
                                            }))
                                            .child(tr_str(
                                                lang,
                                                "🪷 一键填入示范源：sarvakosa.com（梵音宝典 Bot + Skills + 藏经流）",
                                                "🪷 Quick-Fill Flagship Demo: sarvakosa.com (Bot + Skills + Canon Feed)",
                                            )),
                                    ),
                            )
                            .when(!connected_sites.is_empty(), |box_el| {
                                box_el.child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(8.0))
                                        .pt(px(4.0))
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(0xCBD5E1))
                                                .child(tr_str(
                                                    lang,
                                                    "已接入的外部站点 Bot",
                                                    "Connected External Site Bots",
                                                )),
                                        )
                                        .children(connected_sites.iter().enumerate().map(
                                            |(idx, site)| {
                                                let dom_sync = site.domain.clone();
                                                let dom_del = site.domain.clone();
                                                let skills_preview = if site.skill_slugs.is_empty()
                                                {
                                                    tr_str(lang, "无只读 API Skill", "No API Skills")
                                                        .to_string()
                                                } else {
                                                    site.skill_slugs
                                                        .iter()
                                                        .take(3)
                                                        .cloned()
                                                        .collect::<Vec<_>>()
                                                        .join(", ")
                                                };
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "scenes-fed-site-row-{idx}"
                                                    )))
                                                    .p(px(10.0))
                                                    .rounded(px(10.0))
                                                    .bg(rgba(0xFFFFFF0A))
                                                    .border_1()
                                                    .border_color(rgba(0xFFFFFF16))
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap(px(10.0))
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .flex_col()
                                                            .gap(px(3.0))
                                                            .child(
                                                                div()
                                                                    .text_size(px(12.5))
                                                                    .font_weight(FontWeight::SEMIBOLD)
                                                                    .text_color(rgb(0xF8FAFC))
                                                                    .child(format!(
                                                                        "{}  ({})",
                                                                        site.bot_name, site.handle
                                                                    )),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_size(px(11.0))
                                                                    .text_color(rgb(0x94A3B8))
                                                                    .child(format!(
                                                                        "Skills: {} [{}] · Apps: {} · Feed: {}",
                                                                        site.skills_count,
                                                                        skills_preview,
                                                                        site.apps_count,
                                                                        site.items_count
                                                                    )),
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(6.0))
                                                            .child(
                                                                div()
                                                                    .id(SharedString::from(format!(
                                                                        "scenes-fed-sync-{idx}"
                                                                    )))
                                                                    .px(px(8.0))
                                                                    .py(px(4.0))
                                                                    .rounded(px(6.0))
                                                                    .bg(rgba(0x38BDF824))
                                                                    .hover(|s| {
                                                                        s.bg(rgba(0x38BDF83A))
                                                                    })
                                                                    .cursor_pointer()
                                                                    .text_size(px(11.0))
                                                                    .text_color(rgb(0x7DD3FC))
                                                                    .on_click(cx.listener(
                                                                        move |_, _, _, cx| {
                                                                            cx.emit(ScenesWorkspaceEvent::SyncExternalSite {
                                                                                domain: dom_sync.clone(),
                                                                            });
                                                                        },
                                                                    ))
                                                                    .child(tr_str(
                                                                        lang, "同步", "Sync",
                                                                    )),
                                                            )
                                                            .child(
                                                                div()
                                                                    .id(SharedString::from(format!(
                                                                        "scenes-fed-del-{idx}"
                                                                    )))
                                                                    .px(px(8.0))
                                                                    .py(px(4.0))
                                                                    .rounded(px(6.0))
                                                                    .bg(rgba(0xEF444424))
                                                                    .hover(|s| {
                                                                        s.bg(rgba(0xEF44443C))
                                                                    })
                                                                    .cursor_pointer()
                                                                    .text_size(px(11.0))
                                                                    .text_color(rgb(0xFCA5A5))
                                                                    .on_click(cx.listener(
                                                                        move |_, _, _, cx| {
                                                                            cx.emit(ScenesWorkspaceEvent::RemoveExternalSite {
                                                                                domain: dom_del.clone(),
                                                                            });
                                                                        },
                                                                    ))
                                                                    .child(tr_str(
                                                                        lang, "移除", "Remove",
                                                                    )),
                                                            ),
                                                    )
                                            },
                                        )),
                                )
                            })
                        })
                        .when(!is_external_site && !identities.is_empty(), |el| {
                            el.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xCBD5E1))
                                            .child(tr_str(
                                                lang,
                                                "发布身份（绑定 Bot）",
                                                "Publish As (Bound Bot / Identity)",
                                            )),
                                    )
                                    .child(div().flex().flex_wrap().gap(px(8.0)).children(
                                        identities.into_iter().enumerate().map(|(idx, ident)| {
                                            let is_selected = selected_actor_id
                                                .as_deref()
                                                .is_some_and(|s| s == ident.actor_id);
                                            let ident_for_click = ident.clone();
                                            div()
                                                .id(SharedString::from(format!(
                                                    "scenes-pub-ident-{idx}"
                                                )))
                                                .px(px(10.0))
                                                .py(px(5.0))
                                                .rounded(px(999.0))
                                                .cursor_pointer()
                                                .bg(if is_selected {
                                                    rgba(0xFE2C5530)
                                                } else {
                                                    rgba(0xFFFFFF0D)
                                                })
                                                .border_1()
                                                .border_color(if is_selected {
                                                    rgb(0xFE2C55)
                                                } else {
                                                    rgba(0xFFFFFF18)
                                                })
                                                .flex()
                                                .items_center()
                                                .gap(px(6.0))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.state
                                                        .publish_draft
                                                        .select_identity(&ident_for_click);
                                                    cx.notify();
                                                }))
                                                .child(render_immersive_author_avatar(&ident, 20.0))
                                                .child(
                                                    div()
                                                        .text_size(px(11.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgb(0xF8FAFC))
                                                        .child(ident.display_name.clone()),
                                                )
                                                .when(ident.is_bot, |b| {
                                                    b.child(
                                                        div()
                                                            .text_size(px(9.5))
                                                            .font_weight(FontWeight::BOLD)
                                                            .text_color(rgb(0x7DD3FC))
                                                            .child("BOT"),
                                                    )
                                                })
                                        }),
                                    )),
                            )
                        })
                        .when(!is_external_site, |el| {
                            el.child(render_publish_field(
                                "scenes-pub-title",
                                tr_str(lang, "作品标题 *", "Title *"),
                                tr_str(lang, "例如：星云波纹场 · 实时 3D 交互", "e.g. Nebula Wave Field"),
                                &draft.title,
                                SceneInputField::PublishTitle,
                                active_field,
                                false,
                                cx,
                            ))
                            .child(render_publish_field(
                                "scenes-pub-subtitle",
                                tr_str(lang, "副标题 / 一句话亮点", "Subtitle / Hook"),
                                tr_str(
                                    lang,
                                    "例如：Three.js r180 实时交互世界",
                                    "e.g. Interactive Three.js r180 world",
                                ),
                                &draft.subtitle,
                                SceneInputField::PublishSubtitle,
                                active_field,
                                false,
                                cx,
                            ))
                        })
                        .when(target_mode == PublishTargetMode::InteractivePlugin, |el| {
                            el.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xCBD5E1))
                                            .child(tr_str(lang, "互动资产类型", "Interactive Asset Kind")),
                                    )
                                    .child(div().flex().flex_wrap().gap(px(8.0)).children(
                                        [
                                            (InteractiveAssetKind::Scene3d, "3D 场景", "3D Scene"),
                                            (InteractiveAssetKind::Game3d, "3D 游戏", "3D Game"),
                                            (InteractiveAssetKind::Game2d, "2D 游戏", "2D Game"),
                                            (InteractiveAssetKind::Animation2d, "2D 动画", "2D Animation"),
                                            (InteractiveAssetKind::UiPlugin, "UI 插件", "UI Plugin"),
                                        ]
                                        .into_iter()
                                        .map(|(kind, zh, en)| {
                                            let selected = current_asset_kind == kind;
                                            div()
                                                .id(SharedString::from(format!(
                                                    "scenes-pub-asset-kind-{}",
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
                                                    this.state.publish_draft.asset_kind = kind;
                                                    cx.notify();
                                                }))
                                                .child(tr_str(lang, zh, en))
                                        }),
                                    )),
                            )
                        })
                        .when(target_mode == PublishTargetMode::CodeScene, |el| {
                            el.child(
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
                        })
                        .when(target_mode == PublishTargetMode::OnlineWebGame, |el| {
                            el.child(render_publish_field(
                                "scenes-pub-launch-url",
                                tr_str(
                                    lang,
                                    "在线 Web 游戏 HTTPS 地址 *",
                                    "Online Web Game HTTPS URL *",
                                ),
                                "https://example.com/play",
                                &draft.launch_url,
                                SceneInputField::PublishLaunchUrl,
                                active_field,
                                false,
                                cx,
                            ))
                        })
                        .when(
                            target_mode != PublishTargetMode::OnlineWebGame && !is_external_site,
                            |el| {
                                el.child(render_publish_field(
                                    "scenes-pub-html",
                                    tr_str(
                                        lang,
                                        "单文件 HTML / Three.js 源码 *（支持 Cmd/Ctrl+V 粘贴，内置离线 three@0.180.0 与 addons）",
                                        "Single-file HTML / Three.js Bundle * (Paste via Cmd/Ctrl+V; offline three@0.180.0 + addons built-in)",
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
                            },
                        )
                        .when(!is_external_site, |el| {
                            el.child(render_publish_field(
                                "scenes-pub-desc",
                                tr_str(lang, "作品简介", "Description"),
                                tr_str(
                                    lang,
                                    "介绍视觉亮点、游览轨迹或玩法操作...",
                                    "Describe visuals, camera tour, or controls...",
                                ),
                                &draft.description,
                                SceneInputField::PublishDescription,
                                active_field,
                                false,
                                cx,
                            ))
                            .child(render_publish_field(
                                "scenes-pub-tags",
                                tr_str(lang, "标签（逗号分隔）", "Tags (comma-separated)"),
                                "ThreeJS, WebGL2, 3D",
                                &draft.tags_csv,
                                SceneInputField::PublishTags,
                                active_field,
                                false,
                                cx,
                            ))
                        })
                        .when(target_mode == PublishTargetMode::CodeScene, |el| {
                            el.child(render_publish_field(
                                "scenes-pub-video",
                                tr_str(
                                    lang,
                                    "配套视频直链（可选，公开 HTTPS MP4）",
                                    "Companion Video URL (optional HTTPS MP4)",
                                ),
                                "https://.../showcase.mp4",
                                &draft.video_url,
                                SceneInputField::PublishVideoUrl,
                                active_field,
                                false,
                                cx,
                            ))
                        })
                        .when(!is_external_site, |el| {
                            el.child(render_publish_field(
                                "scenes-pub-repo",
                                tr_str(lang, "来源 / 开源仓库链接（可选）", "Source Repository URL (optional)"),
                                "https://github.com/...",
                                &draft.source_repo_url,
                                SceneInputField::PublishRepoUrl,
                                active_field,
                                false,
                                cx,
                            ))
                        })
                        .when(
                            target_mode != PublishTargetMode::CodeScene && !is_external_site,
                            |el| {
                                el.child(
                                    div()
                                        .id("scenes-pub-market-toggle")
                                        .cursor_pointer()
                                        .px(px(12.0))
                                        .py(px(8.0))
                                        .rounded(px(10.0))
                                        .bg(if also_publish {
                                            rgba(0x10B98122)
                                        } else {
                                            rgba(0xFFFFFF0D)
                                        })
                                        .border_1()
                                        .border_color(if also_publish {
                                            rgba(0x10B98166)
                                        } else {
                                            rgba(0xFFFFFF18)
                                        })
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.state.publish_draft.also_publish_to_market =
                                                !this.state.publish_draft.also_publish_to_market;
                                            cx.notify();
                                        }))
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .text_color(rgb(0xE2E8F0))
                                                .child(tr_str(
                                                    lang,
                                                    "安装到本机并同步上传到插件市场",
                                                    "Install locally & publish to Plugin Market",
                                                )),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(if also_publish {
                                                    rgb(0x6EE7B7)
                                                } else {
                                                    rgb(0x94A3B8)
                                                })
                                                .child(if also_publish {
                                                    tr_str(lang, "已开启 ✓", "Enabled ✓")
                                                } else {
                                                    tr_str(lang, "仅本机", "Local Only")
                                                }),
                                        ),
                                )
                            },
                        )
                        .when(target_mode == PublishTargetMode::CodeScene, |el| {
                            let vis = draft.visibility;
                            el.child(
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
                                                            ContentVisibility::Public;
                                                        cx.notify();
                                                    }))
                                                    .child(tr_str(
                                                        lang,
                                                        "公开（官方 AI 审核通过即发布）",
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
                                                            ContentVisibility::Private;
                                                        cx.notify();
                                                    }))
                                                    .child(tr_str(
                                                        lang,
                                                        "仅自己可见（免审核）",
                                                        "Private · Only Me (No Review)",
                                                    )),
                                            ),
                                    ),
                            )
                        }),
                )
                .child(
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
                                    if is_external_site {
                                        tr_str(lang, "正在探测并接入...", "Discovering & Connecting...")
                                    } else {
                                        tr_str(lang, "正在发布...", "Publishing...")
                                    }
                                } else {
                                    match target_mode {
                                        PublishTargetMode::InteractivePlugin => {
                                            tr_str(lang, "打包并发布", "Package & Publish")
                                        }
                                        PublishTargetMode::OnlineWebGame => {
                                            tr_str(lang, "添加并体验", "Add & Play")
                                        }
                                        PublishTargetMode::ExternalSiteBot => {
                                            tr_str(
                                                lang,
                                                "一键探测并接入网站 Bot",
                                                "Discover & Connect Site Bot",
                                            )
                                        }
                                        PublishTargetMode::CodeScene => {
                                            if draft.visibility.is_private() {
                                                tr_str(lang, "私密保存（免审核）", "Save Privately")
                                            } else {
                                                tr_str(lang, "立即发布", "Publish Scene")
                                            }
                                        }
                                    }
                                }),
                        ),
                ),
        )
        .into_any_element()
}
