//! Feature BSKY-F27 / F21-Explore — Bluesky `SearchScreen` & `Explore` (5 Explore sections,
//! exact 6 Search tabs, `AdvancedSearchDialog` with post-only filter collapse vs `lang:`,
//! plus full operator normalization parity across Online Tantivy and Local SQLite).

use gpui::prelude::FluentBuilder;
use gpui::*;
use fabushi_community::parse_search_operators;
use fabushi_proto::community_contracts::{
    ActorKind, CommunityActorDto, CommunitySearchRequestDto, CommunitySearchResultDto,
    CommunitySearchSort, CommunitySearchTab, FeedItemDto, SubCommunityDto, TrendingItemKind,
    TrendingTopicDto,
};

use fabushi_desktop_ui::i18n::tr_str;
use fabushi_desktop_ui::theme::{tg_icon, IconName, TdesktopThemePalette};
use fabushi_desktop_ui::modal_surface::{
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

/// Renders the Bluesky `SearchScreen` & 5-section `Explore` view (`BSKY-F27`) inside the centered `600px` column.
pub fn render_explore_search_view(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let focused = ws.state.active_input == ActiveCommunityInput::ExploreSearch;
    let has_query = !ws.state.explore_search_draft.trim().is_empty();
    let show_discovery = !has_query || ws.state.explore_show_discovery;
    let active_sort = ws.state.search_sort;
    let active_cat = ws.state.search_category_filter.clone();
    let adv_filters = &ws.state.bsky_adv_search;
    let post_only_active = has_post_only_search_filters(adv_filters);
    let any_adv_active = post_only_active || !adv_filters.lang.trim().is_empty();
    let visible_tabs = resolve_bsky_search_tabs(adv_filters);
    let active_tab_label = if visible_tabs
        .iter()
        .any(|t| *t == ws.state.bsky_search_tab_label)
    {
        ws.state.bsky_search_tab_label.clone()
    } else {
        "Top".to_string()
    };

    let sorts: [(CommunitySearchSort, &'static str, &'static str); 3] = [
        (CommunitySearchSort::Relevance, "相关度", "Relevance"),
        (CommunitySearchSort::Top, "最热", "Top"),
        (CommunitySearchSort::Latest, "最新", "Latest"),
    ];

    div()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .flex()
        .flex_col()
        .bg(rgb(bsky.bg))
        .child(
            div()
                .w_full()
                .px(px(14.0))
                .py(px(10.0))
                .border_b_1()
                .border_color(rgb(bsky.border_contrast_low))
                .flex()
                .flex_col()
                .gap(px(8.0))
                // 1. IME-wired Search Bar + Advanced button + Search button
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id("explore-search-box")
                                .cursor_text()
                                .flex_1()
                                .min_w(px(0.0))
                                .px(px(12.0))
                                .py(px(7.5))
                                .rounded_full()
                                .bg(rgb(bsky.bg_contrast_25))
                                .border_1()
                                .border_color(if focused {
                                    rgb(bsky.primary_500)
                                } else {
                                    rgb(bsky.border_contrast_low)
                                })
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state
                                            .focus_input(ActiveCommunityInput::ExploreSearch);
                                        cx.notify();
                                    }),
                                )
                                .child(tg_icon(IconName::Search, 15.0, bsky.text_contrast_medium))
                                .child(div().flex_1().min_w(px(0.0)).child(render_input_display(
                                    &ws.state.explore_search_draft,
                                    if focused {
                                        ws.state.ime_preedit.as_deref()
                                    } else {
                                        None
                                    },
                                    tr_str(
                                        lang,
                                        "搜索帖子、用户、AI Bots、信息流或 #话题…",
                                        "Search posts, people, AI bots, feeds, #tags…",
                                    ),
                                    focused,
                                    &pal,
                                )))
                                .when(has_query, |row| {
                                    row.child(
                                        div()
                                            .id("explore-clear-btn")
                                            .cursor_pointer()
                                            .p(px(3.0))
                                            .rounded_full()
                                            .bg(rgb(bsky.bg_contrast_50))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.clear_explore_search(cx);
                                                }),
                                            )
                                            .child(tg_icon(
                                                IconName::Close,
                                                11.0,
                                                bsky.text_contrast_medium,
                                            )),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .id("explore-advanced-search-btn")
                                .cursor_pointer()
                                .px(px(11.0))
                                .py(px(7.5))
                                .rounded_full()
                                .bg(if any_adv_active {
                                    rgb(bsky.primary_50)
                                } else {
                                    rgb(bsky.bg_contrast_50)
                                })
                                .border_1()
                                .border_color(if any_adv_active {
                                    rgb(bsky.primary_500)
                                } else {
                                    rgb(bsky.border_contrast_low)
                                })
                                .text_size(bsky.fs(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(if any_adv_active {
                                    bsky.primary_500
                                } else {
                                    bsky.text_contrast_high
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.open_advanced_search_modal(cx);
                                    }),
                                )
                                .child(if any_adv_active {
                                    tr_str(lang, "高级筛选 ●", "Advanced ●")
                                } else {
                                    tr_str(lang, "高级", "Advanced")
                                }),
                        )
                        .child(
                            div()
                                .id("explore-submit-btn")
                                .cursor_pointer()
                                .px(px(14.0))
                                .py(px(7.5))
                                .rounded_full()
                                .bg(rgb(bsky.primary_500))
                                .hover({
                                    let hbg = rgb(bsky.primary_hover);
                                    move |s| s.bg(hbg)
                                })
                                .text_size(bsky.fs(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        let q = this
                                            .state
                                            .explore_search_draft
                                            .trim()
                                            .to_string();
                                        this.state.explore_show_discovery = q.is_empty();
                                        this.execute_search(q, this.state.search_tab, cx);
                                    }),
                                )
                                .child(tr_str(lang, "搜索", "Search")),
                        ),
                )
                // 2. Dynamic Bluesky Search TabBar (6 tabs or collapsed to Top/Latest when post-only filters active)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(2.0))
                        .children(visible_tabs.into_iter().map(|tab_lbl| {
                            let sel = active_tab_label == tab_lbl;
                            let mapped = search_tab_for_bsky_label(tab_lbl);
                            let hover_bg = rgb(bsky.bg_contrast_25);
                            div()
                                .id(SharedString::from(format!("explore-tab-{tab_lbl}")))
                                .cursor_pointer()
                                .px(px(10.0))
                                .pt(px(5.0))
                                .pb(px(7.0))
                                .border_b_2()
                                .border_color(if sel {
                                    rgb(bsky.primary_500)
                                } else {
                                    rgb(bsky.bg)
                                })
                                .hover(move |s| s.bg(hover_bg))
                                .text_size(bsky.fs(13.0))
                                .font_weight(if sel {
                                    FontWeight::BOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(rgb(if sel {
                                    bsky.text
                                } else {
                                    bsky.text_contrast_medium
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state.bsky_search_tab_label = tab_lbl.to_string();
                                        let q = this
                                            .state
                                            .explore_search_draft
                                            .trim()
                                            .to_string();
                                        this.execute_search(q, mapped, cx);
                                    }),
                                )
                                .child(localized_bsky_search_tab(tab_lbl, lang))
                        })),
                )
                .when(any_adv_active, |hdr| {
                    hdr.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(8.0))
                            .bg(rgb(bsky.primary_50))
                            .child(
                                div()
                                    .text_size(bsky.fs(11.5))
                                    .text_color(rgb(bsky.primary_500))
                                    .child(if post_only_active {
                                        tr_str(
                                            lang,
                                            "已启用帖子专属高级筛选 — 标签页已收起为 Top / Latest",
                                            "Post-only filters active — tabs collapsed to Top & Latest",
                                        )
                                        .to_string()
                                    } else {
                                        format!(
                                            "{}: lang:{}",
                                            tr_str(lang, "语言筛选（保留全部 6 个标签）", "Language filter (all 6 tabs active)"),
                                            adv_filters.lang.trim()
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .id("explore-clear-adv-filters")
                                    .cursor_pointer()
                                    .text_size(bsky.fs(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(bsky.primary_500))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.clear_advanced_search_filters(cx);
                                        }),
                                    )
                                    .child(tr_str(lang, "清除筛选", "Clear")),
                            ),
                    )
                }),
        )
        .child(
            div()
                .id("community-explore-scroll")
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .overflow_y_scroll()
                .p(px(14.0))
                .child(
                    div()
                        .w_full()
                        .max_w(px(600.0))
                        .mx_auto()
                        .flex()
                        .flex_col()
                        .gap(px(12.0))
                        // Quick-insert structured operator pills + Sort + Discovery toggle
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(4.0))
                                        .children(OPERATOR_PILLS.into_iter().map(
                                            |(op, zh, en, exec_now)| {
                                                let hover_bg = rgb(bsky.bg_contrast_50);
                                                div()
                                                    .id(SharedString::from(format!("explore-op-{op}")))
                                                    .cursor_pointer()
                                                    .px(px(7.0))
                                                    .py(px(3.0))
                                                    .rounded(px(6.0))
                                                    .bg(rgb(bsky.bg_contrast_25))
                                                    .border_1()
                                                    .border_color(rgb(bsky.border_contrast_low))
                                                    .hover(move |s| s.bg(hover_bg))
                                                    .text_size(bsky.fs(10.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(bsky.text_contrast_high))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.insert_explore_operator(
                                                                op, exec_now, cx,
                                                            );
                                                        }),
                                                    )
                                                    .child(tr_str(lang, zh, en))
                                            },
                                        )),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.0))
                                        .children(sorts.into_iter().map(|(s_val, zh, en)| {
                                            let active = active_sort == s_val;
                                            div()
                                                .id(SharedString::from(format!("explore-sort-{en}")))
                                                .cursor_pointer()
                                                .px(px(8.0))
                                                .py(px(3.0))
                                                .rounded(px(7.0))
                                                .bg(if active {
                                                    rgb(bsky.primary_50)
                                                } else {
                                                    rgb(bsky.bg_contrast_25)
                                                })
                                                .text_size(bsky.fs(10.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(if active {
                                                    bsky.primary_500
                                                } else {
                                                    bsky.text_contrast_medium
                                                }))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        this.set_explore_sort(s_val, cx);
                                                    }),
                                                )
                                                .child(tr_str(lang, zh, en))
                                        }))
                                        .when(has_query, |row| {
                                            row.child(
                                                div()
                                                    .id("explore-toggle-discovery-btn")
                                                    .cursor_pointer()
                                                    .px(px(8.0))
                                                    .py(px(3.0))
                                                    .rounded(px(7.0))
                                                    .bg(if show_discovery {
                                                        rgb(bsky.primary_50)
                                                    } else {
                                                        rgb(bsky.bg_contrast_25)
                                                    })
                                                    .text_size(bsky.fs(10.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(if show_discovery {
                                                        bsky.primary_500
                                                    } else {
                                                        bsky.text_contrast_medium
                                                    }))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(|this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.toggle_explore_discovery(cx);
                                                        }),
                                                    )
                                                    .child(tr_str(lang, "探索页", "Explore")),
                                            )
                                        }),
                                ),
                        )
                        // Category filter chips
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(5.0))
                                .children(EXPLORE_CATEGORIES.into_iter().map(|(cat, zh, en)| {
                                    let active = active_cat.as_deref() == cat;
                                    let cat_owned = cat.map(ToString::to_string);
                                    div()
                                        .id(SharedString::from(format!(
                                            "explore-cat-{}",
                                            cat.unwrap_or("all")
                                        )))
                                        .cursor_pointer()
                                        .px(px(9.0))
                                        .py(px(3.0))
                                        .rounded_full()
                                        .bg(if active {
                                            rgb(bsky.primary_50)
                                        } else {
                                            rgb(bsky.bg_contrast_25)
                                        })
                                        .text_size(bsky.fs(11.0))
                                        .font_weight(if active {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(rgb(if active {
                                            bsky.primary_500
                                        } else {
                                            bsky.text_contrast_medium
                                        }))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.set_explore_category(cat_owned.clone(), cx);
                                            }),
                                        )
                                        .child(tr_str(lang, zh, en))
                                })),
                        )
                        // Search Results
                        .child(render_search_results_section(ws, &bsky, cx))
                        // 5-Section Bluesky Explore Discovery Overview
                        .when(show_discovery, |col| {
                            col.child(render_discovery_overview(ws, &bsky, cx))
                        }),
                ),
        )
        .into_any_element()
}

