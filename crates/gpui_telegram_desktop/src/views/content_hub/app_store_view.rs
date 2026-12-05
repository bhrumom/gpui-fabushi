//! Apple App Store macOS unified storefront (`AppStoreHubView`): Today / Discover editorial
//! hero cards, Create / Work / Play / Develop / Categories / Installed tabs, 3-row shelves
//! aggregating published `App` creations, `mini_apps`, and cross-vertical Books/Music/Games.

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::creations::{
    AppStoreListingPayload, AppStoreMiniAppEntry, CatalogSortMode, CreationKind, CreationPayload,
    CreationReviewStatus, PublicCatalogItemDto, UpsertCreationStateRequest, UserCreationDto,
};

use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette};
use crate::views::content_hub::apple_primitives::{
    apple_grouped_card, apple_shelf_header, cover_artwork_box, creation_kind_accent,
    creation_kind_label, empty_state_card_shell, filter_pill, openbot_marketplace_nav_item,
    openbot_marketplace_shell, openbot_page_header, openbot_primary_cta_btn, openbot_secondary_btn,
    parse_hex_color, rating_pill, render_editable_field_box, review_status_badge,
    OPENBOT_MARKETPLACE_CONTENT_MAX_WIDTH,
};
use crate::views::content_hub::{
    render_community_reviews_panel, ContentHubEvent, ContentHubInputTarget, ContentHubSection,
    ContentHubWorkspace,
};

pub const APPSTORE_ACCENT: u32 = 0x3A3A3E;

/// Canonical macOS App Store sub-navigation tabs.
pub const APPSTORE_SUB_TABS: &[(&str, &str, &str)] = &[
    ("today", "探索", "Discover"),
    ("create", "创作", "Create"),
    ("work", "工作", "Work"),
    ("play", "娱乐", "Play"),
    ("develop", "开发", "Develop"),
    ("categories", "类别", "Categories"),
    ("installed", "已安装", "Installed"),
];

pub fn normalize_appstore_sub_tab(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "today" | "discover" | "featured" => "today",
        "create" | "creativity" => "create",
        "work" | "productivity" => "work",
        "play" | "entertainment" => "play",
        "develop" | "developer" => "develop",
        "categories" | "browse" => "categories",
        "installed" | "updates" | "library" => "installed",
        _ => "today",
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
            matches!(item.kind, CreationKind::Book | CreationKind::Music)
                || hay.contains("creat")
                || hay.contains("design")
                || hay.contains("art")
                || hay.contains("studio")
                || hay.contains("创作")
        }
        "work" => {
            item.kind == CreationKind::App
                || hay.contains("work")
                || hay.contains("prod")
                || hay.contains("util")
                || hay.contains("office")
                || hay.contains("工具")
        }
        "play" => {
            matches!(item.kind, CreationKind::Game | CreationKind::Music)
                || hay.contains("game")
                || hay.contains("play")
                || hay.contains("arcade")
                || hay.contains("music")
        }
        "develop" => {
            item.kind == CreationKind::App
                || hay.contains("dev")
                || hay.contains("code")
                || hay.contains("bot")
                || hay.contains("api")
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
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(ob.text_muted())
                                .child(format!(
                                    "{}: {}",
                                    tr_str(&lang, "年龄分级", "Age"),
                                    detail.age_rating
                                )),
                        )
                        .when_some(app_payload.as_ref(), |el, ap| {
                            el.child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(ob.text_muted())
                                    .child(format!(
                                        "{}: {} · {} · {}",
                                        tr_str(&lang, "版本", "Version"),
                                        ap.version_string,
                                        ap.category,
                                        if ap.size_label.trim().is_empty() {
                                            "Cloud App"
                                        } else {
                                            ap.size_label.as_str()
                                        }
                                    )),
                            )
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
                        inner.child(
                            div()
                                .pt(px(8.0))
                                .flex()
                                .flex_wrap()
                                .gap(px(10.0))
                                .children(ap.screenshots.iter().map(|ss| {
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
                                })),
                        )
                    })
                    .when(!ap.permissions.is_empty(), |inner| {
                        inner.child(
                            div()
                                .pt(px(6.0))
                                .flex()
                                .flex_wrap()
                                .gap(px(6.0))
                                .children(ap.permissions.iter().map(|perm| {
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
                                })),
                        )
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

pub fn render_app_store_hub_view(
    ws: &mut ContentHubWorkspace,
    cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    render_app_store_embedded_body(ws, cx)
}

pub fn render_app_store_embedded_body(
    ws: &mut ContentHubWorkspace,
    _cx: &mut Context<ContentHubWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    div()
        .id("fabushi-miniapps-store")
        .flex_1()
        .p(px(16.0))
        .child(
            div()
                .text_size(px(15.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(pal.text_primary))
                .child(tr_str(&ws.language_id, "Fabushi 小程序应用商店", "Fabushi MiniApps Store")),
        )
        .into_any_element()
}
