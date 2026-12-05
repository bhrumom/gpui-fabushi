//! Feature BSKY-F27 / F21-Explore — Bluesky `SearchScreen` & `Explore` (5 Explore sections,
//! exact 6 Search tabs, `AdvancedSearchDialog` with post-only filter collapse vs `lang:`,
//! plus full operator normalization parity across Online Tantivy and Local SQLite).

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_community::parse_search_operators;
use gpui_telegram_proto::community_contracts::{
    ActorKind, CommunityActorDto, CommunitySearchRequestDto, CommunitySearchResultDto,
    CommunitySearchSort, CommunitySearchTab, FeedItemDto, SubCommunityDto, TrendingItemKind,
    TrendingTopicDto,
};

use crate::i18n::tr_str;
use crate::theme::{tg_icon, IconName, TdesktopThemePalette};
use crate::views::app_shell::modal_container::{
    macos_modal_backdrop_rgba, macos_modal_card, macos_primary_pill_btn, macos_secondary_pill_btn,
};

use super::post_card::render_post_card;
use super::shared_widgets::{
    format_compact_count, render_bsky_profile_badges, render_bsky_user_avatar, render_empty_state,
    render_input_display, render_loading_skeleton, BlueskyPalette, BskyAvatarKind,
};
pub use super::state::BskyAdvancedSearchFilters;
use super::state::{
    ActiveCommunityInput, CommunityModal, CommunityRoute, CommunityWorkspaceAction,
};
use super::workspace::{run_on_community_tokio, CommunityWorkspace};

/// Canonical 5 Bluesky Explore discovery section IDs rendered in empty-query Explore (`BSKY-F27`).
pub const BSKY_EXPLORE_SECTIONS: [&str; 5] = [
    "trends",
    "videos",
    "suggested_accounts",
    "starter_packs",
    "featured_ai_bots",
];

/// Canonical ordered 6 Bluesky Search tabs (`BSKY-F27`).
pub const BSKY_SEARCH_TABS: [&str; 6] = [
    "Top",
    "Latest",
    "People",
    "AI Bots",
    "Feeds",
    "Starter Packs",
];

/// Collapsed post-only Bluesky Search tabs active when post-only advanced filters are set (`BSKY-F27`).
pub const BSKY_POST_ONLY_SEARCH_TABS: [&str; 2] = ["Top", "Latest"];

/// Returns `true` iff any post-only advanced search filter is active (`from:`, `mentions:`,
/// `has:media`, `replies:`, `since:`, `until:`, `domain:`). `lang:` is explicitly NOT post-only!
pub fn has_post_only_search_filters(f: &BskyAdvancedSearchFilters) -> bool {
    !f.from_handle.trim().is_empty()
        || !f.mentions.trim().is_empty()
        || f.has_media
        || !f.replies_filter.trim().is_empty()
        || !f.since_date.trim().is_empty()
        || !f.until_date.trim().is_empty()
        || !f.domain.trim().is_empty()
}

/// Resolves visible Bluesky Search tabs: collapses to `["Top", "Latest"]` when any post-only
/// filter is active, otherwise preserves all 6 tabs (including when ONLY `lang:` is set).
pub fn resolve_bsky_search_tabs(f: &BskyAdvancedSearchFilters) -> Vec<&'static str> {
    if has_post_only_search_filters(f) {
        BSKY_POST_ONLY_SEARCH_TABS.to_vec()
    } else {
        BSKY_SEARCH_TABS.to_vec()
    }
}

