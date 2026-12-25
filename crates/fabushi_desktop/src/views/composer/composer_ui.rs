//! Main Input Strip, Reply/Edit/Attachment Banners & Voice Record Bar (`composer_ui`).

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use gpui::*;
use gpui::prelude::FluentBuilder;

use crate::components::ui::{
    blinking_caret, evaluate_and_schedule_caret_blink, record_ime_caret_anchor, ImeAnchorKey,
};
use crate::i18n::{tr_key_or, tr_str};
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use crate::views::stage::openbot_stage_chrome::{openbot_stage_icon, OpenBotStageIcon};
use crate::views::stage::selectable_text::closest_byte_offset_for_position;
use super::editor_state::clamp_char_boundary;
use super::voice_gesture::VoiceGestureMachine;

#[derive(Debug, Clone)]
pub enum ComposerBarAction {
    CancelContext,
    ClearAttachments,
    RemoveAttachment(usize),
    ToggleAttachments,
    ToggleFormatting,
    ToggleEmojiPicker,
    ToggleBotKeyboard,
    OpenBotMenu,
    FocusInput,
    SetCursorByte {
        byte_idx: usize,
        shift: bool,
    },
    BeginTextSelection {
        byte_idx: usize,
        click_count: usize,
        shift: bool,
    },
    SendOrSave,
    OpenSendOptions,
    StartVoice(Point<Pixels>),
    MoveVoice(Point<Pixels>),
    ReleaseVoice,
    SendVoice,
    EndVoice,
    LockVoice,
    CancelVoice,
    CycleSendAs,
    // Additive M3 OpenBot tri-state ComposerSendControl actions (UI-F12)
    StopActiveTurn,
    StartLiveVoice,
    // Inline composer model selector pill actions
    ToggleModelPicker,
    OpenAiProvidersSettings,
    // OpenBot context usage ring & compaction notice actions
    ToggleContextUsagePopover,
    DismissCompactionNotice,
}

/// Snapshot of the composer's latest prepainted `TextLayout` and window-space bounds,
/// enabling full-area mouse-down hit-testing and smooth window-level drag selection
/// across single-line, soft-wrapped, and multi-line composer text (including CJK & preedit).
#[derive(Clone)]
pub struct PaintedComposerTextLayout {
    pub layout: TextLayout,
    pub bounds: Bounds<Pixels>,
    pub display_text: SharedString,
    pub raw_cursor: usize,
    pub preedit_len: usize,
    pub raw_text_len: usize,
}

impl PaintedComposerTextLayout {
    /// Maps a window-space pointer position to a UTF-8 byte index in the raw composer text.
    pub fn raw_byte_for_position(
        &self,
        position: Point<Pixels>,
        clamp_vertical_to_lines: bool,
    ) -> usize {
        if self.display_text.is_empty() || self.raw_text_len == 0 {
            return 0;
        }
        let query_pos = if clamp_vertical_to_lines {
            let top = self.bounds.top() + px(0.5);
            let bottom = (self.bounds.bottom() - px(0.5)).max(top);
            point(position.x, position.y.clamp(top, bottom))
        } else {
            if position.y < self.bounds.top() {
                return 0;
            }
            if position.y > self.bounds.bottom() {
                return self.raw_text_len;
            }
            position
        };
        let display_byte =
            closest_byte_offset_for_position(&self.display_text, &self.layout, query_pos);
        let raw_byte = if display_byte <= self.raw_cursor {
            display_byte
        } else if display_byte <= self.raw_cursor.saturating_add(self.preedit_len) {
            self.raw_cursor
        } else {
            display_byte.saturating_sub(self.preedit_len)
        };
        raw_byte.min(self.raw_text_len)
    }
}

/// Live scroll & measurement handles shared between `CanonicalComposer` and `ComposerTextElement`
/// so multi-line text wraps strictly inside the input bounds, grows up to OpenBot's max height,
/// scrolls vertically on wheel/trackpad, and keeps the caret visible during edits.
#[derive(Clone)]
pub struct ComposerEditorScrollProps {
    pub scroll_handle: ScrollHandle,
    pub measured_width: Rc<Cell<f32>>,
    pub measured_height: Rc<Cell<f32>>,
    pub painted_text_layout: Rc<RefCell<Option<PaintedComposerTextLayout>>>,
    pub sticky_expanded: bool,
    pub scroll_caret_into_view: bool,
}

/// Compact inline model + reasoning effort selector props rendered inside the composer input pill.
#[derive(Debug, Clone, Copy)]
pub struct ComposerModelSelectorInfo<'a> {
    pub visible: bool,
    pub model_label: &'a str,
    pub thinking_effort: &'a str,
    pub provider_connected: bool,
    pub picker_open: bool,
}

/// OpenBot circular context utilization ring props rendered in the composer right action cluster.
#[derive(Debug, Clone, Copy)]
pub struct ComposerContextMeterInfo<'a> {
    pub usage: &'a crate::views::openbot::ContextUsageViewModel,
    pub popover_open: bool,
    pub now_ms: u64,
}

fn compact_composer_model_label(raw: &str, provider_connected: bool, lang_id: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return if provider_connected {
            tr_str(lang_id, "选择模型", "Model").to_string()
        } else {
            tr_str(lang_id, "配置模型", "Connect AI").to_string()
        };
    }
    let short = trimmed
        .rsplit('/')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed);
    short.to_string()
}

pub fn render_composer_context_banner<V: 'static>(
    replying_to: Option<&(u64, String, String)>,
    editing_message: Option<&(u64, String)>,
    attachments: &[PathBuf],
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, ComposerBarAction, &mut Context<V>) + Clone + 'static,
) -> Option<AnyElement> {
    let mut col = div().flex().flex_col().w_full().gap(px(4.0));
    let mut has_any = false;

    if let Some((_id, sender, snippet)) = replying_to {
        has_any = true;
        let a = on_action.clone();
        let reply_title = if palette.is_apple_style() {
            let trimmed_sender = sender.trim();
            if trimmed_sender.is_empty()
                || trimmed_sender.eq_ignore_ascii_case("me")
                || trimmed_sender == "我"
                || trimmed_sender == "自己"
            {
                tr_str(lang_id, "回复自己", "Replying to yourself").to_string()
            } else if lang_id.starts_with("zh") {
                format!("回复 {trimmed_sender}")
            } else {
                format!("Replying to {trimmed_sender}")
            }
        } else {
            format!("{} {}", tr_key_or(lang_id, "lng_reply_to", "Reply to"), sender)
        };
        col = col.child(banner_row(
            IconName::Reply,
            &reply_title,
            snippet,
            palette,
            cx,
            move |this, cx| a(this, ComposerBarAction::CancelContext, cx),
        ));
    } else if let Some((_id, orig)) = editing_message {
        has_any = true;
        let a = on_action.clone();
        col = col.child(banner_row(
            IconName::Edit,
            tr_key_or(lang_id, "lng_edit_message_title", "Edit Message"),
            orig,
            palette,
            cx,
            move |this, cx| a(this, ComposerBarAction::CancelContext, cx),
        ));
    }

    if !attachments.is_empty() {
        has_any = true;
        col = col.child(render_staged_attachments_strip(
            attachments,
            palette,
            lang_id,
            cx,
            on_action,
        ));
    }

    if has_any { Some(col.into_any_element()) } else { None }
}

