//! Themed Tabbed Emoji, Stickers & GIFs Selector Popup (`selector_ui`).

use gpui::*;
use gpui::prelude::FluentBuilder;

use crate::i18n::tr_key_or;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use crate::views::stage::rich_meta::resolve_image_source;
use super::emoji_list_widget::{EmojiListWidget, EmojiSection};
use super::gifs_list_widget::GifsListWidget;
use super::stickers_list_widget::StickersListWidget;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingStickerSend {
    pub file_id: String,
    pub emoji: String,
    pub set_name: Option<String>,
    pub width: u32,
    pub height: u32,
    pub is_animated: bool,
    pub is_video: bool,
    pub mime_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingGifSend {
    pub document_id: u64,
    pub file_id: String,
    pub title: Option<String>,
    pub width: u32,
    pub height: u32,
    pub duration_secs: u32,
    pub mime_type: String,
}

#[derive(Debug, Clone)]
pub enum SelectorUiAction {
    SwitchTab(u8),
    SelectEmojiSection(EmojiSection),
    PickEmoji(String),
    PickSticker(String),
    PickStickerTyped(PendingStickerSend),
    PickDice(String),
    PickGif(u64, String),
    PickGifTyped(PendingGifSend),
    SelectStickerSet(u64),
    ToggleInstallStickerSet { set_id: String, installed: bool },
    PromptCreateStickerSet,
    PromptUploadGif,
    FocusSearch,
    ClearSearch,
}

const BUILTIN_EMOJIS: &[(EmojiSection, &str, &str)] = &[
    (EmojiSection::Recent, "👍", "thumbsup ok"), (EmojiSection::Recent, "❤️", "heart love"),
    (EmojiSection::Recent, "🔥", "fire hot"), (EmojiSection::Recent, "😂", "joy laugh"),
    (EmojiSection::Recent, "🎉", "party tada"), (EmojiSection::Recent, "🙏", "pray thanks"),
    (EmojiSection::Recent, "😍", "heart_eyes love"), (EmojiSection::Recent, "😭", "sob cry"),
    (EmojiSection::People, "😀", "grin smile"), (EmojiSection::People, "😃", "smiley happy"),
    (EmojiSection::People, "😄", "smile"), (EmojiSection::People, "😁", "grinning"),
    (EmojiSection::People, "😅", "sweat_smile"), (EmojiSection::People, "🤣", "rofl"),
    (EmojiSection::People, "😊", "blush"), (EmojiSection::People, "😉", "wink"),
    (EmojiSection::People, "😎", "sunglasses cool"), (EmojiSection::People, "🤔", "thinking"),
    (EmojiSection::People, "🥳", "partying"), (EmojiSection::People, "🤩", "star_struck"),
    (EmojiSection::People, "🥹", "pleading"), (EmojiSection::People, "👏", "clap"),
    (EmojiSection::People, "🤝", "handshake"), (EmojiSection::People, "👌", "ok_hand"),
    (EmojiSection::Nature, "🌟", "star"), (EmojiSection::Nature, "🌈", "rainbow"),
    (EmojiSection::Nature, "🌸", "blossom"), (EmojiSection::Nature, "🌙", "moon"),
    (EmojiSection::Food, "☕", "coffee"), (EmojiSection::Food, "🍕", "pizza"),
    (EmojiSection::Food, "🍔", "burger"), (EmojiSection::Food, "🍰", "cake"),
    (EmojiSection::Activity, "⚽", "soccer"), (EmojiSection::Activity, "🏀", "basketball"),
    (EmojiSection::Activity, "🎯", "dart"), (EmojiSection::Activity, "🎮", "game"),
    (EmojiSection::Travel, "✈️", "plane"), (EmojiSection::Travel, "🚀", "rocket"),
    (EmojiSection::Objects, "💻", "laptop"), (EmojiSection::Objects, "📱", "phone"),
    (EmojiSection::Objects, "📎", "paperclip"), (EmojiSection::Objects, "🔒", "lock"),
    (EmojiSection::Symbols, "✅", "check"), (EmojiSection::Symbols, "💯", "100"),
    (EmojiSection::Symbols, "✨", "sparkles"), (EmojiSection::Symbols, "⚡", "zap"),
];

pub fn render_tabbed_selector_popup<V: 'static>(
    active_tab: u8,
    search_query: &str,
    search_focused: bool,
    emoji_list: &EmojiListWidget,
    stickers_list: &StickersListWidget,
    gifs_list: &GifsListWidget,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, SelectorUiAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let a_focus = on_action.clone();
    let a_clr = on_action.clone();
    let a_t0 = on_action.clone();
    let a_t1 = on_action.clone();
    let a_t2 = on_action.clone();

    let body = match active_tab {
        0 => render_emoji_body(search_query, emoji_list, palette, cx, on_action),
        1 => render_stickers_body(search_query, stickers_list, palette, lang_id, cx, on_action),
        _ => render_gifs_body(search_query, gifs_list, palette, lang_id, cx, on_action),
    };

    let is_apple = palette.is_apple_style();
    let sep_col: Rgba = if is_apple {
        palette.separator_rgba()
    } else {
        rgb(palette.border_fg).into()
    };

    let mut popup = div()
        .id("tabbed-selector-popup")
        .w(px(346.0))
        .h(px(332.0))
        .mb(px(8.0))
        .rounded(px(if is_apple { 14.0 } else { 12.0 }))
        .bg(if is_apple {
            TdesktopThemePalette::rgba_with_alpha(palette.modal_bg, 0.96)
        } else {
            rgb(palette.modal_bg).into()
        })
        .border_1()
        .border_color(sep_col)
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(
            div()
                .px(px(10.0))
                .py(px(8.0))
                .border_b_1()
                .border_color(sep_col)
                .child(
                    div()
                        .id("sel-search-box")
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(if is_apple { 14.0 } else { 8.0 }))
                        .bg(rgb(palette.input_bg))
                        .border_1()
                        .border_color(if search_focused {
                            TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.72)
                        } else {
                            sep_col
                        })
                        .cursor_text()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            crate::components::ui::notify_caret_activity();
                            a_focus(this, SelectorUiAction::FocusSearch, cx);
                        }))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(tg_icon(
                                    IconName::Search,
                                    14.0,
                                    if search_focused { palette.accent } else { palette.icon_fg },
                                ))
                                .child(crate::components::ui::render_unified_single_line_input(
                                    search_query,
                                    None,
                                    tr_key_or(lang_id, "lng_dlg_filter", "Search..."),
                                    search_focused,
                                    false,
                                    false,
                                    12.5,
                                    crate::components::ui::ImeAnchorKey::Generic,
                                    palette,
                                )),
                        )
                        .when(!search_query.is_empty(), |el| {
                            el.child(
                                div()
                                    .id("sel-search-clear")
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| a_clr(this, SelectorUiAction::ClearSearch, cx)))
                                    .child(tg_icon(IconName::Close, 12.0, palette.icon_fg)),
                            )
                        }),
                ),
        )
        .child(div().id("sel-scroll-body").flex_1().overflow_y_scroll().child(body))
        .child(
            div()
                .h(px(40.0))
                .px(px(10.0))
                .border_t_1()
                .border_color(sep_col)
                .bg(rgb(palette.topbar_bg))
                .flex()
                .items_center()
                .justify_around()
                .child(tab_btn("sel-tab-emoji", IconName::SmileEmoji, "Emoji", active_tab == 0, palette, cx, move |this, cx| a_t0(this, SelectorUiAction::SwitchTab(0), cx)))
                .child(tab_btn("sel-tab-stickers", IconName::Sticker, "Stickers", active_tab == 1, palette, cx, move |this, cx| a_t1(this, SelectorUiAction::SwitchTab(1), cx)))
                .child(tab_btn("sel-tab-gifs", IconName::Gif, "GIFs", active_tab == 2, palette, cx, move |this, cx| a_t2(this, SelectorUiAction::SwitchTab(2), cx))),
        );
    popup = if is_apple {
        popup.shadow(palette.popover_shadows())
    } else {
        popup.shadow_lg()
    };
    popup.into_any_element()
}

