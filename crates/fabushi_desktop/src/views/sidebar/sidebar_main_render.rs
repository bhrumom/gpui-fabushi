//! Main GPUI `Render` implementation for [`ChatSidebar`].

use std::collections::HashSet;

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::i18n::tr_str;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use crate::views::chat_sidebar::{
    ChatSidebar, DialogItemModel, OPENBOT_HIDE_TIMESTAMP_WIDTH, ROW_HEIGHT,
};
use crate::views::sidebar::dialogs_overlays::{
    render_dialog_context_menu, render_folder_tabs_strip, render_forum_topics_subtree,
    render_openbot_sidebar_tabs, render_openbot_tabs_edit_popover,
    OPENBOT_THREAD_SUBROW_HEIGHT_PX,
};
use crate::views::sidebar::dialogs_renderer::{
    compute_openbot_pinned_grid_layout, compute_sidebar_empty_state_layout,
    render_archived_header_row, render_guest_sidebar_empty_state,
    render_pinned_chats_grid_localized_with_drop, render_plus_dropdown,
    render_stories_strip_interactive, render_suggestion_bar,
};
use crate::views::sidebar::dialogs_row_view::{
    render_dialog_row_item_with_drop, SidebarDialogMeta,
};
use crate::views::sidebar::gemini_unified_sidebar::{
    render_collapsed_gemini_sidebar_with_drop, render_expanded_community_entry_pill,
    render_expanded_gemini_footer, render_expanded_gemini_search_bar,
    render_expanded_gemini_top_bar, render_openbot_compact_sidebar_with_drop, UnifiedNavSnapshot,
    UnifiedSidebarAction,
};
use crate::views::sidebar::openbot_sidebar_chrome::{
    render_openbot_filter_menu_popover, render_openbot_new_menu_popover,
    render_openbot_sidebar_search_row, render_openbot_sidebar_topbar,
};
use crate::views::sidebar::sidebar_search_view::{
    render_apps_catalog_section_with_recent, render_search_panel, render_search_results_list,
};

const SIDEBAR_VIRTUALIZE_MIN_ROWS: usize = 32;
const SIDEBAR_OVERSCAN_ROWS: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq)]
struct SidebarVisibleWindow {
    start_idx: usize,
    end_idx: usize,
    top_spacer_px: f32,
    bottom_spacer_px: f32,
}

#[derive(Debug, Clone, Copy)]
enum SidebarVirtualSlot {
    ArchivedDialog { archived_idx: usize },
    PendingCreationStandin,
    MainDialog { combined_idx: usize },
    ForumTopicsSubtree { combined_idx: usize },
}