fn render_staged_attachments_strip<V: 'static>(
    attachments: &[PathBuf],
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, ComposerBarAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let is_apple = palette.is_apple_style();
    let ob = palette.openbot_palette();
    let is_dark = palette.mode.is_dark();
    let strip_bg: Rgba = if is_dark { rgb(0x161922).into() } else { rgb(0xF6F7FA).into() };
    let strip_border: Rgba = if is_dark { rgb(0x2A303E).into() } else { rgb(0xE2E8F0).into() };

    let mut items_row = div()
        .flex()
        .items_center()
        .flex_wrap()
        .gap(px(8.0))
        .flex_1()
        .min_w(px(0.0));

    for (idx, path) in attachments.iter().enumerate() {
        let filename = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| format!("file_{idx}"));
        let is_img = super::clipboard_image::is_image_path(path);
        let thumb_img = is_img
            .then(|| crate::views::stage::rich_meta::cached_local_file_render_image(path))
            .flatten();
        let act_rm = on_action.clone();

        if let Some(render_img) = thumb_img {
            items_row = items_row.child(
                div()
                    .id(("composer-att-thumb", idx))
                    .relative()
                    .w(px(60.0))
                    .h(px(60.0))
                    .rounded(px(10.0))
                    .overflow_hidden()
                    .bg(rgb(0x0F172A))
                    .border_1()
                    .border_color(strip_border)
                    .child(img(render_img).size_full().object_fit(ObjectFit::Cover))
                    .child(
                        div()
                            .id(("composer-att-remove", idx))
                            .absolute()
                            .top(px(3.0))
                            .right(px(3.0))
                            .w(px(18.0))
                            .h(px(18.0))
                            .rounded_full()
                            .bg(TdesktopThemePalette::rgba_with_alpha(0x0F172A, 0.82))
                            .hover(|s| s.bg(rgb(0xEF4444)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(10.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    act_rm(this, ComposerBarAction::RemoveAttachment(idx), cx);
                                }),
                            )
                            .child("×"),
                    ),
            );
        } else {
            items_row = items_row.child(
                div()
                    .id(("composer-att-chip", idx))
                    .h(px(34.0))
                    .max_w(px(200.0))
                    .px(px(9.0))
                    .rounded(px(8.0))
                    .bg(if is_dark { rgb(0x1F2533) } else { rgb(0xFFFFFF) })
                    .border_1()
                    .border_color(strip_border)
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(tg_icon(
                        if is_img { IconName::WorkflowImage } else { IconName::Paperclip },
                        13.0,
                        palette.accent,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(rgb(palette.text_primary))
                            .child(filename),
                    )
                    .child(
                        div()
                            .id(("composer-att-remove", idx))
                            .w(px(16.0))
                            .h(px(16.0))
                            .rounded_full()
                            .hover(|s| s.bg(ob.hover()))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(10.5))
                            .text_color(rgb(palette.text_secondary))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    act_rm(this, ComposerBarAction::RemoveAttachment(idx), cx);
                                }),
                            )
                            .child("×"),
                    ),
            );
        }
    }

    let act_clear = on_action;
    let is_zh = lang_id.starts_with("zh");
    div()
        .id("composer-staged-attachments-strip")
        .w_full()
        .px(px(12.0))
        .py(px(8.0))
        .when(is_apple, |el| {
            el.rounded(px(12.0))
                .bg(strip_bg)
                .border_1()
                .border_color(strip_border)
        })
        .when(!is_apple, |el| {
            el.bg(rgb(palette.compose_bg))
                .border_b_1()
                .border_color(rgb(palette.border_fg))
        })
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(items_row)
        .child(
            div()
                .id("composer-att-clear-all")
                .px(px(8.0))
                .h(px(24.0))
                .rounded(px(6.0))
                .hover(|s| s.bg(ob.hover()))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .text_size(px(11.0))
                .text_color(rgb(palette.text_secondary))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        act_clear(this, ComposerBarAction::ClearAttachments, cx);
                    }),
                )
                .child(if is_zh { "清空" } else { "Clear" }),
        )
        .into_any_element()
}

