//! Feature F19 — Full `c/<slug>` Community Page (Banner, Human+Bot Stats, Join/Bell,
//! Pinned Posts, Flair Filters, Sort/Time/Actor Bars, Rules + Mod Rule Editor,
//! Versioned Markdown Wiki Viewer/Editor + Revision History, Mod Roster) and
//! "Create Community" Modal (`macos_modal_card`).

use std::collections::HashSet;

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_community::{normalize_community_slug, ModPermissionValidator};
use gpui_telegram_proto::community_contracts::{
    ActorFilter, CommunityRuleDto, CreateCommunityRequest, FeedItemDto, FeedRequestDto, FeedSort,
    FeedTab, TimeWindow, UpdateCommunityRequest, UpdateCommunityWikiRequest,
};

use crate::components::avatar::parse_fabushi_hex_color;
use crate::i18n::tr_str;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use crate::views::app_shell::modal_container::{
    macos_modal_backdrop_rgba, macos_modal_card, macos_primary_pill_btn, macos_secondary_pill_btn,
};
use crate::views::stage::entities_render::render_rich_message_body;

use super::bookmarks_lists_view::{
    default_bsky_feeds_directory, BskySavedFeedRow, BskyStarterPackViewModel,
};
use super::post_card::render_post_card;
use super::shared_widgets::{
    format_compact_count, format_relative_time, linkify_community_slugs, render_actor_avatar,
    render_actor_badge_row, render_empty_state, render_flair_chip, render_input_display,
    render_loading_skeleton,
};
use super::state::{
    ActiveCommunityInput, BookmarksListsSection, CommunityModal, CommunityPageTab, CommunityRoute,
    CommunityWorkspaceAction, CreateCommunityDraft,
};
use super::workspace::{run_on_community_tokio, CommunityWorkspace};

const COMMUNITY_CATEGORIES: [(&str, &str, &str); 8] = [
    ("tech", "技术", "Tech"),
    ("ai", "人工智能", "AI & Bots"),
    ("rust", "Rust", "Rust"),
    ("science", "科学", "Science"),
    ("gaming", "游戏", "Gaming"),
    ("art", "创意设计", "Design"),
    ("finance", "财经", "Finance"),
    ("general", "综合", "General"),
];

const COMMUNITY_ACCENTS: [&str; 8] = [
    "#3B82F6", "#8B5CF6", "#10B981", "#F59E0B", "#EF4444", "#EC4899", "#06B6D4", "#6366F1",
];

const COMMUNITY_EMOJIS: [&str; 8] = ["🚀", "🦀", "🤖", "⚡", "🧠", "🎨", "🌐", "🔬"];

impl CommunityWorkspace {
    pub fn set_community_tab(&mut self, tab: CommunityPageTab, cx: &mut Context<Self>) {
        if self.state.community_tab != tab {
            self.state.community_tab = tab;
            if tab != CommunityPageTab::Wiki {
                self.state.community_wiki_editing = false;
            }
            cx.notify();
        }
    }

