//! Upstream: Telegram/SourceFiles/info/global_media/info_global_media_inner_widget.h
//! Upstream: Telegram/SourceFiles/info/global_media/info_global_media_inner_widget.cpp
//! Subsystem: info | Feature ID: TCG-N23 | Disposition: gpui_ui_1to1

use gpui::*;
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedMediaType {
    Photo,
    Video,
    File,
    Audio,
    Link,
    RoundVoiceFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionAction {
    SelectAll,
    ClearSelection,
    DeleteSelected,
    ForwardSelected,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScrollToRequest {
    pub y: i32,
    pub min_height: i32,
}

#[derive(Debug, Clone)]
pub struct MediaItemEntry {
    pub id: u64,
    pub title: String,
    pub subtitle: String,
    pub media_type: SharedMediaType,
    pub height: i32,
}

#[derive(Debug, Clone)]
pub struct InfoGlobalMediaInnerWidgetGlobalMedia {
    pub media_type: SharedMediaType,
    pub search_query: String,
    pub items: Vec<MediaItemEntry>,
    pub selected_ids: HashSet<u64>,
    pub scroll_top: i32,
    pub viewport_height: i32,
    pub in_resize: bool,
}

impl InfoGlobalMediaInnerWidgetGlobalMedia {
    pub fn new(media_type: SharedMediaType) -> Self {
        Self {
            media_type,
            search_query: String::new(),
            items: Vec::new(),
            selected_ids: HashSet::new(),
            scroll_top: 0,
            viewport_height: 600,
            in_resize: false,
        }
    }

    pub fn set_search_query(&mut self, query: impl Into<String>) {
        self.search_query = query.into();
    }

    pub fn add_item(&mut self, item: MediaItemEntry) {
        self.items.push(item);
    }

    pub fn set_items(&mut self, items: Vec<MediaItemEntry>) {
        self.items = items;
    }

    pub fn list_height(&self) -> i32 {
        self.items.iter().map(|item| item.height).sum()
    }

    /// Upstream logic: `recountHeight`
    /// If listHeight > 0, empty illustration is hidden. Otherwise empty illustration height is counted.
    pub fn recount_height(&self) -> i32 {
        let lh = self.list_height();
        if lh > 0 {
            lh
        } else {
            // Upstream empty widget minimum height
            240
        }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn map_scroll_to_request(&self, item_y: i32) -> ScrollToRequest {
        ScrollToRequest {
            y: self.scroll_top + item_y,
            min_height: -1,
        }
    }

    pub fn select_item(&mut self, id: u64) {
        self.selected_ids.insert(id);
    }

    pub fn toggle_selection(&mut self, id: u64) {
        if self.selected_ids.contains(&id) {
            self.selected_ids.remove(&id);
        } else {
            self.selected_ids.insert(id);
        }
    }

    pub fn selection_action(&mut self, action: SelectionAction) {
        match action {
            SelectionAction::SelectAll => {
                self.selected_ids = self.items.iter().map(|it| it.id).collect();
            }
            SelectionAction::ClearSelection => {
                self.selected_ids.clear();
            }
            SelectionAction::DeleteSelected => {
                self.items.retain(|it| !self.selected_ids.contains(&it.id));
                self.selected_ids.clear();
            }
            SelectionAction::ForwardSelected => {
                // Keep selection for forward dialog dispatch
            }
        }
    }

    pub fn save_state(&self) -> (i32, Vec<u64>) {
        (self.scroll_top, self.selected_ids.iter().copied().collect())
    }

    pub fn restore_state(&mut self, state: (i32, Vec<u64>)) {
        self.scroll_top = state.0;
        self.selected_ids = state.1.into_iter().collect();
    }
}

impl Default for InfoGlobalMediaInnerWidgetGlobalMedia {
    fn default() -> Self {
        Self::new(SharedMediaType::Photo)
    }
}

impl Render for InfoGlobalMediaInnerWidgetGlobalMedia {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let is_empty = self.is_empty();
        let query = self.search_query.clone();

        let mut root = div().flex().flex_col().size_full().p(px(12.0));

        if is_empty {
            root =
                root.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .py(px(40.0))
                        .child(div().text_sm().text_color(rgb(0x707579)).child(
                            if query.is_empty() {
                                "No media files found".to_string()
                            } else {
                                format!("No results for \"{}\"", query)
                            },
                        )),
                );
        } else {
            root = root.child(div().flex().flex_col().gap(px(4.0)).children(
                self.items.iter().map(|item| {
                    let is_selected = self.selected_ids.contains(&item.id);
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .items_center()
                        .p(px(8.0))
                        .rounded(px(6.0))
                        .bg(if is_selected {
                            rgb(0x2b5278)
                        } else {
                            rgb(0x17212b)
                        })
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .child(div().text_sm().child(item.title.clone()))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(0x707579))
                                        .child(item.subtitle.clone()),
                                ),
                        )
                }),
            ));
        }

        root
    }
}