fn banner_row<V: 'static>(
    icon: IconName, title: &str, snippet: &str, palette: &TdesktopThemePalette,
    cx: &mut Context<V>, on_close: impl Fn(&mut V, &mut Context<V>) + 'static,
) -> AnyElement {
    let is_apple = palette.is_apple_style();
    let ob = palette.openbot_palette();
    let is_dark = palette.mode.is_dark();
    let tucked_bg: Rgba = if is_dark { rgb(0x121212).into() } else { rgb(0xF8F8FA).into() };
    let tucked_border: Rgba = if is_dark { rgb(0x222222).into() } else { rgb(0xE6E6EA).into() };
    let hover_bg = ob.hover();
    let row = div()
        .min_h(px(if is_apple {
            crate::views::openbot::queue_and_voice::COMPOSER_REPLY_PREVIEW_MIN_HEIGHT_PX
        } else {
            42.0
        }))
        .w_full()
        .px(px(if is_apple { 12.0 } else { 14.0 }))
        .when(is_apple, |el| {
            el.rounded(px(12.0))
                .bg(tucked_bg)
                .border_1()
                .border_color(tucked_border)
        })
        .when(!is_apple, |el| {
            el.bg(rgb(palette.compose_bg))
                .border_b_1()
                .border_color(rgb(palette.border_fg))
        })
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .when(!is_apple, |el| el.child(tg_icon(icon, 16.0, palette.accent)))
                .child(
                    div()
                        .w(px(2.5))
                        .h(px(20.0))
                        .rounded_full()
                        .flex_shrink_0()
                        .bg(if is_apple { ob.text_dim() } else { rgb(palette.accent).into() }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(
                            div()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(if is_apple { 13.0 } else { 11.5 }))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if is_apple { ob.text_primary() } else { rgb(palette.accent).into() })
                                .child(title.to_string()),
                        )
                        .child(
                            div()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(if is_apple { 13.5 } else { 11.5 }))
                                .text_color(if is_apple { ob.text_muted() } else { rgb(palette.text_secondary).into() })
                                .child(snippet.to_string()),
                        ),
                ),
        )
        .child(
            div()
                .id("composer-banner-close")
                .w(px(24.0))
                .h(px(24.0))
                .flex_shrink_0()
                .rounded_full()
                .cursor_pointer()
                .hover(move |s| s.bg(if is_apple { hover_bg } else { rgb(palette.menu_hover_bg).into() }))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        on_close(this, cx);
                    }),
                )
                .child(openbot_stage_icon(
                    OpenBotStageIcon::Close,
                    13.5,
                    if is_apple { ob.text_muted() } else { rgb(palette.icon_fg).into() },
                )),
        );

    if is_apple {
        div()
            .w_full()
            .px(px(16.0))
            .pt(px(4.0))
            .bg(ob.bg_canvas())
            .flex()
            .justify_center()
            .child(div().w_full().max_w(px(760.0)).child(row))
            .into_any_element()
    } else {
        row.into_any_element()
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_text_input_strip<V: 'static>(
    text: &str,
    cursor: usize,
    selection: Option<(usize, usize)>,
    preedit: Option<&str>,
    is_focused: bool,
    is_editing: bool,
    has_attachments: bool,
    is_formatting_open: bool,
    is_emoji_open: bool,
    content_height: Pixels,
    overflow_scroll: bool,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, ComposerBarAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    render_text_input_strip_with_bot_menu(
        text,
        cursor,
        selection,
        preedit,
        is_focused,
        is_editing,
        has_attachments,
        is_formatting_open,
        is_emoji_open,
        content_height,
        overflow_scroll,
        None,
        palette,
        lang_id,
        cx,
        on_action,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_text_input_strip_with_bot_menu<V: 'static>(
    text: &str,
    cursor: usize,
    selection: Option<(usize, usize)>,
    preedit: Option<&str>,
    is_focused: bool,
    is_editing: bool,
    has_attachments: bool,
    is_formatting_open: bool,
    is_emoji_open: bool,
    content_height: Pixels,
    overflow_scroll: bool,
    bot_menu_view: Option<AnyElement>,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, ComposerBarAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    render_text_input_strip_with_options(
        text,
        cursor,
        selection,
        preedit,
        is_focused,
        is_editing,
        has_attachments,
        is_formatting_open,
        is_emoji_open,
        content_height,
        overflow_scroll,
        bot_menu_view,
        None,
        false,
        palette,
        lang_id,
        cx,
        on_action,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_text_input_strip_with_options<V: 'static>(
    text: &str,
    cursor: usize,
    selection: Option<(usize, usize)>,
    preedit: Option<&str>,
    is_focused: bool,
    is_editing: bool,
    has_attachments: bool,
    is_formatting_open: bool,
    is_emoji_open: bool,
    content_height: Pixels,
    overflow_scroll: bool,
    bot_menu_view: Option<AnyElement>,
    placeholder_override: Option<&str>,
    send_disabled: bool,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, ComposerBarAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    render_text_input_strip_with_full_options(
        text,
        cursor,
        selection,
        preedit,
        is_focused,
        is_editing,
        has_attachments,
        is_formatting_open,
        is_emoji_open,
        false,
        false,
        content_height,
        overflow_scroll,
        bot_menu_view,
        placeholder_override,
        send_disabled,
        palette,
        lang_id,
        cx,
        on_action,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_text_input_strip_with_full_options<V: 'static>(
    text: &str,
    cursor: usize,
    selection: Option<(usize, usize)>,
    preedit: Option<&str>,
    is_focused: bool,
    is_editing: bool,
    has_attachments: bool,
    is_formatting_open: bool,
    is_emoji_open: bool,
    has_bot_keyboard: bool,
    is_bot_keyboard_open: bool,
    content_height: Pixels,
    overflow_scroll: bool,
    bot_menu_view: Option<AnyElement>,
    placeholder_override: Option<&str>,
    send_disabled: bool,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, ComposerBarAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    render_text_input_strip_openbot(
        text,
        cursor,
        selection,
        preedit,
        is_focused,
        is_editing,
        has_attachments,
        is_formatting_open,
        is_emoji_open,
        has_bot_keyboard,
        is_bot_keyboard_open,
        false,
        content_height,
        overflow_scroll,
        bot_menu_view,
        placeholder_override,
        send_disabled,
        palette,
        lang_id,
        cx,
        on_action,
    )
}

/// Extracts structured OpenBot inline `ReferenceChip` layouts (`@[Name](kind:id)`,
/// `$skill:slug`, `$workflow:slug`, `$routine:slug`, `$mcp:slug`, `@everyone`) from a composer text slice.
/// Consumed directly by [`render_composer_inline_slice`] (single source of truth).
pub fn extract_composer_inline_chips(
    slice: &str,
    palette: &TdesktopThemePalette,
) -> Vec<crate::views::stage::openbot_stage_chrome::OpenBotReferenceChipLayout> {
    extract_composer_inline_chip_spans(slice, palette)
        .into_iter()
        .map(|(_, _, chip)| chip)
        .collect()
}

fn extract_composer_inline_chip_spans(
    slice: &str,
    palette: &TdesktopThemePalette,
) -> Vec<(
    usize,
    usize,
    crate::views::stage::openbot_stage_chrome::OpenBotReferenceChipLayout,
)> {
    let mut chips = Vec::new();
    let mut pos = 0usize;
    let bytes = slice.as_bytes();
    while pos < bytes.len() {
        let rem = &slice[pos..];
        if rem.starts_with("@[") {
            if let Some(cb) = rem[2..].find("](") {
                let label = &rem[2..2 + cb];
                let after = &rem[2 + cb + 2..];
                if let Some(cp) = after.find(')') {
                    let target = &after[..cp];
                    if !label.is_empty() && !target.is_empty() {
                        let (kind, id) = target.split_once(':').unwrap_or(("agent", target));
                        let token_len = 2 + cb + 2 + cp + 1;
                        chips.push((
                            pos,
                            pos + token_len,
                            crate::views::stage::openbot_stage_chrome::compute_openbot_reference_chip_layout(
                                kind,
                                id,
                                label,
                                &rem[..token_len],
                                false,
                                palette,
                            ),
                        ));
                        pos += token_len;
                        continue;
                    }
                }
            }
        }
        let leading_boundary_ok = pos == 0
            || slice[..pos]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_whitespace() || matches!(c, '(' | '（' | '[' | '【'));
        if leading_boundary_ok && rem.starts_with('$') && rem.len() > 2 {
            let tok_len = 1 + rem[1..]
                .find(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '-' | ':' | '.'))
                .unwrap_or(rem.len() - 1);
            if tok_len > 2 {
                let tok = &rem[..tok_len];
                if let Some((kind_raw, slug)) = tok[1..].split_once(':') {
                    let kind_lc = kind_raw.to_ascii_lowercase();
                    if matches!(kind_lc.as_str(), "skill" | "workflow" | "routine" | "mcp")
                        && !slug.is_empty()
                    {
                        chips.push((
                            pos,
                            pos + tok_len,
                            crate::views::stage::openbot_stage_chrome::compute_openbot_reference_chip_layout(
                                &kind_lc,
                                slug,
                                tok,
                                tok,
                                false,
                                palette,
                            ),
                        ));
                        pos += tok_len;
                        continue;
                    }
                }
            }
        }
        if leading_boundary_ok
            && rem.starts_with("@everyone")
            && (rem.len() == 9
                || rem[9..].chars().next().is_some_and(|c| c.is_whitespace()))
        {
            chips.push((
                pos,
                pos + 9,
                crate::views::stage::openbot_stage_chrome::compute_openbot_reference_chip_layout(
                    "everyone",
                    "everyone",
                    "@everyone",
                    "@everyone",
                    false,
                    palette,
                ),
            ));
            pos += 9;
            continue;
        }
        let ch = rem.chars().next().unwrap();
        pos += ch.len_utf8();
    }
    chips
}

pub const OPENBOT_COMPOSER_COMPACT_HEIGHT_PX: f32 = 48.0;
pub const OPENBOT_COMPOSER_TWO_TIER_MIN_HEIGHT_PX: f32 = 74.0;
pub const OPENBOT_COMPOSER_EXPANDED_MIN_HEIGHT_PX: f32 = 96.0;
pub const OPENBOT_COMPOSER_EDITOR_MIN_HEIGHT_PX: f32 = 48.0;
pub const OPENBOT_COMPOSER_EDITOR_MAX_HEIGHT_PX: f32 = 136.0;
pub const OPENBOT_COMPOSER_WRAP_THRESHOLD_PX: f32 = 39.0;
pub const OPENBOT_COMPOSER_COMPACT_RADIUS_PX: f32 = 24.0;
pub const OPENBOT_COMPOSER_TWO_TIER_RADIUS_PX: f32 = 18.0;
pub const OPENBOT_COMPOSER_EXPANDED_RADIUS_PX: f32 = 14.0;
pub const OPENBOT_COMPOSER_ACTION_BTN_PX: f32 = 28.0;
pub const OPENBOT_DICTATION_WAVEFORM_BARS: usize = 12;
pub const OPENBOT_DICTATION_WIDTH_PX: f32 = 170.0;

/// Builds strictly ascending, non-overlapping UTF-8 highlight runs for the composer's
/// `display_text` (`before + preedit + after`), layering inline OpenBot reference chips,
/// IME composition preedit underline, and active selection highlight.
pub fn build_composer_text_highlights(
    display_text: &str,
    before_len: usize,
    preedit_len: usize,
    selection: Option<(usize, usize)>,
    is_apple: bool,
    palette: &TdesktopThemePalette,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if display_text.is_empty() {
        return Vec::new();
    }
    let ob = palette.openbot_palette();
    let total_len = display_text.len();
    let before_end = clamp_char_boundary(display_text, before_len);
    let preedit_end = clamp_char_boundary(display_text, before_end.saturating_add(preedit_len));
    let mut layers: Vec<(u8, usize, usize, HighlightStyle)> = Vec::new();

    if is_apple {
        let chip_bg: Hsla = ob.bg_control_active().into();
        let chip_fg: Hsla = ob.text_primary().into();
        let mut add_chip_spans = |slice: &str, offset: usize| {
            for (s, e, _chip) in extract_composer_inline_chip_spans(slice, palette) {
                let ds = clamp_char_boundary(display_text, offset + s);
                let de = clamp_char_boundary(display_text, offset + e);
                if ds < de {
                    let mut hs = HighlightStyle::default();
                    hs.background_color = Some(chip_bg);
                    hs.color = Some(chip_fg);
                    hs.font_weight = Some(FontWeight::MEDIUM);
                    layers.push((1, ds, de, hs));
                }
            }
        };
        if before_end > 0 {
            add_chip_spans(&display_text[..before_end], 0);
        }
        if preedit_end < total_len {
            add_chip_spans(&display_text[preedit_end..], preedit_end);
        }
    }

    if preedit_end > before_end {
        let preedit_fg: Hsla = if is_apple {
            ob.text_secondary().into()
        } else {
            Hsla::from(rgb(palette.accent))
        };
        let mut hs = HighlightStyle::default();
        hs.color = Some(preedit_fg);
        hs.underline = Some(UnderlineStyle {
            thickness: px(1.0),
            color: Some(preedit_fg),
            wavy: false,
        });
        layers.push((2, before_end, preedit_end, hs));
    }

    if let Some((raw_s, raw_e)) = selection {
        let map_raw = |raw: usize| -> usize {
            let shifted = if raw <= before_len {
                raw
            } else {
                raw.saturating_add(preedit_len)
            };
            clamp_char_boundary(display_text, shifted)
        };
        let ds = map_raw(raw_s.min(raw_e));
        let de = map_raw(raw_s.max(raw_e));
        if ds < de {
            let sel_bg: Hsla = if is_apple {
                let accent = ob.accent();
                Rgba {
                    r: accent.r,
                    g: accent.g,
                    b: accent.b,
                    a: if palette.mode.is_dark() { 0.42 } else { 0.26 },
                }
                .into()
            } else {
                TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.35).into()
            };
            let mut hs = HighlightStyle::default();
            hs.background_color = Some(sel_bg);
            layers.push((3, ds, de, hs));
        }
    }

    if layers.is_empty() {
        return Vec::new();
    }

    let mut bounds = Vec::with_capacity(layers.len() * 2);
    for (_, s, e, _) in &layers {
        bounds.push(*s);
        bounds.push(*e);
    }
    bounds.sort_unstable();
    bounds.dedup();
    layers.sort_by_key(|(prio, _, _, _)| *prio);

    let mut out = Vec::new();
    for pair in bounds.windows(2) {
        let seg_s = pair[0];
        let seg_e = pair[1];
        if seg_s >= seg_e || !display_text.is_char_boundary(seg_s) || !display_text.is_char_boundary(seg_e) {
            continue;
        }
        let mut merged = HighlightStyle::default();
        let mut active = false;
        for (_, ls, le, hs) in &layers {
            if *ls <= seg_s && *le >= seg_e {
                active = true;
                if hs.color.is_some() {
                    merged.color = hs.color;
                }
                if hs.background_color.is_some() {
                    merged.background_color = hs.background_color;
                }
                if hs.font_weight.is_some() {
                    merged.font_weight = hs.font_weight;
                }
                if hs.underline.is_some() {
                    merged.underline = hs.underline;
                }
            }
        }
        if active {
            out.push((seg_s..seg_e, merged));
        }
    }
    out
}

