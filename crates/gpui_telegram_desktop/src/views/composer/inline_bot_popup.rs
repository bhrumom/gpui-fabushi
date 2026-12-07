//! Live Inline `@bot <query>` Popup Picker & 13-Type Inline Result Conversion (`TD-F69`).

use crate::i18n::tr_str;
use crate::views::canonical_composer::CanonicalComposer;
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_client::net::m2_dtos::InlineBotResultItemDto;
use gpui_telegram_proto::message::{
    AnimationItem, ContactItem, InlineKeyboardButton as ProtoInlineBtn, LocationItem,
    MessageContent as ProtoMessageContent, StickerItem, VenueItem, VoiceItem,
};

/// Returns `true` if `result_type` is one of the 5 gallery/grid inline result types.
pub fn is_inline_result_gallery_type(result_type: &str) -> bool {
    matches!(
        result_type.trim().to_ascii_lowercase().as_str(),
        "photo" | "gif" | "mpeg4_gif" | "video" | "sticker"
    )
}

/// Returns `true` when all results in the slice should render in grid/gallery layout.
pub fn should_use_inline_grid_layout(items: &[InlineBotResultItemDto]) -> bool {
    !items.is_empty()
        && items
            .iter()
            .all(|it| is_inline_result_gallery_type(&it.result_type))
}

/// Returns a concise icon & badge for any of the 13 Telegram Bot API inline result types.
pub fn inline_result_type_badge(result_type: &str) -> (&'static str, &'static str) {
    match result_type.trim().to_ascii_lowercase().as_str() {
        "article" => ("📄", "ARTICLE"),
        "photo" => ("🖼", "PHOTO"),
        "gif" => ("🎞", "GIF"),
        "mpeg4_gif" => ("🎬", "MP4 GIF"),
        "video" => ("📹", "VIDEO"),
        "audio" => ("🎵", "AUDIO"),
        "voice" => ("🎤", "VOICE"),
        "document" => ("📎", "FILE"),
        "location" => ("📍", "LOCATION"),
        "venue" => ("📌", "VENUE"),
        "contact" => ("👤", "CONTACT"),
        "game" => ("🎮", "GAME"),
        "sticker" => ("✨", "STICKER"),
        _ => ("💬", "RESULT"),
    }
}

fn extra_str<'a>(item: &'a InlineBotResultItemDto, key: &str) -> Option<&'a str> {
    item.extra
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn extra_u32(item: &InlineBotResultItemDto, key: &str) -> Option<u32> {
    item.extra.get(key).and_then(|v| v.as_u64()).map(|n| n as u32)
}

fn extra_f64(item: &InlineBotResultItemDto, key: &str) -> Option<f64> {
    item.extra.get(key).and_then(|v| v.as_f64())
}

/// Extracts optional inline keyboard rows from an `InlineBotResultItemDto.reply_markup`.
pub fn extract_inline_result_keyboard(
    item: &InlineBotResultItemDto,
) -> Option<Vec<Vec<ProtoInlineBtn>>> {
    let rm = item.reply_markup.as_ref()?;
    let rows_val = rm
        .get("inline_keyboard")
        .or_else(|| rm.get("data").and_then(|d| d.get("inline_keyboard")))
        .unwrap_or(rm);
    let rows = serde_json::from_value::<Vec<Vec<ProtoInlineBtn>>>(rows_val.clone()).ok()?;
    if rows.is_empty() { None } else { Some(rows) }
}