/// Computes the exact visible slot range plus fixed-height top/bottom spacers so large (200+)
/// dialog lists render O(1) visible rows while preserving total scrollable height 100%.
fn compute_sidebar_visible_window(
    slot_heights: &[f32],
    scroll_top_px: f32,
    prefix_offset_px: f32,
    viewport_height_px: f32,
    overscan_px: f32,
) -> SidebarVisibleWindow {
    let count = slot_heights.len();
    if count == 0 {
        return SidebarVisibleWindow {
            start_idx: 0,
            end_idx: 0,
            top_spacer_px: 0.0,
            bottom_spacer_px: 0.0,
        };
    }
    if count <= SIDEBAR_VIRTUALIZE_MIN_ROWS {
        return SidebarVisibleWindow {
            start_idx: 0,
            end_idx: count,
            top_spacer_px: 0.0,
            bottom_spacer_px: 0.0,
        };
    }
    let total_height: f32 = slot_heights.iter().copied().sum();
    let vp_h = if viewport_height_px.is_finite() && viewport_height_px > 0.0 {
        viewport_height_px
    } else {
        600.0
    };
    let safe_scroll = if scroll_top_px.is_finite() {
        scroll_top_px.max(0.0)
    } else {
        0.0
    };
    let safe_prefix = if prefix_offset_px.is_finite() {
        prefix_offset_px.max(0.0)
    } else {
        0.0
    };
    let safe_overscan = if overscan_px.is_finite() {
        overscan_px.max(0.0)
    } else {
        0.0
    };
    let max_local_scroll = (total_height - vp_h).max(0.0);
    let local_top = (safe_scroll - safe_prefix).clamp(0.0, max_local_scroll);
    let view_top = (local_top - safe_overscan).max(0.0);
    let view_bottom = local_top + vp_h + safe_overscan;

    let mut y = 0.0_f32;
    let mut start_idx = count;
    let mut end_idx = 0usize;
    let mut top_spacer_px = 0.0_f32;
    let mut visible_height = 0.0_f32;

    for (idx, &h) in slot_heights.iter().enumerate() {
        let item_top = y;
        let item_bottom = y + h;
        y = item_bottom;
        if item_bottom <= view_top {
            top_spacer_px = item_bottom;
        } else if item_top < view_bottom {
            if start_idx == count {
                start_idx = idx;
            }
            end_idx = idx + 1;
            visible_height += h;
        }
    }

    if start_idx >= end_idx {
        start_idx = count.saturating_sub(1);
        end_idx = count;
        let tail_h = slot_heights[start_idx];
        top_spacer_px = (total_height - tail_h).max(0.0);
        visible_height = tail_h;
    }

    let bottom_spacer_px = (total_height - top_spacer_px - visible_height).max(0.0);
    SidebarVisibleWindow {
        start_idx,
        end_idx,
        top_spacer_px,
        bottom_spacer_px,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_sidebar_dialog_row(
    item: &DialogItemModel,
    idx: usize,
    active_id: Option<u64>,
    sidebar_width_px: f32,
    meta: &SidebarDialogMeta,
    palette: &TdesktopThemePalette,
    lang_id: &str,
    cx: &mut Context<ChatSidebar>,
) -> AnyElement {
    let did = item.id;
    let is_sel = active_id == Some(did);
    render_dialog_row_item_with_drop(
        item,
        idx,
        is_sel,
        sidebar_width_px,
        meta,
        palette,
        lang_id,
        cx,
        move |this, cx| {
            this.close_openbot_popovers();
            this.search_focused = false;
            this.select_dialog_from_user(did);
            cx.notify();
        },
        move |this, pos, cx| {
            this.close_openbot_popovers();
            this.context_menu = Some((did, pos));
            cx.notify();
        },
        move |this, cx| {
            this.toggle_forum_topics(did);
            cx.notify();
        },
        move |this, uri, cx| {
            this.close_openbot_popovers();
            this.search_focused = false;
            this.pending_launch_dialog_miniapp = Some((did, uri));
            cx.notify();
        },
        move |this, payload, cx| {
            this.close_openbot_popovers();
            this.pending_drop_tab_to_chat = Some((payload, did));
            cx.notify();
        },
    )
}

impl Render for ChatSidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _frame_probe = crate::views::FrameProbe::start("chat_sidebar");
        let dialogs_scroll_state = window.use_keyed_state(
            "sidebar-dialogs-scroll-handle",
            cx,
            |_, _| ScrollHandle::new(),
        );
        let dialogs_scroll_handle = dialogs_scroll_state.read(cx).clone();
        let palette = self.palette.clone();
        let lang_id = self.language_id.clone();
        let active_folder = self.active_folder.clone();
        let active_id = self.active_chat_id;
        let query = self.search_query.clone();
        let is_search_focused = self.search_focused;
        let is_plus_open = self.is_plus_menu_open;
        let is_apple_compose = palette.is_apple_style() && is_plus_open;
        let pending_creation = self.compose_draft.pending_creation.clone();
        let row_active_id = if is_apple_compose || pending_creation.is_some() {
            None
        } else {
            active_id
        };
        let creation_modal = self.active_creation_modal;
        let contact_kind = self.contact_kind;
        let active_field = self.active_creation_field;
        let primary_val = self.creation_primary_input.clone();
        let secondary_val = self.creation_secondary_input.clone();
        let tertiary_val = self.creation_tertiary_input.clone();
        let active_search_cat = self.active_search_category.clone();
        let active_search_tag = self.active_search_tag.clone();
        let is_apple = palette.is_apple_style();
        let is_openbot = is_apple && self.has_leading_app_sidebar;
        let ob = palette.openbot_palette();
        let effective_compact = self.is_collapsed || (is_openbot && self.adaptive_compact_override);
        let sidebar_width_px = if is_openbot {
            if let Some(ov) = self.adaptive_width_override.filter(|w| w.is_finite() && *w > 0.0) {
                ov
            } else {
                self.rendered_sidebar_width()
            }
        } else {
            self.rendered_sidebar_width()
        };

        if is_openbot && self.is_sidebar_closed {
            return div().w(px(0.0)).h_full().overflow_hidden().into_any_element();
        }

        let total_dialog_unread: u32 = self.total_unread_badge();
        let nav_snapshot = UnifiedNavSnapshot::from_rail_and_unread(
            self.nav_rail.as_ref().map(|r| r.read(cx)),
            self.standalone_active_destination,
            total_dialog_unread,
        );
        if effective_compact {
            let rail_dialogs = self.collapsed_rail_dialogs();
            if is_openbot {
                let resize_hover = ob.border_strong_hairline();
                let resize_active = ob.accent();
                let is_resizing_now = self.is_resizing;
                let compact_el = render_openbot_compact_sidebar_with_drop(
                    &rail_dialogs,
                    self.is_loading_dialogs,
                    row_active_id,
                    self.hovered_rail_dialog_id,
                    self.external_topbar_hosted,
                    &palette,
                    &lang_id,
                    cx,
                    |this, action, cx| this.handle_unified_action(action, cx),
                    |this, did, payload, cx| {
                        this.close_openbot_popovers();
                        this.pending_drop_tab_to_chat = Some((payload, did));
                        cx.notify();
                    },
                );
                return div()
                    .relative()
                    .h_full()
                    .flex_shrink_0()
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _w, cx| {
                        if this.is_resizing {
                            if let Some(start_x) = this.resize_drag_start_x {
                                let dx = f32::from(ev.position.x) - start_x;
                                this.apply_openbot_drag_width(this.resize_start_width + dx);
                                cx.notify();
                            }
                        }
                    }))
                    .on_mouse_up(MouseButton::Left, cx.listener(|this, _ev: &MouseUpEvent, _w, cx| {
                        if this.is_resizing {
                            this.is_resizing = false;
                            this.resize_drag_start_x = None;
                            this.pending_persist_openbot_width = true;
                            cx.notify();
                        }
                    }))
                    .child(compact_el)
                    .child(
                        div()
                            .id("sidebar-compact-resize-handle")
                            .absolute()
                            .top_0()
                            .right_0()
                            .w(px(6.0))
                            .h_full()
                            .cursor_col_resize()
                            .flex()
                            .items_center()
                            .justify_end()
                            .hover(move |s| s.bg(resize_hover))
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, _w, cx| {
                                cx.stop_propagation();
                                if ev.click_count >= 2 {
                                    this.reset_openbot_width();
                                    this.is_resizing = false;
                                    this.resize_drag_start_x = None;
                                } else {
                                    this.is_resizing = true;
                                    this.resize_drag_start_x = Some(f32::from(ev.position.x));
                                    this.resize_start_width = sidebar_width_px;
                                }
                                cx.notify();
                            }))
                            .when(is_resizing_now, |h| {
                                h.child(div().w(px(2.0)).h_full().bg(resize_active))
                            }),
                    )
                    .into_any_element();
            }
            return render_collapsed_gemini_sidebar_with_drop(
                &nav_snapshot,
                &rail_dialogs,
                self.is_loading_dialogs,
                row_active_id,
                self.hovered_rail_item,
                self.hovered_rail_dialog_id,
                self.has_leading_app_sidebar,
                &palette,
                &lang_id,
                cx,
                |this, action, cx| this.handle_unified_action(action, cx),
                |this, did, payload, cx| {
                    this.close_openbot_popovers();
                    this.pending_drop_tab_to_chat = Some((payload, did));
                    cx.notify();
                },
            );
        }

        let use_inline_search =
            is_search_focused && (!is_openbot || active_search_cat.eq_ignore_ascii_case("Apps"));

        let categorized_results = if use_inline_search {
            self.categorized_search_results()
        } else {
            Vec::new()
        };

        let top_bar: Option<AnyElement> = if is_openbot {
            if self.external_topbar_hosted {
                None
            } else {
                Some(render_openbot_sidebar_topbar(
                    self.can_navigate_back,
                    self.can_navigate_forward,
                    false,
                    false,
                    &palette,
                    cx,
                    |this, cx| this.handle_unified_action(UnifiedSidebarAction::NavigateBack, cx),
                    |this, cx| this.handle_unified_action(UnifiedSidebarAction::NavigateForward, cx),
                    |this, cx| {
                        this.handle_unified_action(UnifiedSidebarAction::ToggleOpenBotCompact, cx)
                    },
                ))
            }
        } else {
            Some(render_expanded_gemini_top_bar(
                &nav_snapshot,
                is_plus_open || creation_modal.is_some(),
                self.hovered_rail_item,
                self.has_leading_app_sidebar,
                &palette,
                &lang_id,
                cx,
                |this, action, cx| this.handle_unified_action(action, cx),
            ))
        };

        let search_bar = if is_openbot {
            render_openbot_sidebar_search_row(
                self.external_topbar_hosted,
                self.list_filter.is_active(),
                self.is_filter_menu_open,
                self.is_new_menu_open,
                &palette,
                &lang_id,
                cx,
                |this, action, cx| this.handle_unified_action(action, cx),
            )
        } else {
            render_expanded_gemini_search_bar(
                &query,
                is_search_focused,
                &palette,
                &lang_id,
                cx,
                |this, action, cx| this.handle_unified_action(action, cx),
            )
        };

        let community_pill = (!use_inline_search && !self.has_leading_app_sidebar).then(|| {
            render_expanded_community_entry_pill(
                &nav_snapshot,
                &palette,
                &lang_id,
                cx,
                |this, action, cx| this.handle_unified_action(action, cx),
            )
        });
        // Defect D2 fix: suppress duplicate bottom account/settings footer when PageRail is active.
        let footer = self.renders_embedded_account_footer().then(|| {
            render_expanded_gemini_footer(
                &nav_snapshot,
                self.has_leading_app_sidebar,
                &palette,
                &lang_id,
                cx,
                |this, action, cx| this.handle_unified_action(action, cx),
            )
        });

        let plus_dropdown = if is_plus_open && !palette.is_apple_style() {
            Some(render_plus_dropdown(
                &palette,
                &lang_id,
                cx,
                |this, cx| {
                    this.is_plus_menu_open = false;
                    cx.notify();
                },
                |this, kind, cx| {
                    this.open_add_contact_modal(kind);
                    cx.notify();
                },
                |this, cx| {
                    this.open_create_group_modal();
                    cx.notify();
                },
                |this, cx| {
                    this.is_plus_menu_open = false;
                    this.pending_open_new_channel = true;
                    cx.notify();
                },
                |this, cx| {
                    this.open_contacts_modal();
                    cx.notify();
                },
            ))
        } else {
            None
        };

        let openbot_new_menu = (is_openbot && self.is_new_menu_open).then(|| {
            render_openbot_new_menu_popover(
                self.external_topbar_hosted,
                &palette,
                &lang_id,
                cx,
                |this, action, cx| this.handle_unified_action(action, cx),
            )
        });

        let openbot_filter_menu = (is_openbot && self.is_filter_menu_open).then(|| {
            let counts = self.filter_counts();
            let filter_copy = self.list_filter;
            render_openbot_filter_menu_popover(
                &filter_copy,
                counts,
                self.external_topbar_hosted,
                &palette,
                &lang_id,
                cx,
                |this, show, cx| {
                    this.list_filter.show = show;
                    cx.notify();
                },
                |this, key, cx| {
                    match key {
                        "unread" => this.list_filter.unread_only = !this.list_filter.unread_only,
                        "working" => {
                            this.list_filter.working_only = !this.list_filter.working_only
                        }
                        "muted" => this.list_filter.muted_only = !this.list_filter.muted_only,
                        _ => {}
                    }
                    cx.notify();
                },
                |this, order, cx| {
                    this.list_filter.sort_order = order;
                    cx.notify();
                },
                |this, cx| {
                    this.list_filter.clear();
                    this.is_filter_menu_open = false;
                    cx.notify();
                },
                |this, cx| {
                    this.is_filter_menu_open = false;
                    cx.notify();
                },
            )
        });

        let openbot_tabs_edit_menu = (is_openbot && self.is_tabs_edit_menu_open).then(|| {
            let folders_list = self.folders.clone();
            let hidden = self.hidden_tab_ids.clone();
            render_openbot_tabs_edit_popover(
                &folders_list,
                &hidden,
                self.external_topbar_hosted,
                &palette,
                &lang_id,
                cx,
                |this, tab_id, cx| {
                    this.toggle_tab_visibility(tab_id);
                    cx.notify();
                },
                |this, cx| {
                    this.is_tabs_edit_menu_open = false;
                    cx.notify();
                },
            )
        });

        let search_panel = if use_inline_search {
            let peers_list = self.top_peers.entries.clone();
            let scope_ui = self.search_in_ui.clone();
            Some(render_search_panel(
                &active_search_cat,
                &active_search_tag,
                &peers_list,
                &scope_ui,
                &palette,
                &lang_id,
                cx,
                |this, cid, cx| {
                    this.select_search_category(cid);
                    cx.notify();
                },
                |this, tid, cx| {
                    this.select_search_tag(tid);
                    cx.notify();
                },
                |this, pid, cx| {
                    this.search_focused = false;
                    this.select_dialog_from_user(pid);
                    cx.notify();
                },
                |this, cx| {
                    this.search_in_ui.clear_scope();
                    cx.notify();
                },
            ))
        } else {
            None
        };

        let suggestion_bar = {
            let sug_ui = self.suggestions.clone();
            render_suggestion_bar(&sug_ui, &palette, cx, |this, cx| {
                this.suggestions.dismiss_current(&mut this.suggestion_manager);
                cx.notify();
            })
        };

        let stories_strip = {
            let stories_ui = self.stories.clone();
            let show_add = self.stories_tray_enabled;
            render_stories_strip_interactive(
                &stories_ui,
                show_add,
                &palette,
                &lang_id,
                cx,
                |this, cx| {
                    this.stories.toggle_expanded();
                    cx.notify();
                },
                |this, cx| {
                    this.pending_open_create_story = true;
                    cx.notify();
                },
                |this, sid, peer, cx| {
                    this.story_clicked_user_id = Some(sid);
                    this.story_clicked_peer = Some(peer);
                    this.stories.active_story_id = Some(sid);
                    cx.notify();
                },
                |this, cx| {
                    this.story_clicked_user_id = Some(0);
                    this.story_clicked_peer =
                        Some("__fabushi_open_global_moments__".to_string());
                    cx.notify();
                },
            )
        };

        let openbot_tabs_layout =
            crate::views::sidebar::dialogs_overlays::compute_openbot_sidebar_tabs_layout(
                self.is_collapsed,
                self.is_sidebar_closed,
                use_inline_search,
                &active_folder,
                self.is_tabs_edit_menu_open,
                &palette,
            );
        let folder_tabs = if !use_inline_search {
            if is_openbot && openbot_tabs_layout.visible {
                let folders_list = self.folders.clone();
                let hidden = self.hidden_tab_ids.clone();
                Some(render_openbot_sidebar_tabs(
                    &folders_list,
                    total_dialog_unread,
                    &active_folder,
                    &hidden,
                    openbot_tabs_layout.sliders_menu_open,
                    &palette,
                    &lang_id,
                    cx,
                    |this, fname, cx| {
                        this.select_folder(fname);
                        cx.notify();
                    },
                    |this, cx| {
                        this.handle_unified_action(UnifiedSidebarAction::ToggleTabsEditMenu, cx);
                    },
                ))
            } else if self.folders.len() > 1 {
                let folders_list = self.folders.clone();
                Some(render_folder_tabs_strip(
                    &folders_list,
                    &active_folder,
                    &palette,
                    &lang_id,
                    cx,
                    |this, fname, cx| {
                        this.select_folder(fname);
                        cx.notify();
                    },
                ))
            } else {
                None
            }
        } else {
            None
        };

        let scroll_children: Vec<AnyElement> = if use_inline_search {
            let q_lower = query.trim().to_lowercase();
            let show_apps_catalog = active_search_cat.eq_ignore_ascii_case("Apps")
                || q_lower.contains("botfather")
                || query.contains("机器人之父")
                || query.contains("小程序")
                || q_lower.contains("miniapp");
            let mut items: Vec<AnyElement> = Vec::new();
            if show_apps_catalog {
                items.extend(render_apps_catalog_section_with_recent(
                    &query,
                    &self.recent_mini_apps,
                    &self.catalog_mini_apps,
                    &palette,
                    &lang_id,
                    cx,
                    |this, cx| {
                        this.search_focused = false;
                        this.pending_open_botfather = true;
                        cx.notify();
                    },
                    |this, app, cx| {
                        this.search_focused = false;
                        this.pending_open_bot_profile = Some(app.bot_username);
                        cx.notify();
                    },
                ));
            }
            if !categorized_results.is_empty() || items.is_empty() {
                items.extend(render_search_results_list(
                    &query,
                    categorized_results,
                    &palette,
                    &lang_id,
                    cx,
                    |this, cid, cx| {
                        this.search_focused = false;
                        if this.dialogs.iter().any(|d| d.id == cid) {
                            this.select_dialog_from_user(cid);
                        } else if let Some(hit) = this
                            .remote_search_results
                            .iter()
                            .find(|r| r.chat_id == cid)
                            .cloned()
                        {
                            if hit.title.eq_ignore_ascii_case("BotFather")
                                || hit.subtitle.to_lowercase().contains("@botfather")
                            {
                                this.pending_open_botfather = true;
                            } else {
                                this.pending_open_search_hit = Some(hit);
                            }
                        } else {
                            this.select_dialog_from_user(cid);
                        }
                        cx.notify();
                    },
                ));
            }
            if palette.is_apple_style() {
                vec![div()
                    .w_full()
                    .px(px(palette.scaled_px(8.0)))
                    .py(px(palette.scaled_px(4.0)))
                    .flex()
                    .flex_col()
                    .children(items)
                    .into_any_element()]
            } else {
                items
            }
        } else {
            let is_apple = palette.is_apple_style();
            let is_default_all = active_folder == "All" && query.trim().is_empty();
            let active_cf_pinned: HashSet<i64> = self
                .custom_folders
                .iter()
                .find(|cf| cf.title == active_folder)
                .map(|cf| cf.pinned_chats.iter().copied().collect())
                .unwrap_or_default();
            let archived_set: HashSet<u64> = self.archived_ids.iter().copied().collect();
            let show_pinned_grid = is_apple && query.trim().is_empty();
            let mut archived: Vec<DialogItemModel> = Vec::new();
            let mut pinned_grid_items: Vec<(DialogItemModel, SidebarDialogMeta)> = Vec::new();
            let mut main_pinned: Vec<std::borrow::Cow<'_, DialogItemModel>> = Vec::new();
            let mut main_regular: Vec<std::borrow::Cow<'_, DialogItemModel>> = Vec::new();

            for d in self.filtered_dialogs() {
                let folder_pinned = active_cf_pinned.contains(&(d.id as i64));
                let effective_pinned = d.is_pinned || folder_pinned;
                let is_archived = archived_set.contains(&d.id);
                if is_default_all && is_archived {
                    let mut item = d.clone();
                    if folder_pinned {
                        item.is_pinned = true;
                    }
                    archived.push(item);
                } else if effective_pinned {
                    if show_pinned_grid && !is_archived && pinned_grid_items.len() < 9 {
                        let mut item = d.clone();
                        if folder_pinned {
                            item.is_pinned = true;
                        }
                        let meta = self.dialog_meta(&item);
                        pinned_grid_items.push((item, meta));
                    } else if folder_pinned && !d.is_pinned {
                        let mut item = d.clone();
                        item.is_pinned = true;
                        main_pinned.push(std::borrow::Cow::Owned(item));
                    } else {
                        main_pinned.push(std::borrow::Cow::Borrowed(d));
                    }
                } else {
                    main_regular.push(std::borrow::Cow::Borrowed(d));
                }
            }

            let mut scroll_sections: Vec<AnyElement> = Vec::new();
            if is_apple {
                if let Some(pinned_grid) = render_pinned_chats_grid_localized_with_drop(
                    &pinned_grid_items,
                    row_active_id,
                    &palette,
                    &lang_id,
                    cx,
                    |this, did, cx| {
                        this.close_openbot_popovers();
                        this.search_focused = false;
                        this.select_dialog_from_user(did);
                        cx.notify();
                    },
                    |this, did, pos, cx| {
                        this.close_openbot_popovers();
                        this.context_menu = Some((did, pos));
                        cx.notify();
                    },
                    |this, did, payload, cx| {
                        this.close_openbot_popovers();
                        this.pending_drop_tab_to_chat = Some((payload, did));
                        cx.notify();
                    },
                ) {
                    scroll_sections.push(pinned_grid);
                }
            }

            let render_pending_creation_standin =
                |pending: &crate::views::chat_sidebar::PendingComposeCreation| -> AnyElement {
                    let row_bg = if palette.mode.is_dark() {
                        TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.08)
                    } else {
                        TdesktopThemePalette::rgba_with_alpha(0x1C1C1C, 0.08)
                    };
                    let avatar_bg = if palette.mode.is_dark() {
                        TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.12)
                    } else {
                        TdesktopThemePalette::rgba_with_alpha(0x1C1C1C, 0.10)
                    };
                    let icon_kind = if pending.recipients.len() >= 2 {
                        IconName::GroupUsers
                    } else {
                        IconName::ContactsUsers
                    };
                    div()
                        .id("sidebar-compose-creating-row")
                        .h(px(palette.scaled_px(54.0)))
                        .flex_shrink_0()
                        .w_full()
                        .px(px(palette.scaled_px(10.0)))
                        .py(px(palette.scaled_px(6.0)))
                        .rounded(px(palette.scaled_px(10.0)))
                        .bg(row_bg)
                        .opacity(0.86)
                        .flex()
                        .items_center()
                        .gap(px(palette.scaled_px(10.0)))
                        .child(
                            div()
                                .w(px(palette.scaled_px(36.0)))
                                .h(px(palette.scaled_px(36.0)))
                                .rounded_full()
                                .flex_shrink_0()
                                .bg(avatar_bg)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(tg_icon(
                                    icon_kind,
                                    palette.scaled_px(17.0),
                                    palette.text_secondary,
                                )),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .justify_center()
                                .gap(px(palette.scaled_px(2.0)))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(palette.scaled_px(13.5)))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(palette.text_primary))
                                        .child(pending.title.clone()),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(palette.scaled_px(12.0)))
                                        .text_color(rgb(palette.text_secondary))
                                        .child(tr_str(&lang_id, "创建中…", "Creating…")),
                                ),
                        )
                        .into_any_element()
                };

            let has_any_dialog = !pinned_grid_items.is_empty()
                || !archived.is_empty()
                || !main_pinned.is_empty()
                || !main_regular.is_empty()
                || pending_creation.is_some();
            let show_chats_section_header = is_apple && has_any_dialog && query.trim().is_empty();

            let mut list: Vec<AnyElement> = Vec::new();
            if let Some(arch_header) = render_archived_header_row(
                &archived,
                self.is_archived_expanded,
                &palette,
                &lang_id,
                cx,
                |this, cx| {
                    this.is_archived_expanded = !this.is_archived_expanded;
                    cx.notify();
                },
            ) {
                list.push(arch_header);
            }

            let is_narrow = sidebar_width_px <= OPENBOT_HIDE_TIMESTAMP_WIDTH;
            let default_row_stride_px = if is_apple {
                palette.scaled_px(ROW_HEIGHT) + 2.0
            } else {
                palette.scaled_px(ROW_HEIGHT)
            };
            let topic_subrow_h = if is_apple {
                OPENBOT_THREAD_SUBROW_HEIGHT_PX
            } else {
                34.0
            };
            let standin_row_h = palette.scaled_px(54.0);
            let dialog_row_stride = |chat_id: u64| -> f32 {
                if is_apple {
                    default_row_stride_px
                } else {
                    let is_forum_with_topics = self
                        .forum_topics
                        .get(&chat_id)
                        .is_some_and(|t| !t.topics.is_empty());
                    let base = if is_forum_with_topics && !is_narrow {
                        80.0
                    } else {
                        ROW_HEIGHT
                    };
                    palette.scaled_px(base)
                }
            };

            let main_pinned_len = main_pinned.len();
            let total_main = main_pinned_len + main_regular.len();
            let est_slots = total_main
                + if self.is_archived_expanded {
                    archived.len()
                } else {
                    0
                }
                + 2;
            let mut slots: Vec<SidebarVirtualSlot> = Vec::with_capacity(est_slots);
            let mut slot_heights: Vec<f32> = Vec::with_capacity(est_slots);

            if self.is_archived_expanded {
                for (archived_idx, item) in archived.iter().enumerate() {
                    slots.push(SidebarVirtualSlot::ArchivedDialog { archived_idx });
                    slot_heights.push(dialog_row_stride(item.id));
                }
            }

            let mut standin_inserted = false;
            for (combined_idx, item_cow) in main_pinned.iter().chain(main_regular.iter()).enumerate()
            {
                let item = item_cow.as_ref();
                if !standin_inserted && !item.is_pinned && pending_creation.is_some() {
                    slots.push(SidebarVirtualSlot::PendingCreationStandin);
                    slot_heights.push(standin_row_h);
                    standin_inserted = true;
                }
                slots.push(SidebarVirtualSlot::MainDialog { combined_idx });
                slot_heights.push(dialog_row_stride(item.id));
                if self.expanded_forum_id == Some(item.id) {
                    let topic_count_opt = self
                        .forum_topics
                        .get(&item.id)
                        .map(|t| t.topics.len())
                        .or_else(|| self.forum_chat_ids.contains(&item.id).then_some(0));
                    if let Some(topic_count) = topic_count_opt {
                        let subtree_h = (topic_count + 2) as f32 * topic_subrow_h
                            + if is_apple { 0.0 } else { 1.0 };
                        slots.push(SidebarVirtualSlot::ForumTopicsSubtree { combined_idx });
                        slot_heights.push(subtree_h);
                    }
                }
            }
            if !standin_inserted && pending_creation.is_some() {
                slots.push(SidebarVirtualSlot::PendingCreationStandin);
                slot_heights.push(standin_row_h);
            }

            let mut prefix_offset_px = 0.0_f32;
            if is_apple && !pinned_grid_items.is_empty() {
                let grid =
                    compute_openbot_pinned_grid_layout(pinned_grid_items.len(), false, &palette);
                if grid.visible {
                    let shown_count = pinned_grid_items.len().min(9);
                    let pinned_rows = shown_count.div_ceil(grid.columns.max(1));
                    let tiles_h = (pinned_rows as f32) * grid.tile_h_px
                        + (pinned_rows.saturating_sub(1) as f32) * grid.gap_px;
                    prefix_offset_px += 32.0 + tiles_h;
                }
            }
            if is_apple {
                prefix_offset_px += palette.scaled_px(4.0);
                if show_chats_section_header {
                    prefix_offset_px += 26.0;
                }
            }
            if !archived.is_empty() {
                prefix_offset_px += 56.0;
            }

            let scroll_top_px = (-f32::from(dialogs_scroll_handle.offset().y)).max(0.0);
            let measured_vp_h = f32::from(dialogs_scroll_handle.bounds().size.height);
            let viewport_h_px = if measured_vp_h.is_finite() && measured_vp_h > 40.0 {
                measured_vp_h
            } else {
                f32::from(window.viewport_size().height).max(600.0)
            };
            let overscan_px = default_row_stride_px * SIDEBAR_OVERSCAN_ROWS as f32;
            let visible = compute_sidebar_visible_window(
                &slot_heights,
                scroll_top_px,
                prefix_offset_px,
                viewport_h_px,
                overscan_px,
            );

            if visible.top_spacer_px > 0.0 {
                list.push(
                    div()
                        .w_full()
                        .h(px(visible.top_spacer_px))
                        .flex_shrink_0()
                        .into_any_element(),
                );
            }

            let selected_topic = self.selected_topic_id;
            for &slot in &slots[visible.start_idx..visible.end_idx] {
                match slot {
                    SidebarVirtualSlot::ArchivedDialog { archived_idx } => {
                        let item = &archived[archived_idx];
                        let meta = self.dialog_meta(item);
                        list.push(render_sidebar_dialog_row(
                            item,
                            archived_idx,
                            row_active_id,
                            sidebar_width_px,
                            &meta,
                            &palette,
                            &lang_id,
                            cx,
                        ));
                    }
                    SidebarVirtualSlot::PendingCreationStandin => {
                        if let Some(ref pending) = pending_creation {
                            list.push(render_pending_creation_standin(pending));
                        }
                    }
                    SidebarVirtualSlot::MainDialog { combined_idx } => {
                        let item = if combined_idx < main_pinned_len {
                            main_pinned[combined_idx].as_ref()
                        } else {
                            main_regular[combined_idx - main_pinned_len].as_ref()
                        };
                        let meta = self.dialog_meta(item);
                        list.push(render_sidebar_dialog_row(
                            item,
                            combined_idx,
                            row_active_id,
                            sidebar_width_px,
                            &meta,
                            &palette,
                            &lang_id,
                            cx,
                        ));
                    }
                    SidebarVirtualSlot::ForumTopicsSubtree { combined_idx } => {
                        let item = if combined_idx < main_pinned_len {
                            main_pinned[combined_idx].as_ref()
                        } else {
                            main_regular[combined_idx - main_pinned_len].as_ref()
                        };
                        let meta = self.dialog_meta(item);
                        if let Some(ref topics_ui) = meta.topics {
                            list.push(render_forum_topics_subtree(
                                topics_ui,
                                selected_topic,
                                &palette,
                                &lang_id,
                                cx,
                                |this, fid, tid, cx| {
                                    let topic_opt = (tid > 0).then_some(tid);
                                    this.selected_topic_id = topic_opt.map(|t| (fid, t));
                                    this.pending_forum_action = Some(
                                        crate::views::chat_sidebar::SidebarForumAction::SelectTopic {
                                            chat_id: fid,
                                            topic_id: topic_opt,
                                        },
                                    );
                                    this.select_dialog_from_user(fid);
                                    cx.notify();
                                },
                                |this, fid, tid, cx| {
                                    this.pending_forum_action = Some(
                                        crate::views::chat_sidebar::SidebarForumAction::OpenEditTopic {
                                            chat_id: fid,
                                            topic_id: tid,
                                        },
                                    );
                                    cx.notify();
                                },
                                |this, fid, cx| {
                                    this.pending_forum_action = Some(
                                        crate::views::chat_sidebar::SidebarForumAction::OpenCreateTopic {
                                            chat_id: fid,
                                        },
                                    );
                                    cx.notify();
                                },
                            ));
                        }
                    }
                }
            }

            if visible.bottom_spacer_px > 0.0 {
                list.push(
                    div()
                        .w_full()
                        .h(px(visible.bottom_spacer_px))
                        .flex_shrink_0()
                        .into_any_element(),
                );
            }

            if !has_any_dialog {
                if self.is_loading_dialogs && query.trim().is_empty() {
                    let is_dark = palette.mode.is_dark();
                    let primary_skel = if is_dark {
                        TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.11)
                    } else {
                        TdesktopThemePalette::rgba_with_alpha(0x000000, 0.08)
                    };
                    let secondary_skel = if is_dark {
                        TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.065)
                    } else {
                        TdesktopThemePalette::rgba_with_alpha(0x000000, 0.05)
                    };
                    let rows_spec: [(f32, f32, f32); 7] = [
                        (104.0, 154.0, 0.96),
                        (128.0, 126.0, 0.85),
                        (92.0, 166.0, 0.74),
                        (118.0, 140.0, 0.62),
                        (98.0, 118.0, 0.50),
                        (132.0, 148.0, 0.38),
                        (86.0, 130.0, 0.26),
                    ];
                    let avatar_sz = palette.scaled_px(if is_apple { 42.0 } else { 44.0 });
                    let row_h = palette.scaled_px(if is_apple { 58.0 } else { 62.0 });
                    let pulse_alpha =
                        crate::views::conversation_stage::compute_low_power_pulse_opacity(
                            crate::components::bloub_avatar::live_avatar::avatar_clock_ms(),
                            1200,
                            0.48,
                            4,
                            window,
                            cx,
                        );
                    list.push(
                        div()
                            .id("sidebar-loading-dialogs-skeleton")
                            .w_full()
                            .flex()
                            .flex_col()
                            .opacity(pulse_alpha)
                            .children(rows_spec.into_iter().map(move |(title_w, preview_w, fade)| {
                                div()
                                    .w_full()
                                    .h(px(row_h))
                                    .px(px(palette.scaled_px(10.0)))
                                    .flex()
                                    .items_center()
                                    .gap(px(palette.scaled_px(11.0)))
                                    .opacity(fade)
                                    .child(
                                        div()
                                            .w(px(avatar_sz))
                                            .h(px(avatar_sz))
                                            .rounded_full()
                                            .flex_shrink_0()
                                            .bg(primary_skel),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .flex_col()
                                            .gap(px(palette.scaled_px(8.0)))
                                            .child(
                                                div()
                                                    .w_full()
                                                    .flex()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap(px(8.0))
                                                    .child(
                                                        div()
                                                            .w(px(palette.scaled_px(title_w)))
                                                            .max_w(px(148.0))
                                                            .h(px(palette.scaled_px(11.0)))
                                                            .rounded_full()
                                                            .bg(primary_skel),
                                                    )
                                                    .child(
                                                        div()
                                                            .w(px(palette.scaled_px(30.0)))
                                                            .h(px(palette.scaled_px(9.0)))
                                                            .rounded_full()
                                                            .flex_shrink_0()
                                                            .bg(secondary_skel),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .w(px(palette.scaled_px(preview_w)))
                                                    .max_w_full()
                                                    .h(px(palette.scaled_px(9.5)))
                                                    .rounded_full()
                                                    .bg(secondary_skel),
                                            ),
                                    )
                            }))
                            .into_any_element(),
                    );
                } else if !self.is_authenticated {
                    list.push(render_guest_sidebar_empty_state(
                        &palette,
                        &lang_id,
                        self.on_login_requested.clone(),
                    ));
                } else {
                    let empty = compute_sidebar_empty_state_layout(0, &palette, &lang_id);
                    let ob = palette.openbot_palette();
                    let mut empty_card = div()
                        .id("sidebar-empty-dialogs-state")
                        .w_full()
                        .py(px(40.0))
                        .px(px(16.0))
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(10.0))
                        .child(tg_icon(IconName::FolderChat, 32.0, palette.text_secondary))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(palette.text_primary))
                                .child(empty.title),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(rgb(palette.text_secondary))
                                .child(empty.subtitle),
                        );
                    if is_apple && empty.visible {
                        empty_card = empty_card.child(
                            div()
                                .id("sidebar-empty-create-first-agent")
                                .mt(px(4.0))
                                .px(px(14.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(ob.surface_light())
                                .cursor_pointer()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_on_light())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.pending_open_create_agent_studio = true;
                                        cx.notify();
                                    }),
                                )
                                .child(empty.cta_label),
                        );
                    }
                    list.push(empty_card.into_any_element());
                }
            }

            if !list.is_empty() {
                if is_apple {
                    let is_dark = palette.mode.is_dark();
                    let section_muted = if is_dark { rgb(0x787880) } else { rgb(0x82828B) };
                    let section_hover_bg = if is_dark { rgb(0x212124) } else { rgb(0xEFEFF3) };
                    let section_hover_fg = if is_dark { rgb(0xECECF2) } else { rgb(0x18181A) };
                    scroll_sections.push(
                        div()
                            .w_full()
                            .px(px(palette.scaled_px(8.0)))
                            .py(px(palette.scaled_px(4.0)))
                            .flex()
                            .flex_col()
                            .when(show_chats_section_header, |col| {
                                col.child(
                                    div()
                                        .id("sidebar-chats-section-header")
                                        .w_full()
                                        .h(px(24.0))
                                        .px(px(4.0))
                                        .mb(px(2.0))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(section_muted)
                                                .child(tr_str(&lang_id, "对话", "Chats")),
                                        )
                                        .child(
                                            div()
                                                .id("sidebar-chats-section-plus-btn")
                                                .cursor_pointer()
                                                .w(px(20.0))
                                                .h(px(20.0))
                                                .rounded_full()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(px(14.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(section_muted)
                                                .hover(move |s| {
                                                    s.bg(section_hover_bg).text_color(section_hover_fg)
                                                })
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _ev, _w, cx| {
                                                        cx.stop_propagation();
                                                        this.handle_unified_action(
                                                            UnifiedSidebarAction::ToggleNewMenu,
                                                            cx,
                                                        );
                                                    }),
                                                )
                                                .child("+"),
                                        ),
                                )
                            })
                            .children(list)
                            .into_any_element(),
                    );
                } else {
                    scroll_sections.extend(list);
                }
            }
            scroll_sections
        };

        let ctx_menu_overlay = if let Some((ctx_id, anchor)) = self.context_menu {
            let (is_pinned, is_muted, has_unread) = self
                .dialogs
                .iter()
                .find(|d| d.id == ctx_id)
                .map(|d| {
                    (
                        d.is_pinned,
                        d.is_muted,
                        d.unread_count > 0 || self.unread_marked_ids.contains(&ctx_id),
                    )
                })
                .unwrap_or((false, false, false));
            let is_archived = self.archived_ids.contains(&ctx_id);
            Some(render_dialog_context_menu(
                ctx_id,
                anchor,
                is_pinned,
                is_muted,
                is_archived,
                has_unread,
                &palette,
                &lang_id,
                cx,
                |this, action, cx| {
                    this.apply_context_action(action);
                    cx.notify();
                },
                |this, cx| {
                    this.context_menu = None;
                    cx.notify();
                },
            ))
        } else {
            None
        };

        let _ = (contact_kind, active_field, &primary_val, &secondary_val, &tertiary_val);
        let is_dark = palette.mode.is_dark();
        let resize_hover = if is_apple {
            if is_dark { rgb(0x36363A) } else { rgb(0xD4D4DC) }
        } else {
            rgb(palette.accent)
        };
        let border_col = if is_apple {
            if is_dark {
                rgb(0x29292A)
            } else {
                rgb(0xE3E3E8)
            }
        } else {
            rgb(palette.border_fg)
        };
        let scaled_sidebar_width = if is_openbot {
            sidebar_width_px
        } else {
            palette.scaled_px(self.width).min(460.0)
        };
        div()
            .relative()
            .w(px(scaled_sidebar_width))
            .flex_shrink_0()
            .h_full()
            .overflow_hidden()
            .bg(if is_apple {
                if is_dark { rgb(0x181819) } else { rgb(0xF5F5F7) }
            } else {
                rgb(palette.dialogs_bg)
            })
            .border_r_1()
            .border_color(border_col)
            .flex()
            .flex_col()
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _w, cx| {
                if this.is_resizing {
                    if let Some(start_x) = this.resize_drag_start_x {
                        let dx = f32::from(ev.position.x) - start_x;
                        if is_openbot {
                            this.apply_openbot_drag_width(this.resize_start_width + dx);
                        } else {
                            this.set_width(this.resize_start_width + dx);
                        }
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _ev: &MouseUpEvent, _w, cx| {
                if this.is_resizing {
                    this.is_resizing = false;
                    this.resize_drag_start_x = None;
                    this.pending_persist_openbot_width = true;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .id("sidebar-resize-handle")
                    .absolute()
                    .top_0()
                    .right_0()
                    .w(px(6.0))
                    .h_full()
                    .cursor_col_resize()
                    .flex()
                    .items_center()
                    .justify_end()
                    .hover(move |s| s.bg(resize_hover))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, _w, cx| {
                        cx.stop_propagation();
                        if ev.click_count >= 2 {
                            if is_openbot {
                                this.reset_openbot_width();
                            } else {
                                this.reset_width();
                            }
                            this.is_resizing = false;
                            this.resize_drag_start_x = None;
                        } else {
                            this.is_resizing = true;
                            this.resize_drag_start_x = Some(f32::from(ev.position.x));
                            this.resize_start_width = scaled_sidebar_width;
                        }
                        cx.notify();
                    }))
                    .when(self.is_resizing, |h| {
                        h.child(div().w(px(2.0)).h_full().bg(ob.accent()))
                    }),
            )
            .when_some(top_bar, |el, bar| el.child(bar))
            .child(search_bar)
            .when_some(community_pill, |el, pill| el.child(pill))
            .when_some(search_panel, |el, panel| el.child(panel))
            .when_some(suggestion_bar, |el, bar| el.child(bar))
            .when_some(stories_strip, |el, strip| el.child(strip))
            .when_some(folder_tabs, |el, tabs| el.child(tabs))
            .child(
                div()
                    .id("sidebar-dialogs-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .overflow_y_scroll()
                    .track_scroll(&dialogs_scroll_handle)
                    .flex()
                    .flex_col()
                    .children(scroll_children),
            )
            .when_some(footer, |el, f| el.child(f))
            .when_some(plus_dropdown, |el, panel| el.child(panel))
            .when_some(openbot_new_menu, |el, panel| el.child(panel))
            .when_some(openbot_filter_menu, |el, panel| el.child(panel))
            .when_some(openbot_tabs_edit_menu, |el, panel| el.child(panel))
            .when_some(ctx_menu_overlay, |el, overlay| el.child(overlay))
            .into_any_element()
    }
}

#[cfg(test)]
mod sidebar_virtualization_tests {
    use super::{
        compute_sidebar_visible_window, ROW_HEIGHT, SIDEBAR_OVERSCAN_ROWS,
        SIDEBAR_VIRTUALIZE_MIN_ROWS,
    };

    #[std::prelude::v1::test]
    fn small_dialog_list_renders_all_rows_without_spacers() {
        let heights = vec![ROW_HEIGHT; SIDEBAR_VIRTUALIZE_MIN_ROWS];
        let w = compute_sidebar_visible_window(&heights, 200.0, 0.0, 600.0, ROW_HEIGHT * 6.0);
        assert_eq!(w.start_idx, 0);
        assert_eq!(w.end_idx, SIDEBAR_VIRTUALIZE_MIN_ROWS);
        assert_eq!(w.top_spacer_px, 0.0);
        assert_eq!(w.bottom_spacer_px, 0.0);
    }

    #[std::prelude::v1::test]
    fn large_dialog_list_culls_to_o1_window_and_preserves_exact_total_height() {
        let stride = ROW_HEIGHT + 2.0;
        let heights = vec![stride; 250];
        let total_h: f32 = heights.iter().sum();
        let viewport_h = 720.0;
        let overscan = stride * SIDEBAR_OVERSCAN_ROWS as f32;
        let prefix = 250.0;

        for scroll_top in [0.0, 120.0, 3200.0, 9600.0, 25000.0] {
            let w = compute_sidebar_visible_window(&heights, scroll_top, prefix, viewport_h, overscan);
            assert!(w.start_idx < w.end_idx);
            let rendered_count = w.end_idx - w.start_idx;
            assert!(
                rendered_count <= 26,
                "expected O(1) rendered rows at scroll_top={scroll_top}, got {rendered_count}"
            );
            let rendered_h: f32 = heights[w.start_idx..w.end_idx].iter().sum();
            let reconstructed = w.top_spacer_px + rendered_h + w.bottom_spacer_px;
            assert!(
                (reconstructed - total_h).abs() < 0.05,
                "height drift at scroll_top={scroll_top}: reconstructed={reconstructed} vs total={total_h}"
            );
        }
    }
}

