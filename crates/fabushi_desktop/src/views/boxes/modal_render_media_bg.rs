use crate::i18n::tr_str;
use crate::theme::assets::IconName;
use crate::theme::palette::{ACCENT_SWATCHES, WALLPAPER_PRESETS};
use crate::views::boxes::modal_theme::{
    modal_card, modal_field, modal_footer_cancel, modal_header, modal_toggle_chip, DialogClose,
    DialogMut,
};
use crate::views::boxes::modal_types::{ActiveTextField, ModalActionOutcome};
use crate::views::modal_boxes_suite::ActiveModalDialog;
use gpui::prelude::FluentBuilder;
use gpui::*;

pub const TRANSLATION_LANGUAGES: &[(&str, &str)] = &[
    ("English", "en"),
    ("简体中文", "zh-CN"),
    ("Русский", "ru"),
    ("Español", "es"),
    ("日本語", "ja"),
    ("Français", "fr"),
    ("Deutsch", "de"),
    ("한국어", "ko"),
];

/// Maps any UI translation label or locale tag into a server-valid ASCII ISO code (`2..=16` chars).
pub fn map_translation_lang_to_iso(label_or_code: &str) -> &'static str {
    let trimmed = label_or_code.trim();
    for &(label, code) in TRANSLATION_LANGUAGES {
        if trimmed == label || trimmed.eq_ignore_ascii_case(code) {
            return code;
        }
    }
    let low = trimmed.to_ascii_lowercase();
    if low.starts_with("zh") || trimmed.contains("中文") {
        "zh-CN"
    } else if low.starts_with("ru") {
        "ru"
    } else if low.starts_with("es") {
        "es"
    } else if low.starts_with("ja") || low.starts_with("jp") {
        "ja"
    } else if low.starts_with("fr") {
        "fr"
    } else if low.starts_with("de") {
        "de"
    } else if low.starts_with("ko") || low.starts_with("kr") {
        "ko"
    } else {
        "en"
    }
}

