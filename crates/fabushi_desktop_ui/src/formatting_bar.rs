//! Rich Text Formatting Bar (`SPEC-02-GPUI-COMPONENT-HIERARCHY` § 2.4).
//! Upstream reference: `tdesktop/Fabushi/SourceFiles/chat_helpers/message_field.cpp`.

use gpui::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextStyleKind {
    Bold,
    Italic,
    Monospace,
    Strikethrough,
    Underline,
    Spoiler,
    Link,
    Blockquote,
    PreCode,
    ClearFormatting,
}


pub struct FormattingBar {
    pub is_visible: bool,
    pub active_styles: Vec<TextStyleKind>,
}

impl FormattingBar {
    pub fn new() -> Self {
        Self {
            is_visible: false,
            active_styles: Vec::new(),
        }
    }

    pub fn toggle_style(&mut self, style: TextStyleKind) {
        if style == TextStyleKind::ClearFormatting {
            self.active_styles.clear();
            return;
        }
        if let Some(pos) = self.active_styles.iter().position(|s| *s == style) {
            self.active_styles.remove(pos);
        } else {
            self.active_styles.push(style);
        }
    }

    pub fn has_style(&self, style: TextStyleKind) -> bool {
        self.active_styles.contains(&style)
    }

    pub fn render(&self) -> impl IntoElement {
        let buttons = [
            (TextStyleKind::Bold, "B", "Bold (Cmd+B)"),
            (TextStyleKind::Italic, "I", "Italic (Cmd+I)"),
            (TextStyleKind::Underline, "U̲", "Underline (Cmd+U)"),
            (TextStyleKind::Strikethrough, "S̶", "Strikethrough (Cmd+Shift+X)"),
            (TextStyleKind::Monospace, "<>", "Inline Code (Cmd+M)"),
            (TextStyleKind::PreCode, "```", "Code Block (Cmd+Shift+M)"),
            (TextStyleKind::Blockquote, "❝", "Blockquote (Cmd+Shift+.)"),
            (TextStyleKind::Spoiler, "👁", "Spoiler (Cmd+Shift+P)"),
            (TextStyleKind::Link, "🔗", "Add Link (Cmd+K)"),
            (TextStyleKind::ClearFormatting, "Tx", "Clear Formatting"),
        ];

        div()
            .flex()
            .items_center()
            .gap(px(2.0))
            .px(px(6.0))
            .py(px(3.0))
            .rounded(px(6.0))
            .bg(rgb(0x1E2B38))
            .border_1()
            .border_color(rgb(0x2B5278))
            .children(buttons.iter().map(|&(kind, label, _tooltip)| {
                let is_active = self.has_style(kind);
                let btn_bg = if is_active {
                    rgb(0x2AABEE)
                } else {
                    rgba(0x00000000)
                };
                let text_color = if is_active {
                    rgb(0xFFFFFF)
                } else {
                    rgb(0x8A9AA8)
                };

                div()
                    .w(px(26.0))
                    .h(px(26.0))
                    .rounded(px(4.0))
                    .bg(btn_bg)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(text_color)
                    .child(label)
            }))
    }
}

impl Default for FormattingBar {
    fn default() -> Self {
        Self::new()
    }
}

/// Reusable formatting toolbar rendered in both the main composer and community composer modal.
pub fn render_formatting_toolbar_styles<V: 'static>(
    fmt: &FormattingBar,
    palette: &crate::theme::TdesktopThemePalette,
    cx: &mut gpui::Context<V>,
    on_apply: impl Fn(&mut V, TextStyleKind, &mut gpui::Context<V>) + Clone + 'static,
) -> gpui::AnyElement {
    use gpui::prelude::FluentBuilder;
    use gpui::{div, px, rgb, Context, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled};
    use crate::theme::TdesktopThemePalette;

    let items = [
        (TextStyleKind::Bold, "B"),
        (TextStyleKind::Italic, "I"),
        (TextStyleKind::Underline, "U"),
        (TextStyleKind::Strikethrough, "S"),
        (TextStyleKind::Monospace, "</>"),
        (TextStyleKind::PreCode, "```"),
        (TextStyleKind::Blockquote, "❝"),
        (TextStyleKind::Spoiler, "||"),
        (TextStyleKind::Link, "Link"),
        (TextStyleKind::ClearFormatting, "Tx"),
    ];
    let hbg = palette.menu_hover_bg;
    let is_apple = palette.is_apple_style();
    let mut row = div()
        .id("composer-formatting-bar")
        .px(px(8.0))
        .py(px(5.0))
        .mb(px(6.0))
        .rounded(px(if is_apple { 12.0 } else { 8.0 }))
        .bg(if is_apple {
            TdesktopThemePalette::rgba_with_alpha(palette.menu_bg, 0.96)
        } else {
            rgb(palette.card_bg).into()
        })
        .border_1()
        .border_color(if is_apple {
            palette.separator_rgba()
        } else {
            rgb(palette.border_fg).into()
        })
        .flex()
        .items_center()
        .gap(px(4.0));
    if is_apple {
        row = row.shadow(palette.popover_shadows());
    }

    for (idx, (kind, lbl)) in items.into_iter().enumerate() {
        let active = fmt.has_style(kind);
        let a = on_apply.clone();
        row = row.child(
            div()
                .id(SharedString::from(format!("fmt-btn-{}", idx)))
                .px(px(9.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .when(active, |el| {
                    el.bg(TdesktopThemePalette::rgba_with_alpha(palette.accent, 0.22))
                })
                .cursor_pointer()
                .hover(move |s| s.bg(rgb(hbg)))
                .on_click(cx.listener(move |this: &mut V, _, _, cx: &mut Context<V>| {
                    a(this, kind, cx)
                }))
                .text_size(px(12.0))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(if active {
                    palette.accent
                } else {
                    palette.text_primary
                }))
                .child(lbl),
        );
    }
    row.into_any_element()
}
