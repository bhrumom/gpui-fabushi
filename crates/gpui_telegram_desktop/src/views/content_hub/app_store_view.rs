//! Apple App Store macOS unified storefront (`AppStoreHubView`): Today / Discover editorial
//! hero cards, Create / Work / Play / Develop / Categories / Installed tabs, and shelves
//! aggregating published `App` creations, `.fapp` offline apps, hosted Web Apps, and MiniApp
//! categories (including Games as a first-class MiniApp category).

use fabushi_harness::apps::{HostedInstalledAppRecord, InstalledAppRecord, SemVer};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::creations::{
    AppStoreListingPayload, AppStoreMiniAppEntry, CatalogSortMode, CreationKind, CreationPayload,
    CreationReviewStatus, PublicCatalogItemDto, UpsertCreationStateRequest, UserCreationDto,
};
use gpui_telegram_proto::miniapp_package_contracts::{
    AppCatalogItemDto, AppDistributionKind, AppForkSourceSpec, CANONICAL_MINIAPP_CATEGORIES,
    is_game_miniapp_category, miniapp_category_display_label, miniapp_category_matches_filter,
    normalize_miniapp_category,
};

use crate::components::bots::fapp_host_ui::FappManageAction;
use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette};
use crate::views::content_hub::apple_primitives::{
    OPENBOT_MARKETPLACE_CONTENT_MAX_WIDTH, apple_grouped_card, apple_shelf_header,
    cover_artwork_box, creation_kind_accent, creation_kind_label, empty_state_card_shell,
    filter_pill, openbot_marketplace_nav_item, openbot_marketplace_shell, openbot_page_header,
    openbot_primary_cta_btn, openbot_secondary_btn, parse_hex_color, rating_pill,
    render_editable_field_box, review_status_badge,
};
use crate::views::content_hub::{
    ContentHubEvent, ContentHubInputTarget, ContentHubSection, ContentHubWorkspace,
    MiniAppStudioTab, render_community_reviews_panel,
};

pub const APPSTORE_ACCENT: u32 = 0x3A3A3E;

/// Primary MiniApp category filter slugs surfaced directly as quick filter pills inside MiniApps.
pub const MINIAPP_QUICK_CATEGORY_FILTERS: &[&str] = &[
    "game",
    "tool",
    "productivity",
    "ai",
    "entertainment",
    "education",
    "developer",
];

/// Canonical macOS App Store sub-navigation tabs.
pub const APPSTORE_SUB_TABS: &[(&str, &str, &str)] = &[
    ("today", "探索", "Discover"),
    ("create", "创作", "Create"),
    ("work", "工作", "Work"),
    ("play", "娱乐", "Play"),
    ("develop", "开发", "Develop"),
    ("categories", "类别", "Categories"),
    ("installed", "常用", "My Apps"),
];

pub fn normalize_appstore_sub_tab(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "today" | "discover" | "featured" => "today",
        "create" | "creativity" => "create",
        "work" | "productivity" => "work",
        "play" | "entertainment" => "play",
        "develop" | "developer" => "develop",
        "categories" | "browse" => "categories",
        "installed" | "saved" | "my_apps" | "favorites" | "updates" | "library" => "installed",
        _ => "today",
    }
}

/// Sanitizes a bot username handle, stripping leading `@` and whitespace and rejecting empty,
/// dot-only (e.g. `.`, `..`), or otherwise malformed slugs so UI never displays `@.` or `@`.
pub fn sanitize_miniapp_bot_username(raw: &str) -> Option<&str> {
    let clean = raw.trim().trim_start_matches('@').trim();
    if clean.is_empty()
        || clean.starts_with('.')
        || clean.ends_with('.')
        || !clean.chars().any(|c| c.is_ascii_alphanumeric())
        || clean
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#'))
    {
        return None;
    }
    Some(clean)
}

/// Extracts a clean display host (e.g. `sarvakosa.com`) from a public HTTP(S) web URL.
pub fn extract_web_url_host(web_url: &str) -> Option<String> {
    let origin = browser_policy::destination_origin(web_url.trim())?;
    let authority = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
        .unwrap_or(&origin);
    let host = if authority.starts_with('[') {
        authority
    } else {
        authority.split(':').next().unwrap_or(authority)
    }
    .trim();
    (!host.is_empty()).then(|| host.to_string())
}

/// Formats an online Mini App card subtitle cleanly:
/// - With a valid bot handle: `@handle · description` (or `@handle` if description is empty)
/// - Without a bot handle (standalone Web App): `host · description` (or `host` / `description`)
/// Never renders broken `@.` or `@ · ...` strings.
pub fn format_miniapp_subtitle(bot_username: &str, web_url: &str, description: &str) -> String {
    let desc = description.trim();
    if let Some(handle) = sanitize_miniapp_bot_username(bot_username) {
        if desc.is_empty() {
            format!("@{handle}")
        } else {
            format!("@{handle} · {desc}")
        }
    } else if let Some(host) = extract_web_url_host(web_url) {
        if desc.is_empty() {
            host
        } else {
            format!("{host} · {desc}")
        }
    } else {
        desc.to_string()
    }
}

/// Returns `true` when an online `AppStoreMiniAppEntry` duplicates a local `HostedInstalledAppRecord`
/// (e.g., locally-projected botless `hostedUrl` entries that already appear under Personal Web Shortcuts).
pub fn miniapp_entry_matches_hosted_record(
    entry: &AppStoreMiniAppEntry,
    rec: &HostedInstalledAppRecord,
) -> bool {
    let entry_origin = browser_policy::destination_origin(entry.web_url.trim());
    let rec_origin = browser_policy::destination_origin(rec.canonical_origin.trim())
        .or_else(|| browser_policy::destination_origin(rec.launch_url.trim()));
    let origin_matches = matches!(
        (entry_origin.as_deref(), rec_origin.as_deref()),
        (Some(eo), Some(ro)) if eo.eq_ignore_ascii_case(ro)
    );
    if sanitize_miniapp_bot_username(&entry.bot_username).is_none() {
        return origin_matches
            || (!entry.short_name.trim().is_empty()
                && (entry.short_name.trim().eq_ignore_ascii_case(rec.slug.trim())
                    || entry.short_name.trim().eq_ignore_ascii_case(rec.app_id.trim())))
            || (!entry.title.trim().is_empty()
                && entry.title.trim().eq_ignore_ascii_case(rec.name.trim()));
    }
    false
}

/// Returns `true` when a botless `AppStoreMiniAppEntry` duplicates a `HostedUrl` item already
/// surfaced in the official store catalog (`remote_fapp_catalog`).
fn miniapp_entry_matches_hosted_catalog_item(
    entry: &AppStoreMiniAppEntry,
    item: &AppCatalogItemDto,
) -> bool {
    if item.distribution_kind != AppDistributionKind::HostedUrl
        || sanitize_miniapp_bot_username(&entry.bot_username).is_some()
    {
        return false;
    }
    let entry_origin = browser_policy::destination_origin(entry.web_url.trim());
    let item_origin = item.hosted_web.as_ref().and_then(|hw| {
        browser_policy::destination_origin(hw.canonical_origin.trim())
            .or_else(|| browser_policy::destination_origin(hw.launch_url.trim()))
    });
    if matches!(
        (entry_origin.as_deref(), item_origin.as_deref()),
        (Some(eo), Some(io)) if eo.eq_ignore_ascii_case(io)
    ) {
        return true;
    }
    !entry.short_name.trim().is_empty()
        && (entry.short_name.trim().eq_ignore_ascii_case(item.slug.trim())
            || entry.short_name.trim().eq_ignore_ascii_case(item.id.trim()))
}

/// Computes the deduplicated total count of online Mini Apps / Web Shortcuts surfaced under
/// Marketplace `小程序` (`Mini Apps`) without double-counting hosted web apps across
/// `installed_hosted_records`, `remote_fapp_catalog`, and `installed_miniapps`.
pub fn deduplicated_online_miniapp_count(ws: &ContentHubWorkspace) -> usize {
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for rec in &ws.installed_hosted_records {
        let key = browser_policy::destination_origin(rec.canonical_origin.trim())
            .or_else(|| browser_policy::destination_origin(rec.launch_url.trim()))
            .map(|o| format!("origin:{}", o.to_ascii_lowercase()))
            .unwrap_or_else(|| format!("id:{}", rec.app_id.trim().to_ascii_lowercase()));
        seen.insert(key);
    }
    for item in &ws.remote_fapp_catalog {
        if item.distribution_kind != AppDistributionKind::HostedUrl {
            continue;
        }
        let key = item
            .hosted_web
            .as_ref()
            .and_then(|hw| {
                browser_policy::destination_origin(hw.canonical_origin.trim())
                    .or_else(|| browser_policy::destination_origin(hw.launch_url.trim()))
            })
            .map(|o| format!("origin:{}", o.to_ascii_lowercase()))
            .unwrap_or_else(|| format!("id:{}", item.id.trim().to_ascii_lowercase()));
        seen.insert(key);
    }
    for m in &ws.installed_miniapps {
        if crate::components::bots::fapp_host::is_fabushi_app_uri(&m.web_url) {
            continue;
        }
        if ws
            .installed_hosted_records
            .iter()
            .any(|rec| miniapp_entry_matches_hosted_record(m, rec))
        {
            continue;
        }
        let key = if let Some(un) = sanitize_miniapp_bot_username(&m.bot_username) {
            format!(
                "bot:{}:{}",
                un.to_ascii_lowercase(),
                m.short_name.trim().to_ascii_lowercase()
            )
        } else if let Some(orig) = browser_policy::destination_origin(m.web_url.trim()) {
            format!("origin:{}", orig.to_ascii_lowercase())
        } else {
            format!("short:{}", m.short_name.trim().to_ascii_lowercase())
        };
        seen.insert(key);
    }
    seen.len()
}

/// Returns a localized display label for a MiniApp category slug or alias
/// (e.g. `"game"` -> `"游戏"` / `"Games"`, `"tool"` -> `"工具"` / `"Tools"`).
pub fn localized_miniapp_category_label(raw: &str, lang: &str) -> &'static str {
    if lang.starts_with("zh") {
        return miniapp_category_display_label(raw);
    }
    match normalize_miniapp_category(raw).as_str() {
        "game" => "Games",
        "tool" => "Tools",
        "productivity" => "Productivity",
        "ai" => "AI Assistants",
        "entertainment" => "Entertainment",
        "education" => "Education",
        "reference" => "Reference",
        "social" => "Social",
        "finance" => "Finance",
        "commerce" => "Commerce",
        "lifestyle" => "Lifestyle",
        "developer" => "Developer",
        _ => "Apps",
    }
}

fn miniapp_category_matches_sub_tab(category: &str, tab: &str) -> bool {
    match tab {
        "work" => matches!(
            normalize_miniapp_category(category).as_str(),
            "productivity" | "tool" | "finance" | "commerce" | "reference"
        ),
        "play" => matches!(
            normalize_miniapp_category(category).as_str(),
            "game" | "entertainment" | "social" | "lifestyle"
        ),
        "develop" => matches!(
            normalize_miniapp_category(category).as_str(),
            "developer" | "ai" | "tool"
        ),
        "create" => matches!(
            normalize_miniapp_category(category).as_str(),
            "ai" | "education" | "reference" | "productivity"
        ),
        _ => true,
    }
}

fn catalog_item_matches_miniapp_category(
    item: &PublicCatalogItemDto,
    filter_category: &str,
) -> bool {
    if item
        .genres
        .iter()
        .chain(item.tags.iter())
        .any(|g| miniapp_category_matches_filter(g, filter_category))
    {
        return true;
    }
    if is_game_miniapp_category(filter_category) {
        let hay = format!("{} {} {}", item.title, item.subtitle, item.summary).to_lowercase();
        return hay.contains("game")
            || hay.contains("游戏")
            || hay.contains("小游戏")
            || hay.contains("arcade")
            || hay.contains("puzzle");
    }
    false
}

fn miniapp_entry_matches_category(
    app: &AppStoreMiniAppEntry,
    filter_category: &str,
    available_fapps: &[AppCatalogItemDto],
    installed_fapps: &[InstalledAppRecord],
) -> bool {
    if let Some(rec) = installed_fapps.iter().find(|rec| {
        crate::components::bots::fapp_host::fapp_record_matches_miniapp(
            rec,
            &app.bot_username,
            &app.short_name,
        )
    }) {
        return miniapp_category_matches_filter(&rec.manifest.category, filter_category);
    }
    if let Some(item) = available_fapps.iter().find(|item| {
        crate::components::bots::fapp_host::fapp_catalog_item_matches_miniapp(
            item,
            &app.bot_username,
            &app.short_name,
        )
    }) {
        return miniapp_category_matches_filter(&item.category, filter_category);
    }
    let hay = format!("{} {} {}", app.title, app.short_name, app.description).to_lowercase();
    let canonical = normalize_miniapp_category(filter_category);
    match canonical.as_str() {
        "game" => {
            hay.contains("game")
                || hay.contains("游戏")
                || hay.contains("小游戏")
                || hay.contains("arcade")
                || hay.contains("puzzle")
        }
        "tool" => {
            hay.contains("tool")
                || hay.contains("util")
                || hay.contains("工具")
                || hay.contains("计算")
        }
        "ai" => hay.contains("ai") || hay.contains("智能") || hay.contains("助手"),
        "education" => {
            hay.contains("edu")
                || hay.contains("study")
                || hay.contains("学习")
                || hay.contains("词典")
        }
        "entertainment" => {
            hay.contains("fun") || hay.contains("娱乐") || hay.contains("video")
        }
        "developer" => {
            hay.contains("dev")
                || hay.contains("code")
                || hay.contains("api")
                || hay.contains("开发")
        }
        _ => hay.contains(canonical.as_str()),
    }
}

fn extract_app_payload(creation: &UserCreationDto) -> Option<AppStoreListingPayload> {
    match &creation.payload {
        CreationPayload::App(ap) => Some(ap.clone()),
        _ => None,
    }
}

fn item_matches_tab(item: &PublicCatalogItemDto, tab: &str) -> bool {
    let hay = format!(
        "{} {} {}",
        item.genres.join(" "),
        item.tags.join(" "),
        item.summary
    )
    .to_ascii_lowercase();
    match tab {
        "create" => {
            hay.contains("creat")
                || hay.contains("design")
                || hay.contains("art")
                || hay.contains("studio")
                || hay.contains("ai")
                || hay.contains("education")
                || hay.contains("创作")
                || hay.contains("教育")
        }
        "work" => {
            hay.contains("work")
                || hay.contains("prod")
                || hay.contains("util")
                || hay.contains("tool")
                || hay.contains("office")
                || hay.contains("finance")
                || hay.contains("效率")
                || hay.contains("工具")
        }
        "play" => {
            hay.contains("game")
                || hay.contains("play")
                || hay.contains("arcade")
                || hay.contains("entertain")
                || hay.contains("游戏")
                || hay.contains("娱乐")
        }
        "develop" => {
            hay.contains("dev")
                || hay.contains("code")
                || hay.contains("bot")
                || hay.contains("api")
                || hay.contains("tool")
                || hay.contains("开发")
        }
        _ => true,
    }
}