fn tab_btn<V: 'static>(
    id: &'static str, icon: IconName, label: &'static str, active: bool, palette: &TdesktopThemePalette,
    cx: &mut Context<V>, on_click: impl Fn(&mut V, &mut Context<V>) + 'static,
) -> AnyElement {
    let fg = if active { palette.accent } else { palette.icon_fg };
    let hbg = palette.menu_hover_bg;
    div()
        .id(id)
        .px(px(12.0))
        .py(px(5.0))
        .rounded(px(8.0))
        .cursor_pointer()
        .hover(move |s| s.bg(rgb(hbg)))
        .on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)))
        .flex()
        .items_center()
        .gap(px(5.0))
        .child(tg_icon(icon, 15.0, fg))
        .child(div().text_size(px(12.0)).font_weight(if active { FontWeight::BOLD } else { FontWeight::NORMAL }).text_color(rgb(fg)).child(label))
        .into_any_element()
}

fn render_emoji_body<V: 'static>(
    query: &str, emoji_list: &EmojiListWidget, palette: &TdesktopThemePalette,
    cx: &mut Context<V>, on_action: impl Fn(&mut V, SelectorUiAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let q = query.trim().to_lowercase();
    let mut grid = Vec::new();
    for (idx, &(sec, glyph, kw)) in BUILTIN_EMOJIS.iter().enumerate() {
        let matches = if q.is_empty() { sec == emoji_list.active_section || emoji_list.active_section == EmojiSection::Recent && idx < 16 } else { kw.contains(&q) || glyph.contains(&q) };
        if matches {
            let em = glyph.to_string();
            let a = on_action.clone();
            grid.push(
                div().id(SharedString::from(format!("em-btn-{}", idx))).w(px(36.0)).h(px(36.0)).rounded(px(8.0)).cursor_pointer()
                    .hover(|s| s.bg(rgb(palette.menu_hover_bg))).flex().items_center().justify_center().text_size(px(20.0))
                    .on_click(cx.listener(move |this, _, _, cx| a(this, SelectorUiAction::PickEmoji(em.clone()), cx)))
                    .child(glyph).into_any_element(),
            );
        }
    }
    let cats = [
        (EmojiSection::Recent, "🕒"), (EmojiSection::People, "😀"), (EmojiSection::Nature, "🌿"),
        (EmojiSection::Food, "🍕"), (EmojiSection::Activity, "⚽"), (EmojiSection::Travel, "✈️"),
        (EmojiSection::Objects, "💡"), (EmojiSection::Symbols, "✅"),
    ];
    let mut cat_bar = div().flex().items_center().justify_between().px(px(8.0)).py(px(4.0)).border_b_1().border_color(rgb(palette.border_fg));
    for (ci, &(sec, icon)) in cats.iter().enumerate() {
        let active = emoji_list.active_section == sec;
        let a = on_action.clone();
        cat_bar = cat_bar.child(
            div().id(SharedString::from(format!("em-cat-{}", ci))).px(px(6.0)).py(px(3.0)).rounded(px(6.0)).cursor_pointer()
                .when(active, |el| el.bg(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.18)))
                .on_click(cx.listener(move |this, _, _, cx| a(this, SelectorUiAction::SelectEmojiSection(sec), cx)))
                .text_size(px(14.0)).child(icon),
        );
    }
    div().flex().flex_col().child(cat_bar).child(div().p(px(8.0)).flex().flex_wrap().gap(px(3.0)).children(grid)).into_any_element()
}