fn render_search_results_section(
    ws: &CommunityWorkspace,
    bsky: &BlueskyPalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let has_query = !ws.state.explore_search_draft.trim().is_empty();
    let tab = ws.state.search_tab;
    let list_when_empty = matches!(
        tab,
        CommunitySearchTab::People
            | CommunitySearchTab::Bots
            | CommunitySearchTab::Communities
            | CommunitySearchTab::Media
            | CommunitySearchTab::Polls
    );
    if !has_query && !list_when_empty {
        return div();
    }
    if ws.state.search_loading {
        return render_loading_skeleton(3, &pal);
    }
    if let Some(err) = ws.state.search_error.clone() {
        return div()
            .p(px(12.0))
            .rounded(px(10.0))
            .bg(TdesktopThemePalette::rgba_with_alpha(bsky.negative_500, 0.12))
            .text_size(bsky.fs(12.5))
            .text_color(rgb(bsky.negative_500))
            .child(err);
    }
    let Some(res) = ws.state.search_result.clone() else {
        return div();
    };
    let parsed_query = parse_search_operators(&normalize_search_query(&res.query));
    let cat_filter = ws.state.search_category_filter.as_deref();
    let comm_op_filter = parsed_query.community.as_deref();
    let author_op_filter = parsed_query.author.as_deref();
    let filtered_actors: Vec<CommunityActorDto> = res
        .actors
        .into_iter()
        .filter(|a| {
            author_op_filter
                .map(|target| a.handle.eq_ignore_ascii_case(target.trim_start_matches('@')))
                .unwrap_or(true)
        })
        .collect();
    let filtered_comms: Vec<SubCommunityDto> = res
        .communities
        .into_iter()
        .filter(|c| {
            let cat_ok = cat_filter
                .map(|cat| c.category.eq_ignore_ascii_case(cat))
                .unwrap_or(true);
            let comm_ok = comm_op_filter
                .map(|target| {
                    let clean = target
                        .trim()
                        .trim_start_matches("c/")
                        .trim_start_matches("C/");
                    clean.is_empty() || c.slug.eq_ignore_ascii_case(clean)
                })
                .unwrap_or(true);
            cat_ok && comm_ok
        })
        .collect();

    let total_visible = res.posts.len() + filtered_actors.len() + filtered_comms.len();
    if total_visible == 0 {
        return div().child(render_empty_state(
            IconName::Search,
            tr_str(lang, "未找到匹配结果", "No matching results"),
            tr_str(
                lang,
                "尝试更换关键词、切换搜索标签页，或打开高级筛选对话框。",
                "Try adjusting keywords, switching tabs, or refining Advanced Search filters.",
            ),
            &pal,
        ));
    }

    let active_actor_id = ws.state.active_actor_id.clone();
    let base_url = ws.media_base_url.clone();

    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .text_size(bsky.fs(12.0))
                .text_color(rgb(bsky.text_contrast_medium))
                .child(format!(
                    "{} ({total_visible})",
                    tr_str(lang, "搜索结果", "Search Results")
                ))
                .when(!res.query.is_empty(), |row| {
                    row.child(format!("query: {}", res.query))
                }),
        )
        .children(res.posts.into_iter().enumerate().map(|(i, p)| {
            let it = FeedItemDto {
                post: p,
                explanation: None,
                rank_score: 0.0,
                is_exploration_slot: false,
            };
            render_post_card(ws, &it, i, cx)
        }))
        .children(filtered_actors.into_iter().map(|a| {
            render_explore_actor_card(a, "search", &active_actor_id, &base_url, bsky, &pal, lang, cx)
        }))
        .children(
            filtered_comms
                .into_iter()
                .map(|c| render_explore_community_card(c, "search", bsky, lang, cx)),
        )
}