/// Custom GPUI text element for the chat composer wrapping `StyledText` with native
/// CJK/word/URL line-wrapping, pixel-exact caret painting, click-to-position cursor,
/// live height measurement for compact->expanded card transitions, and automatic
/// caret-tracking scroll inside `#cmp-text-scroll`.
struct ComposerTextElement {
    element_id: ElementId,
    text: StyledText,
    display_text: SharedString,
    raw_text_len: usize,
    raw_cursor: usize,
    preedit_len: usize,
    caret_display_byte: usize,
    is_focused: bool,
    show_caret: bool,
    caret_color: Rgba,
    allow_auto_expand: bool,
    currently_expanded: bool,
    scroll_props: Option<ComposerEditorScrollProps>,
    on_begin_selection: Option<Box<dyn Fn(usize, usize, bool, &mut Window, &mut App)>>,
}

impl Element for ComposerTextElement {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.element_id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.text.request_layout(None, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Hitbox {
        self.text
            .prepaint(None, inspector_id, bounds, state, window, cx);
        let w = f32::from(bounds.size.width);
        let h = f32::from(bounds.size.height);
        if let Some(ref props) = self.scroll_props {
            *props.painted_text_layout.borrow_mut() = Some(PaintedComposerTextLayout {
                layout: self.text.layout().clone(),
                bounds,
                display_text: self.display_text.clone(),
                raw_cursor: self.raw_cursor,
                preedit_len: self.preedit_len,
                raw_text_len: self.raw_text_len,
            });
            if w > 1.0 {
                props.measured_width.set(w);
            }
            if h > 1.0 {
                props.measured_height.set(h);
            }
            if self.allow_auto_expand
                && !self.currently_expanded
                && h >= OPENBOT_COMPOSER_WRAP_THRESHOLD_PX
            {
                window.refresh();
            }
            if props.scroll_caret_into_view {
                let viewport = props.scroll_handle.bounds();
                let vp_h = f32::from(viewport.size.height);
                if vp_h > 1.0 && h > vp_h {
                    let layout = self.text.layout();
                    if let Some(caret_pos) = layout.position_for_index(self.caret_display_byte) {
                        let caret_rel_y = f32::from(caret_pos.y - bounds.origin.y);
                        let line_h = f32::from(layout.line_height()).max(20.0);
                        let cur_off = props.scroll_handle.offset();
                        let visible_top = -f32::from(cur_off.y);
                        let visible_bottom = visible_top + vp_h;
                        let pad = 4.0;
                        let mut next_off_y = f32::from(cur_off.y);
                        if caret_rel_y < visible_top + pad {
                            next_off_y = -(caret_rel_y - pad).max(0.0);
                        } else if caret_rel_y + line_h > visible_bottom - pad {
                            let max_scroll = (h - vp_h).max(0.0);
                            next_off_y =
                                -((caret_rel_y + line_h + pad - vp_h).clamp(0.0, max_scroll));
                        }
                        if (next_off_y - f32::from(cur_off.y)).abs() > 0.5 {
                            props
                                .scroll_handle
                                .set_offset(point(cur_off.x, px(next_off_y)));
                        }
                    }
                }
            }
        }
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        hitbox: &mut Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        let text_layout = self.text.layout().clone();
        window.set_cursor_style(CursorStyle::IBeam, hitbox);

        if self.scroll_props.is_none() {
            if let Some(on_begin_selection) = self.on_begin_selection.take() {
                let hitbox = hitbox.clone();
                let painted = PaintedComposerTextLayout {
                    layout: text_layout.clone(),
                    bounds,
                    display_text: self.display_text.clone(),
                    raw_cursor: self.raw_cursor,
                    preedit_len: self.preedit_len,
                    raw_text_len: self.raw_text_len,
                };
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble
                        && event.button == MouseButton::Left
                        && hitbox.is_hovered(window)
                    {
                        let raw_byte = painted.raw_byte_for_position(event.position, true);
                        on_begin_selection(
                            raw_byte,
                            event.click_count,
                            event.modifiers.shift,
                            window,
                            cx,
                        );
                    }
                });
            }
        }

        self.text
            .paint(None, inspector_id, bounds, &mut (), &mut (), window, cx);

        if self.is_focused || self.show_caret {
            let lh = f32::from(text_layout.line_height()).max(18.0);
            let fallback_caret_pos = if self.caret_display_byte == self.display_text.len()
                && self.display_text.ends_with('\n')
            {
                point(bounds.left(), (bounds.bottom() - px(lh)).max(bounds.top()))
            } else {
                bounds.origin
            };
            let caret_pos = text_layout
                .position_for_index(self.caret_display_byte)
                .unwrap_or(fallback_caret_pos);
            let caret_h = (lh - 3.0).max(16.0);
            let caret_y = caret_pos.y + px((lh - caret_h) * 0.5);
            let caret_x = caret_pos
                .x
                .min((bounds.right() - px(2.0)).max(bounds.left()))
                .max(bounds.left());

            if self.is_focused {
                let caret_anchor = Bounds::new(point(caret_x, caret_y), size(px(2.0), px(caret_h)));
                let preedit_anchor = if self.preedit_len > 0 {
                    let pre_pos = text_layout
                        .position_for_index(self.raw_cursor)
                        .unwrap_or(caret_pos);
                    let pre_x = pre_pos
                        .x
                        .min((bounds.right() - px(2.0)).max(bounds.left()))
                        .max(bounds.left());
                    let pre_y = pre_pos.y + px((lh - caret_h) * 0.5);
                    let pre_w = if (f32::from(pre_pos.y) - f32::from(caret_pos.y)).abs() < 1.0 {
                        (caret_x - pre_x).max(px(2.0))
                    } else {
                        (bounds.right() - pre_x).max(px(2.0))
                    };
                    Some(Bounds::new(point(pre_x, pre_y), size(pre_w, px(caret_h))))
                } else {
                    None
                };
                record_ime_caret_anchor(window, ImeAnchorKey::Composer, caret_anchor, preedit_anchor);
            }

            if self.show_caret
                && evaluate_and_schedule_caret_blink(window, cx, self.preedit_len > 0)
            {
                window.paint_quad(
                    fill(
                        Bounds::new(point(caret_x, caret_y), size(px(2.0), px(caret_h))),
                        self.caret_color,
                    )
                    .corner_radii(px(1.0)),
                );
            }
        }
    }
}

impl IntoElement for ComposerTextElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OpenBotComposerStripLayout {
    pub compact: bool,
    pub idle_row_count: usize,
    pub height_px: f32,
    pub min_height_px: f32,
    pub border_radius_px: f32,
    pub surface_hex: String,
    pub add_btn_px: f32,
    pub add_btn_disabled: bool,
    pub action_circle_px: f32,
    pub action_circle_bg_hex: String,
    pub action_circle_kind: &'static str,
    pub send_disabled: bool,
    pub dictation_active: bool,
    pub dictation_width_px: f32,
    pub dictation_bars: usize,
    pub attachments_count: usize,
    pub legacy_chip_strip_present: bool,
    pub detached_slash_present: bool,
    pub legacy_aa_emoji_row_present: bool,
    pub focus_border_is_telegram_blue: bool,
    pub send_btn_is_telegram_blue: bool,
}

#[allow(clippy::too_many_arguments)]
pub fn compute_openbot_composer_strip_layout(
    text: &str,
    raw_content_h: f32,
    attachments_count: usize,
    is_agent_busy: bool,
    send_disabled: bool,
    dictation_active: bool,
    is_focused: bool,
    palette: &TdesktopThemePalette,
) -> OpenBotComposerStripLayout {
    let ob = palette.openbot_palette();
    let legacy_mode = !palette.is_apple_style();
    let has_attachments = attachments_count > 0;
    let is_empty = text.trim().is_empty();
    let is_expanded = text.contains('\n') || raw_content_h > 46.5 || has_attachments;
    let compact = !is_expanded;
    let min_height_px = if compact {
        OPENBOT_COMPOSER_COMPACT_HEIGHT_PX
    } else {
        OPENBOT_COMPOSER_EXPANDED_MIN_HEIGHT_PX
    };
    let border_radius_px = if compact {
        OPENBOT_COMPOSER_COMPACT_RADIUS_PX
    } else {
        OPENBOT_COMPOSER_EXPANDED_RADIUS_PX
    };
    let action_circle_kind = if is_agent_busy && is_empty && !has_attachments {
        "stop"
    } else if !is_empty || has_attachments {
        "send"
    } else {
        "voice"
    };
    let surface_hex = if legacy_mode {
        crate::views::content_hub::apple_primitives::rgb24_to_hex(palette.composer_bg)
    } else {
        ob.token("--openbot-bg-surface")
            .unwrap_or("#212121")
            .to_string()
    };
    let action_circle_bg_hex = if legacy_mode {
        crate::views::content_hub::apple_primitives::rgb24_to_hex(palette.accent)
    } else {
        ob.token("--openbot-surface-light")
            .unwrap_or("#f0f0f0")
            .to_string()
    };
    OpenBotComposerStripLayout {
        compact,
        idle_row_count: if legacy_mode { 2 } else { 1 },
        height_px: min_height_px,
        min_height_px,
        border_radius_px,
        surface_hex,
        add_btn_px: OPENBOT_COMPOSER_ACTION_BTN_PX,
        add_btn_disabled: send_disabled,
        action_circle_px: OPENBOT_COMPOSER_ACTION_BTN_PX,
        action_circle_bg_hex,
        action_circle_kind,
        send_disabled,
        dictation_active,
        dictation_width_px: OPENBOT_DICTATION_WIDTH_PX,
        dictation_bars: OPENBOT_DICTATION_WAVEFORM_BARS,
        attachments_count,
        legacy_chip_strip_present: legacy_mode,
        detached_slash_present: legacy_mode,
        legacy_aa_emoji_row_present: legacy_mode,
        focus_border_is_telegram_blue: legacy_mode && is_focused,
        send_btn_is_telegram_blue: legacy_mode,
    }
}