fn render_today_editorial_card(
    item: &PublicCatalogItemDto,
    kicker: &str,
    installed: bool,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Stateful<Div> {
    let ob = pal.openbot_palette();
    let card_hover = ob.bg_control_hover();
    let cid = item.creation_id.clone();
    let cid_cta = item.creation_id.clone();
    let item_open = item.clone();
    let item_cta = item.clone();
    let target_sec = ContentHubSection::from_creation_kind(item.kind);
    let accent = creation_kind_accent(item.kind);

    let cta_btn = if installed {
        openbot_secondary_btn(
            SharedString::from(format!("appstore-today-cta-{cid_cta}")),
            tr_str(lang, "打开", "Open"),
            pal,
        )
    } else {
        openbot_primary_cta_btn(
            SharedString::from(format!("appstore-today-cta-{cid_cta}")),
            tr_str(lang, "获取", "Get"),
            pal,
        )
    }
    .flex_shrink_0()
    .px(px(12.0))
    .py(px(5.0))
    .text_size(px(11.5))
    .on_mouse_down(
        MouseButton::Left,
        cx.listener(move |_this, _, _, cx| {
            cx.stop_propagation();
            if !installed {
                cx.emit(ContentHubEvent::UpsertCreationState {
                    creation_id: cid_cta.clone(),
                    req: UpsertCreationStateRequest {
                        in_library: Some(true),
                        ..Default::default()
                    },
                });
            }
            let action = match item_cta.kind {
                CreationKind::Book => "read",
                CreationKind::Music | CreationKind::Game => "play",
                CreationKind::App => "open",
            };
            cx.emit(ContentHubEvent::OpenCreationDetail {
                section: target_sec,
                creation_id: cid_cta.clone(),
                action: Some(action.to_string()),
            });
        }),
    );

    div()
        .id(SharedString::from(format!("appstore-today-hero-{cid}")))
        .cursor_pointer()
        .flex_1()
        .min_w(px(280.0))
        .max_w_full()
        .rounded(px(14.0))
        .overflow_hidden()
        .bg(ob.bg_surface())
        .hover(move |s| s.bg(card_hover))
        .border_1()
        .border_color(ob.border_strong_hairline())
        .flex()
        .flex_col()
        .justify_between()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                if item_open.kind == CreationKind::App {
                    this.selected_creation_id = Some(cid.clone());
                    this.selected_catalog_item = Some(item_open.clone());
                    cx.emit(ContentHubEvent::OpenCreationDetail {
                        section: ContentHubSection::AppStore,
                        creation_id: cid.clone(),
                        action: Some("open".to_string()),
                    });
                } else {
                    cx.emit(ContentHubEvent::OpenCreationDetail {
                        section: target_sec,
                        creation_id: cid.clone(),
                        action: Some("open".to_string()),
                    });
                }
                cx.notify();
            }),
        )
        .child(
            div()
                .p(px(18.0))
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_muted())
                        .child(kicker.to_string()),
                )
                .child(
                    div()
                        .text_size(px(18.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(item.title.clone()),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(ob.text_secondary())
                        .child(item.summary.clone()),
                ),
        )
        // OpenBot monochrome bottom strip
        .child(
            div()
                .px(px(16.0))
                .py(px(12.0))
                .bg(ob.bg_control_active())
                .border_t_1()
                .border_color(ob.border_hairline())
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(cover_artwork_box(&item.cover, 40.0, 40.0, 10.0, accent))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .truncate()
                                        .child(item.title.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(ob.text_muted())
                                        .truncate()
                                        .child(format!(
                                            "{} · {}",
                                            creation_kind_label(item.kind, lang),
                                            item.author_display_name
                                        )),
                                ),
                        ),
                )
                .child(cta_btn),
        )
}

fn render_app_store_row_card(
    item: &PublicCatalogItemDto,
    installed: bool,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Stateful<Div> {
    let ob = pal.openbot_palette();
    let cid = item.creation_id.clone();
    let cid_btn = item.creation_id.clone();
    let item_open = item.clone();
    let item_btn = item.clone();
    let accent = creation_kind_accent(item.kind);
    let target_sec = ContentHubSection::from_creation_kind(item.kind);
    let hover_bg = ob.bg_control_hover();

    let action_btn = if installed {
        openbot_secondary_btn(
            SharedString::from(format!("appstore-get-btn-{cid_btn}")),
            tr_str(lang, "打开", "Open"),
            pal,
        )
    } else {
        openbot_primary_cta_btn(
            SharedString::from(format!("appstore-get-btn-{cid_btn}")),
            tr_str(lang, "获取", "Get"),
            pal,
        )
    }
    .flex_shrink_0()
    .px(px(11.0))
    .py(px(5.0))
    .text_size(px(11.5))
    .on_mouse_down(
        MouseButton::Left,
        cx.listener(move |_this, _, _, cx| {
            cx.stop_propagation();
            if !installed {
                cx.emit(ContentHubEvent::UpsertCreationState {
                    creation_id: cid_btn.clone(),
                    req: UpsertCreationStateRequest {
                        in_library: Some(true),
                        ..Default::default()
                    },
                });
            }
            let action = match item_btn.kind {
                CreationKind::Book => "read",
                CreationKind::Music | CreationKind::Game => "play",
                CreationKind::App => "open",
            };
            cx.emit(ContentHubEvent::OpenCreationDetail {
                section: target_sec,
                creation_id: cid_btn.clone(),
                action: Some(action.to_string()),
            });
        }),
    );

    div()
        .id(SharedString::from(format!("appstore-row-{cid}")))
        .cursor_pointer()
        .w(px(292.0))
        .max_w_full()
        .p(px(12.0))
        .rounded(px(14.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(ob.frame_card_border())
        .hover(move |s| s.bg(hover_bg))
        .flex()
        .items_center()
        .gap(px(12.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                if item_open.kind == CreationKind::App {
                    this.selected_creation_id = Some(cid.clone());
                    this.selected_catalog_item = Some(item_open.clone());
                    cx.emit(ContentHubEvent::OpenCreationDetail {
                        section: ContentHubSection::AppStore,
                        creation_id: cid.clone(),
                        action: Some("open".to_string()),
                    });
                } else {
                    cx.emit(ContentHubEvent::OpenCreationDetail {
                        section: target_sec,
                        creation_id: cid.clone(),
                        action: Some("open".to_string()),
                    });
                }
                cx.notify();
            }),
        )
        .child(cover_artwork_box(&item.cover, 54.0, 54.0, 12.0, accent))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .truncate()
                        .child(item.title.clone()),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .truncate()
                        .child(format!(
                            "{} · {}",
                            creation_kind_label(item.kind, lang),
                            item.author_display_name
                        )),
                )
                .child(rating_pill(item.rating_avg, item.rating_count, pal)),
        )
        .child(action_btn)
}

fn render_app_detail_card(
    ws: &mut ContentHubWorkspace,
    detail: UserCreationDto,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.clone();
    let cid = detail.creation_id.clone();
    let app_payload = extract_app_payload(&detail);
    let installed = ws
        .my_creation_states
        .get(&cid)
        .is_some_and(|s| s.in_library);
    let is_own = ws.find_my_creation(&cid).is_some();
    let is_published = detail.review_status == CreationReviewStatus::Published;
    let linked_miniapp = app_payload
        .as_ref()
        .and_then(|ap| ap.linked_miniapp.clone());

    let cid_install = cid.clone();
    let linked_for_btn = linked_miniapp.clone();
    let primary_label = if installed {
        tr_str(&lang, "打开", "Open").to_string()
    } else {
        app_payload
            .as_ref()
            .map(|a| a.price_label.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| tr_str(&lang, "获取", "Get").to_string())
    };

    div()
        .id("apple-appstore-detail-panel")
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    openbot_secondary_btn(
                        "appstore-detail-back-btn",
                        tr_str(&lang, "← 返回 App Store", "← Back to App Store"),
                        pal,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.selected_creation_id = None;
                            this.selected_catalog_item = None;
                            this.selected_detail_creation = None;
                            cx.notify();
                        }),
                    ),
                )
                .when(is_own, |el| {
                    el.child(review_status_badge(detail.review_status, &lang, pal))
                }),
        )
        // App Store Product Header
        .child(
            apple_grouped_card(pal)
                .p(px(20.0))
                .flex()
                .flex_col()
                .gap(px(16.0))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(18.0))
                        .child(cover_artwork_box(&detail.cover, 88.0, 88.0, 18.0, 0x3A3A3E))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(200.0))
                                .max_w_full()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(px(22.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(detail.title.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .text_color(ob.text_secondary())
                                        .child(if detail.subtitle.trim().is_empty() {
                                            detail.summary.clone()
                                        } else {
                                            detail.subtitle.clone()
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_muted())
                                        .child(
                                            app_payload
                                                .as_ref()
                                                .filter(|a| !a.developer_name.trim().is_empty())
                                                .map(|a| a.developer_name.clone())
                                                .unwrap_or_else(|| {
                                                    detail.author_display_name.clone()
                                                }),
                                        ),
                                ),
                        )
                        .child(
                            div().flex().items_center().gap(px(8.0)).child(
                                openbot_primary_cta_btn(
                                    "appstore-detail-primary-btn",
                                    primary_label,
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |_this, _, _, cx| {
                                        if !installed {
                                            cx.emit(ContentHubEvent::UpsertCreationState {
                                                creation_id: cid_install.clone(),
                                                req: UpsertCreationStateRequest {
                                                    in_library: Some(true),
                                                    ..Default::default()
                                                },
                                            });
                                        }
                                        if let Some(ref linked) = linked_for_btn {
                                            if !linked.bot_username.trim().is_empty()
                                                || linked
                                                    .web_url
                                                    .as_deref()
                                                    .is_some_and(|u| !u.trim().is_empty())
                                            {
                                                cx.emit(ContentHubEvent::LaunchMiniApp {
                                                    bot_username: linked.bot_username.clone(),
                                                    short_name: linked.short_name.clone(),
                                                    web_url: linked.web_url.clone(),
                                                });
                                            }
                                        }
                                    }),
                                ),
                            ),
                        ),
                )
                // Horizontal metadata bar
                .child(
                    div()
                        .pt(px(12.0))
                        .border_t_1()
                        .border_color(ob.border_hairline())
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(20.0))
                        .child(rating_pill(detail.rating_avg, detail.rating_count, pal))
                        .child(div().text_size(px(12.0)).text_color(ob.text_muted()).child(
                            format!(
                                "{}: {}",
                                tr_str(&lang, "年龄分级", "Age"),
                                detail.age_rating
                            ),
                        ))
                        .when_some(app_payload.as_ref(), |el, ap| {
                            el.child(div().text_size(px(12.0)).text_color(ob.text_muted()).child(
                                format!(
                                    "{}: {} · {} · {}",
                                    tr_str(&lang, "版本", "Version"),
                                    ap.version_string,
                                    localized_miniapp_category_label(&ap.category, &lang),
                                    if ap.size_label.trim().is_empty() {
                                        "Cloud App"
                                    } else {
                                        ap.size_label.as_str()
                                    }
                                ),
                            ))
                        }),
                ),
        )
        // Description, Release Notes & Screenshots
        .when_some(app_payload, |el, ap| {
            el.child(
                apple_grouped_card(pal)
                    .p(px(16.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(apple_shelf_header(
                        tr_str(&lang, "应用介绍", "About This App"),
                        None,
                        pal,
                    ))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .line_height(px(20.0))
                            .text_color(ob.text_secondary())
                            .child(if ap.long_description.trim().is_empty() {
                                detail.summary.clone()
                            } else {
                                ap.long_description.clone()
                            }),
                    )
                    .when(!ap.release_notes.trim().is_empty(), |inner| {
                        inner.child(
                            div()
                                .pt(px(8.0))
                                .border_t_1()
                                .border_color(ob.border_hairline())
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(tr_str(&lang, "新功能", "What's New")),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(ob.text_secondary())
                                        .child(ap.release_notes.clone()),
                                ),
                        )
                    })
                    .when(!ap.screenshots.is_empty(), |inner| {
                        inner.child(div().pt(px(8.0)).flex().flex_wrap().gap(px(10.0)).children(
                            ap.screenshots.iter().map(|ss| {
                                let tint = ss
                                    .accent_hex
                                    .as_deref()
                                    .map(|h| parse_hex_color(h, 0x3A3A3E))
                                    .unwrap_or(0x3A3A3E);
                                div()
                                    .w(px(220.0))
                                    .rounded(px(12.0))
                                    .overflow_hidden()
                                    .border_1()
                                    .border_color(ob.border_hairline())
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .h(px(110.0))
                                            .bg(linear_gradient(
                                                135.0,
                                                linear_color_stop(rgb(tint), 0.0),
                                                linear_color_stop(rgb(0x1C1C1E), 1.0),
                                            ))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xFFFFFF))
                                            .child(ss.title.clone()),
                                    )
                                    .when_some(ss.caption.clone(), |c_el, cap| {
                                        c_el.child(
                                            div()
                                                .p(px(8.0))
                                                .text_size(px(11.0))
                                                .text_color(ob.text_muted())
                                                .child(cap),
                                        )
                                    })
                            }),
                        ))
                    })
                    .when(!ap.permissions.is_empty(), |inner| {
                        inner.child(div().pt(px(6.0)).flex().flex_wrap().gap(px(6.0)).children(
                            ap.permissions.iter().map(|perm| {
                                div()
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(999.0))
                                    .bg(ob.bg_control_active())
                                    .border_1()
                                    .border_color(ob.border_hairline())
                                    .text_size(px(11.0))
                                    .text_color(ob.text_secondary())
                                    .child(perm.clone())
                            }),
                        ))
                    }),
            )
        })
        // Community Ratings & Reviews
        .child(render_community_reviews_panel(
            ws,
            &cid,
            is_published,
            APPSTORE_ACCENT,
            cx,
        ))
        .into_any_element()
}

fn render_distribution_filter_pills(
    id_prefix: &'static str,
    current: Option<AppDistributionKind>,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let options: &[(Option<AppDistributionKind>, &'static str, &'static str, &'static str)] = &[
        (None, "all", "全部", "All"),
        (
            Some(AppDistributionKind::FappBundle),
            "fapp",
            "插件压缩包 (.zip)",
            "Plugin Archives (.zip)",
        ),
        (
            Some(AppDistributionKind::HostedUrl),
            "hosted",
            "网站应用",
            "Web Apps",
        ),
    ];
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .children(options.iter().map(|&(filter_opt, slug, zh, en)| {
            filter_pill(
                SharedString::from(format!("{id_prefix}-dist-{slug}")),
                tr_str(lang, zh, en),
                current == filter_opt,
                pal,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.appstore_distribution_filter = filter_opt;
                    cx.notify();
                }),
            )
        }))
}

fn render_category_filter_pills(
    id_prefix: &'static str,
    selected_category: Option<&str>,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let mut slugs: Vec<&'static str> = MINIAPP_QUICK_CATEGORY_FILTERS.to_vec();
    if let Some(active_slug) = selected_category {
        if !slugs.iter().any(|&s| s == active_slug) {
            if let Some(&(canonical_slug, _)) = CANONICAL_MINIAPP_CATEGORIES
                .iter()
                .find(|&&(s, _)| s == active_slug)
            {
                slugs.push(canonical_slug);
            }
        }
    }
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(
            filter_pill(
                SharedString::from(format!("{id_prefix}-cat-all")),
                tr_str(lang, "全部", "All"),
                selected_category.is_none(),
                pal,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.selected_genre_filter = None;
                    this.selected_creation_id = None;
                    this.selected_catalog_item = None;
                    this.selected_detail_creation = None;
                    cx.notify();
                }),
            ),
        )
        .children(slugs.into_iter().map(|slug| {
            let active = selected_category.is_some_and(|cur| cur == slug);
            let label = localized_miniapp_category_label(slug, lang);
            filter_pill(
                SharedString::from(format!("{id_prefix}-cat-{slug}")),
                label,
                active,
                pal,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.selected_genre_filter = Some(slug.to_string());
                    this.selected_creation_id = None;
                    this.selected_catalog_item = None;
                    this.selected_detail_creation = None;
                    cx.notify();
                }),
            )
        }))
}