fn render_discovery_overview(
    ws: &CommunityWorkspace,
    bsky: &BlueskyPalette,
    cx: &mut Context<CommunityWorkspace>,
) -> Div {
    let pal = ws.palette;
    let lang = ws.language_id.as_str();
    let cat_filter = ws.state.search_category_filter.as_deref();
    let trending: Vec<TrendingTopicDto> = ws
        .state
        .trending
        .iter()
        .filter(|t| {
            cat_filter
                .map(|cat| t.category.eq_ignore_ascii_case(cat))
                .unwrap_or(true)
        })
        .take(5)
        .cloned()
        .collect();
    let rising_comms: Vec<SubCommunityDto> = ws
        .state
        .communities
        .iter()
        .filter(|c| {
            cat_filter
                .map(|cat| c.category.eq_ignore_ascii_case(cat))
                .unwrap_or(true)
        })
        .take(5)
        .cloned()
        .collect();
    let suggested_humans: Vec<CommunityActorDto> = ws
        .state
        .recommended_actors
        .iter()
        .filter(|a| !a.actor_kind.is_bot_like())
        .take(4)
        .cloned()
        .collect();
    let featured_bots: Vec<CommunityActorDto> = ws
        .state
        .recommended_actors
        .iter()
        .filter(|a| a.actor_kind.is_bot_like())
        .take(4)
        .cloned()
        .collect();
    let video_posts: Vec<FeedItemDto> = ws
        .state
        .feed_items
        .iter()
        .filter(|it| {
            it.post.media.iter().any(|m| {
                let k = m.kind.to_ascii_lowercase();
                let u = m.url.as_deref().unwrap_or("").to_ascii_lowercase();
                k.contains("video") || u.ends_with(".mp4") || u.ends_with(".m3u8")
            })
        })
        .take(4)
        .cloned()
        .collect();
    let active_actor_id = ws.state.active_actor_id.clone();
    let base_url = ws.media_base_url.clone();

    let mut col = div().flex().flex_col().gap(px(14.0));

    // Render all 5 canonical Bluesky Explore sections driven by BSKY_EXPLORE_SECTIONS
    for section_id in BSKY_EXPLORE_SECTIONS {
        match section_id {
            "trends" => {
                col = col.child(
                    div()
                        .id("explore-section-trends")
                        .p(px(12.0))
                        .rounded(px(12.0))
                        .bg(rgb(bsky.bg_contrast_25))
                        .border_1()
                        .border_color(rgb(bsky.border_contrast_low))
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(tg_icon(IconName::FlameTrending, 15.0, bsky.primary_500))
                                        .child(
                                            div()
                                                .text_size(bsky.fs(14.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(bsky.text))
                                                .child(tr_str(lang, "实时趋势", "Trending")),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("explore-refresh-trending-btn")
                                        .cursor_pointer()
                                        .px(px(8.0))
                                        .py(px(3.0))
                                        .rounded_full()
                                        .bg(rgb(bsky.bg_contrast_50))
                                        .text_size(bsky.fs(11.0))
                                        .text_color(rgb(bsky.primary_500))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.refresh_trending_discovery(cx);
                                            }),
                                        )
                                        .child(tr_str(lang, "刷新", "Refresh")),
                                ),
                        )
                        .when(trending.is_empty(), |c| {
                            c.child(
                                div()
                                    .text_size(bsky.fs(12.0))
                                    .text_color(rgb(bsky.text_contrast_medium))
                                    .child(tr_str(
                                        lang,
                                        "当前分类暂无趋势话题",
                                        "No trending topics in this category yet",
                                    )),
                            )
                        })
                        .children(trending.iter().cloned().enumerate().map(|(i, t)| {
                            render_trending_row(i, t, bsky, lang, cx)
                        })),
                );
            }
            "videos" => {
                col = col.child(
                    div()
                        .id("explore-section-videos")
                        .p(px(12.0))
                        .rounded(px(12.0))
                        .bg(rgb(bsky.bg_contrast_25))
                        .border_1()
                        .border_color(rgb(bsky.border_contrast_low))
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(tg_icon(IconName::Camera, 15.0, bsky.primary_500))
                                .child(
                                    div()
                                        .text_size(bsky.fs(14.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(bsky.text))
                                        .child(tr_str(lang, "热门视频", "Trending Videos")),
                                ),
                        )
                        .when(video_posts.is_empty(), |c| {
                            c.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .id("explore-video-discover-pill")
                                            .cursor_pointer()
                                            .px(px(12.0))
                                            .py(px(8.0))
                                            .rounded(px(10.0))
                                            .bg(rgb(bsky.bg))
                                            .border_1()
                                            .border_color(rgb(bsky.border_contrast_low))
                                            .text_size(bsky.fs(12.0))
                                            .text_color(rgb(bsky.text_contrast_medium))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.insert_explore_operator(
                                                        "has:media", true, cx,
                                                    );
                                                }),
                                            )
                                            .child(tr_str(
                                                lang,
                                                "▶ 浏览社区精选短视频与直播流 →",
                                                "▶ Browse community video highlights →",
                                            )),
                                    ),
                            )
                        })
                        .when(!video_posts.is_empty(), |c| {
                            c.child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(8.0))
                                    .children(video_posts.iter().cloned().map(|it| {
                                        let pid = it.post.post_id.clone();
                                        let preview = it.post.body.chars().take(48).collect::<String>();
                                        div()
                                            .id(SharedString::from(format!("explore-vid-{pid}")))
                                            .cursor_pointer()
                                            .w(px(172.0))
                                            .p(px(10.0))
                                            .rounded(px(10.0))
                                            .bg(rgb(bsky.bg))
                                            .border_1()
                                            .border_color(rgb(bsky.border_contrast_low))
                                            .flex()
                                            .flex_col()
                                            .gap(px(4.0))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.open_post_detail(pid.clone(), cx);
                                                }),
                                            )
                                            .child(
                                                div()
                                                    .text_size(bsky.fs(11.0))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(rgb(bsky.primary_500))
                                                    .child(format!("▶ @{}", it.post.author_handle)),
                                            )
                                            .child(
                                                div()
                                                    .text_size(bsky.fs(11.5))
                                                    .text_color(rgb(bsky.text_contrast_high))
                                                    .child(preview),
                                            )
                                    })),
                            )
                        }),
                );
            }
            "suggested_accounts" => {
                col = col.child(
                    div()
                        .id("explore-section-suggested-accounts")
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(tg_icon(IconName::ContactsUsers, 15.0, bsky.primary_500))
                                .child(
                                    div()
                                        .text_size(bsky.fs(14.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(bsky.text))
                                        .child(tr_str(lang, "推荐关注账户", "Suggested Accounts")),
                                ),
                        )
                        .when(suggested_humans.is_empty(), |c| {
                            c.child(
                                div()
                                    .text_size(bsky.fs(12.0))
                                    .text_color(rgb(bsky.text_contrast_medium))
                                    .child(tr_str(
                                        lang,
                                        "刷新以发现活跃人类创作者",
                                        "Refresh to discover active human accounts",
                                    )),
                            )
                        })
                        .children(suggested_humans.iter().cloned().map(|a| {
                            render_explore_actor_card(
                                a,
                                "suggested",
                                &active_actor_id,
                                &base_url,
                                bsky,
                                &pal,
                                lang,
                                cx,
                            )
                        })),
                );
            }
            "starter_packs" => {
                let packs = [
                    (
                        "at://did:plc:fabushi/app.bsky.graph.starterpack/rust-ai",
                        "Rust & AI Bot Builders",
                        "Curated Humans & AI Bots building decentralized ATProto apps",
                    ),
                    (
                        "at://did:plc:fabushi/app.bsky.graph.starterpack/bot-citizens",
                        "First-Class AI Bot Citizens",
                        "Follow verified autonomous AI Bots and creation curators in one click",
                    ),
                ];
                col = col.child(
                    div()
                        .id("explore-section-starter-packs")
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(tg_icon(
                                            IconName::WorkflowLayoutGrid,
                                            15.0,
                                            bsky.primary_500,
                                        ))
                                        .child(
                                            div()
                                                .text_size(bsky.fs(14.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(bsky.text))
                                                .child(tr_str(lang, "精选新手包", "Starter Packs")),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("explore-all-packs-link")
                                        .cursor_pointer()
                                        .text_size(bsky.fs(11.5))
                                        .text_color(rgb(bsky.text_link))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.navigate_to(CommunityRoute::Lists, cx);
                                            }),
                                        )
                                        .child(tr_str(lang, "查看全部 →", "See all →")),
                                ),
                        )
                        .children(packs.into_iter().enumerate().map(|(i, (uri, title, desc))| {
                            let pack_uri = uri.to_string();
                            div()
                                .id(SharedString::from(format!("explore-starter-pack-{i}")))
                                .cursor_pointer()
                                .p(px(11.0))
                                .rounded(px(11.0))
                                .bg(rgb(bsky.bg_contrast_25))
                                .border_1()
                                .border_color(rgb(bsky.border_contrast_low))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.navigate_to(
                                            CommunityRoute::StarterPack(pack_uri.clone()),
                                            cx,
                                        );
                                    }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .text_size(bsky.fs(13.5))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(bsky.text))
                                                .child(title),
                                        )
                                        .child(
                                            div()
                                                .text_size(bsky.fs(11.5))
                                                .text_color(rgb(bsky.text_contrast_medium))
                                                .child(desc),
                                        ),
                                )
                                .child(
                                    div()
                                        .px(px(10.0))
                                        .py(px(4.5))
                                        .rounded_full()
                                        .bg(rgb(bsky.primary_500))
                                        .text_size(bsky.fs(11.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xFFFFFF))
                                        .child(tr_str(lang, "打开", "Open")),
                                )
                        })),
                );
            }
            "featured_ai_bots" => {
                col = col.child(
                    div()
                        .id("explore-section-featured-ai-bots")
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(tg_icon(IconName::BotRobot, 15.0, bsky.labeler_purple))
                                        .child(
                                            div()
                                                .text_size(bsky.fs(14.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(bsky.text))
                                                .child(tr_str(
                                                    lang,
                                                    "精选一等公民 AI Bots",
                                                    "Featured AI Bots",
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("explore-bot-studio-link")
                                        .cursor_pointer()
                                        .text_size(bsky.fs(11.5))
                                        .text_color(rgb(bsky.text_link))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.navigate_to(CommunityRoute::BotStudio, cx);
                                            }),
                                        )
                                        .child(tr_str(lang, "Bot 工作室 →", "Bot Studio →")),
                                ),
                        )
                        .children(featured_bots.iter().cloned().map(|a| {
                            render_explore_actor_card(
                                a,
                                "bot",
                                &active_actor_id,
                                &base_url,
                                bsky,
                                &pal,
                                lang,
                                cx,
                            )
                        })),
                );
            }
            _ => {}
        }
    }

    // Legacy Rising c/ Communities shelf preserved below Bluesky's 5 Explore sections
    col.child(
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(tg_icon(IconName::CommunityGlobe, 14.5, bsky.primary_500))
                            .child(
                                div()
                                    .text_size(bsky.fs(13.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(bsky.text))
                                    .child(tr_str(lang, "活跃社区与 Feeds (c/)", "Feeds & Communities (c/)")),
                            ),
                    )
                    .child(
                        div()
                            .id("explore-create-comm-btn")
                            .cursor_pointer()
                            .px(px(9.0))
                            .py(px(3.5))
                            .rounded_full()
                            .bg(rgb(bsky.primary_50))
                            .text_size(bsky.fs(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(bsky.primary_500))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.open_create_community_modal(cx);
                                }),
                            )
                            .child(tr_str(lang, "+ 创建社区", "+ Create c/")),
                    ),
            )
            .children(
                rising_comms
                    .into_iter()
                    .map(|c| render_explore_community_card(c, "disc", bsky, lang, cx)),
            ),
    )
}

