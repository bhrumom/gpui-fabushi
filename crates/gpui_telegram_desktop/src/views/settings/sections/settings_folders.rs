use std::collections::HashMap;
use gpui::*;
use gpui::prelude::FluentBuilder;
use gpui_telegram_proto::contracts::{ChatFolderDto, FolderShareLinkDto};
use crate::i18n::tr_str;
use crate::theme::assets::{tg_icon_rgba, IconName};
use crate::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};
use crate::views::settings::settings_theme_ui::{
    settings_card, settings_container, settings_empty_state, settings_group_card,
    settings_section_block, settings_toggle_row,
};

/// Upstream counterpart: `Settings::Folders` (`settings_folders.cpp`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatFolderItem {
    pub id: i32,
    pub title: String,
    pub icon_name: String,
    pub included_peers_count: usize,
    pub excluded_peers_count: usize,
    pub unread_count: usize,
    pub is_removed: bool,
}

pub struct SettingsFoldersSections {
    pub folders: Vec<ChatFolderItem>,
    pub folder_dtos: Vec<ChatFolderDto>,
    pub available_chats: Vec<(i64, String)>,
    pub folder_links_by_id: HashMap<i64, Vec<FolderShareLinkDto>>,
    pub tags_enabled: bool,
    pub selected_folder_id: Option<i32>,
    pub is_visible: bool,
    pub context_description: String,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub pending_create_folder: bool,
    pub new_folder_title: String,
    pub is_editing_title: bool,
    pub import_link_input: String,
    pub is_editing_import_link: bool,
    pub ime_preedit: Option<String>,
    pub pending_created_folder: Option<(i32, String)>,
    pub pending_update_folder: Option<ChatFolderDto>,
    pub pending_reorder_folders: Option<Vec<ChatFolderDto>>,
    pub pending_deleted_folder_id: Option<i32>,
    pub pending_create_folder_link: Option<i64>,
    pub pending_delete_folder_link: Option<(i64, String)>,
    pub pending_import_folder_link: Option<String>,
    pub pending_copy_text: Option<String>,
    pub pending_prefs_sync: bool,
}