/// Returns `true` when `item` (respecting the `stable` channel pointer `item.version`) has a
/// strictly newer SemVer release than `installed_version`.
pub fn is_catalog_upgrade_available(
    item: &AppCatalogItemDto,
    installed_version: Option<&str>,
) -> bool {
    if item.distribution_kind != AppDistributionKind::FappBundle {
        return false;
    }
    if item
        .active_channel
        .as_deref()
        .is_some_and(|ch| ch.trim().eq_ignore_ascii_case("beta"))
    {
        return false;
    }
    let Some(inst) = installed_version.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let catalog_ver = item.version.trim();
    match (SemVer::parse(catalog_ver), SemVer::parse(inst)) {
        (Some(cat), Some(cur)) => cat > cur,
        _ => false,
    }
}

/// Returns `true` when `item`'s active `stable` channel pointer was rolled back to a lower
/// SemVer than the user's currently installed version.
pub fn is_catalog_channel_rolled_back(
    item: &AppCatalogItemDto,
    installed_version: Option<&str>,
) -> bool {
    if item.distribution_kind != AppDistributionKind::FappBundle {
        return false;
    }
    let Some(inst) = installed_version.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let catalog_ver = item.version.trim();
    match (SemVer::parse(catalog_ver), SemVer::parse(inst)) {
        (Some(cat), Some(cur)) => cat < cur,
        _ => false,
    }
}

/// Resolves the trimmed non-empty release notes for a store catalog item.
pub fn catalog_item_release_notes(item: &AppCatalogItemDto) -> Option<&str> {
    item.release_notes
        .as_deref()
        .or_else(|| item.listing.as_ref().and_then(|l| l.release_notes.as_deref()))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Resolves the trimmed non-empty public GitHub/source repository URL for a store catalog item.
pub fn catalog_item_repository_url(item: &AppCatalogItemDto) -> Option<&str> {
    item.repository_url
        .as_deref()
        .or_else(|| {
            item.listing
                .as_ref()
                .and_then(|l| l.repository_url.as_deref())
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Resolves upstream remix/fork attribution metadata for a store catalog item, if present.
pub fn catalog_item_forked_from(item: &AppCatalogItemDto) -> Option<&AppForkSourceSpec> {
    item.forked_from
        .as_ref()
        .or_else(|| item.listing.as_ref().and_then(|l| l.forked_from.as_ref()))
}

/// Returns `true` when the author enabled community Remix/Fork for this store MiniApp.
pub fn catalog_item_allows_remix(item: &AppCatalogItemDto) -> bool {
    if let Some(sp) = item
        .source_policy
        .as_ref()
        .or_else(|| item.manifest.as_ref().and_then(|m| m.source_policy.as_ref()))
    {
        if !sp.allow_ai_derive {
            return false;
        }
    }
    item.allow_remix || item.listing.as_ref().is_some_and(|l| l.allow_remix)
}

/// Returns a human-readable source-protection badge (`(label, is_protected)`) for `.fapp` store items.
pub fn catalog_item_source_policy_badge(
    item: &AppCatalogItemDto,
    lang: &str,
) -> Option<(&'static str, bool)> {
    if item.distribution_kind != AppDistributionKind::FappBundle {
        return None;
    }
    let sp = item
        .source_policy
        .as_ref()
        .or_else(|| item.manifest.as_ref().and_then(|m| m.source_policy.as_ref()));
    match sp {
        Some(policy) => match policy.visibility {
            gpui_telegram_proto::miniapp_package_contracts::AppSourceVisibility::Closed => {
                Some((tr_str(lang, "闭源受保护", "Source Protected"), true))
            }
            gpui_telegram_proto::miniapp_package_contracts::AppSourceVisibility::InspectOnly => {
                Some((tr_str(lang, "源码只读", "Inspect Only"), false))
            }
            gpui_telegram_proto::miniapp_package_contracts::AppSourceVisibility::Open => None,
        },
        None if !catalog_item_allows_remix(item) => {
            Some((tr_str(lang, "闭源受保护", "Source Protected"), true))
        }
        None => None,
    }
}

/// Returns a concise monetization/pricing badge label for paid, subscription, or freemium apps.
pub fn catalog_item_pricing_badge(item: &AppCatalogItemDto, lang: &str) -> Option<&'static str> {
    let mon = item
        .monetization
        .as_ref()
        .or_else(|| item.manifest.as_ref().and_then(|m| m.monetization.as_ref()))?;
    match mon.pricing_model {
        gpui_telegram_proto::miniapp_package_contracts::AppPricingModel::Free => None,
        gpui_telegram_proto::miniapp_package_contracts::AppPricingModel::OneTime => {
            Some(tr_str(lang, "付费买断", "Paid"))
        }
        gpui_telegram_proto::miniapp_package_contracts::AppPricingModel::Subscription => {
            Some(tr_str(lang, "订阅制", "Subscription"))
        }
        gpui_telegram_proto::miniapp_package_contracts::AppPricingModel::Freemium => {
            Some(tr_str(lang, "含内购", "Freemium"))
        }
    }
}

fn render_store_dual_track_card(
    item: &AppCatalogItemDto,
    installed_fapp_ver: Option<&str>,
    is_hosted_installed: bool,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let ob = pal.openbot_palette();
    let succ = ob.success();
    let warn = ob.warning();
    let is_hosted = item.distribution_kind == AppDistributionKind::HostedUrl;
    let upgrade_available = is_catalog_upgrade_available(item, installed_fapp_ver);
    let channel_rolled_back = is_catalog_channel_rolled_back(item, installed_fapp_ver);
    let release_notes = catalog_item_release_notes(item).map(str::to_string);
    let repo_url = catalog_item_repository_url(item).map(str::to_string);
    let forked_from = catalog_item_forked_from(item).cloned();
    let allow_remix = catalog_item_allows_remix(item);
    let source_policy_badge = catalog_item_source_policy_badge(item, lang);
    let pricing_badge = catalog_item_pricing_badge(item, lang);
    let beta_badge_ver = item
        .beta_version
        .as_deref()
        .map(str::trim)
        .filter(|bv| !bv.is_empty() && *bv != item.version.trim())
        .map(str::to_string);

    let is_game = is_game_miniapp_category(&item.category);
    let category_label = localized_miniapp_category_label(&item.category, lang);
    let icon_glyph = item
        .icon_emoji
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(if is_game {
            "🎮"
        } else if is_hosted {
            "🌐"
        } else {
            "📦"
        })
        .to_string();
    let dist_label = if is_hosted {
        tr_str(lang, "网站应用", "Web App")
    } else {
        ".zip"
    };
    let primary_label = if is_hosted {
        if is_hosted_installed {
            tr_str(lang, "打开", "Open")
        } else {
            tr_str(lang, "打开网站应用", "Open")
        }
    } else if upgrade_available {
        tr_str(lang, "升级", "Upgrade")
    } else if channel_rolled_back {
        tr_str(lang, "同步版本", "Sync Version")
    } else {
        match installed_fapp_ver {
            Some(v) if v.trim() == item.version.trim() => tr_str(lang, "打开", "Open"),
            Some(_) => tr_str(lang, "升级", "Upgrade"),
            None => tr_str(lang, "安装", "Install"),
        }
    };
    let publisher_label = fabushi_harness::apps::format_publisher_label(
        item.publisher_username.as_deref(),
        item.verified_domain.as_deref(),
        item.hosted_web
            .as_ref()
            .and_then(|hw| extract_web_url_host(&hw.canonical_origin))
            .as_deref(),
    );
    let attribution_caption = if is_hosted {
        if item.domain_verified {
            let dom = item
                .verified_domain
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .or_else(|| {
                    item.hosted_web
                        .as_ref()
                        .and_then(|hw| extract_web_url_host(&hw.canonical_origin))
                })
                .unwrap_or_default();
            let pub_part = if !dom.is_empty() && !publisher_label.eq_ignore_ascii_case(&dom) {
                format!("{publisher_label} · {dom}")
            } else if !dom.is_empty() {
                dom
            } else {
                publisher_label.clone()
            };
            Some(pub_part)
        } else {
            item.hosted_web.as_ref().and_then(|hw| {
                let attr = hw.attribution_text.trim();
                if !attr.is_empty() {
                    Some(attr.to_string())
                } else if !hw.canonical_origin.trim().is_empty() {
                    Some(format!(
                        "{} · {}",
                        tr_str(lang, "第三方网站", "Third-Party Web"),
                        hw.canonical_origin
                    ))
                } else {
                    None
                }
            })
        }
    } else if item.publisher_username.is_some() || item.publisher_display_name.is_some() {
        let author = item
            .publisher_display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| publisher_label.clone());
        Some(format!(
            "{author} · {category_label} · {} {}",
            item.install_count,
            tr_str(lang, "次安装", "installs")
        ))
    } else {
        None
    };
    let summary_text = item
        .listing
        .as_ref()
        .and_then(|l| l.tagline.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| item.description.clone());

    let item_launch = item.clone();
    let report_app_id = item.id.clone();
    let report_app_name = item.name.clone();
    let fork_app_id = item.id.clone();
    let fork_slug = item.slug.clone();
    let fork_name = item.name.clone();
    let fork_version = item.version.clone();
    let hover_report = ob.bg_control_hover();

    apple_grouped_card(pal)
        .w(px(340.0))
        .max_w_full()
        .p(px(14.0))
        .flex()
        .flex_col()
        .gap(px(9.0))
        .child(
            div()
                .flex()
                .items_start()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_start()
                        .gap(px(10.0))
                        .child(
                            div()
                                .w(px(42.0))
                                .h(px(42.0))
                                .flex_shrink_0()
                                .rounded(px(11.0))
                                .bg(ob.bg_control_active())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(20.0))
                                .child(icon_glyph),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .truncate()
                                        .child(format!("{} v{}", item.name, item.version)),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(5.0))
                                        .child(
                                            div()
                                                .px(px(6.5))
                                                .py(px(1.5))
                                                .rounded(px(999.0))
                                                .bg(ob.bg_control_active())
                                                .border_1()
                                                .border_color(ob.border_hairline())
                                                .text_size(px(10.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ob.text_secondary())
                                                .child(dist_label),
                                        )
                                        .when(item.domain_verified, |row| {
                                            let badge_text = match item
                                                .verified_domain
                                                .as_deref()
                                                .map(str::trim)
                                                .filter(|s| !s.is_empty())
                                            {
                                                Some(dom) => format!(
                                                    "{} · {dom}",
                                                    tr_str(
                                                        lang,
                                                        "✓ 官方已验证域名",
                                                        "✓ Verified Domain"
                                                    )
                                                ),
                                                None => tr_str(
                                                    lang,
                                                    "✓ 官方已验证域名",
                                                    "✓ Verified Domain",
                                                )
                                                .to_string(),
                                            };
                                            row.child(
                                                div()
                                                    .px(px(6.5))
                                                    .py(px(1.5))
                                                    .rounded(px(999.0))
                                                    .bg(Rgba { a: 0.14, ..succ })
                                                    .border_1()
                                                    .border_color(Rgba { a: 0.30, ..succ })
                                                    .text_size(px(10.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(succ)
                                                    .child(badge_text),
                                            )
                                        })
                                        .when(is_hosted && !item.domain_verified, |row| {
                                            row.child(
                                                div()
                                                    .px(px(6.5))
                                                    .py(px(1.5))
                                                    .rounded(px(999.0))
                                                    .bg(Rgba { a: 0.14, ..warn })
                                                    .border_1()
                                                    .border_color(Rgba { a: 0.30, ..warn })
                                                    .text_size(px(10.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(warn)
                                                    .child(tr_str(
                                                        lang,
                                                        "未验证第三方网站",
                                                        "Unverified Third-Party Site",
                                                    )),
                                            )
                                        })
                                        .child(
                                            div()
                                                .px(px(6.5))
                                                .py(px(1.5))
                                                .rounded(px(999.0))
                                                .bg(ob.bg_control())
                                                .border_1()
                                                .border_color(ob.border_hairline())
                                                .text_size(px(10.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ob.text_secondary())
                                                .child(category_label),
                                        )
                                        .when(upgrade_available, |row| {
                                            let badge_text = if lang.starts_with("zh") {
                                                format!("有新版本可升级 · v{}", item.version)
                                            } else {
                                                format!("Update Available · v{}", item.version)
                                            };
                                            row.child(
                                                div()
                                                    .px(px(6.5))
                                                    .py(px(1.5))
                                                    .rounded(px(999.0))
                                                    .bg(Rgba { a: 0.16, ..warn })
                                                    .border_1()
                                                    .border_color(Rgba { a: 0.36, ..warn })
                                                    .text_size(px(10.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(warn)
                                                    .child(badge_text),
                                            )
                                        })
                                        .when(channel_rolled_back, |row| {
                                            row.child(
                                                div()
                                                    .px(px(6.5))
                                                    .py(px(1.5))
                                                    .rounded(px(999.0))
                                                    .bg(ob.bg_control_active())
                                                    .border_1()
                                                    .border_color(ob.border_hairline())
                                                    .text_size(px(10.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(ob.text_secondary())
                                                    .child(tr_str(
                                                        lang,
                                                        "稳定版已切换",
                                                        "Stable Switched",
                                                    )),
                                            )
                                        })
                                        .when_some(beta_badge_ver, |row, bv| {
                                            row.child(
                                                div()
                                                    .px(px(6.5))
                                                    .py(px(1.5))
                                                    .rounded(px(999.0))
                                                    .bg(ob.bg_control())
                                                    .border_1()
                                                    .border_color(ob.border_hairline())
                                                    .text_size(px(10.0))
                                                    .text_color(ob.text_muted())
                                                    .child(format!("beta v{bv}")),
                                            )
                                        })
                                        .when_some(item.review_badge.as_ref(), |row, badge| {
                                            row.child(
                                                div()
                                                    .px(px(6.5))
                                                    .py(px(1.5))
                                                    .rounded(px(999.0))
                                                    .bg(Rgba { a: 0.14, ..succ })
                                                    .border_1()
                                                    .border_color(Rgba { a: 0.30, ..succ })
                                                    .text_size(px(10.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(succ)
                                                    .child(if lang.starts_with("zh") {
                                                        format!("AI 审核 {}分", badge.overall_score)
                                                    } else {
                                                        format!("AI Review {}", badge.overall_score)
                                                    }),
                                            )
                                        })
                                        .when_some(repo_url, |row, url_str| {
                                            row.child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "appstore-repo-badge-{}",
                                                        item.id
                                                    )))
                                                    .cursor_pointer()
                                                    .px(px(6.5))
                                                    .py(px(1.5))
                                                    .rounded(px(999.0))
                                                    .bg(ob.bg_control_active())
                                                    .border_1()
                                                    .border_color(ob.border_strong_hairline())
                                                    .text_size(px(10.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(ob.text_primary())
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |_this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            cx.emit(
                                                                ContentHubEvent::MarketplaceOpenExternalUrl {
                                                                    url: url_str.clone(),
                                                                },
                                                            );
                                                        }),
                                                    )
                                                    .child("GitHub ↗"),
                                            )
                                        })
                                        .when(allow_remix, |row| {
                                            row.child(
                                                div()
                                                    .px(px(6.5))
                                                    .py(px(1.5))
                                                    .rounded(px(999.0))
                                                    .bg(Rgba { a: 0.12, ..succ })
                                                    .border_1()
                                                    .border_color(Rgba { a: 0.28, ..succ })
                                                    .text_size(px(10.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(succ)
                                                    .child(tr_str(lang, "允许二创", "Remixable")),
                                            )
                                        })
                                        .when_some(source_policy_badge, |row, (label, is_protected)| {
                                            let badge_color = if is_protected { warn } else { ob.text_secondary() };
                                            row.child(
                                                div()
                                                    .px(px(6.5))
                                                    .py(px(1.5))
                                                    .rounded(px(999.0))
                                                    .bg(Rgba { a: 0.11, ..badge_color })
                                                    .border_1()
                                                    .border_color(Rgba { a: 0.26, ..badge_color })
                                                    .text_size(px(10.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(badge_color)
                                                    .child(label),
                                            )
                                        })
                                        .when_some(pricing_badge, |row, label| {
                                            let accent = ob.accent();
                                            row.child(
                                                div()
                                                    .px(px(6.5))
                                                    .py(px(1.5))
                                                    .rounded(px(999.0))
                                                    .bg(Rgba { a: 0.12, ..accent })
                                                    .border_1()
                                                    .border_color(Rgba { a: 0.28, ..accent })
                                                    .text_size(px(10.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(accent)
                                                    .child(label),
                                            )
                                        })
                                        .when_some(item.interactive.as_ref(), |row, spec| {
                                            use gpui_telegram_proto::miniapp_package_contracts::{
                                                CameraTourMode, InteractiveAssetKind,
                                            };
                                            let kind_lbl = match spec.asset_kind {
                                                InteractiveAssetKind::Scene3d => {
                                                    tr_str(lang, "3D 场景", "3D Scene")
                                                }
                                                InteractiveAssetKind::Game3d => {
                                                    tr_str(lang, "3D 游戏", "3D Game")
                                                }
                                                InteractiveAssetKind::Game2d => {
                                                    tr_str(lang, "2D 游戏", "2D Game")
                                                }
                                                InteractiveAssetKind::Animation2d => {
                                                    tr_str(lang, "2D 动画", "2D Animation")
                                                }
                                                InteractiveAssetKind::WebGame => {
                                                    tr_str(lang, "在线 Web 游戏", "Web Game")
                                                }
                                                InteractiveAssetKind::UiPlugin => {
                                                    tr_str(lang, "UI 插件", "UI Plugin")
                                                }
                                            };
                                            let has_tour = spec.tour.as_ref().is_some_and(|t| {
                                                t.supported && t.mode != CameraTourMode::None
                                            });
                                            row.child(
                                                div()
                                                    .px(px(6.5))
                                                    .py(px(1.5))
                                                    .rounded(px(999.0))
                                                    .bg(rgba(0xFE2C551E))
                                                    .border_1()
                                                    .border_color(rgba(0xFE2C554D))
                                                    .text_size(px(10.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(0xFB7185))
                                                    .child(kind_lbl),
                                            )
                                            .when(has_tour, |r| {
                                                r.child(
                                                    div()
                                                        .px(px(6.5))
                                                        .py(px(1.5))
                                                        .rounded(px(999.0))
                                                        .bg(rgba(0x10B9811E))
                                                        .border_1()
                                                        .border_color(rgba(0x10B9814D))
                                                        .text_size(px(10.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgb(0x34D399))
                                                        .child(tr_str(
                                                            lang,
                                                            "含自动游览",
                                                            "Auto Tour",
                                                        )),
                                                )
                                            })
                                        }),
                                ),
                        ),
                )
                .child({
                    let swipe_eligible = item.is_swipe_feed_eligible();
                    let swipe_app_id = item.id.clone();
                    let swipe_btn_id =
                        SharedString::from(format!("appstore-swipe-open-{}", item.id));
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .when(swipe_eligible, |btns| {
                            btns.child(
                                openbot_secondary_btn(
                                    swipe_btn_id,
                                    tr_str(lang, "刷一刷体验", "Swipe"),
                                    pal,
                                )
                                .px(px(9.5))
                                .py(px(5.0))
                                .text_size(px(11.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |_this, _, _, cx| {
                                        cx.stop_propagation();
                                        cx.emit(ContentHubEvent::OpenCreationDetail {
                                            section: ContentHubSection::AppStore,
                                            creation_id: swipe_app_id.clone(),
                                            action: Some("open_in_swipe_feed".to_string()),
                                        });
                                    }),
                                ),
                            )
                        })
                        .child(
                            openbot_primary_cta_btn(
                                SharedString::from(format!(
                                    "appstore-launch-store-{}-{}",
                                    item.id, item.version
                                )),
                                primary_label,
                                pal,
                            )
                            .px(px(11.0))
                            .py(px(5.0))
                            .text_size(px(11.5))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_this, _, _, cx| {
                                    cx.emit(ContentHubEvent::LaunchStoreMiniAppItem(
                                        item_launch.clone(),
                                    ));
                                }),
                            ),
                        )
                }),
        )
        .when(!summary_text.trim().is_empty(), |card| {
            card.child(
                div()
                    .text_size(px(11.5))
                    .text_color(ob.text_secondary())
                    .truncate()
                    .child(summary_text),
            )
        })
        .when_some(release_notes, |card, notes| {
            card.child(
                div()
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(7.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .text_size(px(10.5))
                    .text_color(ob.text_secondary())
                    .truncate()
                    .child(format!(
                        "{}: {notes}",
                        tr_str(lang, "更新日志", "What's New")
                    )),
            )
        })
        .when_some(forked_from, |card, src| {
            let author_part = src
                .author_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|a| format!(" ({a})"))
                .unwrap_or_default();
            card.child(
                div()
                    .text_size(px(10.5))
                    .text_color(ob.text_muted())
                    .truncate()
                    .child(format!(
                        "↳ {}: {} v{}{author_part}",
                        tr_str(lang, "二创自", "Forked from"),
                        src.app_id,
                        src.version
                    )),
            )
        })
        .when(allow_remix && !is_hosted, |card| {
            card.child(
                div().flex().items_center().justify_start().child(
                    openbot_secondary_btn(
                        SharedString::from(format!("appstore-fork-remix-{}", item.id)),
                        tr_str(lang, "✦ Fork 并用 Bot 改造", "✦ Fork & Remix with Bot"),
                        pal,
                    )
                    .px(px(10.0))
                    .py(px(4.0))
                    .text_size(px(11.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_this, _, _, cx| {
                            cx.stop_propagation();
                            cx.emit(ContentHubEvent::ForkStoreMiniAppWithBot {
                                app_id: fork_app_id.clone(),
                                slug: fork_slug.clone(),
                                name: fork_name.clone(),
                                version: fork_version.clone(),
                            });
                        }),
                    ),
                ),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(10.5))
                        .text_color(ob.text_muted())
                        .truncate()
                        .child(attribution_caption.unwrap_or_else(|| {
                            format!(
                                "{} · {} {}",
                                category_label,
                                item.install_count,
                                if is_hosted {
                                    tr_str(lang, "次访问", "opens")
                                } else {
                                    tr_str(lang, "次安装", "installs")
                                }
                            )
                        })),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .when_some(
                            (!is_hosted)
                                .then(|| {
                                    crate::components::bots::fapp_host::fapp_catalog_item_online_target(
                                        item,
                                    )
                                })
                                .flatten(),
                            |row, (bot_un, short_nm, fallback_url)| {
                                row.child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "appstore-fapp-online-{}",
                                            item.id
                                        )))
                                        .cursor_pointer()
                                        .px(px(6.0))
                                        .py(px(2.0))
                                        .rounded(px(6.0))
                                        .hover(move |s| s.bg(hover_report))
                                        .text_size(px(10.5))
                                        .text_color(ob.text_secondary())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |_this, _, _, cx| {
                                                cx.stop_propagation();
                                                cx.emit(ContentHubEvent::LaunchMiniAppOnline {
                                                    bot_username: bot_un.clone(),
                                                    short_name: short_nm.clone(),
                                                    web_url: fallback_url.clone(),
                                                });
                                            }),
                                        )
                                        .child(tr_str(lang, "在线打开", "Open Online")),
                                )
                            },
                        )
                        .when(!is_hosted && installed_fapp_ver.is_some(), |row| {
                            let aid_uninstall = item.id.clone();
                            row.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "appstore-uninstall-fapp-{}",
                                        item.id
                                    )))
                                    .cursor_pointer()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(6.0))
                                    .hover(move |s| s.bg(hover_report))
                                    .text_size(px(10.5))
                                    .text_color(rgb(pal.danger))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |_this, _, _, cx| {
                                            cx.stop_propagation();
                                            cx.emit(ContentHubEvent::FappManage(
                                                crate::components::bots::fapp_host_ui::FappManageAction::Uninstall {
                                                    app_id: aid_uninstall.clone(),
                                                    purge_data: false,
                                                },
                                            ));
                                        }),
                                    )
                                    .child(tr_str(lang, "卸载", "Uninstall")),
                            )
                        })
                        .child(
                            div()
                                .id(SharedString::from(format!("appstore-report-{}", item.id)))
                                .cursor_pointer()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(6.0))
                                .hover(move |s| s.bg(hover_report))
                                .text_size(px(10.5))
                                .text_color(ob.text_dim())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |_this, _, _, cx| {
                                        cx.stop_propagation();
                                        cx.emit(ContentHubEvent::ReportStoreMiniApp {
                                            app_id: report_app_id.clone(),
                                            name: report_app_name.clone(),
                                        });
                                    }),
                                )
                                .child(tr_str(lang, "举报", "Report")),
                        ),
                ),
        )
}