fn render_trending_row(
    idx: usize,
    topic: TrendingTopicDto,
    bsky: &BlueskyPalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> Stateful<Div> {
    let kind = topic.kind;
    let slug_or_tag = topic.slug_or_tag.clone();
    let max_bin = topic.sparkline.iter().copied().max().unwrap_or(1).max(1);
    let hover_bg = rgb(bsky.bg_contrast_50);

    div()
        .id(SharedString::from(format!("explore-trend-{idx}-{}", topic.id)))
        .cursor_pointer()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(9.0))
        .bg(rgb(bsky.bg))
        .border_1()
        .border_color(rgb(bsky.border_contrast_low))
        .hover(move |s| s.bg(hover_bg))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                if kind == TrendingItemKind::Community {
                    let clean = slug_or_tag.trim_start_matches("c/").to_string();
                    this.navigate_to(CommunityRoute::CommunityPage(clean), cx);
                } else {
                    this.state.explore_search_draft = slug_or_tag.clone();
                    this.state.explore_show_discovery = false;
                    this.execute_search(slug_or_tag.clone(), CommunitySearchTab::Top, cx);
                }
            }),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(bsky.fs(10.5))
                        .text_color(rgb(bsky.text_contrast_medium))
                        .child(format!("{}. · {}", idx + 1, topic.category))
                        .child(format!(
                            "· {}H / {}B",
                            topic.human_posts_count, topic.bot_posts_count
                        )),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(bsky.fs(13.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(bsky.text))
                        .child(topic.label),
                )
                .child(
                    div()
                        .text_size(bsky.fs(10.5))
                        .text_color(rgb(bsky.text_contrast_low))
                        .child(format!(
                            "{} {} · v={:.1}",
                            format_compact_count(topic.posts_count_24h as i64),
                            tr_str(lang, "条帖子 (24h)", "posts (24h)"),
                            topic.velocity_score
                        )),
                ),
        )
        .when(!topic.sparkline.is_empty(), |row| {
            row.child(
                div()
                    .flex()
                    .items_end()
                    .gap(px(2.0))
                    .h(px(22.0))
                    .children(topic.sparkline.into_iter().take(6).map(|v| {
                        let h_px = ((v as f32 / max_bin as f32) * 18.0).clamp(3.0, 20.0);
                        div()
                            .w(px(4.0))
                            .h(px(h_px))
                            .rounded(px(2.0))
                            .bg(rgb(bsky.primary_500))
                    })),
            )
        })
}