/// Composes a base query with active `BskyAdvancedSearchFilters` operators cleanly.
pub fn compose_advanced_search_query(base_query: &str, f: &BskyAdvancedSearchFilters) -> String {
    let mut parts: Vec<String> = tokenize_preserving_quotes(base_query)
        .into_iter()
        .filter(|tok| {
            let low = tok.to_ascii_lowercase();
            !(low.starts_with("from:")
                || low.starts_with("mentions:")
                || low == "has:media"
                || low.starts_with("replies:")
                || low.starts_with("since:")
                || low.starts_with("until:")
                || low.starts_with("domain:")
                || low.starts_with("lang:"))
        })
        .collect();
    let from = f.from_handle.trim().trim_start_matches('@');
    if !from.is_empty() {
        parts.push(format!("from:@{from}"));
    }
    let mentions = f.mentions.trim().trim_start_matches('@');
    if !mentions.is_empty() {
        parts.push(format!("mentions:@{mentions}"));
    }
    if f.has_media {
        parts.push("has:media".to_string());
    }
    let rep = f.replies_filter.trim();
    if !rep.is_empty() {
        parts.push(format!("replies:{rep}"));
    }
    let since = f.since_date.trim();
    if !since.is_empty() {
        parts.push(format!("since:{since}"));
    }
    let until = f.until_date.trim();
    if !until.is_empty() {
        parts.push(format!("until:{until}"));
    }
    let domain = f.domain.trim();
    if !domain.is_empty() {
        parts.push(format!("domain:{domain}"));
    }
    let lang = f.lang.trim();
    if !lang.is_empty() {
        parts.push(format!("lang:{lang}"));
    }
    parts.join(" ")
}

fn search_tab_for_bsky_label(label: &str) -> CommunitySearchTab {
    match label {
        "Top" => CommunitySearchTab::Top,
        "Latest" => CommunitySearchTab::Latest,
        "People" => CommunitySearchTab::People,
        "AI Bots" => CommunitySearchTab::Bots,
        "Feeds" | "Starter Packs" => CommunitySearchTab::Communities,
        _ => CommunitySearchTab::Top,
    }
}