fn render_installed_hosted_app_row(
    rec: &HostedInstalledAppRecord,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let ob = pal.openbot_palette();
    let app_id_open = rec.app_id.clone();
    let app_id_new_tab = rec.app_id.clone();
    let app_id_remove = rec.app_id.clone();

    apple_grouped_card(pal)
        .p(px(12.0))
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            div()
                .flex_1()
                .min_w(px(200.0))
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .w(px(34.0))
                        .h(px(34.0))
                        .flex_shrink_0()
                        .rounded(px(9.0))
                        .bg(ob.bg_control_active())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(17.0))
                        .child(
                            rec.manifest
                                .icon_emoji
                                .as_deref()
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or(if is_game_miniapp_category(&rec.manifest.category) {
                                    "🎮"
                                } else {
                                    "🌐"
                                })
                                .to_string(),
                        ),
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
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(rec.name.clone()),
                                )
                                .child(
                                    div()
                                        .px(px(6.5))
                                        .py(px(1.5))
                                        .rounded(px(999.0))
                                        .bg(ob.bg_control_active())
                                        .border_1()
                                        .border_color(ob.border_hairline())
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_secondary())
                                        .child(tr_str(
                                            lang,
                                            "个人快捷方式 · 仅自己可见",
                                            "Personal Shortcut · Private",
                                        )),
                                )
                                .child(
                                    div()
                                        .px(px(6.5))
                                        .py(px(1.5))
                                        .rounded(px(999.0))
                                        .bg(ob.bg_control())
                                        .border_1()
                                        .border_color(ob.border_hairline())
                                        .text_size(px(10.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_secondary())
                                        .child(localized_miniapp_category_label(
                                            &rec.manifest.category,
                                            lang,
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(ob.text_muted())
                                .truncate()
                                .child(if rec.attribution_text.trim().is_empty() {
                                    rec.canonical_origin.clone()
                                } else {
                                    format!("{} · {}", rec.canonical_origin, rec.attribution_text)
                                }),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    openbot_primary_cta_btn(
                        SharedString::from(format!("hosted-open-{}", rec.slug)),
                        tr_str(lang, "打开", "Open"),
                        pal,
                    )
                    .px(px(11.0))
                    .py(px(4.5))
                    .text_size(px(11.5))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_this, _, _, cx| {
                            cx.emit(ContentHubEvent::FappManage(FappManageAction::LaunchOffline {
                                app_id: app_id_open.clone(),
                            }));
                        }),
                    ),
                )
                .child({
                    let app_id_swipe = rec.app_id.clone();
                    openbot_secondary_btn(
                        SharedString::from(format!("hosted-swipe-{}", rec.slug)),
                        tr_str(lang, "刷一刷体验", "Swipe"),
                        pal,
                    )
                    .px(px(10.0))
                    .py(px(4.5))
                    .text_size(px(11.5))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_this, _, _, cx| {
                            cx.emit(ContentHubEvent::OpenCreationDetail {
                                section: ContentHubSection::AppStore,
                                creation_id: app_id_swipe.clone(),
                                action: Some("open_in_swipe_feed".to_string()),
                            });
                        }),
                    )
                })
                .child(
                    openbot_secondary_btn(
                        SharedString::from(format!("hosted-new-tab-{}", rec.slug)),
                        tr_str(lang, "新标签", "New Tab"),
                        pal,
                    )
                    .px(px(10.0))
                    .py(px(4.5))
                    .text_size(px(11.5))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_this, _, _, cx| {
                            cx.emit(ContentHubEvent::FappManage(
                                FappManageAction::LaunchOfflineNewTab {
                                    app_id: app_id_new_tab.clone(),
                                },
                            ));
                        }),
                    ),
                )
                .child(
                    openbot_secondary_btn(
                        SharedString::from(format!("hosted-remove-{}", rec.slug)),
                        tr_str(lang, "移除", "Remove"),
                        pal,
                    )
                    .px(px(10.0))
                    .py(px(4.5))
                    .text_size(px(11.5))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_this, _, _, cx| {
                            cx.emit(ContentHubEvent::FappManage(FappManageAction::Uninstall {
                                app_id: app_id_remove.clone(),
                                purge_data: false,
                            }));
                        }),
                    ),
                ),
        )
}

/// Renders the Apple App Store unified storefront (`AppStoreHubView`).
pub fn render_app_store_hub_view(
    ws: &mut ContentHubWorkspace,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    render_app_store_inner(ws, false, cx)
}