#[allow(clippy::too_many_arguments)]
fn render_explore_actor_card(
    actor: CommunityActorDto,
    prefix: &str,
    active_actor_id: &str,
    base_url: &str,
    bsky: &BlueskyPalette,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> Stateful<Div> {
    let handle = actor.handle.clone();
    let aid = actor.actor_id.clone();
    let is_self = actor.actor_id == active_actor_id;
    let following = actor.is_following;
    let linked_uid = actor.linked_user_id.filter(|uid| *uid > 0 && !is_self);

    div()
        .id(SharedString::from(format!(
            "explore-{prefix}-actor-{}",
            actor.actor_id
        )))
        .cursor_pointer()
        .p(px(11.0))
        .rounded(px(11.0))
        .bg(rgb(bsky.bg_contrast_25))
        .border_1()
        .border_color(rgb(bsky.border_contrast_low))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.open_actor_profile(handle.clone(), cx);
            }),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(render_bsky_user_avatar(
                    &actor.actor_id,
                    &actor.display_name,
                    actor.actor_kind,
                    BskyAvatarKind::User,
                    actor.avatar_media_id.as_deref(),
                    &actor.avatar_shape,
                    &actor.avatar_color,
                    40.0,
                    false,
                    false,
                    base_url,
                    bsky,
                    pal,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(bsky.fs(13.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(bsky.text))
                                        .child(actor.display_name),
                                )
                                .child(render_bsky_profile_badges(
                                    &actor.actor_id,
                                    &actor.handle,
                                    actor.actor_kind,
                                    actor.verified_tier,
                                    false,
                                    actor.actor_kind.is_bot_like(),
                                    actor.bot_badge.as_deref(),
                                    actor.bot_model.as_deref(),
                                    bsky,
                                    lang,
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(bsky.fs(11.5))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .child(format!(
                                    "@{} · {} {}",
                                    actor.handle,
                                    format_compact_count(actor.followers_count as i64),
                                    tr_str(lang, "关注者", "followers"),
                                )),
                        )
                        .when(!actor.bio.trim().is_empty(), |col| {
                            col.child(
                                div()
                                    .truncate()
                                    .text_size(bsky.fs(12.0))
                                    .text_color(rgb(bsky.text_contrast_high))
                                    .child(actor.bio),
                            )
                        }),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .flex_shrink_0()
                .when_some(linked_uid, |row, uid| {
                    row.child(
                        div()
                            .id(SharedString::from(format!(
                                "explore-{prefix}-dm-{}",
                                actor.actor_id
                            )))
                            .cursor_pointer()
                            .px(px(9.0))
                            .py(px(4.5))
                            .rounded_full()
                            .bg(rgb(bsky.bg_contrast_50))
                            .text_size(bsky.fs(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(bsky.text))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.emit_action(
                                        CommunityWorkspaceAction::OpenDmWithActor {
                                            linked_user_id: uid,
                                        },
                                        cx,
                                    );
                                }),
                            )
                            .child(if actor.actor_kind.is_bot_like() {
                                tr_str(lang, "对话", "Chat")
                            } else {
                                tr_str(lang, "私信", "Message")
                            }),
                    )
                })
                .when(!is_self, |row| {
                    row.child(
                        div()
                            .id(SharedString::from(format!(
                                "explore-{prefix}-follow-{}",
                                actor.actor_id
                            )))
                            .cursor_pointer()
                            .px(px(11.0))
                            .py(px(4.5))
                            .rounded_full()
                            .bg(if following {
                                rgb(bsky.bg_contrast_50)
                            } else {
                                rgb(bsky.primary_500)
                            })
                            .text_size(bsky.fs(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(if following { bsky.text } else { 0xFFFFFF }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_follow_actor(aid.clone(), !following, cx);
                                }),
                            )
                            .child(if following {
                                tr_str(lang, "已关注", "Following")
                            } else {
                                tr_str(lang, "关注", "Follow")
                            }),
                    )
                }),
        )
}