/// Pure-Rust layout contract deciding whether the Apple/OpenBot composer uses a unified
/// two-tier card (full-width text row above a dedicated bottom toolbar holding `+`, optional
/// bot menu chip, compact model/effort selector, and right action cluster) vs. a single-row
/// compact capsule for plain human/group single-line messages.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ComposerToolbarLayout {
    pub uses_two_tier_card: bool,
    pub text_input_full_width: bool,
    pub model_selector_in_toolbar_row: bool,
    pub bot_menu_inline_in_toolbar: bool,
    pub card_min_height_px: f32,
    pub card_radius_px: f32,
}

pub fn compute_composer_toolbar_layout(
    has_model_selector: bool,
    is_expanded: bool,
    is_apple: bool,
) -> ComposerToolbarLayout {
    if !is_apple {
        return ComposerToolbarLayout {
            uses_two_tier_card: false,
            text_input_full_width: false,
            model_selector_in_toolbar_row: false,
            bot_menu_inline_in_toolbar: false,
            card_min_height_px: 44.0,
            card_radius_px: 14.0,
        };
    }
    let uses_two_tier_card = has_model_selector || is_expanded;
    let card_min_height_px = if is_expanded {
        OPENBOT_COMPOSER_EXPANDED_MIN_HEIGHT_PX
    } else if uses_two_tier_card {
        OPENBOT_COMPOSER_TWO_TIER_MIN_HEIGHT_PX
    } else {
        OPENBOT_COMPOSER_COMPACT_HEIGHT_PX
    };
    let card_radius_px = if is_expanded {
        OPENBOT_COMPOSER_EXPANDED_RADIUS_PX
    } else if uses_two_tier_card {
        OPENBOT_COMPOSER_TWO_TIER_RADIUS_PX
    } else {
        OPENBOT_COMPOSER_COMPACT_RADIUS_PX
    };
    ComposerToolbarLayout {
        uses_two_tier_card,
        text_input_full_width: uses_two_tier_card,
        model_selector_in_toolbar_row: has_model_selector,
        bot_menu_inline_in_toolbar: uses_two_tier_card,
        card_min_height_px,
        card_radius_px,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_text_input_strip_openbot<V: 'static>(
    text: &str,
    cursor: usize,
    selection: Option<(usize, usize)>,
    preedit: Option<&str>,
    is_focused: bool,
    is_editing: bool,
    has_attachments: bool,
    is_formatting_open: bool,
    is_emoji_open: bool,
    has_bot_keyboard: bool,
    is_bot_keyboard_open: bool,
    is_agent_busy: bool,
    content_height: Pixels,
    overflow_scroll: bool,
    bot_menu_view: Option<AnyElement>,
    placeholder_override: Option<&str>,
    send_disabled: bool,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, ComposerBarAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    render_text_input_strip_openbot_full(
        text,
        cursor,
        selection,
        preedit,
        is_focused,
        is_editing,
        has_attachments,
        is_formatting_open,
        is_emoji_open,
        has_bot_keyboard,
        is_bot_keyboard_open,
        is_agent_busy,
        content_height,
        overflow_scroll,
        bot_menu_view,
        placeholder_override,
        send_disabled,
        None,
        None,
        None,
        palette,
        lang_id,
        cx,
        on_action,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_text_input_strip_openbot_with_model<V: 'static>(
    text: &str,
    cursor: usize,
    selection: Option<(usize, usize)>,
    preedit: Option<&str>,
    is_focused: bool,
    is_editing: bool,
    has_attachments: bool,
    is_formatting_open: bool,
    is_emoji_open: bool,
    has_bot_keyboard: bool,
    is_bot_keyboard_open: bool,
    is_agent_busy: bool,
    content_height: Pixels,
    overflow_scroll: bool,
    bot_menu_view: Option<AnyElement>,
    placeholder_override: Option<&str>,
    send_disabled: bool,
    model_selector: Option<ComposerModelSelectorInfo<'_>>,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, ComposerBarAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    render_text_input_strip_openbot_full(
        text,
        cursor,
        selection,
        preedit,
        is_focused,
        is_editing,
        has_attachments,
        is_formatting_open,
        is_emoji_open,
        has_bot_keyboard,
        is_bot_keyboard_open,
        is_agent_busy,
        content_height,
        overflow_scroll,
        bot_menu_view,
        placeholder_override,
        send_disabled,
        model_selector,
        None,
        None,
        palette,
        lang_id,
        cx,
        on_action,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_text_input_strip_openbot_full<V: 'static>(
    text: &str,
    cursor: usize,
    selection: Option<(usize, usize)>,
    preedit: Option<&str>,
    is_focused: bool,
    is_editing: bool,
    has_attachments: bool,
    is_formatting_open: bool,
    is_emoji_open: bool,
    has_bot_keyboard: bool,
    is_bot_keyboard_open: bool,
    is_agent_busy: bool,
    content_height: Pixels,
    overflow_scroll: bool,
    bot_menu_view: Option<AnyElement>,
    placeholder_override: Option<&str>,
    send_disabled: bool,
    model_selector: Option<ComposerModelSelectorInfo<'_>>,
    context_meter: Option<ComposerContextMeterInfo<'_>>,
    editor_scroll: Option<ComposerEditorScrollProps>,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, ComposerBarAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let is_empty = text.is_empty() && preedit.map_or(true, |p| p.is_empty());
    let show_send = (!is_empty || is_editing || has_attachments) && !send_disabled;
    let a_att = on_action.clone();
    let a_fmt = on_action.clone();
    let a_emo = on_action.clone();
    let a_kb = on_action.clone();
    let a_foc = on_action.clone();
    let a_cur = on_action.clone();
    let a_snd = on_action.clone();
    let a_sopt = on_action.clone();
    let a_stop = on_action.clone();
    let a_live_voice = on_action.clone();
    let a_model = on_action.clone();
    let a_ctx = on_action.clone();
    let a_mic = on_action;

    let cur = clamp_char_boundary(text, cursor);
    let before = &text[..cur];
    let after = &text[cur..];
    let preedit_str = preedit.unwrap_or("");
    let is_apple = palette.is_apple_style();
    let ob = palette.openbot_palette();
    let placeholder_text = placeholder_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if is_apple {
                tr_str(lang_id, "输入消息…", "Message…").to_string()
            } else {
                tr_key_or(lang_id, "lng_message_ph", "Write a message...").to_string()
            }
        });

    let font_px = palette.scaled_px(palette.font_size_px as f32);
    let composer_font = px(font_px);
    let composer_lh = px((font_px * 1.46).round().max(22.0));
    let caret_color: Rgba = if is_apple {
        ob.text_primary()
    } else {
        rgb(palette.accent).into()
    };

    let raw_content_h = f32::from(content_height);
    let cmp_layout = compute_openbot_composer_strip_layout(
        text,
        raw_content_h,
        usize::from(has_attachments),
        is_agent_busy,
        send_disabled,
        false,
        is_focused,
        palette,
    );
    let is_expanded = is_apple
        && (!cmp_layout.compact || editor_scroll.as_ref().is_some_and(|s| s.sticky_expanded));

    let composer_caret_h = (f32::from(composer_lh) - 3.0).max(16.0);
    let text_el = if is_empty {
        div()
            .w_full()
            .min_w(px(0.0))
            .overflow_hidden()
            .flex()
            .items_center()
            .text_size(composer_font)
            .line_height(composer_lh)
            .text_color(if is_apple {
                ob.text_dim()
            } else {
                rgb(palette.text_secondary).into()
            })
            .when(is_focused, |el| {
                el.child(
                    div()
                        .mr(px(2.0))
                        .flex_shrink_0()
                        .child(blinking_caret(
                            px(composer_caret_h),
                            caret_color,
                            ImeAnchorKey::Composer,
                            false,
                        )),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(placeholder_text),
            )
            .into_any_element()
    } else {
        let display_str = format!("{before}{preedit_str}{after}");
        let highlights = build_composer_text_highlights(
            &display_str,
            before.len(),
            preedit_str.len(),
            selection,
            is_apple,
            palette,
        );
        let display_shared = SharedString::from(display_str);
        let styled = if highlights.is_empty() {
            StyledText::new(display_shared.clone())
        } else {
            StyledText::new(display_shared.clone()).with_highlights(highlights)
        };
        let entity = cx.entity().clone();
        let a_cur_el = a_cur.clone();
        let on_begin_selection = Box::new(
            move |byte_idx: usize,
                  click_count: usize,
                  shift: bool,
                  _window: &mut Window,
                  app: &mut App| {
                let act = a_cur_el.clone();
                entity.update(app, |this, cx| {
                    act(
                        this,
                        ComposerBarAction::BeginTextSelection {
                            byte_idx,
                            click_count,
                            shift,
                        },
                        cx,
                    );
                });
            },
        );
        div()
            .w_full()
            .min_w(px(0.0))
            .text_size(composer_font)
            .line_height(composer_lh)
            .text_color(if is_apple {
                ob.text_primary()
            } else {
                rgb(palette.text_primary).into()
            })
            .child(ComposerTextElement {
                element_id: ElementId::Name(SharedString::from("cmp-text-body")),
                text: styled,
                display_text: display_shared,
                raw_text_len: text.len(),
                raw_cursor: cur,
                preedit_len: preedit_str.len(),
                caret_display_byte: cur + preedit_str.len(),
                is_focused,
                show_caret: is_focused && selection.is_none(),
                caret_color,
                allow_auto_expand: is_apple,
                currently_expanded: is_expanded,
                scroll_props: editor_scroll.clone(),
                on_begin_selection: Some(on_begin_selection),
            })
            .into_any_element()
    };

    let painted_layout_for_scroll = editor_scroll
        .as_ref()
        .map(|s| s.painted_text_layout.clone());

    if is_apple {
        let has_visible_model_selector = model_selector.is_some_and(|m| m.visible);
        let toolbar_layout =
            compute_composer_toolbar_layout(has_visible_model_selector, is_expanded, is_apple);
        let use_two_tier = toolbar_layout.uses_two_tier_card;
        let pill_radius = toolbar_layout.card_radius_px;
        let pill_min_h = toolbar_layout.card_min_height_px;
        let pill_border: Rgba = if is_focused {
            ob.text_muted()
        } else {
            ob.border_strong_hairline()
        };
        let hover_bg = ob.hover();
        let icon_muted = ob.text_muted();
        let cta_bg = ob.surface_light();
        let cta_fg = ob.text_on_light();

        let attach_btn = div()
            .id("cmp-attach-btn")
            .w(px(cmp_layout.add_btn_px))
            .h(px(cmp_layout.add_btn_px))
            .rounded_full()
            .flex_shrink_0()
            .when(cmp_layout.add_btn_disabled, |el| el.opacity(0.4))
            .when(!cmp_layout.add_btn_disabled, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        a_att(this, ComposerBarAction::ToggleAttachments, cx);
                    }))
            })
            .flex()
            .items_center()
            .justify_center()
            .child(openbot_stage_icon(OpenBotStageIcon::Plus, 16.0, icon_muted));

        let mic_btn = div()
            .id("cmp-mic-btn")
            .w(px(28.0))
            .h(px(28.0))
            .rounded_full()
            .flex_shrink_0()
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                a_mic(this, ComposerBarAction::StartVoice(ev.position), cx);
            }))
            .child(openbot_stage_icon(OpenBotStageIcon::Mic, 15.0, icon_muted));

        // OpenBot tri-state ComposerSendControl (UI-F12):
        // 1) Busy + empty -> StopSquare (#f0f0f0/#1c1c1e)
        // 2) Draft ready -> ArrowUp / Check (#f0f0f0/#1c1c1e)
        // 3) Idle + empty -> AudioLines live voice (#f0f0f0/#1c1c1e)
        let send_btn = if is_agent_busy && is_empty && !has_attachments {
            let _ = (&a_sopt, &a_live_voice);
            div()
                .id("cmp-send-btn")
                .w(px(28.0))
                .h(px(28.0))
                .rounded_full()
                .flex_shrink_0()
                .bg(cta_bg)
                .hover(|s| s.opacity(0.86))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    a_stop(this, ComposerBarAction::StopActiveTurn, cx);
                }))
                .child(openbot_stage_icon(OpenBotStageIcon::StopSquare, 12.0, cta_fg))
        } else if show_send {
            let _ = (&a_stop, &a_live_voice);
            div()
                .id("cmp-send-btn")
                .w(px(28.0))
                .h(px(28.0))
                .rounded_full()
                .flex_shrink_0()
                .bg(cta_bg)
                .hover(|s| s.opacity(0.86))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    a_snd(this, ComposerBarAction::SendOrSave, cx);
                }))
                .on_mouse_down(MouseButton::Right, cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    a_sopt(this, ComposerBarAction::OpenSendOptions, cx);
                }))
                .child(openbot_stage_icon(
                    if is_editing {
                        OpenBotStageIcon::Check
                    } else {
                        OpenBotStageIcon::ArrowUp
                    },
                    14.5,
                    cta_fg,
                ))
        } else if send_disabled {
            let _ = (&a_sopt, &a_stop, &a_live_voice);
            div()
                .id("cmp-send-btn")
                .w(px(28.0))
                .h(px(28.0))
                .rounded_full()
                .flex_shrink_0()
                .bg(ob.bg_control_active())
                .opacity(0.45)
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(openbot_stage_icon(OpenBotStageIcon::ArrowUp, 14.0, icon_muted))
        } else {
            let _ = (&a_sopt, &a_stop);
            div()
                .id("cmp-send-btn")
                .w(px(28.0))
                .h(px(28.0))
                .rounded_full()
                .flex_shrink_0()
                .bg(cta_bg)
                .hover(|s| s.opacity(0.86))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    a_live_voice(this, ComposerBarAction::StartLiveVoice, cx);
                }))
                .child(openbot_stage_icon(OpenBotStageIcon::AudioLines, 14.0, cta_fg))
        };

        let _ = (a_fmt, a_emo, is_formatting_open, is_emoji_open);
        let model_pill_el: Option<AnyElement> = model_selector.filter(|m| m.visible).map(|m| {
            let label = compact_composer_model_label(m.model_label, m.provider_connected, lang_id);
            let effort = crate::views::stage::stage_bars::format_thinking_effort_pill(
                m.thinking_effort,
                lang_id,
            );
            let bg_norm: Rgba = if m.picker_open {
                ob.bg_control_active()
            } else {
                ob.bg_control()
            };
            let bg_hov: Rgba = if m.picker_open {
                ob.bg_control_active()
            } else {
                ob.bg_control_hover()
            };
            let border_col: Rgba = if m.picker_open {
                ob.border_strong_hairline()
            } else {
                ob.border_hairline()
            };
            let a_m = a_model.clone();
            let unconnected = !m.provider_connected && m.model_label.trim().is_empty();
            let icon_tint = if m.picker_open {
                ob.text_primary()
            } else if !unconnected {
                ob.text_secondary()
            } else {
                ob.text_dim()
            };
            let model_icon_el: AnyElement = if !unconnected && !m.model_label.trim().is_empty() {
                crate::components::openbot_model_picker::render_provider_icon(
                    crate::components::openbot_model_picker::infer_provider_icon_key_from_model(
                        m.model_label,
                    ),
                    12.0,
                    icon_tint,
                    false,
                )
            } else {
                openbot_stage_icon(OpenBotStageIcon::Sparkles, 11.5, icon_tint)
            };
            div()
                .id("cmp-model-picker-btn")
                .h(px(26.0))
                .min_w(px(0.0))
                .flex_shrink()
                .px(px(8.0))
                .rounded_full()
                .cursor_pointer()
                .bg(bg_norm)
                .border_1()
                .border_color(border_col)
                .hover(move |s| s.bg(bg_hov))
                .flex()
                .items_center()
                .gap(px(4.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if unconnected {
                            a_m(this, ComposerBarAction::OpenAiProvidersSettings, cx);
                        } else {
                            a_m(this, ComposerBarAction::ToggleModelPicker, cx);
                        }
                    }),
                )
                .child(model_icon_el)
                .child(
                    div()
                        .min_w(px(0.0))
                        .flex_shrink()
                        .max_w(px(156.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if m.picker_open {
                            ob.text_primary()
                        } else {
                            ob.text_secondary()
                        })
                        .child(label),
                )
                .when_some(effort, |el, eff| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(ob.text_muted())
                            .child(format!("· {eff}")),
                    )
                })
                .child(openbot_stage_icon(
                    if m.picker_open {
                        OpenBotStageIcon::ChevronUp
                    } else {
                        OpenBotStageIcon::ChevronDown
                    },
                    10.0,
                    ob.text_dim(),
                ))
                .into_any_element()
        });
        let context_ring_el: Option<AnyElement> = context_meter.map(|cm| {
            let act_ctx = a_ctx.clone();
            crate::views::openbot::render_composer_context_ring_button(
                cm.usage,
                cm.popover_open,
                cm.now_ms,
                palette,
                cx,
                move |this, cx| act_ctx(this, ComposerBarAction::ToggleContextUsagePopover, cx),
            )
        });
        let right_cluster = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .flex_shrink_0()
            .when_some(context_ring_el, |cluster, ring| cluster.child(ring))
            .when(has_bot_keyboard, |cluster| {
                cluster.child(
                    div()
                        .id("cmp-bot-kb-toggle")
                        .w(px(28.0))
                        .h(px(28.0))
                        .rounded_full()
                        .cursor_pointer()
                        .when(is_bot_keyboard_open, |d| d.bg(ob.bg_control_active()))
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            a_kb(this, ComposerBarAction::ToggleBotKeyboard, cx);
                        }))
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if is_bot_keyboard_open {
                            ob.text_primary()
                        } else {
                            icon_muted
                        })
                        .child("⌘"),
                )
            })
            .child(mic_btn)
            .child(send_btn);

        let (outer_bot_menu, toolbar_bot_menu) = if toolbar_layout.bot_menu_inline_in_toolbar {
            (None, bot_menu_view)
        } else {
            (bot_menu_view, None)
        };

        return div()
            .w_full()
            .px(px(16.0))
            .pt(px(4.0))
            .pb(px(14.0))
            .bg(ob.bg_canvas())
            .flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .max_w(px(760.0))
                    .flex()
                    .items_end()
                    .gap(px(8.0))
                    .when_some(outer_bot_menu, |row, btn| {
                        row.child(
                            div()
                                .h(px(48.0))
                                .flex()
                                .items_center()
                                .flex_shrink_0()
                                .child(btn),
                        )
                    })
                    .child({
                        let pill_base = div()
                            .id("cmp-input-wrap")
                            .flex_1()
                            .min_w(px(0.0))
                            .min_h(px(pill_min_h))
                            .rounded(px(pill_radius))
                            .bg(ob.bg_surface())
                            .border_1()
                            .border_color(pill_border)
                            .cursor_text()
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                a_foc(this, ComposerBarAction::FocusInput, cx);
                            }));
                        if !use_two_tier {
                            let scroll_layout_ref = painted_layout_for_scroll.clone();
                            let a_sel = a_cur.clone();
                            pill_base
                                .px(px(10.0))
                                .py(px(8.0))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(attach_btn)
                                .child(
                                    div()
                                        .id("cmp-text-scroll")
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .overflow_hidden()
                                        .px(px(2.0))
                                        .cursor_text()
                                        .when_some(scroll_layout_ref, |el, layout_ref| {
                                            el.on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                                    cx.stop_propagation();
                                                    let byte_opt = layout_ref
                                                        .borrow()
                                                        .as_ref()
                                                        .filter(|p| p.raw_text_len > 0)
                                                        .map(|p| p.raw_byte_for_position(ev.position, true));
                                                    if let Some(byte_idx) = byte_opt {
                                                        a_sel(
                                                            this,
                                                            ComposerBarAction::BeginTextSelection {
                                                                byte_idx,
                                                                click_count: ev.click_count,
                                                                shift: ev.modifiers.shift,
                                                            },
                                                            cx,
                                                        );
                                                    } else {
                                                        a_sel(this, ComposerBarAction::FocusInput, cx);
                                                    }
                                                }),
                                            )
                                        })
                                        .child(text_el),
                                )
                                .child(right_cluster)
                        } else {
                            let _ = overflow_scroll;
                            let scroll_layout_ref = painted_layout_for_scroll.clone();
                            let a_sel = a_cur.clone();
                            let text_container = div()
                                .id("cmp-text-scroll")
                                .w_full()
                                .min_w(px(0.0))
                                .px(px(14.0))
                                .pt(px(10.0))
                                .pb(px(4.0))
                                .overflow_hidden()
                                .cursor_text()
                                .when(is_expanded, |el| {
                                    el.min_h(px(OPENBOT_COMPOSER_EDITOR_MIN_HEIGHT_PX))
                                        .max_h(px(OPENBOT_COMPOSER_EDITOR_MAX_HEIGHT_PX))
                                        .overflow_y_scroll()
                                        .when_some(editor_scroll.as_ref(), |sc, s| {
                                            sc.track_scroll(&s.scroll_handle)
                                        })
                                })
                                .when(!is_expanded, |el| el.min_h(px(24.0)))
                                .when_some(scroll_layout_ref, |el, layout_ref| {
                                    el.on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            let byte_opt = layout_ref
                                                .borrow()
                                                .as_ref()
                                                .filter(|p| p.raw_text_len > 0)
                                                .map(|p| p.raw_byte_for_position(ev.position, true));
                                            if let Some(byte_idx) = byte_opt {
                                                a_sel(
                                                    this,
                                                    ComposerBarAction::BeginTextSelection {
                                                        byte_idx,
                                                        click_count: ev.click_count,
                                                        shift: ev.modifiers.shift,
                                                    },
                                                    cx,
                                                );
                                            } else {
                                                a_sel(this, ComposerBarAction::FocusInput, cx);
                                            }
                                        }),
                                    )
                                })
                                .child(text_el);
                            let left_toolbar = div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .child(attach_btn)
                                .when_some(toolbar_bot_menu, |bar, btn| bar.child(btn))
                                .when_some(model_pill_el, |bar, pill| bar.child(pill));
                            pill_base
                                .flex()
                                .flex_col()
                                .justify_between()
                                .gap(px(2.0))
                                .child(text_container)
                                .child(
                                    div()
                                        .id("cmp-toolbar-row")
                                        .w_full()
                                        .px(px(8.0))
                                        .pt(px(2.0))
                                        .pb(px(7.0))
                                        .cursor_default()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(6.0))
                                        .child(left_toolbar)
                                        .child(right_cluster),
                                )
                        }
                    }),
            )
            .into_any_element();
    }

    let _ = (&model_selector, &a_model, &context_meter, &a_ctx);
    let scaled_content_h = px(palette.scaled_px(raw_content_h));
    let input_border_hex = if is_focused {
        palette.accent
    } else {
        palette.border_fg
    };
    let (send_bg, send_hover, send_icon_fg) = (palette.accent, palette.accent_hover, 0xFFFFFF);
    let classic_scroll_layout_ref = painted_layout_for_scroll;
    let classic_a_sel = a_cur;
    div()
        .w_full()
        .min_h(px(palette.scaled_px(46.0)))
        .px(px(palette.scaled_px(10.0)))
        .py(px(palette.scaled_px(6.0)))
        .bg(rgb(palette.composer_bg))
        .border_t_1()
        .border_color(rgb(palette.border_fg))
        .flex()
        .items_end()
        .gap(px(palette.scaled_px(6.0)))
        .when_some(bot_menu_view, |el, btn| {
            el.child(div().pb(px(5.0)).flex_shrink_0().child(btn))
        })
        .child(
            div()
                .id("cmp-attach-btn")
                .w(px(palette.scaled_px(36.0)))
                .h(px(palette.scaled_px(44.0)))
                .rounded_full()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(palette.menu_hover_bg)))
                .flex()
                .items_center()
                .justify_center()
                .on_click(cx.listener(move |this, _, _, cx| a_att(this, ComposerBarAction::ToggleAttachments, cx)))
                .child(tg_icon(IconName::Paperclip, palette.scaled_px(20.0), palette.icon_fg)),
        )
        .child(
            div()
                .id("cmp-input-wrap")
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(palette.scaled_px(44.0)))
                .h(scaled_content_h)
                .px(px(palette.scaled_px(12.0)))
                .py(px(palette.scaled_px(10.0)))
                .rounded(px(palette.scaled_px(14.0)))
                .bg(rgb(palette.input_bg))
                .border_1()
                .border_color(rgb(input_border_hex))
                .cursor_text()
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                    a_foc(this, ComposerBarAction::FocusInput, cx);
                }))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .id("cmp-text-scroll")
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .cursor_text()
                        .when(overflow_scroll, |el| {
                            el.overflow_y_scroll()
                                .max_h(px(172.0))
                                .when_some(editor_scroll.as_ref(), |s_el, s| {
                                    s_el.track_scroll(&s.scroll_handle)
                                })
                        })
                        .when_some(classic_scroll_layout_ref, |el, layout_ref| {
                            el.on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    let byte_opt = layout_ref
                                        .borrow()
                                        .as_ref()
                                        .filter(|p| p.raw_text_len > 0)
                                        .map(|p| p.raw_byte_for_position(ev.position, true));
                                    if let Some(byte_idx) = byte_opt {
                                        classic_a_sel(
                                            this,
                                            ComposerBarAction::BeginTextSelection {
                                                byte_idx,
                                                click_count: ev.click_count,
                                                shift: ev.modifiers.shift,
                                            },
                                            cx,
                                        );
                                    } else {
                                        classic_a_sel(this, ComposerBarAction::FocusInput, cx);
                                    }
                                }),
                            )
                        })
                        .child(text_el),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .when(has_bot_keyboard, |cluster| {
                            cluster.child(
                                div()
                                    .id("cmp-bot-kb-toggle")
                                    .w(px(28.0))
                                    .h(px(28.0))
                                    .rounded_full()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgb(palette.menu_hover_bg)))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        a_kb(this, ComposerBarAction::ToggleBotKeyboard, cx);
                                    }))
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(if is_bot_keyboard_open {
                                        palette.icon_active
                                    } else {
                                        palette.icon_fg
                                    }))
                                    .child("⌘"),
                            )
                        })
                        .child(
                            div()
                                .id("cmp-fmt-toggle")
                                .px(px(6.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(palette.menu_hover_bg)))
                                .on_click(cx.listener(move |this, _, _, cx| a_fmt(this, ComposerBarAction::ToggleFormatting, cx)))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(if is_formatting_open { palette.icon_active } else { palette.icon_fg }))
                                .child("Aa"),
                        )
                        .child(
                            div()
                                .id("cmp-emoji-toggle")
                                .w(px(30.0))
                                .h(px(30.0))
                                .rounded_full()
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(palette.menu_hover_bg)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_click(cx.listener(move |this, _, _, cx| a_emo(this, ComposerBarAction::ToggleEmojiPicker, cx)))
                                .child(tg_icon(IconName::SmileEmoji, 20.0, if is_emoji_open { palette.icon_active } else { palette.icon_fg })),
                        ),
                ),
        )
        .child(if show_send {
            div()
                .id("cmp-send-btn")
                .w(px(44.0))
                .h(px(46.0))
                .rounded_full()
                .bg(rgb(send_bg))
                .hover(move |s| s.bg(rgb(send_hover)))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                    a_snd(this, ComposerBarAction::SendOrSave, cx);
                }))
                .on_mouse_down(MouseButton::Right, cx.listener(move |this, _, _, cx| {
                    a_sopt(this, ComposerBarAction::OpenSendOptions, cx);
                }))
                .child(tg_icon(if is_editing { IconName::SelectCheck } else { IconName::SendPlane }, 20.0, send_icon_fg))
                .into_any_element()
        } else {
            div()
                .id("cmp-mic-btn")
                .w(px(44.0))
                .h(px(46.0))
                .rounded_full()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(palette.menu_hover_bg)))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    a_mic(this, ComposerBarAction::StartVoice(ev.position), cx);
                }))
                .child(tg_icon(IconName::Mic, 20.0, palette.icon_fg))
                .into_any_element()
        })
        .into_any_element()
}