pub fn render_translate_box<V: 'static>(
    dlg: &ActiveModalDialog,
    original_text: String,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let has_translation = dlg
        .translated_text
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let err_opt = dlg
        .translate_error
        .as_deref()
        .or(dlg.validation_error.as_deref())
        .filter(|s| !s.trim().is_empty())
        .map(ToString::to_string);
    let provider_pill = dlg
        .translate_provider
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(ToString::to_string);
    let translated_display = if let Some(ref translated) = dlg.translated_text.as_deref().filter(|s| !s.trim().is_empty()) {
        (*translated).to_string()
    } else if let Some(ref err) = err_opt {
        err.clone()
    } else if dlg.translate_loading {
        tr_str(lang, "正在翻译…", "Translating…").to_string()
    } else {
        tr_str(lang, "请选择目标语言开始翻译", "Select a target language to translate").to_string()
    };
    let copy_payload = dlg.translated_text.clone().unwrap_or_default();
    let orig_for_req = original_text.clone();
    let orig_for_retry = original_text.clone();
    let retry_label = dlg.target_lang.clone();
    let retry_code = map_translation_lang_to_iso(&dlg.target_lang).to_string();

    modal_card(460.0, pal)
        .child(modal_header(
            IconName::Translate,
            tr_str(lang, "翻译消息", "Translate Message"),
            pal,
            on_close,
            cx,
        ))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .children(TRANSLATION_LANGUAGES.iter().map(|&(t, code)| {
                    let active = dlg.target_lang == t || map_translation_lang_to_iso(&dlg.target_lang) == code;
                    let ts = t.to_string();
                    let code_s = code.to_string();
                    let orig_s = orig_for_req.clone();
                    div()
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(8.0))
                        .bg(rgb(if active { pal.accent } else { pal.input_bg }))
                        .text_size(px(12.0))
                        .text_color(rgb(if active { pal.active_button_fg } else { pal.text_primary }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _e, _w, cx| {
                                let d = access(this);
                                d.target_lang = ts.clone();
                                d.translated_text = None;
                                d.translate_error = None;
                                d.translate_provider = None;
                                d.translate_loading = true;
                                d.validation_error = None;
                                d.pending_outcome =
                                    Some(ModalActionOutcome::RequestTranslateLanguage {
                                        original_text: orig_s.clone(),
                                        target_lang_label: ts.clone(),
                                        target_lang_code: code_s.clone(),
                                    });
                                cx.notify();
                            }),
                        )
                        .child(t)
                })),
        )
        .child(
            div()
                .p(px(10.0))
                .rounded(px(8.0))
                .bg(rgb(pal.input_bg))
                .text_size(px(12.5))
                .text_color(rgb(pal.text_secondary))
                .child(original_text),
        )
        .child(
            div()
                .p(px(12.0))
                .rounded(px(8.0))
                .bg(rgb(pal.card_bg))
                .border_1()
                .border_color(rgb(if err_opt.is_some() {
                    pal.danger
                } else {
                    pal.border_fg
                }))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .text_color(rgb(if err_opt.is_some() {
                            pal.danger
                        } else if has_translation {
                            pal.text_primary
                        } else {
                            pal.text_secondary
                        }))
                        .child(translated_display),
                )
                .when(provider_pill.is_some() || err_opt.is_some(), |el| {
                    el.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .when_some(provider_pill, |row, prov| {
                                row.child(
                                    div()
                                        .px(px(7.0))
                                        .py(px(2.0))
                                        .rounded(px(5.0))
                                        .bg(rgb(pal.input_bg))
                                        .text_size(px(10.5))
                                        .text_color(rgb(pal.text_secondary))
                                        .child(format!("via {prov}")),
                                )
                            })
                            .when(err_opt.is_some(), |row| {
                                row.child(
                                    div()
                                        .id("translate-retry-btn")
                                        .cursor_pointer()
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(rgb(pal.accent))
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(pal.active_button_fg))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                let d = access(this);
                                                d.translate_error = None;
                                                d.validation_error = None;
                                                d.translate_loading = true;
                                                d.pending_outcome = Some(
                                                    ModalActionOutcome::RequestTranslateLanguage {
                                                        original_text: orig_for_retry.clone(),
                                                        target_lang_label: retry_label.clone(),
                                                        target_lang_code: retry_code.clone(),
                                                    },
                                                );
                                                cx.notify();
                                            }),
                                        )
                                        .child(tr_str(lang, "重试", "Retry")),
                                )
                            }),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(modal_footer_cancel(lang, pal, on_close, cx))
                .child(
                    div()
                        .cursor_pointer()
                        .px(px(14.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(if has_translation { pal.accent } else { pal.input_bg }))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(if has_translation {
                            pal.active_button_fg
                        } else {
                            pal.text_secondary
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _e, _w, cx| {
                                if !copy_payload.trim().is_empty() {
                                    access(this).pending_outcome =
                                        Some(ModalActionOutcome::CopyToClipboard(copy_payload.clone()));
                                    on_close(this);
                                    cx.notify();
                                }
                            }),
                        )
                        .child(tr_str(lang, "复制译文", "Copy Translation").to_string()),
                ),
        )
        .into_any_element()
}