impl SettingsFoldersSections {
    pub fn new() -> Self {
        Self {
            folders: vec![
                ChatFolderItem { id: 1, title: "Unread".into(), icon_name: "folder_unread".into(), included_peers_count: 15, excluded_peers_count: 2, unread_count: 15, is_removed: false },
                ChatFolderItem { id: 2, title: "Work".into(), icon_name: "folder_work".into(), included_peers_count: 8, excluded_peers_count: 0, unread_count: 3, is_removed: false },
                ChatFolderItem { id: 3, title: "Personal".into(), icon_name: "folder_personal".into(), included_peers_count: 12, excluded_peers_count: 1, unread_count: 0, is_removed: false },
            ],
            folder_dtos: Vec::new(),
            available_chats: Vec::new(),
            folder_links_by_id: HashMap::new(),
            tags_enabled: false,
            selected_folder_id: Some(1),
            is_visible: false,
            context_description: "Create folders for different groups of chats and quickly switch between them.".into(),
            palette: TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3390ec, 14, 12),
            language_id: "en".into(),
            pending_create_folder: false,
            new_folder_title: String::new(),
            is_editing_title: false,
            import_link_input: String::new(),
            is_editing_import_link: false,
            ime_preedit: None,
            pending_created_folder: None,
            pending_update_folder: None,
            pending_reorder_folders: None,
            pending_deleted_folder_id: None,
            pending_create_folder_link: None,
            pending_delete_folder_link: None,
            pending_import_folder_link: None,
            pending_copy_text: None,
            pending_prefs_sync: false,
        }
    }

    pub fn new_live(palette: TdesktopThemePalette, language_id: &str) -> Self {
        Self {
            folders: Vec::new(),
            folder_dtos: Vec::new(),
            available_chats: Vec::new(),
            folder_links_by_id: HashMap::new(),
            tags_enabled: false,
            selected_folder_id: None,
            is_visible: true,
            context_description: tr_str(language_id, "为不同聊天分组创建文件夹，并在它们之间快速切换。", "Create folders for different groups of chats and quickly switch between them.").to_string(),
            palette,
            language_id: language_id.to_string(),
            pending_create_folder: false,
            new_folder_title: String::new(),
            is_editing_title: false,
            import_link_input: String::new(),
            is_editing_import_link: false,
            ime_preedit: None,
            pending_created_folder: None,
            pending_update_folder: None,
            pending_reorder_folders: None,
            pending_deleted_folder_id: None,
            pending_create_folder_link: None,
            pending_delete_folder_link: None,
            pending_import_folder_link: None,
            pending_copy_text: None,
            pending_prefs_sync: false,
        }
    }

    pub fn sync_folders(&mut self, folders: Vec<ChatFolderItem>) {
        self.folders = folders;
        if self.selected_folder_id.is_none()
            || !self
                .folders
                .iter()
                .any(|f| !f.is_removed && Some(f.id) == self.selected_folder_id)
        {
            self.selected_folder_id = self.folders.iter().find(|f| !f.is_removed).map(|f| f.id);
        }
    }

    pub fn sync_folder_dtos(&mut self, dtos: Vec<ChatFolderDto>, available_chats: Vec<(i64, String)>) {
        self.folder_dtos = dtos;
        self.available_chats = available_chats;
    }

    pub fn sync_folder_links(&mut self, folder_id: i64, links: Vec<FolderShareLinkDto>) {
        self.folder_links_by_id.insert(folder_id, links);
    }

    pub fn move_folder_by(&mut self, folder_id: i32, delta: isize) -> bool {
        let Some(pos) = self.folder_dtos.iter().position(|f| f.id == i64::from(folder_id)) else {
            return false;
        };
        let target = pos as isize + delta;
        if target < 0 || target >= self.folder_dtos.len() as isize {
            return false;
        }
        let target = target as usize;
        self.folder_dtos.swap(pos, target);
        for (i, dto) in self.folder_dtos.iter_mut().enumerate() {
            dto.sort_order = (i + 1) as i32;
        }
        if let (Some(p1), Some(p2)) = (
            self.folders.iter().position(|f| f.id == folder_id),
            self.folders.iter().position(|f| f.id == self.folder_dtos[pos].id as i32),
        ) {
            self.folders.swap(p1, p2);
        }
        self.pending_reorder_folders = Some(self.folder_dtos.clone());
        true
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) { self.palette = palette; }
    pub fn set_language(&mut self, language_id: impl Into<String>) {
        let lang = language_id.into();
        self.context_description = tr_str(
            &lang,
            "为不同聊天分组创建文件夹，并在它们之间快速切换。",
            "Create folders for different groups of chats and quickly switch between them.",
        )
        .to_string();
        self.language_id = lang;
    }
    pub fn toggle_visibility(&mut self) { self.is_visible = !self.is_visible; }
    pub fn text_context(&self) -> &str { &self.context_description }

    pub fn set_removed(&mut self, folder_id: i32) {
        if let Some(f) = self.folders.iter_mut().find(|f| f.id == folder_id) { f.is_removed = true; }
    }

    pub fn find(&self, folder_id: i32) -> Option<&ChatFolderItem> {
        self.folders.iter().find(|f| f.id == folder_id && !f.is_removed)
    }

    pub fn lng_filters_chats_count(&self, folder_id: i32) -> usize {
        self.find(folder_id).map(|f| f.included_peers_count).unwrap_or(0)
    }

    pub fn lng_filters_no_chats(&self, folder_id: i32) -> bool { self.lng_filters_chats_count(folder_id) == 0 }

    pub fn update_data(&mut self, folder_id: i32, new_title: String) {
        if let Some(folder) = self.folders.iter_mut().find(|f| f.id == folder_id) { folder.title = new_title; }
    }
}

impl Default for SettingsFoldersSections {
    fn default() -> Self { Self::new() }
}

impl Render for SettingsFoldersSections {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.language_id.clone();
        let active: Vec<ChatFolderItem> = self.folders.iter().filter(|f| !f.is_removed).cloned().collect();
        let active_len = active.len();
        let sel = self.selected_folder_id;
        let hover_bg = ob.hover();