fn render_stickers_body<V: 'static>(
    query: &str, stickers_list: &StickersListWidget, palette: &TdesktopThemePalette, lang_id: &str,
    cx: &mut Context<V>, on_action: impl Fn(&mut V, SelectorUiAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let q = query.trim().to_lowercase();
    let dice_bar = ["🎲", "🎯", "🏀", "⚽", "🎳", "🎰"];
    let mut dice_row = div().flex().items_center().gap(px(6.0)).px(px(10.0)).py(px(6.0)).border_b_1().border_color(rgb(palette.border_fg));
    for (i, &d) in dice_bar.iter().enumerate() {
        let ds = d.to_string();
        let a = on_action.clone();
        dice_row = dice_row.child(
            div().id(SharedString::from(format!("stk-dice-{}", i))).w(px(38.0)).h(px(36.0)).rounded(px(8.0))
                .bg(rgb(palette.input_bg)).cursor_pointer().hover(|s| s.bg(rgb(palette.menu_hover_bg)))
                .flex().items_center().justify_center().text_size(px(20.0))
                .on_click(cx.listener(move |this, _, _, cx| a(this, SelectorUiAction::PickDice(ds.clone()), cx)))
                .child(d),
        );
    }
    let is_zh = lang_id.starts_with("zh");
    let mut body = div().flex().flex_col().child(dice_row);

    if !stickers_list.sets.is_empty() {
        for set in &stickers_list.sets {
            let matching: Vec<_> = set
                .stickers
                .iter()
                .filter(|st| {
                    q.is_empty()
                        || st.alt_emoticon.to_lowercase().contains(&q)
                        || set.title.to_lowercase().contains(&q)
                        || set.short_name.to_lowercase().contains(&q)
                })
                .collect();
            if matching.is_empty() && !q.is_empty() {
                continue;
            }
            let server_id = stickers_list
                .server_set_ids
                .get(&set.id)
                .cloned()
                .unwrap_or_else(|| set.short_name.clone());
            let next_installed = !set.installed;
            let act_inst = on_action.clone();
            let mut pack_grid = div().px(px(10.0)).pb(px(8.0)).flex().flex_wrap().gap(px(6.0));
            for (idx, st) in matching.iter().enumerate() {
                let meta = stickers_list.item_meta.get(&st.id);
                let file_id = meta
                    .map(|m| m.file_id.clone())
                    .or_else(|| st.thumbnail_url.clone())
                    .unwrap_or_else(|| format!("sticker_{}_{}", set.id, st.id));
                let payload = PendingStickerSend {
                    file_id: file_id.clone(),
                    emoji: st.alt_emoticon.clone(),
                    set_name: Some(set.short_name.clone()),
                    width: meta.map(|m| m.width).unwrap_or(192),
                    height: meta.map(|m| m.height).unwrap_or(192),
                    is_animated: st.is_lottie,
                    is_video: st.is_webm,
                    mime_type: meta
                        .map(|m| m.mime_type.clone())
                        .unwrap_or_else(|| "image/webp".to_string()),
                };
                let img_src = st
                    .thumbnail_url
                    .as_deref()
                    .and_then(|u| resolve_image_source(u, None));
                let a = on_action.clone();
                pack_grid = pack_grid.child(
                    div()
                        .id(SharedString::from(format!("stk-it-{}-{}", set.id, idx)))
                        .w(px(64.0))
                        .h(px(64.0))
                        .rounded(px(8.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(palette.menu_hover_bg)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .overflow_hidden()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            a(this, SelectorUiAction::PickStickerTyped(payload.clone()), cx);
                        }))
                        .when_some(img_src.clone(), |el, s| {
                            el.child(img(s).size_full().object_fit(ObjectFit::Contain))
                        })
                        .when(img_src.is_none(), |el| {
                            el.text_size(px(30.0)).child(st.alt_emoticon.clone())
                        }),
                );
            }
            body = body
                .child(
                    div()
                        .px(px(10.0))
                        .pt(px(8.0))
                        .pb(px(4.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(palette.text_secondary))
                                .child(set.title.clone()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("stk-inst-{}", set.id)))
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(if set.installed {
                                    TdesktopThemePalette::rgba_with_alpha(palette.border_fg, 0.35)
                                } else {
                                    TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.16)
                                })
                                .cursor_pointer()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(if set.installed {
                                    palette.text_secondary
                                } else {
                                    palette.accent
                                }))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    act_inst(
                                        this,
                                        SelectorUiAction::ToggleInstallStickerSet {
                                            set_id: server_id.clone(),
                                            installed: next_installed,
                                        },
                                        cx,
                                    );
                                }))
                                .child(if set.installed {
                                    if is_zh { "已安装" } else { "Remove" }
                                } else if is_zh {
                                    "安装"
                                } else {
                                    "Add"
                                }),
                        ),
                )
                .child(pack_grid);
        }
    } else {
        let items = stickers_list.prepare_stickers(false);
        let mut grid = Vec::new();
        for (idx, st) in items.iter().enumerate() {
            if !q.is_empty() && !st.alt_emoticon.to_lowercase().contains(&q) {
                continue;
            }
            let payload = PendingStickerSend {
                file_id: st
                    .thumbnail_url
                    .clone()
                    .unwrap_or_else(|| format!("sticker_local_{}", st.id)),
                emoji: st.alt_emoticon.clone(),
                set_name: None,
                width: 192,
                height: 192,
                is_animated: st.is_lottie,
                is_video: st.is_webm,
                mime_type: "image/webp".to_string(),
            };
            let img_src = st
                .thumbnail_url
                .as_deref()
                .and_then(|u| resolve_image_source(u, None));
            let a = on_action.clone();
            grid.push(
                div()
                    .id(SharedString::from(format!("stk-it-{}", idx)))
                    .w(px(64.0))
                    .h(px(64.0))
                    .rounded(px(8.0))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(palette.menu_hover_bg)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        a(this, SelectorUiAction::PickStickerTyped(payload.clone()), cx);
                    }))
                    .when_some(img_src.clone(), |el, s| {
                        el.child(img(s).size_full().object_fit(ObjectFit::Contain))
                    })
                    .when(img_src.is_none(), |el| {
                        el.text_size(px(30.0)).child(st.alt_emoticon.clone())
                    })
                    .into_any_element(),
            );
        }
        body = body.child(
            div()
                .p(px(10.0))
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .when(grid.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(px(12.0))
                            .text_color(rgb(palette.text_secondary))
                            .child(tr_key_or(
                                lang_id,
                                "lng_stickers_default_hint",
                                "Tap an animated dice above or add sticker packs",
                            )),
                    )
                })
                .children(grid),
        );
    }

    let act_create = on_action;
    body.child(
        div()
            .px(px(10.0))
            .pb(px(10.0))
            .pt(px(4.0))
            .child(
                div()
                    .id("stk-create-pack-btn")
                    .w_full()
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.45))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(palette.accent))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        act_create(this, SelectorUiAction::PromptCreateStickerSet, cx);
                    }))
                    .child(if is_zh { "+ 创建贴纸包" } else { "+ Create Pack" }),
            ),
    )
    .into_any_element()
}