    pub fn reload_community_posts(&mut self, slug: String, cx: &mut Context<Self>) {
        self.state.community_gen = self.state.community_gen.wrapping_add(1);
        let my_gen = self.state.community_gen;
        self.state.community_loading = true;
        self.state.community_loading_more = false;
        let req = FeedRequestDto {
            tab: FeedTab::Community(slug),
            sort: self.state.community_sort,
            time_window: self.state.community_time_window,
            actor_filter: self.state.community_actor_filter,
            flair: self.state.community_selected_flair.clone(),
            limit: 25,
            ..Default::default()
        };
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.get_feed(&req).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.community_gen != my_gen {
                    return;
                }
                this.state.community_loading = false;
                if let Ok(Ok(mut feed)) = res {
                    this.state.overlay_in_flight_feed_items(&mut feed.items);
                    this.state.community_posts = feed.items;
                    this.state.community_next_cursor = feed.next_cursor;
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn load_more_community_posts(&mut self, slug: String, cx: &mut Context<Self>) {
        if self.state.community_loading || self.state.community_loading_more {
            return;
        }
        let Some(cursor) = self.state.community_next_cursor.clone() else {
            return;
        };
        let my_gen = self.state.community_gen;
        self.state.community_loading_more = true;
        let req = FeedRequestDto {
            tab: FeedTab::Community(slug),
            sort: self.state.community_sort,
            time_window: self.state.community_time_window,
            actor_filter: self.state.community_actor_filter,
            flair: self.state.community_selected_flair.clone(),
            cursor: Some(cursor),
            limit: 25,
            ..Default::default()
        };
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.get_feed(&req).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.community_gen != my_gen {
                    return;
                }
                this.state.community_loading_more = false;
                if let Ok(Ok(mut feed)) = res {
                    this.state.overlay_in_flight_feed_items(&mut feed.items);
                    let existing: HashSet<String> = this
                        .state
                        .community_posts
                        .iter()
                        .map(|i| i.post.post_id.clone())
                        .collect();
                    for item in feed.items {
                        if !existing.contains(&item.post.post_id) {
                            this.state.community_posts.push(item);
                        }
                    }
                    this.state.community_next_cursor = feed.next_cursor;
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set_community_flair_filter(
        &mut self,
        slug: String,
        flair: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.state.community_selected_flair = flair;
        self.reload_community_posts(slug, cx);
    }

    pub fn set_community_sort(&mut self, slug: String, sort: FeedSort, cx: &mut Context<Self>) {
        if self.state.community_sort != sort {
            self.state.community_sort = sort;
            self.reload_community_posts(slug, cx);
        }
    }

    pub fn set_community_time_window(
        &mut self,
        slug: String,
        tw: TimeWindow,
        cx: &mut Context<Self>,
    ) {
        if self.state.community_time_window != tw {
            self.state.community_time_window = tw;
            self.reload_community_posts(slug, cx);
        }
    }

    pub fn set_community_actor_filter(
        &mut self,
        slug: String,
        af: ActorFilter,
        cx: &mut Context<Self>,
    ) {
        if self.state.community_actor_filter != af {
            self.state.community_actor_filter = af;
            self.reload_community_posts(slug, cx);
        }
    }

    pub fn toggle_community_bell(&mut self, slug: String, cx: &mut Context<Self>) {
        let key = slug.to_lowercase();
        let current = self
            .state
            .community_bell_enabled
            .get(&key)
            .copied()
            .or_else(|| {
                self.state
                    .community_detail
                    .as_ref()
                    .filter(|d| d.community.slug.eq_ignore_ascii_case(&slug))
                    .map(|d| d.community.notifications_enabled)
            })
            .unwrap_or(true);
        let next = !current;
        self.state.community_bell_enabled.insert(key, next);
        if let Some(ref mut det) = self.state.community_detail {
            if det.community.slug.eq_ignore_ascii_case(&slug) {
                det.community.notifications_enabled = next;
            }
        }
        let lang = self.language_id.clone();
        self.emit_action(
            CommunityWorkspaceAction::ShowToast {
                text: if next {
                    format!("{} c/{slug}", tr_str(&lang, "已开启社区动态通知：", "Notifications enabled for"))
                } else {
                    format!("{} c/{slug}", tr_str(&lang, "已关闭社区动态通知：", "Notifications muted for"))
                },
                is_error: false,
            },
            cx,
        );
    }

    pub fn start_edit_community_wiki(&mut self, initial_markdown: Option<String>, cx: &mut Context<Self>) {
        let lang = self.language_id.clone();
        let can_mod = self
            .state
            .community_detail
            .as_ref()
            .is_some_and(|d| ModPermissionValidator::can_moderate(d.community.viewer_role));
        if !can_mod {
            self.emit_action(
                CommunityWorkspaceAction::ShowToast {
                    text: tr_str(&lang, "仅社区版主或 Bot 版主可编辑 Wiki", "Only community moderators can edit Wiki").to_string(),
                    is_error: true,
                },
                cx,
            );
            return;
        }
        let md = initial_markdown.unwrap_or_else(|| {
            self.state
                .community_detail
                .as_ref()
                .map(|d| d.community.wiki_markdown.clone())
                .unwrap_or_default()
        });
        self.state.community_wiki_draft = md;
        self.state.community_wiki_summary.clear();
        self.state.community_wiki_editing = true;
        self.state.focus_input(ActiveCommunityInput::CommunityWikiMarkdown);
        cx.notify();
    }

    pub fn save_community_wiki(&mut self, slug: String, cx: &mut Context<Self>) {
        let lang = self.language_id.clone();
        let can_mod = self
            .state
            .community_detail
            .as_ref()
            .filter(|d| d.community.slug.eq_ignore_ascii_case(&slug))
            .is_some_and(|d| ModPermissionValidator::can_moderate(d.community.viewer_role));
        if !can_mod {
            self.emit_action(
                CommunityWorkspaceAction::ShowToast {
                    text: tr_str(&lang, "权限不足：需要版主角色才能保存 Wiki", "Permission denied: moderator role required to edit Wiki")
                        .to_string(),
                    is_error: true,
                },
                cx,
            );
            return;
        }
        if self.state.community_wiki_saving {
            return;
        }
        let markdown = self.state.community_wiki_draft.clone();
        let summary = if self.state.community_wiki_summary.trim().is_empty() {
            "Updated community wiki".to_string()
        } else {
            self.state.community_wiki_summary.trim().to_string()
        };
        let req = UpdateCommunityWikiRequest { markdown, summary };
        let slug_key = slug.to_ascii_lowercase();
        self.state.community_wiki_save_seq = self.state.community_wiki_save_seq.wrapping_add(1);
        let my_session_seq = self.state.community_wiki_save_seq;
        let entity_entry = self
            .state
            .community_wiki_entity_save_seq
            .entry(slug_key.clone())
            .or_insert(0);
        *entity_entry = entity_entry.wrapping_add(1);
        let my_entity_seq = *entity_entry;
        self.state.community_wiki_saving = true;
        let my_actor_gen = self.state.actor_switch_gen;
        let my_comm_gen = self.state.community_gen;
        let submitter_actor_id = self.state.active_actor_id.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let reload_slug = slug.clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.update_wiki(&slug, &req).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                let same_actor = this.state.actor_switch_gen == my_actor_gen
                    && this.state.active_actor_id == submitter_actor_id;
                let still_current_editor_session =
                    same_actor && this.state.community_wiki_save_seq == my_session_seq;
                let is_latest_entity_save = this
                    .state
                    .community_wiki_entity_save_seq
                    .get(&slug_key)
                    .copied()
                    == Some(my_entity_seq);
                if still_current_editor_session {
                    this.state.community_wiki_saving = false;
                }
                let still_same_comm_gen = same_actor && this.state.community_gen == my_comm_gen;
                let lang = this.language_id.clone();
                match res {
                    Ok(Ok(rev)) => {
                        let on_same_comm_route = matches!(
                            &this.state.route,
                            CommunityRoute::CommunityPage(s) if s.eq_ignore_ascii_case(&reload_slug)
                        );
                        if still_current_editor_session
                            && (still_same_comm_gen || on_same_comm_route)
                        {
                            this.state.community_wiki_editing = false;
                            this.state.community_wiki_preview_rev = None;
                            if matches!(
                                this.state.active_input,
                                ActiveCommunityInput::CommunityWikiMarkdown
                                    | ActiveCommunityInput::CommunityWikiSummary
                            ) {
                                this.state.blur_input();
                            }
                        }
                        if is_latest_entity_save {
                            this.state.patch_community_wiki(
                                &reload_slug,
                                &rev.markdown,
                                rev.revision,
                            );
                            if let Some(ref mut det) = this.state.community_detail {
                                if det.community.slug.eq_ignore_ascii_case(&reload_slug)
                                    && !det
                                        .wiki_revisions
                                        .iter()
                                        .any(|r| r.revision == rev.revision)
                                {
                                    det.wiki_revisions.insert(0, rev);
                                }
                            }
                        }
                        if this.state.communities_loading {
                            this.reload_communities_list(cx);
                        }
                        if on_same_comm_route
                            && (this.state.community_loading
                                || (is_latest_entity_save && !still_same_comm_gen))
                        {
                            this.load_community_page(reload_slug.clone(), cx);
                        }
                        if this.state.mod_loading
                            && this
                                .state
                                .mod_slug
                                .as_deref()
                                .is_some_and(|s| s.eq_ignore_ascii_case(&reload_slug))
                        {
                            this.load_mod_queue(reload_slug, cx);
                        }
                        if this.state.search_loading
                            && matches!(this.state.route, CommunityRoute::Explore { .. })
                        {
                            let q = this.state.explore_search_draft.trim().to_string();
                            this.execute_search(q, this.state.search_tab, cx);
                        }
                        if still_current_editor_session {
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: tr_str(
                                        &lang,
                                        "社区 Wiki 新版本已保存！",
                                        "Community Wiki revision saved!",
                                    )
                                    .to_string(),
                                    is_error: false,
                                },
                                cx,
                            );
                        }
                        cx.notify();
                    }
                    Ok(Err(e)) => {
                        if still_current_editor_session {
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: e.to_string(),
                                    is_error: true,
                                },
                                cx,
                            );
                            cx.notify();
                        }
                    }
                    Err(_) => {
                        if still_current_editor_session {
                            cx.notify();
                        }
                    }
                }
            });
        })
        .detach();
    }

    pub fn add_community_rule(&mut self, slug: String, cx: &mut Context<Self>) {
        let lang = self.language_id.clone();
        let Some(det) = self.state.community_detail.as_ref() else {
            return;
        };
        if !ModPermissionValidator::can_moderate(det.community.viewer_role) {
            self.emit_action(
                CommunityWorkspaceAction::ShowToast {
                    text: tr_str(&lang, "仅版主可修改社区规则", "Only moderators can edit rules").to_string(),
                    is_error: true,
                },
                cx,
            );
            return;
        }
        let title = self.state.community_new_rule_title.trim().to_string();
        if title.is_empty() {
            self.emit_action(
                CommunityWorkspaceAction::ShowToast {
                    text: tr_str(&lang, "请输入规则标题", "Rule title cannot be empty").to_string(),
                    is_error: true,
                },
                cx,
            );
            return;
        }
        let desc = self.state.community_new_rule_desc.trim().to_string();
        let mut rules = det.community.rules.clone();
        let next_order = (rules.len() as u32) + 1;
        rules.push(CommunityRuleDto {
            id: format!("rule_{next_order}"),
            title,
            description: desc,
            order: next_order,
        });
        self.save_community_rules(slug, rules, cx);
    }

    pub fn remove_community_rule(&mut self, slug: String, rule_idx: usize, cx: &mut Context<Self>) {
        let Some(det) = self.state.community_detail.as_ref() else {
            return;
        };
        if !ModPermissionValidator::can_moderate(det.community.viewer_role) {
            return;
        }
        let mut rules = det.community.rules.clone();
        if rule_idx < rules.len() {
            rules.remove(rule_idx);
            for (i, r) in rules.iter_mut().enumerate() {
                r.order = (i as u32) + 1;
            }
            self.save_community_rules(slug, rules, cx);
        }
    }

    fn save_community_rules(
        &mut self,
        slug: String,
        rules: Vec<CommunityRuleDto>,
        cx: &mut Context<Self>,
    ) {
        if self.state.community_rules_saving {
            return;
        }
        let slug_key = slug.to_ascii_lowercase();
        self.state.community_rules_save_seq = self.state.community_rules_save_seq.wrapping_add(1);
        let my_session_seq = self.state.community_rules_save_seq;
        let entity_entry = self
            .state
            .community_rules_entity_save_seq
            .entry(slug_key.clone())
            .or_insert(0);
        *entity_entry = entity_entry.wrapping_add(1);
        let my_entity_seq = *entity_entry;
        self.state.community_rules_saving = true;
        let my_actor_gen = self.state.actor_switch_gen;
        let my_comm_gen = self.state.community_gen;
        let submitter_actor_id = self.state.active_actor_id.clone();
        let req = UpdateCommunityRequest {
            rules: Some(rules),
            ..Default::default()
        };
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        let reload_slug = slug.clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                facade.update_community(&slug, &req).await
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                let same_actor = this.state.actor_switch_gen == my_actor_gen
                    && this.state.active_actor_id == submitter_actor_id;
                let still_current_editor_session =
                    same_actor && this.state.community_rules_save_seq == my_session_seq;
                let is_latest_entity_save = this
                    .state
                    .community_rules_entity_save_seq
                    .get(&slug_key)
                    .copied()
                    == Some(my_entity_seq);
                if still_current_editor_session {
                    this.state.community_rules_saving = false;
                }
                let still_same_comm_gen = same_actor && this.state.community_gen == my_comm_gen;
                let lang = this.language_id.clone();
                match res {
                    Ok(Ok(updated)) => {
                        if still_current_editor_session {
                            this.state.community_new_rule_title.clear();
                            this.state.community_new_rule_desc.clear();
                        }
                        if is_latest_entity_save {
                            this.state
                                .patch_community_rules(&updated.slug, &updated.rules);
                        }
                        if this.state.communities_loading {
                            this.reload_communities_list(cx);
                        }
                        let on_same_comm_route = matches!(
                            &this.state.route,
                            CommunityRoute::CommunityPage(s) if s.eq_ignore_ascii_case(&reload_slug)
                        );
                        if on_same_comm_route
                            && (this.state.community_loading
                                || (is_latest_entity_save && !still_same_comm_gen))
                        {
                            this.load_community_page(reload_slug.clone(), cx);
                        }
                        if this.state.mod_loading
                            && this
                                .state
                                .mod_slug
                                .as_deref()
                                .is_some_and(|s| s.eq_ignore_ascii_case(&reload_slug))
                        {
                            this.load_mod_queue(reload_slug, cx);
                        }
                        if this.state.search_loading
                            && matches!(this.state.route, CommunityRoute::Explore { .. })
                        {
                            let q = this.state.explore_search_draft.trim().to_string();
                            this.execute_search(q, this.state.search_tab, cx);
                        }
                        if still_current_editor_session {
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: tr_str(&lang, "社区规则已更新", "Community rules updated")
                                        .to_string(),
                                    is_error: false,
                                },
                                cx,
                            );
                        }
                        cx.notify();
                    }
                    Ok(Err(e)) => {
                        if still_current_editor_session {
                            this.emit_action(
                                CommunityWorkspaceAction::ShowToast {
                                    text: e.to_string(),
                                    is_error: true,
                                },
                                cx,
                            );
                            cx.notify();
                        }
                    }
                    Err(_) => {
                        if still_current_editor_session {
                            cx.notify();
                        }
                    }
                }
            });
        })
        .detach();
    }

    pub fn open_create_community_modal(&mut self, cx: &mut Context<Self>) {
        if self.state.create_community.submitting {
            return;
        }
        self.state.create_community = CreateCommunityDraft::default();
        self.state.active_popover = None;
        self.state.active_modal = Some(CommunityModal::CreateCommunity);
        self.state.focus_input(ActiveCommunityInput::CreateCommSlug);
        cx.notify();
    }

    pub fn close_create_community_modal(&mut self, cx: &mut Context<Self>) {
        if self.state.active_modal == Some(CommunityModal::CreateCommunity) {
            self.state.active_modal = None;
        }
        if self.state.active_input.is_create_comm_input() {
            self.state.blur_input();
        }
        cx.notify();
    }

    pub fn submit_create_community(&mut self, cx: &mut Context<Self>) {
        if self.state.create_community.submitting {
            return;
        }
        let lang = self.language_id.clone();
        let raw_slug_trimmed = self.state.create_community.slug.trim();
        let raw_slug_body = raw_slug_trimmed
            .strip_prefix("c/")
            .unwrap_or(raw_slug_trimmed);
        if raw_slug_trimmed.starts_with("C/")
            || raw_slug_body.bytes().any(|b| b.is_ascii_uppercase())
        {
            self.state.create_community.error = Some(
                tr_str(
                    &lang,
                    "社区标识不能包含大写字母（仅限 2–32 位小写字母、数字或下划线 [a-z0-9_]）",
                    "Invalid slug: uppercase letters are not allowed (2–32 lowercase ASCII [a-z0-9_])",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let slug = match normalize_community_slug(raw_slug_trimmed) {
            Ok(s) => s,
            Err(e) => {
                self.state.create_community.error = Some(format!(
                    "{} ({e})",
                    tr_str(&lang, "社区标识无效（需 2–32 位小写字母、数字或下划线）", "Invalid slug (2–32 ASCII [a-z0-9_])")
                ));
                cx.notify();
                return;
            }
        };
        let name = self.state.create_community.name.trim().to_string();
        if name.is_empty() || name.chars().count() > 80 {
            self.state.create_community.error = Some(
                tr_str(&lang, "社区名称需为 1–80 个字符", "Community title must be 1–80 characters").to_string(),
            );
            cx.notify();
            return;
        }
        let draft = self.state.create_community.clone();
        let req = CreateCommunityRequest {
            slug,
            name,
            description: draft.description.trim().to_string(),
            category: draft.category,
            banner_media_id: None,
            icon_media_id: None,
            icon_emoji: Some(draft.icon_emoji.trim().to_string()).filter(|s| !s.is_empty()),
            accent_color: Some(draft.accent_color),
            rules: Vec::new(),
            post_flairs: Vec::new(),
            user_flairs: Vec::new(),
            wiki_markdown: String::new(),
            automod_rules: Vec::new(),
            allow_bots: draft.allow_bots,
            require_bot_disclosure: draft.require_bot_disclosure,
            is_nsfw: draft.is_nsfw,
        };
        self.state.create_community.submitting = true;
        self.state.create_community.error = None;
        self.state.communities_gen = self.state.communities_gen.wrapping_add(1);
        self.state.communities_loading = true;
        let my_comm_gen = self.state.communities_gen;
        let my_actor_gen = self.state.actor_switch_gen;
        let submitter_actor_id = self.state.active_actor_id.clone();
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                let created = facade.create_community(&req).await?;
                let list = facade.list_communities(None, Some(50)).await.ok();
                Ok::<_, gpui_telegram_core::TelegramError>((created, list))
            })
            .await;
            let _ = weak.update(app, |this, cx| {
                if this.state.actor_switch_gen != my_actor_gen
                    || this.state.active_actor_id != submitter_actor_id
                {
                    if res.as_ref().is_ok_and(Result::is_ok) {
                        this.reload_communities_list(cx);
                        if this.state.search_loading
                            && matches!(this.state.route, CommunityRoute::Explore { .. })
                        {
                            let q = this.state.explore_search_draft.trim().to_string();
                            this.execute_search(q, this.state.search_tab, cx);
                        }
                    }
                    return;
                }
                this.state.create_community.submitting = false;
                let same_comm_gen = this.state.communities_gen == my_comm_gen;
                if same_comm_gen {
                    this.state.communities_loading = false;
                }
                let lang = this.language_id.clone();
                match res {
                    Ok(Ok((created, list))) => {
                        if same_comm_gen {
                            if let Some(mut l) = list {
                                for comm in &mut l.communities {
                                    this.state.overlay_in_flight_community_mutations(comm);
                                }
                                this.state.communities = l.communities;
                            }
                        }
                        if !this
                            .state
                            .communities
                            .iter()
                            .any(|c| c.slug.eq_ignore_ascii_case(&created.slug))
                        {
                            this.state.communities.insert(0, created.clone());
                        }
                        if this.state.communities_loading {
                            this.reload_communities_list(cx);
                        }
                        this.close_create_community_modal(cx);
                        this.emit_action(
                            CommunityWorkspaceAction::ShowToast {
                                text: format!(
                                    "{} c/{}!",
                                    tr_str(&lang, "已创建社区", "Created community"),
                                    created.slug
                                ),
                                is_error: false,
                            },
                            cx,
                        );
                        this.navigate_to(CommunityRoute::CommunityPage(created.slug), cx);
                    }
                    Ok(Err(e)) => {
                        this.state.create_community.error = Some(e.to_string());
                        cx.notify();
                    }
                    Err(e) => {
                        this.state.create_community.error = Some(e);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }
}

pub fn render_community_page_view(
    ws: &CommunityWorkspace,
    slug: &str,
    _cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    div()
        .id("community-page-view")
        .flex_1()
        .p(px(20.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .text_size(px(17.0))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(pal.text_primary))
                .child(format!("c/{slug}")),
        )
        .into_any_element()
}

pub fn render_create_community_modal(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    div()
        .id("community-create-modal")
        .p(px(18.0))
        .rounded(px(12.0))
        .bg(rgb(pal.modal_bg))
        .border_1()
        .border_color(rgb(pal.border_fg))
        .child(
            div()
                .id("community-create-close")
                .cursor_pointer()
                .text_color(rgb(pal.text_primary))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.active_modal = None;
                    cx.notify();
                }))
                .child(tr_str(&ws.language_id, "创建社区", "Create Community")),
        )
        .into_any_element()
}

pub fn render_bsky_custom_feed_view(
    ws: &CommunityWorkspace,
    _uri: &str,
    display_name: &str,
    _cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    div()
        .id("community-custom-feed-view")
        .flex_1()
        .p(px(20.0))
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_primary))
                .child(display_name.to_string()),
        )
        .into_any_element()
}

pub fn render_bsky_starter_pack_view(
    ws: &CommunityWorkspace,
    uri: &str,
    _cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    div()
        .id("community-starter-pack-view")
        .flex_1()
        .p(px(20.0))
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_primary))
                .child(uri.to_string()),
        )
        .into_any_element()
}