/// Converts any of the 13 Telegram inline result types into `(ProtoMessageContent, fallback_text, inline_keyboard)`.
pub fn inline_bot_result_to_proto_message(
    item: &InlineBotResultItemDto,
) -> (ProtoMessageContent, String, Option<Vec<Vec<ProtoInlineBtn>>>) {
    let kb = extract_inline_result_keyboard(item);
    let caption = item
        .caption
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| extra_str(item, "caption").map(ToString::to_string));

    if let Some(imc) = item.input_message_content.as_ref() {
        if let Some(msg_text) = imc
            .get("message_text")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return (
                ProtoMessageContent::plain_text(msg_text.to_string()),
                msg_text.to_string(),
                kb,
            );
        }
        if let (Some(lat), Some(lon)) = (
            imc.get("latitude").and_then(|v| v.as_f64()),
            imc.get("longitude").and_then(|v| v.as_f64()),
        ) {
            if let (Some(title), Some(addr)) = (
                imc.get("title").and_then(|v| v.as_str()),
                imc.get("address").and_then(|v| v.as_str()),
            ) {
                return (
                    ProtoMessageContent::Venue(VenueItem {
                        latitude: lat,
                        longitude: lon,
                        title: title.to_string(),
                        address: addr.to_string(),
                        foursquare_id: imc.get("foursquare_id").and_then(|v| v.as_str()).map(ToString::to_string),
                        foursquare_type: imc.get("foursquare_type").and_then(|v| v.as_str()).map(ToString::to_string),
                    }),
                    format!("📌 {title} — {addr}"),
                    kb,
                );
            }
            return (
                ProtoMessageContent::Location(LocationItem {
                    latitude: lat,
                    longitude: lon,
                    horizontal_accuracy: imc.get("horizontal_accuracy").and_then(|v| v.as_f64()),
                }),
                format!("📍 {lat:.5}, {lon:.5}"),
                kb,
            );
        }
        if let (Some(phone), Some(first)) = (
            imc.get("phone_number").and_then(|v| v.as_str()),
            imc.get("first_name").and_then(|v| v.as_str()),
        ) {
            return (
                ProtoMessageContent::Contact(ContactItem {
                    phone_number: phone.to_string(),
                    first_name: first.to_string(),
                    last_name: imc.get("last_name").and_then(|v| v.as_str()).map(ToString::to_string),
                    user_id: None,
                    vcard: imc.get("vcard").and_then(|v| v.as_str()).map(ToString::to_string),
                }),
                format!("👤 {first} ({phone})"),
                kb,
            );
        }
    }

    let rtype = item.result_type.trim().to_ascii_lowercase();
    let media_id = item
        .file_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| extra_str(item, "photo_file_id").map(ToString::to_string))
        .or_else(|| extra_str(item, "photo_url").map(ToString::to_string))
        .or_else(|| extra_str(item, "gif_file_id").map(ToString::to_string))
        .or_else(|| extra_str(item, "gif_url").map(ToString::to_string))
        .or_else(|| extra_str(item, "mpeg4_file_id").map(ToString::to_string))
        .or_else(|| extra_str(item, "mpeg4_url").map(ToString::to_string))
        .or_else(|| extra_str(item, "video_file_id").map(ToString::to_string))
        .or_else(|| extra_str(item, "video_url").map(ToString::to_string))
        .or_else(|| extra_str(item, "audio_file_id").map(ToString::to_string))
        .or_else(|| extra_str(item, "audio_url").map(ToString::to_string))
        .or_else(|| extra_str(item, "voice_file_id").map(ToString::to_string))
        .or_else(|| extra_str(item, "voice_url").map(ToString::to_string))
        .or_else(|| extra_str(item, "document_file_id").map(ToString::to_string))
        .or_else(|| extra_str(item, "document_url").map(ToString::to_string))
        .or_else(|| extra_str(item, "sticker_file_id").map(ToString::to_string))
        .or_else(|| item.url.clone().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| item.id.clone());

    match rtype.as_str() {
        "photo" => {
            let txt = caption.clone().or_else(|| item.title.clone()).unwrap_or_else(|| "[Photo]".into());
            (
                ProtoMessageContent::Photo {
                    file_id: media_id,
                    caption,
                    width: extra_u32(item, "photo_width").unwrap_or(800),
                    height: extra_u32(item, "photo_height").unwrap_or(600),
                },
                txt,
                kb,
            )
        }
        "gif" | "mpeg4_gif" => {
            let txt = caption.clone().or_else(|| item.title.clone()).unwrap_or_else(|| "[GIF]".into());
            (
                ProtoMessageContent::Animation(AnimationItem {
                    file_id: media_id,
                    file_name: item.title.clone(),
                    mime_type: if rtype == "mpeg4_gif" { "video/mp4".into() } else { "image/gif".into() },
                    width: extra_u32(item, "gif_width").or_else(|| extra_u32(item, "mpeg4_width")).unwrap_or(320),
                    height: extra_u32(item, "gif_height").or_else(|| extra_u32(item, "mpeg4_height")).unwrap_or(240),
                    duration_seconds: extra_u32(item, "gif_duration").or_else(|| extra_u32(item, "mpeg4_duration")).unwrap_or(0),
                    size_bytes: 0,
                    thumbnail: None,
                    caption,
                }),
                txt,
                kb,
            )
        }
        "video" => {
            let txt = caption.clone().or_else(|| item.title.clone()).unwrap_or_else(|| "[Video]".into());
            (
                ProtoMessageContent::Video {
                    file_id: media_id,
                    duration: extra_u32(item, "video_duration").unwrap_or(0),
                    width: extra_u32(item, "video_width").unwrap_or(640),
                    height: extra_u32(item, "video_height").unwrap_or(360),
                    caption,
                },
                txt,
                kb,
            )
        }
        "audio" => {
            let title = item.title.clone();
            let performer = extra_str(item, "performer").map(ToString::to_string);
            let caption = extra_str(item, "caption").map(ToString::to_string);
            let txt = caption
                .clone()
                .or_else(|| title.clone())
                .unwrap_or_else(|| "[Audio]".into());
            (
                ProtoMessageContent::Audio {
                    file_id: media_id,
                    duration: extra_u32(item, "audio_duration").unwrap_or(0),
                    title,
                    performer,
                    caption,
                },
                txt,
                kb,
            )
        }
        "voice" => {
            let txt = item.title.clone().unwrap_or_else(|| "[Voice]".into());
            (
                ProtoMessageContent::Voice(VoiceItem {
                    file_id: media_id,
                    duration_seconds: extra_u32(item, "voice_duration").unwrap_or(0),
                    waveform: vec![4, 12, 20, 14, 8, 16, 10, 6],
                    mime_type: "audio/ogg".into(),
                    size_bytes: 0,
                    transcript: None,
                }),
                txt,
                kb,
            )
        }
        "document" => {
            let fname = item.title.clone().unwrap_or_else(|| "document".into());
            let mime = extra_str(item, "mime_type").unwrap_or("application/octet-stream").to_string();
            let caption = extra_str(item, "caption").map(ToString::to_string);
            let txt = caption.clone().unwrap_or_else(|| fname.clone());
            (
                ProtoMessageContent::Document {
                    file_id: media_id,
                    file_name: fname,
                    mime_type: mime,
                    size_bytes: 0,
                    caption,
                },
                txt,
                kb,
            )
        }
        "location" => {
            let lat = extra_f64(item, "latitude").unwrap_or(0.0);
            let lon = extra_f64(item, "longitude").unwrap_or(0.0);
            (
                ProtoMessageContent::Location(LocationItem {
                    latitude: lat,
                    longitude: lon,
                    horizontal_accuracy: extra_f64(item, "horizontal_accuracy"),
                }),
                format!("📍 {lat:.5}, {lon:.5}"),
                kb,
            )
        }
        "venue" => {
            let lat = extra_f64(item, "latitude").unwrap_or(0.0);
            let lon = extra_f64(item, "longitude").unwrap_or(0.0);
            let title = item.title.clone().unwrap_or_else(|| "Venue".into());
            let address = extra_str(item, "address").unwrap_or("").to_string();
            (
                ProtoMessageContent::Venue(VenueItem {
                    latitude: lat,
                    longitude: lon,
                    title: title.clone(),
                    address: address.clone(),
                    foursquare_id: extra_str(item, "foursquare_id").map(ToString::to_string),
                    foursquare_type: extra_str(item, "foursquare_type").map(ToString::to_string),
                }),
                format!("📌 {title} {address}").trim().to_string(),
                kb,
            )
        }
        "contact" => {
            let phone = extra_str(item, "phone_number").unwrap_or("").to_string();
            let first = extra_str(item, "first_name")
                .map(ToString::to_string)
                .or_else(|| item.title.clone())
                .unwrap_or_else(|| "Contact".into());
            (
                ProtoMessageContent::Contact(ContactItem {
                    phone_number: phone.clone(),
                    first_name: first.clone(),
                    last_name: extra_str(item, "last_name").map(ToString::to_string),
                    user_id: None,
                    vcard: extra_str(item, "vcard").map(ToString::to_string),
                }),
                format!("👤 {first} {phone}").trim().to_string(),
                kb,
            )
        }
        "sticker" => {
            let emoji = extra_str(item, "emoji").map(ToString::to_string);
            let txt = emoji.clone().unwrap_or_else(|| "✨".into());
            (
                ProtoMessageContent::Sticker(StickerItem {
                    file_id: media_id,
                    emoji,
                    set_name: extra_str(item, "set_name").map(ToString::to_string),
                    width: 512,
                    height: 512,
                    is_animated: false,
                    is_video: false,
                    mime_type: Some("image/webp".into()),
                    thumbnail: None,
                    size_bytes: 0,
                }),
                txt,
                kb,
            )
        }
        "game" => {
            let short = extra_str(item, "game_short_name")
                .map(ToString::to_string)
                .or_else(|| item.title.clone())
                .unwrap_or_else(|| item.id.clone());
            let txt = format!("🎮 {short}");
            (ProtoMessageContent::plain_text(txt.clone()), txt, kb)
        }
        _ => {
            let title = item.title.as_deref().unwrap_or("").trim();
            let desc = item.description.as_deref().unwrap_or("").trim();
            let url = item.url.as_deref().unwrap_or("").trim();
            let mut parts = Vec::new();
            if !title.is_empty() {
                parts.push(title.to_string());
            }
            if !desc.is_empty() {
                parts.push(desc.to_string());
            }
            if !url.is_empty() {
                parts.push(url.to_string());
            }
            let txt = if parts.is_empty() {
                item.id.clone()
            } else {
                parts.join("\n")
            };
            (ProtoMessageContent::plain_text(txt.clone()), txt, kb)
        }
    }
}