pub fn render_voice_recording_strip<V: 'static>(
    vg: &VoiceGestureMachine,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, ComposerBarAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let dur = vg.duration_secs();
    let mins = (dur as u32) / 60;
    let secs = (dur as u32) % 60;
    let tenths = ((dur * 10.0) as u32) % 10;
    let locked = vg.is_locked();
    let a_cancel = on_action.clone();
    let a_lock = on_action.clone();
    let a_send = on_action;

    let is_apple = palette.is_apple_style();
    let ob = palette.openbot_palette();
    let voice_cancel_hover: Rgba = if is_apple {
        ob.hover()
    } else {
        rgb(palette.menu_hover_bg).into()
    };
    let bar_count = OPENBOT_DICTATION_WAVEFORM_BARS;
    let live_bars: Vec<f32> = (0..bar_count)
        .map(|i| {
            let len = vg.waveform_samples.len();
            let sample = if len >= bar_count {
                vg.waveform_samples[len - bar_count + i]
            } else {
                let pad = bar_count - len;
                if i >= pad {
                    vg.waveform_samples[i - pad]
                } else {
                    0
                }
            };
            let norm = (sample.min(31) as f32) / 31.0;
            4.0 + norm * 18.0
        })
        .collect();
    let voice_row = div()
        .id("cmp-voice-bar")
        .w_full()
        .h(px(if is_apple { 48.0 } else { 58.0 }))
        .px(px(14.0))
        .when(is_apple, |el| {
            el.rounded(px(24.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_strong_hairline())
        })
        .when(!is_apple, |el| {
            el.bg(rgb(palette.composer_bg))
                .border_t_1()
                .border_color(rgb(palette.border_fg))
        })
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(div().w(px(9.0)).h(px(9.0)).rounded_full().bg(ob.danger()))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if is_apple { ob.text_primary() } else { rgb(palette.text_primary).into() })
                        .child(format!("{:01}:{:02}.{}", mins, secs, tenths)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(2.5))
                        .children(live_bars.into_iter().map(|h| {
                            div()
                                .w(px(2.5))
                                .h(px(h))
                                .rounded_full()
                                .bg(if is_apple { ob.text_muted() } else { rgb(palette.accent).into() })
                        })),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .id("voice-cancel-btn")
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(8.0))
                        .cursor_pointer()
                        .hover(move |s| s.bg(voice_cancel_hover))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| a_cancel(this, ComposerBarAction::CancelVoice, cx)))
                        .text_size(px(12.5))
                        .text_color(if is_apple { ob.danger() } else { rgb(palette.danger).into() })
                        .child(tr_key_or(lang_id, "lng_cancel", "Cancel")),
                )
                .when(!locked, |el| {
                    el.child(
                        div()
                            .id("voice-lock-btn")
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded_full()
                            .bg(if is_apple { ob.bg_control_active() } else { rgb(palette.card_bg).into() })
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, _, cx| a_lock(this, ComposerBarAction::LockVoice, cx)))
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::Lock,
                                13.5,
                                if is_apple { ob.text_primary() } else { rgb(palette.accent).into() },
                            )),
                    )
                })
                .child(
                    div()
                        .id("voice-send-btn")
                        .w(px(if is_apple { 28.0 } else { 40.0 }))
                        .h(px(if is_apple { 28.0 } else { 40.0 }))
                        .rounded_full()
                        .bg(if is_apple { ob.surface_light() } else { rgb(palette.accent).into() })
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| a_send(this, ComposerBarAction::SendVoice, cx)))
                        .child(if is_apple {
                            openbot_stage_icon(OpenBotStageIcon::ArrowUp, 14.5, ob.text_on_light())
                        } else {
                            tg_icon(IconName::SendPlane, 18.0, 0xFFFFFF).into_any_element()
                        }),
                ),
        );

    if is_apple {
        div()
            .w_full()
            .px(px(16.0))
            .pt(px(4.0))
            .pb(px(14.0))
            .bg(ob.bg_canvas())
            .flex()
            .justify_center()
            .child(div().w_full().max_w(px(760.0)).child(voice_row))
            .into_any_element()
    } else {
        voice_row.into_any_element()
    }
}