pub fn render_media_editor<V: 'static>(
    dlg: &ActiveModalDialog,
    is_video: bool,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let aspects = ["Original", "16:9", "4:3", "1:1", "9:16"];
    let is_dirty = dlg.media_editor_is_dirty();
    let confirm_discard = dlg.media_editor_confirm_discard;

    modal_card(480.0, pal)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .pb(px(6.0))
                .border_b_1()
                .border_color(rgb(pal.border_fg))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(crate::theme::tg_icon(IconName::Edit, 16.0, pal.accent))
                        .child(
                            div()
                                .text_size(px(15.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(if is_video {
                                    tr_str(lang, "视频编辑器", "Video Editor")
                                } else {
                                    tr_str(lang, "图片编辑器", "Photo Editor")
                                }),
                        ),
                )
                .child(
                    div()
                        .id("media-editor-header-close")
                        .cursor_pointer()
                        .w(px(26.0))
                        .h(px(26.0))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .hover(move |s| s.bg(rgb(pal.hover_bg)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _e, _w, cx| {
                                let d = access(this);
                                if d.media_editor_is_dirty() && !d.media_editor_confirm_discard {
                                    d.media_editor_confirm_discard = true;
                                    cx.notify();
                                    return;
                                }
                                d.media_editor_confirm_discard = false;
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(crate::theme::tg_icon(IconName::Close, 14.0, pal.text_secondary)),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .gap(px(6.0))
                        .children(aspects.into_iter().map(|asp| {
                            let active = dlg.crop_aspect == asp;
                            let asp_s = asp.to_string();
                            div()
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .bg(rgb(if active { pal.accent } else { pal.input_bg }))
                                .text_size(px(11.5))
                                .text_color(rgb(if active { pal.active_button_fg } else { pal.text_primary }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _e, _w, cx| {
                                        let d = access(this);
                                        d.crop_aspect = asp_s.clone();
                                        d.media_editor_confirm_discard = false;
                                        cx.notify();
                                    }),
                                )
                                .child(asp)
                        })),
                )
                .child(
                    div()
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .bg(rgb(pal.input_bg))
                        .text_size(px(11.5))
                        .text_color(rgb(pal.text_primary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _e, _w, cx| {
                                let d = access(this);
                                d.rotation_deg = (d.rotation_deg + 90) % 360;
                                d.media_editor_confirm_discard = false;
                                cx.notify();
                            }),
                        )
                        .child(if lang.starts_with("zh") {
                            format!("旋转 {}°", dlg.rotation_deg)
                        } else {
                            format!("Rotate {}°", dlg.rotation_deg)
                        }),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .children(ACCENT_SWATCHES.iter().take(6).map(|sw| {
                    let active = dlg.brush_color == sw.hex;
                    let hex = sw.hex;
                    div()
                        .cursor_pointer()
                        .w(px(22.0))
                        .h(px(22.0))
                        .rounded_full()
                        .bg(rgb(hex))
                        .border_2()
                        .border_color(rgb(if active { pal.text_primary } else { pal.border_fg }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _e, _w, cx| {
                                let d = access(this);
                                d.brush_color = hex;
                                d.media_editor_confirm_discard = false;
                                cx.notify();
                            }),
                        )
                })),
        )
        .child(
            div()
                .flex()
                .gap(px(8.0))
                .child(modal_toggle_chip(
                    tr_str(lang, "剧透遮罩", "Hide With Spoiler"),
                    dlg.media_spoiler,
                    pal,
                    move |this| {
                        let d = access(this);
                        d.media_spoiler = !d.media_spoiler;
                        d.media_editor_confirm_discard = false;
                    },
                    cx,
                ))
                .child(modal_toggle_chip(
                    tr_str(lang, "原图发送", "Send Uncompressed"),
                    dlg.send_uncompressed,
                    pal,
                    move |this| {
                        let d = access(this);
                        d.send_uncompressed = !d.send_uncompressed;
                        d.media_editor_confirm_discard = false;
                    },
                    cx,
                )),
        )
        .child(modal_field(
            tr_str(lang, "媒体说明", "Caption"),
            &dlg.primary_input,
            tr_str(lang, "添加说明文字...", "Add a caption..."),
            ActiveTextField::Primary,
            dlg.active_field == ActiveTextField::Primary,
            pal,
            access,
            cx,
        ))
        .when(is_dirty && confirm_discard, |el| {
            el.child(
                div()
                    .p(px(10.0))
                    .rounded(px(8.0))
                    .bg(rgb(pal.input_bg))
                    .border_1()
                    .border_color(rgb(pal.danger))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(rgb(pal.danger))
                            .child(tr_str(
                                lang,
                                "有未保存的编辑内容，确定放弃更改吗？",
                                "You have unsaved edits. Discard changes?",
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("media-editor-keep-editing")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(rgb(pal.card_bg))
                                    .text_size(px(11.5))
                                    .text_color(rgb(pal.text_primary))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _e, _w, cx| {
                                            access(this).media_editor_confirm_discard = false;
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "继续编辑", "Keep Editing")),
                            )
                            .child(
                                div()
                                    .id("media-editor-discard-changes")
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(rgb(pal.danger))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _e, _w, cx| {
                                            access(this).media_editor_confirm_discard = false;
                                            on_close(this);
                                            cx.notify();
                                        }),
                                    )
                                    .child(tr_str(lang, "放弃更改", "Discard Changes")),
                            ),
                    ),
            )
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(
                    div()
                        .id("media-editor-cancel-btn")
                        .cursor_pointer()
                        .px(px(14.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.input_bg))
                        .text_size(px(13.0))
                        .text_color(rgb(pal.text_primary))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _e, _w, cx| {
                                let d = access(this);
                                if d.media_editor_is_dirty() && !d.media_editor_confirm_discard {
                                    d.media_editor_confirm_discard = true;
                                    cx.notify();
                                    return;
                                }
                                d.media_editor_confirm_discard = false;
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "取消", "Cancel").to_string()),
                )
                .child(
                    div()
                        .cursor_pointer()
                        .px(px(16.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.accent))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(pal.active_button_fg))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _e, _w, cx| {
                                let d = access(this);
                                d.media_editor_confirm_discard = false;
                                d.pending_outcome = Some(ModalActionOutcome::SendEditedMedia {
                                    is_video,
                                    aspect_label: d.crop_aspect.clone(),
                                    rotation_deg: d.rotation_deg,
                                    has_spoiler: d.media_spoiler,
                                    uncompressed_file: d.send_uncompressed,
                                    caption: d.primary_input.clone(),
                                });
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(tr_str(lang, "发送", "Send").to_string()),
                ),
        )
        .into_any_element()
}