impl CanonicalComposer {
    /// Renders the live inline `@bot <query>` results popup above `CanonicalComposer`.
    pub(crate) fn render_inline_bot_results_popup(
        &self,
        bot_username: &str,
        query: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = self.palette;
        let is_apple = pal.is_apple_style();
        let ob = pal.openbot_palette();
        let lang = self.lang_id.as_str();
        let is_grid = should_use_inline_grid_layout(&self.inline_bot_results);
        let sel = self
            .inline_bot_selected
            .min(self.inline_bot_results.len().saturating_sub(1));
        let loading = self.inline_bot_loading;
        let next_off = self.inline_bot_next_offset.clone();
        let switch_pm = self.inline_bot_switch_pm.clone();
        let bot_owned = bot_username.to_string();
        let query_owned = query.to_string();
        let bg_c: Rgba = if is_apple {
            ob.bg_surface()
        } else {
            rgb(pal.menu_bg).into()
        };
        let border_c: Rgba = if is_apple {
            ob.border_strong_hairline()
        } else {
            rgb(pal.border_fg).into()
        };
        let row_hover = if is_apple {
            ob.hover()
        } else {
            rgb(pal.menu_hover_bg).into()
        };
        let row_sel = if is_apple {
            ob.bg_control_active()
        } else {
            rgb(pal.input_bg).into()
        };

        let mut container = div()
            .id("composer-inline-bot-popup")
            .mb(px(6.0))
            .w_full()
            .max_h(px(290.0))
            .overflow_y_scroll()
            .rounded(px(14.0))
            .bg(bg_c)
            .border_1()
            .border_color(border_c)
            .shadow_lg()
            .p(px(8.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .pb(px(4.0))
                    .border_b_1()
                    .border_color(border_c)
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.accent))
                            .child(format!(
                                "@{}{}",
                                bot_username.trim_start_matches('@'),
                                if loading {
                                    tr_str(lang, " · 加载中...", " · Loading...")
                                } else {
                                    ""
                                }
                            )),
                    )
                    .when_some(switch_pm, |hdr, (btn_text, param)| {
                        let bot_for_pm = bot_owned.clone();
                        hdr.child(
                            div()
                                .id("inline-bot-switch-pm-btn")
                                .cursor_pointer()
                                .px(px(9.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .bg(rgb(pal.accent))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.pending_inline_bot_switch_pm =
                                            Some((bot_for_pm.clone(), param.clone()));
                                        this.clear_inline_bot_state();
                                        cx.notify();
                                    }),
                                )
                                .child(btn_text),
                        )
                    }),
            );

        if self.inline_bot_results.is_empty() && !loading {
            container = container.child(
                div()
                    .py(px(14.0))
                    .flex()
                    .justify_center()
                    .text_size(px(12.0))
                    .text_color(rgb(pal.text_secondary))
                    .child(tr_str(lang, "无内联结果", "No inline results")),
            );
        } else if is_grid {
            let mut rows_el = div().flex().flex_col().gap(px(6.0));
            for (chunk_idx, chunk) in self.inline_bot_results.chunks(3).enumerate() {
                let mut row_el = div().flex().flex_row().gap(px(6.0)).w_full();
                for (offset_i, item) in chunk.iter().enumerate() {
                    let idx = chunk_idx * 3 + offset_i;
                    let is_sel = idx == sel;
                    let (icon, badge) = inline_result_type_badge(&item.result_type);
                    let title = item
                        .title
                        .clone()
                        .or_else(|| item.caption.clone())
                        .unwrap_or_else(|| item.id.clone());
                    row_el = row_el.child(
                        div()
                            .id(SharedString::from(format!("inline-grid-tile-{idx}")))
                            .flex_1()
                            .min_w(px(0.0))
                            .h(px(68.0))
                            .p(px(8.0))
                            .rounded(px(8.0))
                            .when(is_sel, |d| d.bg(row_sel))
                            .when(!is_sel, |d| d.bg(ob.bg_control()))
                            .hover(move |s| s.bg(row_hover))
                            .cursor_pointer()
                            .flex()
                            .flex_col()
                            .justify_between()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.select_inline_bot_result_index(idx);
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(div().text_size(px(15.0)).child(icon))
                                    .child(
                                        div()
                                            .text_size(px(9.5))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgb(pal.accent))
                                            .child(badge),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(pal.text_primary))
                                    .truncate()
                                    .child(title),
                            ),
                    );
                }
                rows_el = rows_el.child(row_el);
            }
            container = container.child(rows_el);
        } else {
            let mut list_el = div().flex().flex_col().gap(px(3.0));
            for (idx, item) in self.inline_bot_results.iter().enumerate() {
                let is_sel = idx == sel;
                let (icon, badge) = inline_result_type_badge(&item.result_type);
                let title = item
                    .title
                    .clone()
                    .or_else(|| item.caption.clone())
                    .unwrap_or_else(|| item.id.clone());
                let desc = item
                    .description
                    .clone()
                    .or_else(|| item.url.clone())
                    .unwrap_or_default();
                list_el = list_el.child(
                    div()
                        .id(SharedString::from(format!("inline-list-row-{idx}")))
                        .w_full()
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .when(is_sel, |d| d.bg(row_sel))
                        .hover(move |s| s.bg(row_hover))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.select_inline_bot_result_index(idx);
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(div().text_size(px(15.0)).child(icon))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(pal.text_primary))
                                                .truncate()
                                                .child(title),
                                        )
                                        .when(!desc.is_empty(), |col| {
                                            col.child(
                                                div()
                                                    .text_size(px(11.0))
                                                    .text_color(rgb(pal.text_secondary))
                                                    .truncate()
                                                    .child(desc),
                                            )
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(6.0))
                                .py(px(1.5))
                                .rounded(px(4.0))
                                .bg(ob.bg_control())
                                .text_size(px(9.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(pal.accent))
                                .child(badge),
                        ),
                );
            }
            container = container.child(list_el);
        }

        if let Some(offset) = next_off {
            container = container.child(
                div()
                    .id("inline-bot-load-more")
                    .cursor_pointer()
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(ob.bg_control())
                    .flex()
                    .justify_center()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(pal.accent))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.inline_bot_loading = true;
                            this.pending_inline_bot_fetch =
                                Some((bot_owned.clone(), query_owned.clone(), Some(offset.clone())));
                            cx.notify();
                        }),
                    )
                    .child(tr_str(lang, "加载更多结果", "Load more results")),
            );
        }

        container.into_any_element()
    }
}
