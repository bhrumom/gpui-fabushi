//! AppShell Modal Container: Orchestrates modal layer stack, backdrop effects,
//! and real interactive GPUI dialog boxes (`ActiveModalDialog`).
//!
//! Upstream: `Fabushi/SourceFiles/ui/layers/standalone_layer_stack.cpp:L88-L172`
//! Upstream: `Fabushi/SourceFiles/ui/effects/layer_backdrop.cpp:L210-L286`

use crate::components::ui::effects::LayerBackdropEffects;
use crate::components::ui::layers::{LayerEntry, LayerStackOption, StandaloneLayerStackLayers};
use crate::theme::palette::TdesktopThemePalette;
use crate::views::boxes::modal_render::render_dialog_overlay;
use crate::views::modal_boxes_suite::{ActiveModalDialog, ModalActionOutcome, ModalDialogKind};
use gpui::prelude::FluentBuilder;
use gpui::*;
use zeroize::Zeroize as _;

pub struct ModalContainer {
    pub stack: StandaloneLayerStackLayers,
    pub backdrop: LayerBackdropEffects,
    pub dialog: ActiveModalDialog,
    pub action_menu: Option<ActionMenuState>,
}

impl ModalContainer {
    pub fn new() -> Self {
        Self {
            stack: StandaloneLayerStackLayers::new(),
            backdrop: LayerBackdropEffects::new(),
            dialog: ActiveModalDialog::new(Vec::new()),
            action_menu: None,
        }
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.dialog.set_palette(palette);
    }

    pub fn set_language(&mut self, language_id: impl Into<String>) {
        self.dialog.set_language(language_id);
    }

    pub fn show_modal(
        &mut self,
        title: impl Into<String>,
        width: f32,
        height: f32,
        option: LayerStackOption,
    ) -> u64 {
        let title_str = title.into();
        self.backdrop.start(true);
        self.dialog.open_for_title(&title_str, Vec::new());
        self.stack.show_box(title_str, width, height, option)
    }

    pub fn show_dialog(
        &mut self,
        title: impl Into<String>,
        kind: ModalDialogKind,
        forward_targets: Vec<(u64, String, String, u32)>,
        width: f32,
        height: f32,
        option: LayerStackOption,
    ) -> u64 {
        self.backdrop.start(true);
        self.dialog.open(kind, forward_targets);
        self.stack.show_box(title, width, height, option)
    }

    pub fn dismiss_top(&mut self) -> Option<LayerEntry> {
        let entry = self.stack.close_top();
        if !self.stack.has_active_layers() {
            self.dialog.close();
            self.backdrop.invalidate();
        }
        entry
    }

    pub fn hide_all(&mut self) {
        self.stack.hide_layers();
        self.dialog.close();
        self.backdrop.invalidate();
        self.action_menu = None;
    }

    /// Dismisses all active modals and wipes account-scoped dialog data & secret input drafts
    /// across logout / account-switch boundaries while preserving `palette` and `language_id`.
    pub fn reset_for_logout_or_account_switch(&mut self) {
        self.hide_all();
        self.dialog.primary_input.zeroize();
        self.dialog.secondary_input.zeroize();
        self.dialog.tertiary_input.zeroize();
        self.dialog.poll_options = vec![String::new(), String::new()];
        self.dialog.selected_members.clear();
        self.dialog.contacts_list.clear();
        self.dialog.contacts_meta.clear();
        self.dialog.call_logs.clear();
        self.dialog.proxies.clear();
        self.dialog.translated_text = None;
        self.dialog.translate_loading = false;
        self.dialog.translate_error = None;
        self.dialog.translate_provider = None;
        self.dialog.translate_message_ctx = None;
        self.dialog.pending_peer_avatar_path = None;
        self.dialog.stories.clear();
        self.dialog.story_slide_idx = 0;
        self.dialog.story_media_path = None;
        self.dialog.story_media_type = "photo".to_string();
        self.dialog.story_privacy_mode = "contacts".to_string();
        self.dialog.story_ttl_hours = 24;
        self.dialog.story_allow_user_ids.clear();
        self.dialog.privacy_allow_user_ids.clear();
        self.dialog.privacy_deny_user_ids.clear();
        self.dialog.forward_targets.clear();
        if let Some(ref mut tok) = self.dialog.bot_dev_rotated_token {
            tok.zeroize();
        }
        self.dialog.bot_dev_rotated_token = None;
        self.dialog.bot_dev_localized_entries.clear();
        self.dialog.bot_dev_media_previews.clear();
        self.dialog.bot_dev_transfer_candidates.clear();
        self.dialog.bot_dev_status = None;
        self.dialog.pending_outcome = None;
    }