fn render_gifs_body<V: 'static>(
    query: &str, gifs_list: &GifsListWidget, palette: &TdesktopThemePalette, lang_id: &str,
    cx: &mut Context<V>, on_action: impl Fn(&mut V, SelectorUiAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let is_zh = lang_id.starts_with("zh");
    let q = query.trim().to_lowercase();
    let mut cards = Vec::new();
    for (idx, gif) in gifs_list.visible_items().iter().enumerate() {
        let meta = gifs_list.item_meta.get(&gif.document_id);
        let title_matches = meta.is_some_and(|m| m.title.to_lowercase().contains(&q));
        if !q.is_empty() && !gif.stream_url.to_lowercase().contains(&q) && !title_matches {
            continue;
        }
        let thumb = resolve_image_source(&gif.thumbnail_url, None);
        let payload = PendingGifSend {
            document_id: gif.document_id,
            file_id: meta
                .map(|m| m.file_id.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| gif.stream_url.clone()),
            title: meta.map(|m| m.title.clone()).filter(|s| !s.is_empty()),
            width: gif.width,
            height: gif.height,
            duration_secs: gif.duration_seconds.round().max(1.0) as u32,
            mime_type: meta
                .map(|m| m.mime_type.clone())
                .unwrap_or_else(|| "image/gif".to_string()),
        };
        let a = on_action.clone();
        cards.push(
            div()
                .id(SharedString::from(format!("gif-it-{}", idx)))
                .w(px(100.0))
                .h(px(72.0))
                .rounded(px(8.0))
                .bg(rgb(palette.input_bg))
                .overflow_hidden()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    a(this, SelectorUiAction::PickGifTyped(payload.clone()), cx);
                }))
                .relative()
                .when_some(thumb, |el, s| el.child(img(s).size_full().object_fit(ObjectFit::Cover)))
                .child(
                    div()
                        .absolute()
                        .top(px(4.0))
                        .left(px(4.0))
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.55))
                        .text_size(px(9.5))
                        .text_color(rgb(0xFFFFFF))
                        .child("GIF"),
                )
                .into_any_element(),
        );
    }
    let act_upload = on_action;
    div()
        .flex()
        .flex_col()
        .child(
            div()
                .p(px(10.0))
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .when(cards.is_empty(), |el| {
                    el.child(
                        div()
                            .w_full()
                            .py(px(24.0))
                            .flex()
                            .justify_center()
                            .text_size(px(12.5))
                            .text_color(rgb(palette.text_secondary))
                            .child(tr_key_or(lang_id, "lng_gifs_no_saved", "No saved GIFs yet")),
                    )
                })
                .children(cards),
        )
        .child(
            div()
                .px(px(10.0))
                .pb(px(10.0))
                .child(
                    div()
                        .id("gif-upload-btn")
                        .w_full()
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.45))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(palette.accent))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            act_upload(this, SelectorUiAction::PromptUploadGif, cx);
                        }))
                        .child(if is_zh { "+ 上传 GIF" } else { "+ Upload GIF" }),
                ),
        )
        .into_any_element()
}