#[cfg(test)]
mod selection_highlight_tests {
    use super::*;

    #[std::prelude::v1::test]
    fn partial_and_full_cjk_selection_highlights_produce_visible_non_overlapping_runs() {
        let mut pal = TdesktopThemePalette::default();
        pal.mode = crate::theme::TdesktopThemeMode::Night;

        let text = "但是到底是对是错";
        let sel_s = "但是".len();
        let sel_e = "但是到底".len();
        let partial = build_composer_text_highlights(
            text,
            text.len(),
            0,
            Some((sel_s, sel_e)),
            true,
            &pal,
        );
        assert_eq!(partial.len(), 1);
        assert_eq!(partial[0].0, sel_s..sel_e);
        let bg = partial[0].1.background_color.expect("selection background");
        assert!(
            bg.a >= 0.40,
            "dark-mode Apple selection alpha must be clearly visible: {}",
            bg.a
        );

        let full = build_composer_text_highlights(
            text,
            text.len(),
            0,
            Some((0, text.len())),
            true,
            &pal,
        );
        assert_eq!(full.len(), 1);
        assert_eq!(full[0].0, 0..text.len());
        assert!(full[0].1.background_color.is_some());

        pal.mode = crate::theme::TdesktopThemeMode::Day;
        let light = build_composer_text_highlights(
            text,
            text.len(),
            0,
            Some((sel_s, sel_e)),
            true,
            &pal,
        );
        let light_bg = light[0].1.background_color.expect("light selection bg");
        assert!(
            light_bg.a >= 0.25,
            "light-mode Apple selection alpha must be clearly visible: {}",
            light_bg.a
        );
    }
}