/// Renders the dedicated「插件 (Plugins)」body embedded inside the unified OpenBot Marketplace
/// for offline `.fapp` plugin packages (running locally and side-by-side with online Mini Apps
/// in independent tabs without ever overwriting them).
pub fn render_plugins_embedded_body(
    ws: &mut ContentHubWorkspace,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.clone();
    let search_focused = ws.active_input == ContentHubInputTarget::CatalogSearch;
    let search_field = ws.catalog_search.clone();
    let q_lower = ws.catalog_search.text.trim().to_lowercase();

    let available_fapps: Vec<_> = ws
        .available_fapp_catalog()
        .into_iter()
        .filter(|item| item.distribution_kind == AppDistributionKind::FappBundle)
        .collect();

    let installed_plugins: Vec<_> = ws
        .installed_fapp_records
        .iter()
        .filter(|r| {
            q_lower.is_empty()
                || r.name.to_lowercase().contains(&q_lower)
                || r.app_id.to_lowercase().contains(&q_lower)
                || r.slug.to_lowercase().contains(&q_lower)
        })
        .cloned()
        .collect();

    let remote_plugins: Vec<_> = available_fapps
        .iter()
        .filter(|item| {
            q_lower.is_empty()
                || item.name.to_lowercase().contains(&q_lower)
                || item.id.to_lowercase().contains(&q_lower)
                || item.description.to_lowercase().contains(&q_lower)
                || item.category.to_lowercase().contains(&q_lower)
        })
        .cloned()
        .collect();

    let pending_import = ws.pending_plugin_archive_import.clone();
    let import_error = ws.plugin_archive_import_error.clone();
    let danger = ob.danger();

    let content_col = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(20.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(14.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_start()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .text_size(px(28.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(tr_str(&lang, "插件", "Plugins")),
                                )
                                .child(
                                    div()
                                        .text_size(px(13.5))
                                        .text_color(ob.text_muted())
                                        .child(tr_str(
                                            &lang,
                                            "支持直接上传标准 .zip / .tar.gz 插件压缩包（兼容 Codex / Agent 插件、技能包与 Web 小程序），在独立标签页中本地运行",
                                            "Upload standard .zip / .tar.gz plugin archives (Codex/Agent plugins, Skill packs, or Web MiniApps) and run them locally in independent tabs.",
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    openbot_primary_cta_btn(
                                        "plugins-upload-archive-btn",
                                        tr_str(
                                            &lang,
                                            "↑ 上传插件压缩包 (.zip / .tar.gz)",
                                            "↑ Upload Plugin (.zip / .tar.gz)",
                                        ),
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|_this, _, _, cx| {
                                            cx.emit(ContentHubEvent::PickAndImportPluginArchive);
                                        }),
                                    ),
                                )
                                .child(
                                    openbot_secondary_btn(
                                        "plugins-embedded-submit-btn",
                                        tr_str(&lang, "+ 发布插件", "+ Submit Plugin"),
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|_this, _, _, cx| {
                                            cx.emit(
                                                ContentHubEvent::OpenMiniAppPublishStudio {
                                                    initial_tab: MiniAppStudioTab::FappPackage,
                                                },
                                            );
                                        }),
                                    ),
                                )
                                .child(
                                    openbot_secondary_btn(
                                        "plugins-embedded-my-submissions-btn",
                                        tr_str(&lang, "我的发布", "My Submissions"),
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|_this, _, _, cx| {
                                            cx.emit(
                                                ContentHubEvent::OpenMiniAppPublishStudio {
                                                    initial_tab: MiniAppStudioTab::MySubmissions,
                                                },
                                            );
                                        }),
                                    ),
                                )
                                .child(
                                    openbot_secondary_btn(
                                        "plugins-refresh-btn",
                                        tr_str(&lang, "刷新", "Refresh"),
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|_this, _, _, cx| {
                                            cx.emit(ContentHubEvent::RefreshCatalog(
                                                ContentHubSection::AppStore,
                                            ));
                                        }),
                                    ),
                                ),
                        ),
                )
                .child(
                    div()
                        .w(px(300.0))
                        .max_w_full()
                        .child(
                            render_editable_field_box(
                                "content-hub-catalog-search-input",
                                &search_field,
                                tr_str(&lang, "搜索插件 (.zip / .tar.gz)…", "Search plugins…"),
                                search_focused,
                                false,
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.focus_input(
                                        ContentHubInputTarget::CatalogSearch,
                                        cx,
                                    );
                                }),
                            ),
                        ),
                ),
        )
        .when_some(import_error, |col, err| {
            col.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(9.0))
                    .rounded(px(10.0))
                    .bg(Rgba { a: 0.12, ..danger })
                    .border_1()
                    .border_color(Rgba { a: 0.30, ..danger })
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(12.0))
                            .text_color(danger)
                            .child(err),
                    )
                    .child(
                        openbot_secondary_btn(
                            "plugins-import-err-dismiss",
                            tr_str(&lang, "关闭", "Dismiss"),
                            pal,
                        )
                        .px(px(8.0))
                        .py(px(3.0))
                        .text_size(px(11.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.plugin_archive_import_error = None;
                                cx.notify();
                            }),
                        ),
                    ),
            )
        })
        .when_some(pending_import, |col, staged| {
            col.child(render_plugin_archive_import_preview_card(
                &staged, pal, &lang, cx,
            ))
        })
        .when(!installed_plugins.is_empty(), |inner| {
            inner
                .child(apple_shelf_header(
                    tr_str(&lang, "已安装插件", "Installed Plugins"),
                    Some(format!(
                        "{} {}",
                        installed_plugins.len(),
                        tr_str(&lang, "个插件", "plugins")
                    )),
                    pal,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .children(installed_plugins.iter().map(|rec| {
                            let upgrade_cat = available_fapps
                                .iter()
                                .find(|cat| {
                                    cat.id == rec.app_id
                                        && is_catalog_upgrade_available(cat, Some(&rec.version))
                                })
                                .cloned();
                            let warn = ob.warning();
                            let row = crate::components::bots::fapp_host_ui::render_installed_fapp_row(
                                rec,
                                pal,
                                &lang,
                                |_this, action, cx| {
                                    cx.emit(ContentHubEvent::FappManage(action));
                                },
                                cx,
                            );
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(row)
                                .when_some(upgrade_cat, |col, cat| {
                                    let aid = cat.id.clone();
                                    let ver = cat.version.clone();
                                    let notes =
                                        catalog_item_release_notes(&cat).map(str::to_string);
                                    col.child(
                                        div()
                                            .px(px(12.0))
                                            .py(px(7.0))
                                            .rounded(px(10.0))
                                            .bg(Rgba { a: 0.12, ..warn })
                                            .border_1()
                                            .border_color(Rgba { a: 0.30, ..warn })
                                            .flex()
                                            .flex_wrap()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(180.0))
                                                    .text_size(px(11.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(warn)
                                                    .truncate()
                                                    .child(match notes {
                                                        Some(n) => format!(
                                                            "{} v{} → v{} · {n}",
                                                            tr_str(
                                                                &lang,
                                                                "有新版本可升级",
                                                                "Update Available"
                                                            ),
                                                            rec.version,
                                                            cat.version
                                                        ),
                                                        None => format!(
                                                            "{} v{} → v{}",
                                                            tr_str(
                                                                &lang,
                                                                "有新版本可升级",
                                                                "Update Available"
                                                            ),
                                                            rec.version,
                                                            cat.version
                                                        ),
                                                    }),
                                            )
                                            .child(
                                                openbot_primary_cta_btn(
                                                    SharedString::from(format!(
                                                        "plugins-installed-upgrade-{}",
                                                        cat.id
                                                    )),
                                                    tr_str(&lang, "立即升级", "Upgrade Now"),
                                                    pal,
                                                )
                                                .px(px(10.0))
                                                .py(px(3.5))
                                                .text_size(px(11.0))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(move |_this, _, _, cx| {
                                                        cx.emit(
                                                            ContentHubEvent::InstallFappAndLaunch {
                                                                app_id: aid.clone(),
                                                                version: ver.clone(),
                                                            },
                                                        );
                                                    }),
                                                ),
                                            ),
                                    )
                                })
                        })),
                )
        })
        .when(!remote_plugins.is_empty(), |inner| {
            inner
                .child(apple_shelf_header(
                    tr_str(&lang, "官方插件商店 (.zip)", "Official Plugin Store (.zip)"),
                    Some(format!(
                        "{} {}",
                        remote_plugins.len(),
                        tr_str(&lang, "个插件", "plugins")
                    )),
                    pal,
                ))
                .child(div().flex().flex_wrap().gap(px(12.0)).children(
                    remote_plugins.iter().map(|item| {
                        let installed_ver = ws
                            .installed_fapp_records
                            .iter()
                            .find(|r| r.app_id == item.id)
                            .map(|r| r.version.as_str());
                        render_store_dual_track_card(
                            item,
                            installed_ver,
                            false,
                            pal,
                            &lang,
                            cx,
                        )
                    }),
                ))
        })
        .when(installed_plugins.is_empty() && remote_plugins.is_empty(), |inner| {
            let cta = openbot_primary_cta_btn(
                "plugins-empty-upload-btn",
                tr_str(
                    &lang,
                    "↑ 上传插件压缩包 (.zip / .tar.gz)",
                    "↑ Upload Plugin (.zip / .tar.gz)",
                ),
                pal,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_this, _, _, cx| {
                    cx.emit(ContentHubEvent::PickAndImportPluginArchive);
                }),
            );
            inner.child(empty_state_card_shell(
                IconName::MarketplacePlug,
                tr_str(&lang, "暂无本地插件", "No Local Plugins Yet"),
                tr_str(
                    &lang,
                    "直接上传标准 .zip / .tar.gz 压缩包即可安装使用（支持 Codex / Claude Agent 插件、技能包与 Web 小程序），在独立标签页中运行。",
                    "Upload any standard .zip or .tar.gz archive (Codex/Claude Agent plugin, Skill pack, or Web MiniApp) to install and run locally in an independent tab.",
                ),
                cta,
                pal,
            ))
        });

    div()
        .id("apple-plugins-embedded-root")
        .w_full()
        .child(content_col)
        .into_any_element()
}

/// Renders the inline inspection preview & confirmation card for a user-selected standard plugin
/// archive (`.zip`, `.tar.gz`, `.tgz`, `.tar`, or legacy `.fapp`).
fn render_plugin_archive_import_preview_card(
    staged: &crate::views::content_hub::PendingPluginArchiveImport,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    use crate::views::content_hub::miniapp_publish_modal::badge_pill;

    let ob = pal.openbot_palette();
    let is_zh = lang.starts_with("zh");
    let preview = &staged.preview;
    let succ = ob.success();
    let warn = ob.warning();
    let danger = ob.danger();
    let accent = ob.accent();
    let is_installing = staged.is_installing;

    let kind_label = preview.package_kind.display_label(is_zh);
    let format_badge = format!(".{}", preview.source_format.as_str());
    let scan_ok = preview.security_scan.passed;
    let file_summary = if is_zh {
        format!(
            "{} · {} 个文件 · ID: {}",
            staged.file_name, preview.file_count, preview.app_id
        )
    } else {
        format!(
            "{} · {} file(s) · ID: {}",
            staged.file_name, preview.file_count, preview.app_id
        )
    };

    apple_grouped_card(pal)
        .p(px(16.0))
        .border_color(Rgba { a: 0.45, ..accent })
        .flex()
        .flex_col()
        .gap(px(12.0))
        // Header row: Name + Version + Kind/Format/Security Badges + Cancel
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_start()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(15.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(format!("{} v{}", preview.name, preview.version)),
                                )
                                .child(badge_pill(
                                    kind_label,
                                    accent,
                                    Rgba { a: 0.14, ..accent },
                                    Rgba { a: 0.30, ..accent },
                                ))
                                .child(badge_pill(
                                    format_badge,
                                    ob.text_secondary(),
                                    ob.bg_control_active(),
                                    ob.border_hairline(),
                                ))
                                .child(if scan_ok {
                                    badge_pill(
                                        tr_str(lang, "✓ 安全扫描通过", "✓ Security Scan Passed"),
                                        succ,
                                        Rgba { a: 0.14, ..succ },
                                        Rgba { a: 0.30, ..succ },
                                    )
                                } else {
                                    badge_pill(
                                        tr_str(lang, "⚠ 存在安全阻断", "⚠ Security Blocked"),
                                        danger,
                                        Rgba { a: 0.14, ..danger },
                                        Rgba { a: 0.32, ..danger },
                                    )
                                })
                                .when(preview.auto_generated_manifest, |row| {
                                    row.child(badge_pill(
                                        tr_str(lang, "标准压缩包自动识别", "Auto-Wrapped Archive"),
                                        ob.text_secondary(),
                                        ob.bg_control(),
                                        ob.border_hairline(),
                                    ))
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(ob.text_muted())
                                .child(file_summary),
                        ),
                )
                .child(
                    openbot_secondary_btn(
                        "plugin-import-preview-close",
                        tr_str(lang, "取消", "Cancel"),
                        pal,
                    )
                    .px(px(9.0))
                    .py(px(4.0))
                    .text_size(px(11.5))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_this, _, _, cx| {
                            cx.emit(ContentHubEvent::CancelImportPluginArchive);
                        }),
                    ),
                ),
        )
        // Description
        .when(!preview.description.trim().is_empty(), |col| {
            col.child(
                div()
                    .text_size(px(12.5))
                    .text_color(ob.text_secondary())
                    .child(preview.description.clone()),
            )
        })
        // Upgrade indicator
        .when_some(preview.already_installed_version.clone(), |col, old_ver| {
            col.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(Rgba { a: 0.10, ..accent })
                    .border_1()
                    .border_color(Rgba { a: 0.25, ..accent })
                    .text_size(px(11.5))
                    .text_color(accent)
                    .child(if is_zh {
                        format!(
                            "已安装 v{old_ver}，确认安装将安全升级至 v{}（支持一键回滚）",
                            preview.version
                        )
                    } else {
                        format!(
                            "Already installed v{old_ver} — installing will safely upgrade to v{} (A/B rollback supported)",
                            preview.version
                        )
                    }),
            )
        })
        // Bundled Skills
        .when(!preview.skills.is_empty(), |col| {
            col.child(
                div()
                    .w_full()
                    .p(px(10.0))
                    .rounded(px(9.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(format!(
                                "{} ({})",
                                tr_str(
                                    lang,
                                    "包含 AI 技能 (安装后自动导入 ~/.fabushi/skills)",
                                    "Bundled AI Skills (auto-activated on install)"
                                ),
                                preview.skills.len()
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(6.0))
                            .children(preview.skills.iter().map(|sk| {
                                badge_pill(
                                    format!("${} · {}", sk.slug, sk.title),
                                    succ,
                                    Rgba { a: 0.12, ..succ },
                                    Rgba { a: 0.28, ..succ },
                                )
                            })),
                    ),
            )
        })
        // Bundled MCP Servers
        .when(!preview.mcp_servers.is_empty(), |col| {
            col.child(
                div()
                    .w_full()
                    .p(px(10.0))
                    .rounded(px(9.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(format!(
                                "{} ({})",
                                tr_str(
                                    lang,
                                    "包含 MCP 服务 (安装后自动接入 MCP Hub)",
                                    "Bundled MCP Servers (auto-registered on install)"
                                ),
                                preview.mcp_servers.len()
                            )),
                    )
                    .children(preview.mcp_servers.iter().map(|srv| {
                        let target = srv
                            .url
                            .as_deref()
                            .or(srv.command.as_deref())
                            .unwrap_or("-");
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .child(badge_pill(
                                format!("{} [{}]", srv.name, srv.transport.to_uppercase()),
                                ob.text_primary(),
                                ob.bg_surface(),
                                ob.border_hairline(),
                            ))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(ob.text_muted())
                                    .child(target.to_string()),
                            )
                            .when(srv.requires_local_execution, |row| {
                                row.child(badge_pill(
                                    tr_str(lang, "仅本机运行", "Local Execution"),
                                    warn,
                                    Rgba { a: 0.14, ..warn },
                                    Rgba { a: 0.30, ..warn },
                                ))
                            })
                    })),
            )
        })
        // Hooks notice
        .when(!preview.hooks.is_empty(), |col| {
            col.child(
                div()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .bg(Rgba { a: 0.12, ..warn })
                    .border_1()
                    .border_color(Rgba { a: 0.30, ..warn })
                    .text_size(px(11.5))
                    .text_color(warn)
                    .child(if is_zh {
                        format!(
                            "检测到 {} 条生命周期 Hook（hooks.json）：出于安全隔离策略，导入时不会自动执行外部 Hook 命令，可在信任审查后再启用。",
                            preview.hooks.len()
                        )
                    } else {
                        format!(
                            "Detected {} lifecycle hook(s) (hooks.json): hooks are recorded for trust review and never auto-executed on import.",
                            preview.hooks.len()
                        )
                    }),
            )
        })
        // Capabilities & Network Allowlist
        .when(
            !preview.required_capabilities.is_empty() || !preview.network_allow_hosts.is_empty(),
            |col| {
                col.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .children(preview.required_capabilities.iter().map(|cap| {
                            badge_pill(
                                format!("cap:{cap}"),
                                ob.text_secondary(),
                                ob.bg_control_active(),
                                ob.border_hairline(),
                            )
                        }))
                        .children(preview.network_allow_hosts.iter().map(|host| {
                            badge_pill(
                                format!("net:{host}"),
                                ob.text_secondary(),
                                ob.bg_control_active(),
                                ob.border_hairline(),
                            )
                        })),
                )
            },
        )
        // Warnings
        .when(!preview.warnings.is_empty(), |col| {
            col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .children(preview.warnings.iter().map(|w| {
                        div()
                            .text_size(px(11.0))
                            .text_color(warn)
                            .child(format!("• {w}"))
                    })),
            )
        })
        // Error banner
        .when_some(staged.error.clone(), |col, err| {
            col.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(Rgba { a: 0.12, ..danger })
                    .border_1()
                    .border_color(Rgba { a: 0.30, ..danger })
                    .text_size(px(11.5))
                    .text_color(danger)
                    .child(err),
            )
        })
        // Footer action buttons
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(
                    openbot_primary_cta_btn(
                        "plugin-import-confirm-local-btn",
                        if is_installing {
                            tr_str(lang, "正在安装…", "Installing…")
                        } else {
                            tr_str(lang, "立即本地安装并使用", "Install & Open Locally")
                        },
                        pal,
                    )
                    .when(is_installing || !scan_ok, |el| el.opacity(0.45))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_this, _, _, cx| {
                            if is_installing || !scan_ok {
                                return;
                            }
                            cx.emit(ContentHubEvent::ConfirmImportPluginArchive {
                                publish_to_store: false,
                            });
                        }),
                    ),
                )
                .child(
                    openbot_secondary_btn(
                        "plugin-import-submit-store-btn",
                        tr_str(lang, "提交发布到商店", "Submit to Store"),
                        pal,
                    )
                    .when(is_installing || !scan_ok, |el| el.opacity(0.45))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_this, _, _, cx| {
                            if is_installing || !scan_ok {
                                return;
                            }
                            cx.emit(ContentHubEvent::ConfirmImportPluginArchive {
                                publish_to_store: true,
                            });
                        }),
                    ),
                ),
        )
}