fn render_explore_community_card(
    comm: SubCommunityDto,
    prefix: &str,
    bsky: &BlueskyPalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> Stateful<Div> {
    let nav_slug = comm.slug.clone();
    let join_slug = comm.slug.clone();
    let joined = comm.is_joined;
    let emoji = if comm.icon_emoji.trim().is_empty() {
        "🌐".to_string()
    } else {
        comm.icon_emoji.clone()
    };

    div()
        .id(SharedString::from(format!(
            "explore-{prefix}-comm-{}",
            comm.slug
        )))
        .cursor_pointer()
        .p(px(11.0))
        .rounded(px(11.0))
        .bg(rgb(bsky.bg_contrast_25))
        .border_1()
        .border_color(rgb(bsky.border_contrast_low))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.navigate_to(CommunityRoute::CommunityPage(nav_slug.clone()), cx);
            }),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap(px(9.0))
                .child(
                    div()
                        .w(px(36.0))
                        .h(px(36.0))
                        .rounded(px(9.0))
                        .bg(rgb(bsky.bg_contrast_50))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(16.0))
                        .child(emoji),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .truncate()
                                .text_size(bsky.fs(13.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(bsky.text_link))
                                .child(format!("c/{} · {}", comm.slug, comm.name)),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(bsky.fs(11.5))
                                .text_color(rgb(bsky.text_contrast_medium))
                                .child(comm.description),
                        )
                        .child(
                            div()
                                .text_size(bsky.fs(10.5))
                                .text_color(rgb(bsky.text_contrast_low))
                                .child(format!(
                                    "{} {} ({}H · {}B) · {} {}",
                                    format_compact_count(comm.member_count as i64),
                                    tr_str(lang, "成员", "members"),
                                    comm.human_member_count,
                                    comm.bot_member_count,
                                    format_compact_count(comm.posts_count as i64),
                                    tr_str(lang, "帖子", "posts"),
                                )),
                        ),
                ),
        )
        .child(
            div()
                .id(SharedString::from(format!(
                    "explore-{prefix}-join-{}",
                    comm.slug
                )))
                .cursor_pointer()
                .flex_shrink_0()
                .px(px(11.0))
                .py(px(5.0))
                .rounded_full()
                .bg(if joined {
                    rgb(bsky.bg_contrast_50)
                } else {
                    rgb(bsky.primary_500)
                })
                .text_size(bsky.fs(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(if joined { bsky.text } else { 0xFFFFFF }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_join_community(join_slug.clone(), !joined, cx);
                    }),
                )
                .child(if joined {
                    tr_str(lang, "已加入", "Joined")
                } else {
                    tr_str(lang, "加入", "Join")
                }),
        )
}