    pub fn is_modal_active(&self) -> bool {
        self.stack.has_active_layers() || self.dialog.is_open()
    }

    pub fn current_box(&self) -> Option<&LayerEntry> {
        self.stack.current_box()
    }

    pub fn handle_key_input(&mut self, key: &str, key_char: Option<&str>) -> bool {
        if let Some(menu) = self.action_menu.as_mut() {
            if menu.open {
                match key {
                    "down" | "arrowdown" => {
                        menu.move_highlight_down();
                        return true;
                    }
                    "up" | "arrowup" => {
                        menu.move_highlight_up();
                        return true;
                    }
                    "enter" => {
                        menu.activate_highlighted();
                        return true;
                    }
                    "escape" => {
                        menu.open = false;
                        return true;
                    }
                    _ => {}
                }
            }
        }
        if key == "escape" && self.is_modal_active() {
            if self.stack.has_active_layers() {
                self.dismiss_top();
            } else {
                self.dialog.close();
            }
            return true;
        }
        self.dialog.handle_key_input(key, key_char)
    }

    pub fn take_outcome(&mut self) -> Option<ModalActionOutcome> {
        self.dialog.pending_outcome.take()
    }
}

impl Default for ModalContainer {
    fn default() -> Self {
        Self::new()
    }
}

pub use fabushi_desktop_ui::modal_surface::*;

impl Render for ModalContainer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.dialog.palette;
        let ob = pal.openbot_palette();
        let vp = window.viewport_size();
        let vp_w = f32::from(vp.width);
        let vp_h = f32::from(vp.height);

        let action_menu_overlay: Option<AnyElement> =
            self.action_menu.as_ref().filter(|m| m.open).map(|menu| {
                let layout = menu.compute_layout_with_flip(vp_w, vp_h, &pal);
                let highlighted = menu.highlighted_index;
                let hover_bg = ob.hover();
                let mut rows = Vec::with_capacity(menu.items.len());
                for (idx, item) in menu.items.iter().enumerate() {
                    let disabled = item.disabled;
                    let is_hl = highlighted == Some(idx) && !disabled;
                    let fg = if disabled {
                        ob.text_dim()
                    } else if item.destructive {
                        ob.danger()
                    } else {
                        ob.text_primary()
                    };
                    rows.push(
                        div()
                            .id(("openbot-action-menu-item", idx))
                            .w_full()
                            .h(px(layout.row_height_px))
                            .px(px(10.0))
                            .rounded(px(8.0))
                            .flex()
                            .items_center()
                            .text_size(px(13.0))
                            .text_color(fg)
                            .when(is_hl, |el| el.bg(hover_bg))
                            .when(disabled, |el| el.opacity(0.45))
                            .when(!disabled, |el| {
                                el.cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            if let Some(m) = this.action_menu.as_mut() {
                                                m.activate_index(idx);
                                            }
                                            cx.notify();
                                        }),
                                    )
                            })
                            .child(item.label.clone())
                            .into_any_element(),
                    );
                }
                let surface = macos_popover_surface("openbot-action-menu-popover", pal)
                    .absolute()
                    .left(px(layout.resolved_x))
                    .top(px(layout.resolved_y))
                    .w(px(layout.width_px))
                    .p(px(4.0))
                    .flex()
                    .flex_col()
                    .children(rows);
                deferred(surface)
                    .with_priority(layout.z_index)
                    .into_any_element()
            });

        if !self.is_modal_active() {
            if let Some(menu_el) = action_menu_overlay {
                return div()
                    .id("modal-container-action-menu-host")
                    .absolute()
                    .inset_0()
                    .child(menu_el)
                    .into_any_element();
            }
            return div()
                .absolute()
                .w(px(0.0))
                .h(px(0.0))
                .overflow_hidden()
                .into_any_element();
        }

        if !self.dialog.is_open() {
            if let Some(entry) = self.stack.current_box().cloned() {
                self.dialog.open_for_title(&entry.title, Vec::new());
            }
        }

        let overlay = render_dialog_overlay(
            &self.dialog,
            |this| &mut this.dialog,
            |this| {
                if this.stack.has_active_layers() {
                    this.dismiss_top();
                } else {
                    this.dialog.close();
                    this.backdrop.invalidate();
                }
            },
            cx,
        );

        div()
            .id("modal-container-overlay")
            .absolute()
            .inset_0()
            .occlude()
            .child(overlay)
            .when_some(action_menu_overlay, |el, menu_el| el.child(menu_el))
            .into_any_element()
    }
}