/// Renders the Mini-Apps & Storefront body embedded inside the unified OpenBot Marketplace
/// (strictly online Web App Mini Apps; offline `.fapp` packages live under `插件 (Plugins)`).
pub fn render_app_store_embedded_body(
    ws: &mut ContentHubWorkspace,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    render_app_store_inner(ws, true, cx)
}

fn render_app_store_inner(
    ws: &mut ContentHubWorkspace,
    embedded: bool,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let lang = ws.language_id.clone();
    let active_tab = normalize_appstore_sub_tab(&ws.active_sub_tab);
    let search_focused = ws.active_input == ContentHubInputTarget::CatalogSearch;
    let search_field = ws.catalog_search.clone();
    let sort_mode = ws.sort_mode;
    let selected_detail = ws.resolve_selected_detail_creation();

    let selected_category: Option<String> = ws
        .selected_genre_filter
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all") && *s != "全部")
        .map(normalize_miniapp_category);

    let available_fapps = ws.available_fapp_catalog();
    let all_items: Vec<PublicCatalogItemDto> = ws
        .active_catalog_items(ContentHubSection::AppStore)
        .into_iter()
        .filter(|i| i.kind == CreationKind::App)
        .filter(|i| {
            selected_category
                .as_deref()
                .is_none_or(|cat| catalog_item_matches_miniapp_category(i, cat))
        })
        .collect();
    let miniapps: Vec<AppStoreMiniAppEntry> = if !ws.appstore_catalog.mini_apps.is_empty() {
        ws.appstore_catalog.mini_apps.clone()
    } else {
        ws.local_miniapps_fallback.clone()
    };

    let q_lower = ws.catalog_search.text.trim().to_lowercase();
    let filtered_miniapps: Vec<AppStoreMiniAppEntry> = miniapps
        .into_iter()
        .filter(|m| {
            let online_ok = !crate::components::bots::fapp_host::is_fabushi_app_uri(&m.web_url);
            let not_dup_hosted = !ws
                .installed_hosted_records
                .iter()
                .any(|rec| miniapp_entry_matches_hosted_record(m, rec))
                && !available_fapps
                    .iter()
                    .any(|item| miniapp_entry_matches_hosted_catalog_item(m, item));
            let q_ok = q_lower.is_empty()
                || m.title.to_lowercase().contains(&q_lower)
                || m.description.to_lowercase().contains(&q_lower)
                || m.bot_username.to_lowercase().contains(&q_lower);
            let cat_ok = selected_category.as_deref().is_none_or(|cat| {
                miniapp_entry_matches_category(
                    m,
                    cat,
                    &available_fapps,
                    &ws.installed_fapp_records,
                )
            });
            online_ok && not_dup_hosted && q_ok && cat_ok
        })
        .collect();

    let installed_items: Vec<PublicCatalogItemDto> = all_items
        .iter()
        .filter(|i| {
            ws.my_creation_states
                .get(&i.creation_id)
                .is_some_and(|st| st.in_library)
        })
        .cloned()
        .collect();

    let tab_items: Vec<PublicCatalogItemDto> = match active_tab {
        "installed" => installed_items.clone(),
        "today" | "categories" => all_items.clone(),
        other if selected_category.is_none() => all_items
            .iter()
            .filter(|i| item_matches_tab(i, other))
            .cloned()
            .collect(),
        _ => all_items.clone(),
    };

    let today_heroes: Vec<PublicCatalogItemDto> = if !ws.appstore_catalog.featured.is_empty() {
        ws.appstore_catalog
            .featured
            .iter()
            .filter(|i| i.kind == CreationKind::App)
            .filter(|i| {
                selected_category
                    .as_deref()
                    .is_none_or(|cat| catalog_item_matches_miniapp_category(i, cat))
            })
            .take(2)
            .cloned()
            .collect()
    } else {
        tab_items.iter().take(2).cloned().collect()
    };

    let sort_options: &[(CatalogSortMode, &'static str, &'static str, &'static str)] = &[
        (
            CatalogSortMode::Featured,
            "store-sort-featured",
            "精选",
            "Featured",
        ),
        (
            CatalogSortMode::Popular,
            "store-sort-popular",
            "热门",
            "Popular",
        ),
        (
            CatalogSortMode::TopRated,
            "store-sort-rated",
            "高分",
            "Top Rated",
        ),
        (
            CatalogSortMode::Newest,
            "store-sort-newest",
            "最新",
            "Newest",
        ),
    ];

    let ob = pal.openbot_palette();
    let total_installed_count = installed_items.len() + ws.installed_hosted_records.len();

    let content_col = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(20.0))
        .when(embedded && selected_detail.is_none(), |el| {
            el.child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_wrap()
                            .items_start()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .text_size(px(28.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ob.text_primary())
                                            .child(tr_str(&lang, "小程序", "Mini Apps")),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .text_color(ob.text_muted())
                                            .child(tr_str(
                                                &lang,
                                                "在线 Web App 小程序，支持多标签页同时打开，并与「插件」中的本地插件压缩包并行运行",
                                                "Online Web App Mini Apps that open across multiple tabs alongside local Plugins without overwriting.",
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        openbot_secondary_btn(
                                            "appstore-embedded-add-shortcut-btn",
                                            tr_str(&lang, "+ 添加个人网页", "+ Add Web Shortcut"),
                                            pal,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                let next = !this.miniapp_gov.shortcut_bar_open;
                                                this.miniapp_gov.shortcut_bar_open = next;
                                                this.miniapp_gov.shortcut_error = None;
                                                this.miniapp_gov.shortcut_notice = None;
                                                if next {
                                                    this.focus_input(
                                                        ContentHubInputTarget::MiniAppShortcutUrl,
                                                        cx,
                                                    );
                                                } else if matches!(
                                                    this.active_input,
                                                    ContentHubInputTarget::MiniAppShortcutUrl
                                                        | ContentHubInputTarget::MiniAppShortcutTitle
                                                ) {
                                                    this.blur_input();
                                                }
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .child(
                                        openbot_primary_cta_btn(
                                            "appstore-embedded-submit-miniapp-btn",
                                            tr_str(&lang, "+ 发布小程序", "+ Submit MiniApp"),
                                            pal,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|_this, _, _, cx| {
                                                cx.emit(
                                                    ContentHubEvent::OpenMiniAppPublishStudio {
                                                        initial_tab: MiniAppStudioTab::Website,
                                                    },
                                                );
                                            }),
                                        ),
                                    )
                                    .child(
                                        openbot_secondary_btn(
                                            "appstore-embedded-my-submissions-btn",
                                            tr_str(&lang, "我的发布", "My Submissions"),
                                            pal,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                let next = !this.miniapp_gov.my_submissions_open;
                                                this.miniapp_gov.my_submissions_open = next;
                                                if next {
                                                    this.miniapp_gov.admin_queue_open = false;
                                                    cx.emit(
                                                        ContentHubEvent::MiniAppRefreshMySubmissionsAndDomains,
                                                    );
                                                }
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .when(
                                        ws.miniapp_gov.admin_access
                                            == crate::views::content_hub::ReviewerAccessState::Allowed
                                            || ws.publish_modal.reviewer_access
                                                == crate::views::content_hub::ReviewerAccessState::Allowed,
                                        |row| {
                                            let pending_n = ws.miniapp_gov.admin_queue_items.len();
                                            let lbl = if pending_n > 0 {
                                                format!(
                                                    "{} ({pending_n})",
                                                    tr_str(&lang, "审核队列", "Review Queue")
                                                )
                                            } else {
                                                tr_str(&lang, "审核队列", "Review Queue")
                                                    .to_string()
                                            };
                                            row.child(
                                                openbot_secondary_btn(
                                                    "appstore-embedded-admin-queue-btn",
                                                    lbl,
                                                    pal,
                                                )
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(|this, _, _, cx| {
                                                        let next = !this.miniapp_gov.admin_queue_open;
                                                        this.miniapp_gov.admin_queue_open = next;
                                                        if next {
                                                            this.miniapp_gov.my_submissions_open = false;
                                                            let st = (this.miniapp_gov.admin_status_filter != "all")
                                                                .then(|| this.miniapp_gov.admin_status_filter.clone());
                                                            cx.emit(
                                                                ContentHubEvent::MiniAppRefreshAdminQueue {
                                                                    status: st,
                                                                },
                                                            );
                                                        }
                                                        cx.notify();
                                                    }),
                                                ),
                                            )
                                        },
                                    )
                                    .child(
                                        openbot_secondary_btn(
                                            "appstore-refresh-btn",
                                            tr_str(&lang, "刷新", "Refresh"),
                                            pal,
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|_this, _, _, cx| {
                                                cx.emit(ContentHubEvent::RefreshCatalog(
                                                    ContentHubSection::AppStore,
                                                ));
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div().w(px(280.0)).max_w_full().child(
                                    render_editable_field_box(
                                        "content-hub-catalog-search-input",
                                        &search_field,
                                        tr_str(&lang, "搜索在线小程序…", "Search online Mini Apps…"),
                                        search_focused,
                                        false,
                                        pal,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.focus_input(
                                                ContentHubInputTarget::CatalogSearch,
                                                cx,
                                            );
                                        }),
                                    ),
                                ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.0))
                                    .children(sort_options.iter().map(|&(mode, id, zh, en)| {
                                        filter_pill(id, tr_str(&lang, zh, en), sort_mode == mode, pal)
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.sort_mode = mode;
                                                    cx.emit(ContentHubEvent::RefreshCatalog(
                                                        ContentHubSection::AppStore,
                                                    ));
                                                    cx.notify();
                                                }),
                                            )
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .children(APPSTORE_SUB_TABS.iter().map(|&(slug, zh, en)| {
                                let installed_online_count = ws
                                    .installed_miniapps
                                    .iter()
                                    .filter(|m| {
                                        !crate::components::bots::fapp_host::is_fabushi_app_uri(
                                            &m.web_url,
                                        ) && !ws
                                            .installed_hosted_records
                                            .iter()
                                            .any(|rec| miniapp_entry_matches_hosted_record(m, rec))
                                    })
                                    .count();
                                let total_installed =
                                    total_installed_count + installed_online_count;
                                let label = match slug {
                                    "installed" if total_installed > 0 => {
                                        format!("{} ({total_installed})", tr_str(&lang, zh, en))
                                    }
                                    _ => tr_str(&lang, zh, en).to_string(),
                                };
                                filter_pill(
                                    SharedString::from(format!("appstore-tab-{slug}")),
                                    label,
                                    active_tab == slug,
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.active_sub_tab = slug.to_string();
                                        this.selected_creation_id = None;
                                        this.selected_catalog_item = None;
                                        this.selected_detail_creation = None;
                                        cx.notify();
                                    }),
                                )
                            })),
                    )
                    .child(render_category_filter_pills(
                        "appstore-embedded",
                        selected_category.as_deref(),
                        pal,
                        &lang,
                        cx,
                    )),
            )
        })
        .when(selected_detail.is_none() && ws.miniapp_gov.shortcut_bar_open, |el| {
            el.child(
                crate::views::content_hub::miniapp_governance_panels::render_personal_shortcut_bar(
                    ws, cx,
                ),
            )
        })
        .when(
            selected_detail.is_none() && ws.miniapp_gov.my_submissions_open,
            |el| {
                el.child(
                    crate::views::content_hub::miniapp_governance_panels::render_my_submissions_and_domains_panel(
                        ws, cx,
                    ),
                )
            },
        )
        .when(selected_detail.is_none() && ws.miniapp_gov.admin_queue_open, |el| {
            el.child(
                crate::views::content_hub::miniapp_governance_panels::render_admin_review_queue_panel(
                    ws, cx,
                ),
            )
        })
        .when_some(selected_detail.clone(), |el, detail| {
            el.child(render_app_detail_card(ws, detail, cx))
        })
        .when(selected_detail.is_none(), |el| {
            let tile_hover = ob.bg_control_hover();
            // Online Mini Apps stay visible here even when a paired `.fapp` Plugin is installed,
            // while deduplicating against `installed_hosted_records` (Personal Web Shortcuts).
            let installed_online_only: Vec<AppStoreMiniAppEntry> = ws
                .installed_miniapps
                .iter()
                .filter(|m| {
                    !crate::components::bots::fapp_host::is_fabushi_app_uri(&m.web_url)
                        && !ws
                            .installed_hosted_records
                            .iter()
                            .any(|rec| miniapp_entry_matches_hosted_record(m, rec))
                        && (q_lower.is_empty()
                            || m.title.to_lowercase().contains(&q_lower)
                            || m.description.to_lowercase().contains(&q_lower)
                            || m.bot_username.to_lowercase().contains(&q_lower))
                        && selected_category.as_deref().is_none_or(|cat| {
                            miniapp_entry_matches_category(
                                m,
                                cat,
                                &available_fapps,
                                &ws.installed_fapp_records,
                            )
                        })
                })
                .cloned()
                .collect();
            // Offline `.fapp` packages now live exclusively under the「插件 (Plugins)」category.
            let fapp_recs: Vec<fabushi_harness::apps::InstalledAppRecord> = Vec::new();
            let hosted_recs: Vec<_> = ws
                .installed_hosted_records
                .iter()
                .filter(|r| {
                    let q_ok = q_lower.is_empty()
                        || r.name.to_lowercase().contains(&q_lower)
                        || r.app_id.to_lowercase().contains(&q_lower)
                        || r.slug.to_lowercase().contains(&q_lower)
                        || r.canonical_origin.to_lowercase().contains(&q_lower)
                        || r.manifest.category.to_lowercase().contains(&q_lower)
                        || localized_miniapp_category_label(&r.manifest.category, &lang)
                            .to_lowercase()
                            .contains(&q_lower);
                    let cat_ok = selected_category.as_deref().is_none_or(|cat| {
                        miniapp_category_matches_filter(&r.manifest.category, cat)
                    });
                    q_ok && cat_ok
                })
                .cloned()
                .collect();
            let remote_items: Vec<_> = available_fapps
                .iter()
                .filter(|item| {
                    let kind_ok = item.distribution_kind == AppDistributionKind::HostedUrl;
                    let q_ok = q_lower.is_empty()
                        || item.name.to_lowercase().contains(&q_lower)
                        || item.id.to_lowercase().contains(&q_lower)
                        || item.description.to_lowercase().contains(&q_lower)
                        || item.category.to_lowercase().contains(&q_lower)
                        || localized_miniapp_category_label(&item.category, &lang)
                            .to_lowercase()
                            .contains(&q_lower)
                        || item
                            .hosted_web
                            .as_ref()
                            .is_some_and(|hw| hw.canonical_origin.to_lowercase().contains(&q_lower));
                    let cat_ok = if let Some(cat) = selected_category.as_deref() {
                        miniapp_category_matches_filter(&item.category, cat)
                    } else {
                        miniapp_category_matches_sub_tab(&item.category, active_tab)
                    };
                    kind_ok && q_ok && cat_ok
                })
                .cloned()
                .collect();
            let count_for_category = |cat_filter: Option<&str>| -> usize {
                let mut seen = std::collections::HashSet::new();
                for item in &available_fapps {
                    if cat_filter
                        .is_none_or(|c| miniapp_category_matches_filter(&item.category, c))
                    {
                        seen.insert(item.id.as_str());
                    }
                }
                for rec in &ws.installed_fapp_records {
                    if cat_filter.is_none_or(|c| {
                        miniapp_category_matches_filter(&rec.manifest.category, c)
                    }) {
                        seen.insert(rec.app_id.as_str());
                    }
                }
                for rec in &ws.installed_hosted_records {
                    if cat_filter.is_none_or(|c| {
                        miniapp_category_matches_filter(&rec.manifest.category, c)
                    }) {
                        seen.insert(rec.app_id.as_str());
                    }
                }
                seen.len()
            };
            el
                // Today Editorial Hero Cards (OpenBot monochrome editorial cards)
                .when(active_tab == "today" && !today_heroes.is_empty(), |inner| {
                    inner
                        .child(apple_shelf_header(
                            tr_str(&lang, "今日精选 · Today", "Today"),
                            Some(
                                tr_str(&lang, "编辑精选与热门上架", "Editor's Picks")
                                    .to_string(),
                            ),
                            pal,
                        ))
                        .child(div().flex().flex_wrap().gap(px(14.0)).children(
                            today_heroes.iter().enumerate().map(|(idx, item)| {
                                let kicker = if idx == 0 {
                                    tr_str(&lang, "今日推荐 · TODAY'S PICK", "TODAY'S PICK")
                                } else {
                                    tr_str(&lang, "精品聚焦 · FEATURED", "FEATURED STORY")
                                };
                                let installed = ws
                                    .my_creation_states
                                    .get(&item.creation_id)
                                    .is_some_and(|s| s.in_library);
                                render_today_editorial_card(
                                    item, kicker, installed, pal, &lang, cx,
                                )
                            }),
                        ))
                })
                // MiniApp Category filter tiles on Categories tab (filters in-place inside MiniApps)
                .when(active_tab == "categories", |inner| {
                    let all_active = selected_category.is_none();
                    let all_count = count_for_category(None);
                    inner
                        .child(apple_shelf_header(
                            tr_str(&lang, "小程序分类 · Categories", "Mini App Categories"),
                            Some(
                                tr_str(
                                    &lang,
                                    "游戏、工具、效率等分类均在小程序商店内直接筛选",
                                    "Filter Games, Tools, Productivity & more right inside Mini Apps",
                                )
                                .to_string(),
                            ),
                            pal,
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .id("appstore-cat-card-all")
                                        .cursor_pointer()
                                        .w(px(184.0))
                                        .max_w_full()
                                        .p(px(14.0))
                                        .rounded(px(14.0))
                                        .bg(if all_active {
                                            ob.bg_control_active()
                                        } else {
                                            ob.bg_surface()
                                        })
                                        .when(!all_active, |tile| {
                                            tile.hover(move |s| s.bg(tile_hover))
                                        })
                                        .border_1()
                                        .border_color(if all_active {
                                            ob.border_strong_hairline()
                                        } else {
                                            ob.frame_card_border()
                                        })
                                        .flex()
                                        .flex_col()
                                        .gap(px(3.0))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.selected_genre_filter = None;
                                                this.selected_creation_id = None;
                                                this.selected_catalog_item = None;
                                                this.selected_detail_creation = None;
                                                cx.notify();
                                            }),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(14.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(ob.text_primary())
                                                .child(tr_str(&lang, "全部小程序", "All Mini Apps")),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(ob.text_muted())
                                                .child(format!(
                                                    "{all_count} {}",
                                                    tr_str(&lang, "个小程序", "apps")
                                                )),
                                        ),
                                )
                                .children(CANONICAL_MINIAPP_CATEGORIES.iter().map(
                                    |&(slug, _zh_label)| {
                                        let active =
                                            selected_category.as_deref() == Some(slug);
                                        let count = count_for_category(Some(slug));
                                        let label = localized_miniapp_category_label(slug, &lang);
                                        div()
                                            .id(SharedString::from(format!(
                                                "appstore-cat-card-{slug}"
                                            )))
                                            .cursor_pointer()
                                            .w(px(184.0))
                                            .max_w_full()
                                            .p(px(14.0))
                                            .rounded(px(14.0))
                                            .bg(if active {
                                                ob.bg_control_active()
                                            } else {
                                                ob.bg_surface()
                                            })
                                            .when(!active, |tile| {
                                                tile.hover(move |s| s.bg(tile_hover))
                                            })
                                            .border_1()
                                            .border_color(if active {
                                                ob.border_strong_hairline()
                                            } else {
                                                ob.frame_card_border()
                                            })
                                            .flex()
                                            .flex_col()
                                            .gap(px(3.0))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.selected_genre_filter =
                                                        Some(slug.to_string());
                                                    this.selected_creation_id = None;
                                                    this.selected_catalog_item = None;
                                                    this.selected_detail_creation = None;
                                                    cx.notify();
                                                }),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(14.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(ob.text_primary())
                                                    .child(label),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.0))
                                                    .text_color(ob.text_muted())
                                                    .child(format!(
                                                        "{count} {} · {slug}",
                                                        tr_str(&lang, "个小程序", "apps")
                                                    )),
                                            )
                                    },
                                )),
                        )
                })
                // Saved Personal Web Shortcuts Shelf (`hostedUrl` private shortcuts)
                .when(
                    !hosted_recs.is_empty()
                        && (active_tab == "installed"
                            || active_tab == "today"
                            || active_tab == "categories"),
                    |inner| {
                        inner
                            .child(apple_shelf_header(
                                tr_str(
                                    &lang,
                                    "个人网页快捷方式",
                                    "Personal Web Shortcuts",
                                ),
                                Some(format!(
                                    "{} {}",
                                    hosted_recs.len(),
                                    tr_str(&lang, "个快捷方式", "shortcuts")
                                )),
                                pal,
                            ))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .children(hosted_recs.iter().map(|rec| {
                                        render_installed_hosted_app_row(rec, pal, &lang, cx)
                                    })),
                            )
                    },
                )
                // Saved / Frequently Used Online Mini Apps shelf on My Apps tab (zero Uninstall button)
                .when(
                    active_tab == "installed" && !installed_online_only.is_empty(),
                    |inner| {
                        inner
                            .child(apple_shelf_header(
                                tr_str(&lang, "常用在线小程序", "My Online Mini Apps"),
                                Some(format!(
                                    "{} {}",
                                    installed_online_only.len(),
                                    tr_str(&lang, "个小程序", "mini apps")
                                )),
                                pal,
                            ))
                            .child(div().flex().flex_wrap().gap(px(12.0)).children(
                                installed_online_only.iter().map(|app| {
                                    let bot_un = app.bot_username.clone();
                                    let short = app.short_name.clone();
                                    let bot_un_new = app.bot_username.clone();
                                    let short_new = app.short_name.clone();
                                    let bot_un_rm = app.bot_username.clone();
                                    let short_rm = app.short_name.clone();
                                    let web_url = (!app.web_url.trim().is_empty())
                                        .then(|| app.web_url.clone());
                                    let web_url_new = web_url.clone();
                                    let subtitle = format_miniapp_subtitle(
                                        &app.bot_username,
                                        &app.web_url,
                                        &app.description,
                                    );
                                    apple_grouped_card(pal)
                                        .w(px(330.0))
                                        .max_w_full()
                                        .p(px(12.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap(px(2.0))
                                                .child(
                                                    div()
                                                        .text_size(px(13.5))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(ob.text_primary())
                                                        .truncate()
                                                        .child(app.title.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(11.0))
                                                        .text_color(ob.text_muted())
                                                        .truncate()
                                                        .child(subtitle),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_wrap()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    openbot_primary_cta_btn(
                                                        SharedString::from(format!(
                                                            "appstore-inst-online-{}-{}",
                                                            app.bot_username, app.short_name
                                                        )),
                                                        tr_str(&lang, "打开", "Open"),
                                                        pal,
                                                    )
                                                    .px(px(10.0))
                                                    .py(px(4.5))
                                                    .text_size(px(11.5))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |_this, _, _, cx| {
                                                            cx.emit(
                                                                ContentHubEvent::LaunchMiniAppOnline {
                                                                    bot_username: bot_un.clone(),
                                                                    short_name: short.clone(),
                                                                    web_url: web_url.clone(),
                                                                },
                                                            );
                                                        }),
                                                    ),
                                                )
                                                .child(
                                                    openbot_secondary_btn(
                                                        SharedString::from(format!(
                                                            "appstore-inst-new-tab-{}-{}",
                                                            app.bot_username, app.short_name
                                                        )),
                                                        tr_str(&lang, "新标签", "New Tab"),
                                                        pal,
                                                    )
                                                    .px(px(10.0))
                                                    .py(px(4.5))
                                                    .text_size(px(11.5))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |_this, _, _, cx| {
                                                            cx.emit(
                                                                ContentHubEvent::LaunchMiniAppOnlineNewTab {
                                                                    bot_username: bot_un_new.clone(),
                                                                    short_name: short_new.clone(),
                                                                    web_url: web_url_new.clone(),
                                                                },
                                                            );
                                                        }),
                                                    ),
                                                )
                                                .child(
                                                    openbot_secondary_btn(
                                                        SharedString::from(format!(
                                                            "appstore-remove-saved-online-{}-{}",
                                                            app.bot_username, app.short_name
                                                        )),
                                                        tr_str(&lang, "移出常用", "Remove"),
                                                        pal,
                                                    )
                                                    .px(px(10.0))
                                                    .py(px(4.5))
                                                    .text_size(px(11.5))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |_this, _, _, cx| {
                                                            cx.emit(
                                                                ContentHubEvent::RemoveSavedOnlineMiniApp {
                                                                    bot_username: bot_un_rm.clone(),
                                                                    short_name: short_rm.clone(),
                                                                },
                                                            );
                                                        }),
                                                    ),
                                                ),
                                        )
                                }),
                            ))
                    },
                )
                // Remote + built-in Official Online Web App Store Shelf (`hostedUrl` only)
                .when(!remote_items.is_empty() && active_tab != "installed", |inner| {
                    let shelf_subtitle = match selected_category.as_deref() {
                        Some(cat) => format!(
                            "{} · {} {}",
                            localized_miniapp_category_label(cat, &lang),
                            remote_items.len(),
                            tr_str(&lang, "个小程序", "apps")
                        ),
                        None => format!(
                            "{} {}",
                            remote_items.len(),
                            tr_str(&lang, "个小程序", "apps")
                        ),
                    };
                    inner
                        .child(apple_shelf_header(
                            tr_str(
                                &lang,
                                "官方网站小程序（在线 Web App）",
                                "Official Web Mini Apps",
                            ),
                            Some(shelf_subtitle),
                            pal,
                        ))
                        .child(div().flex().flex_wrap().gap(px(12.0)).children(
                            remote_items.iter().map(|item| {
                                let hosted_installed = ws
                                    .installed_hosted_records
                                    .iter()
                                    .any(|r| r.app_id == item.id);
                                render_store_dual_track_card(
                                    item,
                                    None,
                                    hosted_installed,
                                    pal,
                                    &lang,
                                    cx,
                                )
                            }),
                        ))
                })
                // Published Online Mini Apps shelf (strictly online Web Apps — Open / New Tab only, never Uninstall)
                .when(
                    !filtered_miniapps.is_empty() && active_tab != "installed",
                    |inner| {
                        inner
                            .child(apple_shelf_header(
                                tr_str(
                                    &lang,
                                    "精选在线小程序（Web App）",
                                    "Featured Online Mini Apps",
                                ),
                                Some(format!(
                                    "{} {}",
                                    filtered_miniapps.len(),
                                    tr_str(&lang, "个小程序", "mini apps")
                                )),
                                pal,
                            ))
                            .child(div().flex().flex_wrap().gap(px(12.0)).children(
                                filtered_miniapps.iter().map(|app| {
                                    let bot_un_online = app.bot_username.clone();
                                    let short_online = app.short_name.clone();
                                    let bot_un_new = app.bot_username.clone();
                                    let short_new = app.short_name.clone();
                                    let online_web_url = (!app.web_url.trim().is_empty()
                                        && !crate::components::bots::fapp_host::is_fabushi_app_uri(
                                            &app.web_url,
                                        ))
                                    .then(|| app.web_url.clone());
                                    let online_web_url_new = online_web_url.clone();
                                    let subtitle = format_miniapp_subtitle(
                                        &app.bot_username,
                                        &app.web_url,
                                        &app.description,
                                    );
                                    apple_grouped_card(pal)
                                        .w(px(340.0))
                                        .max_w_full()
                                        .p(px(12.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap(px(8.0))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w(px(0.0))
                                                        .flex()
                                                        .flex_col()
                                                        .gap(px(2.0))
                                                        .child(
                                                            div()
                                                                .text_size(px(13.5))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(ob.text_primary())
                                                                .truncate()
                                                                .child(app.title.clone()),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(11.0))
                                                                .text_color(ob.text_muted())
                                                                .truncate()
                                                                .child(subtitle),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .px(px(6.0))
                                                        .py(px(2.0))
                                                        .rounded(px(999.0))
                                                        .bg(rgba(0x3B82F622))
                                                        .text_size(px(10.0))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(rgb(pal.accent))
                                                        .child(tr_str(&lang, "在线 Web", "Online Web")),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_wrap()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    openbot_primary_cta_btn(
                                                        SharedString::from(format!(
                                                            "appstore-miniapp-online-{}-{}",
                                                            app.bot_username, app.short_name
                                                        )),
                                                        tr_str(&lang, "打开", "Open"),
                                                        pal,
                                                    )
                                                    .px(px(11.0))
                                                    .py(px(5.0))
                                                    .text_size(px(11.5))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |_this, _, _, cx| {
                                                            cx.emit(
                                                                ContentHubEvent::LaunchMiniAppOnline {
                                                                    bot_username: bot_un_online.clone(),
                                                                    short_name: short_online.clone(),
                                                                    web_url: online_web_url.clone(),
                                                                },
                                                            );
                                                        }),
                                                    ),
                                                )
                                                .child(
                                                    openbot_secondary_btn(
                                                        SharedString::from(format!(
                                                            "appstore-miniapp-new-tab-{}-{}",
                                                            app.bot_username, app.short_name
                                                        )),
                                                        tr_str(&lang, "新标签", "New Tab"),
                                                        pal,
                                                    )
                                                    .px(px(10.0))
                                                    .py(px(4.5))
                                                    .text_size(px(11.5))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(move |_this, _, _, cx| {
                                                            cx.emit(
                                                                ContentHubEvent::LaunchMiniAppOnlineNewTab {
                                                                    bot_username: bot_un_new.clone(),
                                                                    short_name: short_new.clone(),
                                                                    web_url: online_web_url_new.clone(),
                                                                },
                                                            );
                                                        }),
                                                    ),
                                                ),
                                        )
                                }),
                            ))
                    },
                )
                // Unified Apps & Verticals Shelf
                .when(!tab_items.is_empty(), |inner| {
                    inner
                        .child(apple_shelf_header(
                            if active_tab == "installed" {
                                tr_str(&lang, "已收藏 / 常用", "Saved / My Apps")
                            } else {
                                tr_str(&lang, "小程序与精选公开作品", "Mini Apps & Featured Creations")
                            },
                            Some(format!(
                                "{} {}",
                                tab_items.len(),
                                tr_str(&lang, "项", "items")
                            )),
                            pal,
                        ))
                        .child(div().flex().flex_wrap().gap(px(12.0)).children(
                            tab_items.iter().map(|item| {
                                let installed = ws
                                    .my_creation_states
                                    .get(&item.creation_id)
                                    .is_some_and(|s| s.in_library);
                                render_app_store_row_card(item, installed, pal, &lang, cx)
                            }),
                        ))
                })
                // Empty state when truly empty
                .when(
                    if active_tab == "installed" {
                        tab_items.is_empty()
                            && fapp_recs.is_empty()
                            && hosted_recs.is_empty()
                            && installed_online_only.is_empty()
                    } else {
                        tab_items.is_empty()
                            && filtered_miniapps.is_empty()
                            && fapp_recs.is_empty()
                            && hosted_recs.is_empty()
                            && remote_items.is_empty()
                    },
                    |inner| {
                        let cta = openbot_primary_cta_btn(
                            "appstore-empty-submit-btn",
                            tr_str(&lang, "+ 发布小程序", "+ Submit MiniApp"),
                            pal,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|_this, _, _, cx| {
                                cx.emit(ContentHubEvent::OpenMiniAppPublishStudio {
                                    initial_tab: MiniAppStudioTab::Website,
                                });
                            }),
                        );
                        inner.child(empty_state_card_shell(
                            IconName::HubAppStore,
                            if active_tab == "installed" {
                                tr_str(&lang, "暂无常用小程序或快捷方式", "No Saved Mini Apps Yet")
                            } else {
                                tr_str(&lang, "暂无匹配的小程序应用", "No Matching Mini App Listings")
                            },
                            tr_str(
                                &lang,
                                "点击「+ 发布小程序」通过 Fabushi 助手提交：支持私密发布（仅自己可见，免审核），或公开发布经域名验证与官方订阅模型 AI 审核通过后自动上架。",
                                "Click '+ Submit MiniApp' via Fabushi Assistant to publish privately (only visible to you, no review) or submit publicly for domain verification and instant Official Subscription AI Reviewer auto-publishing.",
                            ),
                            cta,
                            pal,
                        ))
                    },
                )
        });

    if embedded {
        return div()
            .id("apple-appstore-embedded-root")
            .w_full()
            .child(content_col)
            .into_any_element();
    }

    let hover_crumb = ob.bg_control();
    let text_pri = ob.text_primary();
    let header = if let Some(ref detail) = selected_detail {
        let parent_btn = div()
            .id("appstore-header-parent-crumb")
            .cursor_pointer()
            .px(px(6.0))
            .py(px(3.0))
            .rounded(px(6.0))
            .text_size(px(13.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(ob.text_muted())
            .hover(move |s| s.bg(hover_crumb).text_color(text_pri))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.selected_creation_id = None;
                    this.selected_catalog_item = None;
                    this.selected_detail_creation = None;
                    cx.notify();
                }),
            )
            .child("App Store");
        openbot_page_header(detail.title.clone(), Some(parent_btn), None, pal)
    } else {
        let trailing_actions = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                openbot_primary_cta_btn(
                    "appstore-header-submit-miniapp-btn",
                    tr_str(&lang, "+ 发布小程序", "+ Submit MiniApp"),
                    pal,
                )
                .px(px(11.0))
                .py(px(4.5))
                .text_size(px(11.5))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_this, _, _, cx| {
                        cx.emit(ContentHubEvent::OpenMiniAppPublishStudio {
                            initial_tab: MiniAppStudioTab::Website,
                        });
                    }),
                ),
            )
            .child(
                openbot_secondary_btn(
                    "appstore-header-my-submissions-btn",
                    tr_str(&lang, "我的发布", "My Submissions"),
                    pal,
                )
                .px(px(10.0))
                .py(px(4.5))
                .text_size(px(11.5))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_this, _, _, cx| {
                        cx.emit(ContentHubEvent::OpenMiniAppPublishStudio {
                            initial_tab: MiniAppStudioTab::MySubmissions,
                        });
                    }),
                ),
            )
            .child(
                openbot_secondary_btn(
                    "appstore-refresh-btn",
                    tr_str(&lang, "刷新", "Refresh"),
                    pal,
                )
                .px(px(10.0))
                .py(px(4.5))
                .text_size(px(11.5))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_this, _, _, cx| {
                        cx.emit(ContentHubEvent::RefreshCatalog(ContentHubSection::AppStore));
                    }),
                ),
            )
            .into_any_element();
        openbot_page_header("App Store", None, Some(trailing_actions), pal)
    };

    let left_nav = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(
            render_editable_field_box(
                "content-hub-catalog-search-input",
                &search_field,
                tr_str(&lang, "搜索应用、小程序与作品…", "Search App Store…"),
                search_focused,
                false,
                pal,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.focus_input(ContentHubInputTarget::CatalogSearch, cx);
                }),
            ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .px(px(10.0))
                        .pb(px(4.0))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_muted())
                        .child(tr_str(&lang, "商店", "Storefront")),
                )
                .children(APPSTORE_SUB_TABS.iter().map(|&(slug, zh, en)| {
                    let installed_online_count = ws
                        .installed_miniapps
                        .iter()
                        .filter(|m| {
                            !crate::components::bots::fapp_host::is_fabushi_app_uri(&m.web_url)
                                && !ws
                                    .installed_hosted_records
                                    .iter()
                                    .any(|rec| miniapp_entry_matches_hosted_record(m, rec))
                        })
                        .count();
                    let count = match slug {
                        "installed" => Some(total_installed_count + installed_online_count),
                        "today" => Some(
                            all_items.len()
                                + ws.installed_fapp_records.len()
                                + ws.installed_hosted_records.len()
                                + ws.available_fapp_catalog().len(),
                        ),
                        _ => None,
                    };
                    openbot_marketplace_nav_item(
                        SharedString::from(format!("appstore-tab-{slug}")),
                        tr_str(&lang, zh, en),
                        active_tab == slug,
                        count,
                        pal,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.active_sub_tab = slug.to_string();
                            this.selected_creation_id = None;
                            this.selected_catalog_item = None;
                            this.selected_detail_creation = None;
                            cx.notify();
                        }),
                    )
                })),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .px(px(10.0))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_muted())
                        .child(tr_str(&lang, "应用类型", "Distribution")),
                )
                .child(div().px(px(4.0)).child(render_distribution_filter_pills(
                    "appstore-standalone",
                    ws.appstore_distribution_filter,
                    pal,
                    &lang,
                    cx,
                ))),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .px(px(10.0))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_muted())
                        .child(tr_str(&lang, "分类", "Categories")),
                )
                .child(div().px(px(4.0)).child(render_category_filter_pills(
                    "appstore-standalone",
                    selected_category.as_deref(),
                    pal,
                    &lang,
                    cx,
                ))),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .px(px(10.0))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_muted())
                        .child(tr_str(&lang, "排序", "Sort")),
                )
                .child(div().flex().flex_wrap().gap(px(6.0)).px(px(4.0)).children(
                    sort_options.iter().map(|&(mode, id, zh, en)| {
                        filter_pill(id, tr_str(&lang, zh, en), sort_mode == mode, pal)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.sort_mode = mode;
                                    cx.emit(ContentHubEvent::RefreshCatalog(
                                        ContentHubSection::AppStore,
                                    ));
                                    cx.notify();
                                }),
                            )
                    }),
                )),
        );

    let body_scroll = div().id("apple-appstore-hub-scroll").child(
        div()
            .w_full()
            .max_w(px(OPENBOT_MARKETPLACE_CONTENT_MAX_WIDTH))
            .mx_auto()
            .px(px(24.0))
            .py(px(20.0))
            .grid()
            .grid_cols(1)
            .child(content_col),
    );

    div()
        .id("apple-appstore-hub-root")
        .size_full()
        .bg(ob.bg_canvas())
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(header)
        .child(openbot_marketplace_shell(left_nav, body_scroll, pal))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use fabushi_harness::apps::{
        FabushiAppManifestV1, HostedWebBridgeMode, HostedWebOwnershipMode, InstalledAppStatus,
    };

    #[std::prelude::v1::test]
    fn sanitize_bot_username_rejects_empty_and_dot_handles() {
        assert_eq!(sanitize_miniapp_bot_username(""), None);
        assert_eq!(sanitize_miniapp_bot_username("   "), None);
        assert_eq!(sanitize_miniapp_bot_username("."), None);
        assert_eq!(sanitize_miniapp_bot_username(".."), None);
        assert_eq!(sanitize_miniapp_bot_username("@."), None);
        assert_eq!(sanitize_miniapp_bot_username(" @.. "), None);
        assert_eq!(sanitize_miniapp_bot_username("bad/handle"), None);
        assert_eq!(
            sanitize_miniapp_bot_username("@fabushi_bot"),
            Some("fabushi_bot")
        );
        assert_eq!(
            sanitize_miniapp_bot_username("  fabushi_bot  "),
            Some("fabushi_bot")
        );
    }

    #[std::prelude::v1::test]
    fn format_miniapp_subtitle_never_renders_broken_at_dot() {
        assert_eq!(
            format_miniapp_subtitle(
                "",
                "https://sarvakosa.com/",
                "梵文陀罗尼资料库"
            ),
            "sarvakosa.com · 梵文陀罗尼资料库"
        );
        assert_eq!(
            format_miniapp_subtitle(
                ".",
                "https://sarvakosa.com/dict",
                "梵文陀罗尼资料库"
            ),
            "sarvakosa.com · 梵文陀罗尼资料库"
        );
        assert_eq!(
            format_miniapp_subtitle("@fabushi_bot", "https://connect.ombhrum.com", "全球法布施"),
            "@fabushi_bot · 全球法布施"
        );
        assert_eq!(
            format_miniapp_subtitle("", "", "纯描述"),
            "纯描述"
        );
    }

    #[std::prelude::v1::test]
    fn appstore_sub_tabs_use_my_apps_instead_of_installed() {
        let saved_tab = APPSTORE_SUB_TABS
            .iter()
            .find(|&&(slug, _, _)| slug == "installed")
            .expect("saved tab present");
        assert_eq!(saved_tab.1, "常用");
        assert_eq!(saved_tab.2, "My Apps");
        assert_eq!(normalize_appstore_sub_tab("saved"), "installed");
        assert_eq!(normalize_appstore_sub_tab("my_apps"), "installed");
        assert_eq!(normalize_appstore_sub_tab("installed"), "installed");
    }

    #[std::prelude::v1::test]
    fn deduplicated_online_miniapp_count_eliminates_hosted_duplicates() {
        let mut ws = ContentHubWorkspace::new(TdesktopThemePalette::default(), "zh-CN");
        let hosted = HostedInstalledAppRecord {
            app_id: "web.thirdparty.com.sarvakosa".to_string(),
            slug: "sarvakosa".to_string(),
            name: "梵音宝典".to_string(),
            version: "1.0.0".to_string(),
            launch_url: "https://sarvakosa.com/".to_string(),
            canonical_origin: "https://sarvakosa.com".to_string(),
            allowed_nav_origins: vec!["https://sarvakosa.com".to_string()],
            ownership_mode: HostedWebOwnershipMode::ThirdPartyDirectory,
            bridge_injection: HostedWebBridgeMode::None,
            attribution_text: "第三方网站 · sarvakosa.com".to_string(),
            manifest: FabushiAppManifestV1::default(),
            status: InstalledAppStatus::Active,
            installed_at_ms: 1,
            updated_at_ms: 1,
            pinned_nav_rail: false,
        };
        let projected_dup = AppStoreMiniAppEntry {
            bot_user_id: 1,
            bot_username: String::new(),
            short_name: "sarvakosa".to_string(),
            title: "梵音宝典".to_string(),
            description: "梵文陀罗尼资料库".to_string(),
            web_url: "https://sarvakosa.com/".to_string(),
            icon_url: None,
            deep_link: "fabushi://apps/sarvakosa".to_string(),
        };
        let bot_online = AppStoreMiniAppEntry {
            bot_user_id: 2,
            bot_username: "fabushi_bot".to_string(),
            short_name: "fabushi".to_string(),
            title: "全球法布施 / 禅房".to_string(),
            description: "全球法布施共修".to_string(),
            web_url: "https://connect.ombhrum.com/miniapps/fabushi".to_string(),
            icon_url: None,
            deep_link: "tg://miniapp/fabushi_bot/fabushi".to_string(),
        };
        let remote_hosted: AppCatalogItemDto = serde_json::from_value(serde_json::json!({
            "id": "web.thirdparty.com.sarvakosa",
            "slug": "sarvakosa",
            "name": "梵音宝典",
            "version": "1.0.0",
            "sha256": "",
            "downloadUrl": "",
            "distributionKind": "hostedUrl",
            "hostedWeb": {
                "launchUrl": "https://sarvakosa.com/",
                "canonicalOrigin": "https://sarvakosa.com"
            }
        }))
        .expect("deserialize AppCatalogItemDto");

        assert!(miniapp_entry_matches_hosted_record(&projected_dup, &hosted));
        assert!(!miniapp_entry_matches_hosted_record(&bot_online, &hosted));

        ws.installed_hosted_records.push(hosted);
        ws.remote_fapp_catalog.push(remote_hosted);
        ws.installed_miniapps.push(projected_dup);
        ws.installed_miniapps.push(bot_online);

        assert_eq!(deduplicated_online_miniapp_count(&ws), 2);
    }
}