fn localized_bsky_search_tab(label: &'static str, lang: &str) -> &'static str {
    if !lang.starts_with("zh") {
        return label;
    }
    match label {
        "Top" => "综合",
        "Latest" => "最新",
        "People" => "用户",
        "AI Bots" => "AI Bots",
        "Feeds" => "信息流",
        "Starter Packs" => "新手包",
        other => other,
    }
}

const EXPLORE_CATEGORIES: [(Option<&str>, &str, &str); 9] = [
    (None, "全部", "All"),
    (Some("tech"), "技术", "Tech"),
    (Some("ai"), "AI 与 Bots", "AI & Bots"),
    (Some("rust"), "Rust", "Rust"),
    (Some("art"), "设计", "Design"),
    (Some("news"), "资讯", "News"),
    (Some("science"), "科学", "Science"),
    (Some("gaming"), "游戏", "Gaming"),
    (Some("general"), "综合", "General"),
];

const OPERATOR_PILLS: [(&str, &str, &str, bool); 7] = [
    ("c:", "c:社区", "c:", false),
    ("author:", "author:作者", "author:", false),
    ("flair:", "flair:标签", "flair:", false),
    ("kind:bot", "kind:bot", "kind:bot", true),
    ("kind:human", "kind:human", "kind:human", true),
    ("has:media", "has:media", "has:media", true),
    ("has:poll", "has:poll", "has:poll", true),
];

/// Splits a raw search query into whitespace-separated tokens while keeping double-quoted
/// substrings (e.g. `flair:"deep dive"`) intact.
fn tokenize_preserving_quotes(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for ch in raw.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                current.push(ch);
            }
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Normalizes user search operator aliases into the canonical syntax understood identically
/// by BOTH server Tantivy (`search.rs`) and local SQLite (`local_ops.rs`):
/// - `is:bot` / `is:bots` -> `kind:bot`
/// - `is:human` / `is:humans` -> `kind:human`
/// - `is:hybrid` / `is:hybrid_agent` -> `kind:hybrid_agent`
/// - `from:@handle` / `from:handle` -> `author:handle`
/// - `author:@handle` -> `author:handle`
/// - `c/<slug>` -> `c:<slug>`
pub fn normalize_search_query(raw: &str) -> String {
    tokenize_preserving_quotes(raw)
        .into_iter()
        .map(|tok| {
            let lower = tok.to_ascii_lowercase();
            if matches!(lower.as_str(), "is:bot" | "is:bots") {
                return "kind:bot".to_string();
            }
            if matches!(lower.as_str(), "is:human" | "is:humans") {
                return "kind:human".to_string();
            }
            if matches!(lower.as_str(), "is:hybrid" | "is:hybrid_agent") {
                return "kind:hybrid_agent".to_string();
            }
            if lower.starts_with("from:") {
                let handle = tok[5..].trim_start_matches('@');
                if !handle.is_empty() {
                    return format!("author:{handle}");
                }
                return "author:".to_string();
            }
            if lower.starts_with("author:@") {
                let handle = tok[8..].trim_start_matches('@');
                return format!("author:{handle}");
            }
            if lower.starts_with("c/") && tok.len() > 2 && !lower.contains("://") {
                let slug = tok[2..].trim();
                if !slug.is_empty()
                    && slug
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    return format!("c:{}", slug.to_ascii_lowercase());
                }
            }
            tok
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Builds a canonical [`CommunitySearchRequestDto`] with normalized operators and
/// People/Bots/Media/Polls tab constraints aligned across Online Tantivy and Local SQLite.
pub fn build_search_request(
    raw_query: &str,
    tab: CommunitySearchTab,
    sort: CommunitySearchSort,
) -> CommunitySearchRequestDto {
    let normalized = normalize_search_query(raw_query);
    let parsed = parse_search_operators(&normalized);
    let actor_kind = match tab {
        CommunitySearchTab::People => Some(ActorKind::Human),
        CommunitySearchTab::Bots => Some(ActorKind::Bot),
        _ => parsed.actor_kind,
    };
    let has_media = if tab == CommunitySearchTab::Media {
        Some(true)
    } else {
        parsed.has_media
    };
    let has_poll = if tab == CommunitySearchTab::Polls {
        Some(true)
    } else {
        parsed.has_poll
    };
    CommunitySearchRequestDto {
        query: normalized,
        tab,
        sort,
        community_slug: parsed.community,
        author_handle: parsed.author,
        flair: parsed.flair,
        actor_kind,
        has_media,
        has_poll,
        limit: 25,
        offset: 0,
    }
}

/// Applies structured operator filters (`c:<slug>`, `author:<handle>`, `kind:...`) to a
/// [`CommunitySearchResultDto`] so `Communities`, `People`, and `Bots` tabs match strictly
/// across both Online Tantivy and Local SQLite fallback.
pub fn filter_search_result_by_operators(
    req: &CommunitySearchRequestDto,
    mut res: CommunitySearchResultDto,
) -> CommunitySearchResultDto {
    if let Some(ref slug) = req.community_slug {
        let target = slug.trim().trim_start_matches("c/").trim_start_matches("C/");
        if !target.is_empty() {
            res.communities
                .retain(|c| c.slug.eq_ignore_ascii_case(target));
        }
    }
    if let Some(ref author) = req.author_handle {
        let target = author.trim().trim_start_matches('@');
        if !target.is_empty() {
            res.actors
                .retain(|a| a.handle.eq_ignore_ascii_case(target));
        }
    }
    if let Some(kind) = req.actor_kind {
        res.actors.retain(|a| match kind {
            ActorKind::Human => a.actor_kind == ActorKind::Human,
            ActorKind::Bot => a.actor_kind.is_bot_like(),
            ActorKind::HybridAgent => a.actor_kind == ActorKind::HybridAgent,
        });
    }
    res.total_hits = res.posts.len() + res.actors.len() + res.communities.len();
    res
}

impl CommunityWorkspace {
    pub fn set_explore_sort(&mut self, sort: CommunitySearchSort, cx: &mut Context<Self>) {
        if self.state.search_sort != sort {
            self.state.search_sort = sort;
            let q = self.state.explore_search_draft.trim().to_string();
            self.execute_search(q, self.state.search_tab, cx);
        }
    }

    pub fn set_explore_category(&mut self, category: Option<String>, cx: &mut Context<Self>) {
        self.state.search_category_filter = category;
        cx.notify();
    }

    pub fn toggle_explore_discovery(&mut self, cx: &mut Context<Self>) {
        self.state.explore_show_discovery = !self.state.explore_show_discovery;
        cx.notify();
    }

    pub fn clear_explore_search(&mut self, cx: &mut Context<Self>) {
        self.state.explore_search_draft.clear();
        self.state.explore_show_discovery = true;
        self.state.search_error = None;
        self.execute_search(String::new(), self.state.search_tab, cx);
    }

    pub fn insert_explore_operator(
        &mut self,
        operator: &str,
        execute_immediately: bool,
        cx: &mut Context<Self>,
    ) {
        let trimmed = self.state.explore_search_draft.trim_end();
        if !trimmed.is_empty() && !trimmed.contains(operator) {
            self.state.explore_search_draft = format!("{trimmed} {operator}");
        } else if trimmed.is_empty() {
            self.state.explore_search_draft = operator.to_string();
        }
        self.state.focus_input(ActiveCommunityInput::ExploreSearch);
        if execute_immediately {
            let q = self.state.explore_search_draft.trim().to_string();
            self.execute_search(q, self.state.search_tab, cx);
        } else {
            cx.notify();
        }
    }

    pub fn refresh_trending_discovery(&mut self, cx: &mut Context<Self>) {
        self.state.communities_gen = self.state.communities_gen.wrapping_add(1);
        self.state.communities_loading = true;
        let my_comm_gen = self.state.communities_gen;
        let my_actor_gen = self.state.actor_switch_gen;
        let facade = self.facade.clone();
        let handle = facade.runtime_handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = run_on_community_tokio(&handle, async move {
                let trending = facade.get_trending(Some(12)).await.ok();
                let comms = facade.list_communities(None, Some(40)).await.ok();
                (trending, comms)
            })
            .await;
            match res {
                Ok((t, c)) => {
                    let _ = weak.update(app, |this, cx| {
                        if let Some(tr) = t {
                            this.state.trending = tr.topics;
                        }
                        if this.state.communities_gen == my_comm_gen
                            && this.state.actor_switch_gen == my_actor_gen
                        {
                            this.state.communities_loading = false;
                            if let Some(mut cm) = c {
                                for comm in &mut cm.communities {
                                    this.state.overlay_in_flight_community_mutations(comm);
                                }
                                this.state.communities = cm.communities;
                            }
                        }
                        cx.notify();
                    });
                }
                Err(_) => {
                    let _ = weak.update(app, |this, cx| {
                        if this.state.communities_gen == my_comm_gen
                            && this.state.actor_switch_gen == my_actor_gen
                        {
                            this.state.communities_loading = false;
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    pub fn open_advanced_search_modal(&mut self, cx: &mut Context<Self>) {
        self.state.active_popover = None;
        self.state.active_modal = Some(CommunityModal::AdvancedSearch);
        self.state.focus_input(ActiveCommunityInput::AdvSearchFrom);
        cx.notify();
    }

    pub fn close_advanced_search_modal(&mut self, cx: &mut Context<Self>) {
        if self.state.active_modal == Some(CommunityModal::AdvancedSearch) {
            self.state.active_modal = None;
        }
        if self.state.active_input.is_advanced_search_input() {
            self.state.blur_input();
        }
        cx.notify();
    }

    pub fn clear_advanced_search_filters(&mut self, cx: &mut Context<Self>) {
        self.state.bsky_adv_search = BskyAdvancedSearchFilters::default();
        cx.notify();
    }

    pub fn apply_advanced_search_modal(&mut self, cx: &mut Context<Self>) {
        let filters = self.state.bsky_adv_search.clone();
        let next_query = compose_advanced_search_query(&self.state.explore_search_draft, &filters);
        self.state.explore_search_draft = next_query.clone();
        self.state.explore_show_discovery = next_query.trim().is_empty();
        let visible_tabs = resolve_bsky_search_tabs(&filters);
        if !visible_tabs
            .iter()
            .any(|t| *t == self.state.bsky_search_tab_label)
        {
            self.state.bsky_search_tab_label = "Top".to_string();
            self.state.search_tab = CommunitySearchTab::Top;
        }
        self.close_advanced_search_modal(cx);
        self.execute_search(next_query, self.state.search_tab, cx);
    }
}

pub fn render_explore_search_view(
    ws: &CommunityWorkspace,
    _cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    div()
        .id("community-explore-search")
        .flex_1()
        .p(px(20.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_primary))
                .child(tr_str(&ws.language_id, "探索与搜索", "Explore & Search")),
        )
        .into_any_element()
}

pub fn render_advanced_search_modal(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    div()
        .id("community-advanced-search-modal")
        .p(px(18.0))
        .rounded(px(12.0))
        .bg(rgb(pal.modal_bg))
        .border_1()
        .border_color(rgb(pal.border_fg))
        .child(
            div()
                .id("community-advanced-search-close")
                .cursor_pointer()
                .text_color(rgb(pal.text_primary))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.active_modal = None;
                    cx.notify();
                }))
                .child(tr_str(&ws.language_id, "高级搜索", "Advanced Search")),
        )
        .into_any_element()
}