        let is_editing_title = self.is_editing_title;
        let draft_title = self.new_folder_title.clone();
        let is_editing_import = self.is_editing_import_link;
        let import_draft = self.import_link_input.clone();

        let create_card = settings_card(pal)
            .py(px(14.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(36.0))
                            .px(px(12.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_control())
                            .border_1()
                            .border_color(if is_editing_title { ob.text_primary() } else { ob.border_hairline() })
                            .cursor_text()
                            .flex()
                            .items_center()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.is_editing_title = true;
                                    this.is_editing_import_link = false;
                                    crate::components::ui::notify_caret_activity();
                                    cx.notify();
                                }),
                            )
                            .child(crate::components::ui::render_unified_single_line_input(
                                &draft_title,
                                if is_editing_title { self.ime_preedit.as_deref() } else { None },
                                tr_str(&lang, "输入文件夹名称…", "Folder name..."),
                                is_editing_title,
                                false,
                                false,
                                13.0,
                                crate::components::ui::ImeAnchorKey::SettingsField,
                                &pal,
                            )),
                    )
                    .child(
                        div()
                            .h(px(36.0))
                            .px(px(14.0))
                            .rounded(px(8.0))
                            .bg(ob.surface_light())
                            .flex()
                            .items_center()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_on_light())
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                let next_id = this.folders.iter().map(|f| f.id).max().unwrap_or(0) + 1;
                                let title = if this.new_folder_title.trim().is_empty() {
                                    if this.language_id.starts_with("zh") {
                                        format!("分组 {}", next_id)
                                    } else {
                                        format!("Folder {}", next_id)
                                    }
                                } else {
                                    this.new_folder_title.trim().to_string()
                                };
                                this.folders.push(ChatFolderItem { id: next_id, title: title.clone(), icon_name: "folder".into(), included_peers_count: 0, excluded_peers_count: 0, unread_count: 0, is_removed: false });
                                this.selected_folder_id = Some(next_id);
                                this.new_folder_title.clear();
                                this.is_editing_title = false;
                                this.pending_create_folder = true;
                                this.pending_created_folder = Some((next_id, title));
                                cx.notify();
                            }))
                            .child(format!("+ {}", tr_str(&lang, "创建", "Create"))),
                    ),
            );

        let folder_list_el: AnyElement = if active.is_empty() {
            settings_card(pal)
                .child(settings_empty_state(
                    IconName::FolderAll,
                    tr_str(&lang, "尚未创建任何分组", "No custom folders configured yet."),
                    pal,
                ))
                .into_any_element()
        } else {
            let rows: Vec<AnyElement> = active
                .into_iter()
                .enumerate()
                .map(|(idx, folder)| {
                    let fid = folder.id;
                    let is_sel = sel == Some(fid);
                    div()
                        .w_full()
                        .min_h(px(54.0))
                        .px(px(16.0))
                        .py(px(10.0))
                        .when(is_sel, |el| el.bg(ob.bg_control_hover()))
                        .hover(move |s| s.bg(hover_bg))
                        .flex()
                        .flex_row()
                        .justify_between()
                        .items_center()
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| { this.selected_folder_id = Some(fid); cx.notify(); }))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(10.0))
                                .child(tg_icon_rgba(IconName::FolderChat, 15.0, ob.text_muted()))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(1.0))
                                        .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(ob.text_primary()).child(folder.title))
                                        .child(div().text_size(px(12.0)).text_color(ob.text_muted()).child(if lang.starts_with("zh") {
                                            format!("{} 个对话", folder.included_peers_count)
                                        } else {
                                            format!("{} chats", folder.included_peers_count)
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .when(folder.unread_count > 0, |el| {
                                    el.child(
                                        div()
                                            .px(px(7.0))
                                            .py(px(2.0))
                                            .rounded_full()
                                            .bg(ob.bg_control_active())
                                            .text_size(px(11.5))
                                            .text_color(ob.text_primary())
                                            .child(format!("{}", folder.unread_count)),
                                    )
                                })
                                .when(idx > 0, |el| {
                                    el.child(
                                        div()
                                            .px(px(5.0))
                                            .py(px(2.0))
                                            .rounded(px(5.0))
                                            .hover(move |s| s.bg(hover_bg))
                                            .text_size(px(11.5))
                                            .text_color(ob.text_muted())
                                            .cursor_pointer()
                                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                                this.move_folder_by(fid, -1);
                                                cx.notify();
                                            }))
                                            .child("↑"),
                                    )
                                })
                                .when(idx + 1 < active_len, |el| {
                                    el.child(
                                        div()
                                            .px(px(5.0))
                                            .py(px(2.0))
                                            .rounded(px(5.0))
                                            .hover(move |s| s.bg(hover_bg))
                                            .text_size(px(11.5))
                                            .text_color(ob.text_muted())
                                            .cursor_pointer()
                                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                                this.move_folder_by(fid, 1);
                                                cx.notify();
                                            }))
                                            .child("↓"),
                                    )
                                })
                                .child(
                                    div()
                                        .p(px(5.0))
                                        .rounded(px(6.0))
                                        .hover(move |s| s.bg(hover_bg))
                                        .cursor_pointer()
                                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                            this.set_removed(fid);
                                            this.pending_deleted_folder_id = Some(fid);
                                            cx.notify();
                                        }))
                                        .child(tg_icon_rgba(IconName::DeleteTrash, 14.0, ob.danger())),
                                ),
                        )
                        .into_any_element()
                })
                .collect();
            settings_group_card(pal, rows)
        };

        let selected_dto = sel.and_then(|fid| {
            self.folder_dtos
                .iter()
                .find(|d| d.id == i64::from(fid))
                .cloned()
        });
        let selected_editor_block = selected_dto.map(|dto| {
            let fid = dto.id;
            let links = self.folder_links_by_id.get(&fid).cloned().unwrap_or_default();
            let avail_chats = self.available_chats.clone();
            let chip = |active: bool, label: &str| {
                div()
                    .cursor_pointer()
                    .px(px(9.0))
                    .py(px(4.0))
                    .rounded(px(999.0))
                    .bg(if active { rgb(pal.accent) } else { ob.bg_control() })
                    .text_size(px(11.5))
                    .text_color(if active { rgb(pal.active_button_fg) } else { ob.text_primary() })
                    .child(label.to_string())
            };

            let editor_card = settings_card(pal)
                .py(px(12.0))
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_muted())
                        .child(tr_str(&lang, "包含对话类型", "Include Chat Types")),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(6.0))
                        .child(chip(dto.include_contacts, tr_str(&lang, "联系人", "Contacts")).on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                            if let Some(d) = this.folder_dtos.iter_mut().find(|x| x.id == fid) {
                                d.include_contacts = !d.include_contacts;
                                this.pending_update_folder = Some(d.clone());
                            }
                            cx.notify();
                        })))
                        .child(chip(dto.include_non_contacts, tr_str(&lang, "非联系人", "Non-Contacts")).on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                            if let Some(d) = this.folder_dtos.iter_mut().find(|x| x.id == fid) {
                                d.include_non_contacts = !d.include_non_contacts;
                                this.pending_update_folder = Some(d.clone());
                            }
                            cx.notify();
                        })))
                        .child(chip(dto.include_groups, tr_str(&lang, "群组", "Groups")).on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                            if let Some(d) = this.folder_dtos.iter_mut().find(|x| x.id == fid) {
                                d.include_groups = !d.include_groups;
                                this.pending_update_folder = Some(d.clone());
                            }
                            cx.notify();
                        })))
                        .child(chip(dto.include_channels, tr_str(&lang, "频道", "Channels")).on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                            if let Some(d) = this.folder_dtos.iter_mut().find(|x| x.id == fid) {
                                d.include_channels = !d.include_channels;
                                this.pending_update_folder = Some(d.clone());
                            }
                            cx.notify();
                        })))
                        .child(chip(dto.include_bots, tr_str(&lang, "机器人", "Bots")).on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                            if let Some(d) = this.folder_dtos.iter_mut().find(|x| x.id == fid) {
                                d.include_bots = !d.include_bots;
                                this.pending_update_folder = Some(d.clone());
                            }
                            cx.notify();
                        }))),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_muted())
                        .child(tr_str(&lang, "排除条件", "Exclude Filters")),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(6.0))
                        .child(chip(dto.exclude_muted, tr_str(&lang, "已静音", "Muted")).on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                            if let Some(d) = this.folder_dtos.iter_mut().find(|x| x.id == fid) {
                                d.exclude_muted = !d.exclude_muted;
                                this.pending_update_folder = Some(d.clone());
                            }
                            cx.notify();
                        })))
                        .child(chip(dto.exclude_read, tr_str(&lang, "已读", "Read")).on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                            if let Some(d) = this.folder_dtos.iter_mut().find(|x| x.id == fid) {
                                d.exclude_read = !d.exclude_read;
                                this.pending_update_folder = Some(d.clone());
                            }
                            cx.notify();
                        })))
                        .child(chip(dto.exclude_archived, tr_str(&lang, "已归档", "Archived")).on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                            if let Some(d) = this.folder_dtos.iter_mut().find(|x| x.id == fid) {
                                d.exclude_archived = !d.exclude_archived;
                                this.pending_update_folder = Some(d.clone());
                            }
                            cx.notify();
                        }))),
                )
                .when(!avail_chats.is_empty(), |el| {
                    el.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_muted())
                                    .child(tr_str(&lang, "指定包含/排除对话", "Included / Excluded Chats")),
                            )
                            .children(avail_chats.into_iter().take(6).map(|(cid, cname)| {
                                let is_inc = dto.include_chats.contains(&cid);
                                let is_exc = dto.exclude_chats.contains(&cid);
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .py(px(2.0))
                                    .child(div().text_size(px(12.0)).text_color(ob.text_primary()).child(cname))
                                    .child(
                                        div()
                                            .flex()
                                            .gap(px(4.0))
                                            .child(
                                                div()
                                                    .cursor_pointer()
                                                    .px(px(7.0))
                                                    .py(px(2.0))
                                                    .rounded(px(5.0))
                                                    .bg(if is_inc { rgb(pal.accent) } else { ob.bg_control() })
                                                    .text_size(px(11.0))
                                                    .text_color(if is_inc { rgb(pal.active_button_fg) } else { ob.text_muted() })
                                                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                                        if let Some(d) = this.folder_dtos.iter_mut().find(|x| x.id == fid) {
                                                            d.exclude_chats.retain(|&x| x != cid);
                                                            if let Some(pos) = d.include_chats.iter().position(|&x| x == cid) {
                                                                d.include_chats.remove(pos);
                                                            } else {
                                                                d.include_chats.push(cid);
                                                            }
                                                            this.pending_update_folder = Some(d.clone());
                                                        }
                                                        cx.notify();
                                                    }))
                                                    .child(tr_str(&lang, "包含", "Include")),
                                            )
                                            .child(
                                                div()
                                                    .cursor_pointer()
                                                    .px(px(7.0))
                                                    .py(px(2.0))
                                                    .rounded(px(5.0))
                                                    .bg(if is_exc { rgb(pal.danger) } else { ob.bg_control() })
                                                    .text_size(px(11.0))
                                                    .text_color(if is_exc { rgb(0xFFFFFF) } else { ob.text_muted() })
                                                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                                        if let Some(d) = this.folder_dtos.iter_mut().find(|x| x.id == fid) {
                                                            d.include_chats.retain(|&x| x != cid);
                                                            if let Some(pos) = d.exclude_chats.iter().position(|&x| x == cid) {
                                                                d.exclude_chats.remove(pos);
                                                            } else {
                                                                d.exclude_chats.push(cid);
                                                            }
                                                            this.pending_update_folder = Some(d.clone());
                                                        }
                                                        cx.notify();
                                                    }))
                                                    .child(tr_str(&lang, "排除", "Exclude")),
                                            ),
                                    )
                            })),
                    )
                })
                .child(
                    div()
                        .pt(px(4.0))
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_muted())
                                        .child(tr_str(&lang, "可分享分组链接", "Shareable Folder Links")),
                                )
                                .child(
                                    div()
                                        .id("folder-create-share-link-btn")
                                        .cursor_pointer()
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .rounded(px(7.0))
                                        .bg(rgb(pal.accent))
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(pal.active_button_fg))
                                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                            this.pending_create_folder_link = Some(fid);
                                            cx.notify();
                                        }))
                                        .child(tr_str(&lang, "+ 生成分享链接", "+ Create Share Link")),
                                ),
                        )
                        .children(links.into_iter().map(|lk| {
                            let url_copy = lk.url.clone();
                            let slug_del = lk.slug.clone();
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .px(px(8.0))
                                .py(px(5.0))
                                .rounded(px(7.0))
                                .bg(ob.bg_control())
                                .child(
                                    div()
                                        .flex_1()
                                        .text_size(px(11.5))
                                        .text_color(ob.text_primary())
                                        .child(lk.url),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .cursor_pointer()
                                                .text_size(px(11.5))
                                                .text_color(rgb(pal.accent))
                                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                                    this.pending_copy_text = Some(url_copy.clone());
                                                    cx.notify();
                                                }))
                                                .child(tr_str(&lang, "复制", "Copy")),
                                        )
                                        .child(
                                            div()
                                                .cursor_pointer()
                                                .text_size(px(11.5))
                                                .text_color(rgb(pal.danger))
                                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                                    this.pending_delete_folder_link = Some((fid, slug_del.clone()));
                                                    cx.notify();
                                                }))
                                                .child(tr_str(&lang, "撤销", "Revoke")),
                                        ),
                                )
                        })),
                );

            let header_title = format!(
                "{}: {}",
                tr_str(&lang, "分组过滤与分享", "Folder Filters & Sharing"),
                dto.title
            );
            settings_section_block(&header_title, None, pal, editor_card)
        });

        let import_card = settings_card(pal)
            .py(px(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(34.0))
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_control())
                            .border_1()
                            .border_color(if is_editing_import { ob.text_primary() } else { ob.border_hairline() })
                            .cursor_text()
                            .flex()
                            .items_center()
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                this.is_editing_import_link = true;
                                this.is_editing_title = false;
                                crate::components::ui::notify_caret_activity();
                                cx.notify();
                            }))
                            .child(crate::components::ui::render_unified_single_line_input(
                                &import_draft,
                                if is_editing_import { self.ime_preedit.as_deref() } else { None },
                                tr_str(&lang, "粘贴 /addlist/... 分组链接", "Paste /addlist/... folder link"),
                                is_editing_import,
                                false,
                                false,
                                12.5,
                                crate::components::ui::ImeAnchorKey::SettingsField,
                                &pal,
                            )),
                    )
                    .child(
                        div()
                            .id("folder-import-link-btn")
                            .cursor_pointer()
                            .h(px(34.0))
                            .px(px(12.0))
                            .rounded(px(8.0))
                            .bg(rgb(pal.accent))
                            .flex()
                            .items_center()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.active_button_fg))
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                let raw = this.import_link_input.trim().to_string();
                                if !raw.is_empty() {
                                    this.pending_import_folder_link = Some(raw);
                                    this.import_link_input.clear();
                                    this.is_editing_import_link = false;
                                }
                                cx.notify();
                            }))
                            .child(tr_str(&lang, "导入分组", "Import Folder")),
                    ),
            );

        settings_container(pal)
            .child(settings_section_block(tr_str(&lang, "新建分组", "New Folder"), None, pal, create_card))
            .child(settings_section_block(tr_str(&lang, "我的分组", "Your Folders"), None, pal, folder_list_el))
            .when_some(selected_editor_block, |el, blk| el.child(blk))
            .child(settings_section_block(tr_str(&lang, "通过链接导入分组", "Import Shared Folder"), None, pal, import_card))
            .child(settings_section_block(
                tr_str(&lang, "显示选项", "Display"),
                None,
                pal,
                settings_group_card(
                    pal,
                    vec![settings_toggle_row(
                        IconName::FolderWork,
                        tr_str(&lang, "显示分组标签", "Show folder tags"),
                        Some(tr_str(&lang, "在对话列表每行显示所属分组标签。", "Display folder badges on chat list rows.")),
                        self.tags_enabled,
                        pal,
                        |this| {
                            this.tags_enabled = !this.tags_enabled;
                            this.pending_prefs_sync = true;
                        },
                        cx,
                    )],
                ),
            ))
    }
}