pub fn render_background_picker<V: 'static>(
    dlg: &ActiveModalDialog,
    peer_name: Option<String>,
    access: DialogMut<V>,
    on_close: DialogClose<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    let pal = dlg.palette;
    let lang = &dlg.language_id;
    let title = match peer_name {
        Some(ref p) => format!("{} ({})", tr_str(lang, "聊天背景", "Chat Background"), p),
        None => tr_str(lang, "聊天背景", "Chat Background").to_string(),
    };

    modal_card(440.0, pal)
        .child(modal_header(IconName::Camera, &title, pal, on_close, cx))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(10.0))
                .children(WALLPAPER_PRESETS.iter().map(|preset| {
                    let active = dlg.selected_wallpaper_id == preset.id;
                    let pid = preset.id.to_string();
                    div()
                        .cursor_pointer()
                        .w(px(124.0))
                        .rounded(px(10.0))
                        .overflow_hidden()
                        .border_2()
                        .border_color(rgb(if active { pal.accent } else { pal.border_fg }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _e, _w, cx| {
                                let d = access(this);
                                d.selected_wallpaper_id = pid.clone();
                                d.pending_outcome = Some(ModalActionOutcome::SelectBackground {
                                    preset_id: pid.clone(),
                                });
                                on_close(this);
                                cx.notify();
                            }),
                        )
                        .child(div().h(px(64.0)).bg(rgb(preset.top_hex)))
                        .child(
                            div()
                                .px(px(8.0))
                                .py(px(5.0))
                                .bg(rgb(pal.card_bg))
                                .text_size(px(11.5))
                                .text_color(rgb(pal.text_primary))
                                .child(preset.name),
                        )
                })),
        )
        .into_any_element()
}