/// Renders the Bluesky `AdvancedSearchDialog` modal (`BSKY-F27`) with IME-wired inputs and live
/// post-only filter tab-collapse preview (`Top` / `Latest` vs all 6 tabs when only `lang:` is set).
pub fn render_advanced_search_modal(
    ws: &CommunityWorkspace,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let bsky = ws.bsky_palette();
    let lang = ws.language_id.as_str();
    let f = &ws.state.bsky_adv_search;
    let preview_tabs = resolve_bsky_search_tabs(f);
    let post_only = has_post_only_search_filters(f);

    let field_box = |id: &'static str,
                     text: &str,
                     placeholder: &str,
                     target: ActiveCommunityInput,
                     cx: &mut Context<CommunityWorkspace>| {
        let focused = ws.state.active_input == target;
        let preedit = if focused {
            ws.state.ime_preedit.as_deref()
        } else {
            None
        };
        div()
            .id(id)
            .cursor_text()
            .w_full()
            .min_h(px(34.0))
            .px(px(10.0))
            .py(px(7.0))
            .rounded(px(8.0))
            .bg(rgb(bsky.bg_contrast_25))
            .border_1()
            .border_color(if focused {
                rgb(bsky.primary_500)
            } else {
                rgb(bsky.border_contrast_low)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.state.focus_input(target);
                    cx.notify();
                }),
            )
            .child(render_input_display(text, preedit, placeholder, focused, &pal))
    };

    let reply_opts = [("", "Any"), ("exclude", "Exclude replies"), ("only", "Replies only")];

    let card = macos_modal_card("community-advanced-search-modal-card", pal)
        .w(px(500.0))
        .max_w_full()
        .bg(rgb(bsky.bg))
        .border_color(rgb(bsky.border_contrast_low))
        .flex()
        .flex_col()
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .px(px(16.0))
                .py(px(12.0))
                .border_b_1()
                .border_color(rgb(bsky.border_contrast_low))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(bsky.fs(15.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(bsky.text))
                        .child(tr_str(lang, "高级搜索筛选", "Advanced Search")),
                )
                .child(
                    div()
                        .id("adv-search-close")
                        .cursor_pointer()
                        .p(px(5.0))
                        .rounded_full()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.close_advanced_search_modal(cx);
                            }),
                        )
                        .child(tg_icon(IconName::Close, 14.0, bsky.text_contrast_medium)),
                ),
        )
        .child(
            div()
                .p(px(14.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(bsky.fs(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(bsky.text_contrast_medium))
                        .child(tr_str(lang, "发帖作者 (from:@handle)", "From account (from:@handle)")),
                )
                .child(field_box(
                    "adv-search-from",
                    &f.from_handle,
                    "alice.bsky.social",
                    ActiveCommunityInput::AdvSearchFrom,
                    cx,
                ))
                .child(
                    div()
                        .text_size(bsky.fs(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(bsky.text_contrast_medium))
                        .child(tr_str(lang, "提及账户 (mentions:@handle)", "Mentions (mentions:@handle)")),
                )
                .child(field_box(
                    "adv-search-mentions",
                    &f.mentions,
                    "ferris_bot.bsky.social",
                    ActiveCommunityInput::AdvSearchMentions,
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(bsky.fs(11.0))
                                        .text_color(rgb(bsky.text_contrast_medium))
                                        .child("Since (YYYY-MM-DD)"),
                                )
                                .child(field_box(
                                    "adv-search-since",
                                    &f.since_date,
                                    "2026-01-01",
                                    ActiveCommunityInput::AdvSearchSince,
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(bsky.fs(11.0))
                                        .text_color(rgb(bsky.text_contrast_medium))
                                        .child("Until (YYYY-MM-DD)"),
                                )
                                .child(field_box(
                                    "adv-search-until",
                                    &f.until_date,
                                    "2026-12-31",
                                    ActiveCommunityInput::AdvSearchUntil,
                                    cx,
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(bsky.fs(11.0))
                                        .text_color(rgb(bsky.text_contrast_medium))
                                        .child("Domain (domain:)"),
                                )
                                .child(field_box(
                                    "adv-search-domain",
                                    &f.domain,
                                    "bsky.app",
                                    ActiveCommunityInput::AdvSearchDomain,
                                    cx,
                                )),
                        )
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(bsky.fs(11.0))
                                        .text_color(rgb(bsky.text_contrast_medium))
                                        .child("Language (lang: — keeps all 6 tabs)"),
                                )
                                .child(field_box(
                                    "adv-search-lang",
                                    &f.lang,
                                    "en / zh / ja",
                                    ActiveCommunityInput::AdvSearchLang,
                                    cx,
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(6.0))
                        .pt(px(2.0))
                        .child(
                            div()
                                .id("adv-search-has-media-toggle")
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded_full()
                                .bg(if f.has_media {
                                    rgb(bsky.primary_500)
                                } else {
                                    rgb(bsky.bg_contrast_50)
                                })
                                .text_size(bsky.fs(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(if f.has_media { 0xFFFFFF } else { bsky.text }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state.bsky_adv_search.has_media =
                                            !this.state.bsky_adv_search.has_media;
                                        cx.notify();
                                    }),
                                )
                                .child(if f.has_media {
                                    "✓ has:media"
                                } else {
                                    "has:media"
                                }),
                        )
                        .children(reply_opts.into_iter().map(|(val, lbl)| {
                            let active = f.replies_filter == val;
                            let val_s = val.to_string();
                            div()
                                .id(SharedString::from(format!("adv-search-rep-{lbl}")))
                                .cursor_pointer()
                                .px(px(9.0))
                                .py(px(5.0))
                                .rounded_full()
                                .bg(if active {
                                    rgb(bsky.primary_50)
                                } else {
                                    rgb(bsky.bg_contrast_50)
                                })
                                .text_size(bsky.fs(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(if active {
                                    bsky.primary_500
                                } else {
                                    bsky.text_contrast_medium
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state.bsky_adv_search.replies_filter = val_s.clone();
                                        cx.notify();
                                    }),
                                )
                                .child(lbl)
                        })),
                )
                .child(
                    div()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(rgb(bsky.bg_contrast_25))
                        .text_size(bsky.fs(11.5))
                        .text_color(rgb(if post_only {
                            bsky.primary_500
                        } else {
                            bsky.text_contrast_medium
                        }))
                        .child(format!(
                            "Visible tabs ({}): {}",
                            preview_tabs.len(),
                            preview_tabs.join(" · ")
                        )),
                ),
        )
        .child(
            div()
                .px(px(16.0))
                .py(px(11.0))
                .border_t_1()
                .border_color(rgb(bsky.border_contrast_low))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .id("adv-search-reset")
                        .cursor_pointer()
                        .text_size(bsky.fs(12.0))
                        .text_color(rgb(bsky.text_contrast_medium))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.clear_advanced_search_filters(cx);
                            }),
                        )
                        .child(tr_str(lang, "重置", "Reset")),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            macos_secondary_pill_btn(
                                "adv-search-cancel",
                                tr_str(lang, "取消", "Cancel"),
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.close_advanced_search_modal(cx);
                                }),
                            ),
                        )
                        .child(
                            macos_primary_pill_btn(
                                "adv-search-apply",
                                tr_str(lang, "应用搜索", "Apply"),
                                pal,
                            )
                            .bg(rgb(bsky.primary_500))
                            .text_color(rgb(0xFFFFFF))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.apply_advanced_search_modal(cx);
                                }),
                            ),
                        ),
                ),
        );

    div()
        .id("community-advanced-search-backdrop")
        .absolute()
        .inset_0()
        .occlude()
        .bg(macos_modal_backdrop_rgba(pal))
        .p(px(16.0))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.close_advanced_search_modal(cx);
            }),
        )
        .child(card)
        .into_any_element()
}

