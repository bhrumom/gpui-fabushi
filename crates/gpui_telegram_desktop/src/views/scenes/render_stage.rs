//! Full-screen Douyin-style polymorphic content stage, collapsed bottom-left caption bar
//! (strictly outside macOS `WKWebView` bounds), click-to-expand caption sheet, and honest
//! loading / error / empty states for `ScenesWorkspace`.

use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::fabushi_scenes_contracts::CodeScenePlaybackMode;

use crate::i18n::tr_str;
use crate::theme::IconName;
use crate::views::stage::rich_meta::resolve_image_source;

use super::render_overlays::{format_scene_count, render_immersive_author_avatar};
use super::state::{ImmersiveFeedItem, ImmersiveItemPayload};
use super::workspace::ScenesWorkspace;

/// Resolves a local file path, `data:image/...` URI, authenticated `/api/v1/media/<fid>`
/// cached file, or HTTP(S)/`file://` URL into a GPUI [`ImageSource`].
pub(super) fn resolve_stage_image_source(raw: &str) -> Option<ImageSource> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.to_ascii_lowercase().starts_with("data:image/") {
        return crate::components::bloub_avatar::clusters_and_editor::cached_custom_url_render_image(
            trimmed,
        )
        .map(ImageSource::Render);
    }
    if let Some(fid) = crate::views::community::moments_sync::extract_moment_media_file_id(trimmed)
    {
        if let Some(cached) = crate::views::stage::rich_meta::lookup_local_media_path(&fid) {
            return resolve_image_source("", cached.to_str());
        }
        return None;
    }
    if std::path::Path::new(trimmed).is_file() {
        if let Some(src) = resolve_image_source("", Some(trimmed)) {
            return Some(src);
        }
    }
    resolve_image_source(trimmed, None)
}

/// Renders the honest empty stage when zero real items match the active filter.
pub(super) fn render_empty_stage(
    ws: &ScenesWorkspace,
    cx: &mut Context<ScenesWorkspace>,
) -> AnyElement {
    let lang = &ws.language_id;
    let loading = ws.state.feed_loading;

    div()
        .id("scenes-empty-stage")
        .size_full()
        .bg(rgb(0x05060B))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(14.0))
        .p(px(32.0))
        .child(
            div()
                .w(px(64.0))
                .h(px(64.0))
                .rounded_full()
                .bg(rgba(0xFFFFFF0D))
                .border_1()
                .border_color(rgba(0xFFFFFF1C))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    svg()
                        .path(IconName::HubScenes.path())
                        .size(px(28.0))
                        .text_color(rgb(0xFE2C55)),
                ),
        )
        .child(
            div()
                .text_size(px(17.0))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(0xF8FAFC))
                .child(if loading {
                    tr_str(lang, "正在加载互动插件与 3D 世界...", "Loading interactive plugins & 3D worlds...")
                } else {
                    tr_str(lang, "暂无可体验的互动插件", "No interactive plugins ready yet")
                }),
        )
        .child(
            div()
                .max_w(px(380.0))
                .text_size(px(12.5))
                .line_height(px(19.0))
                .text_color(rgb(0x94A3B8))
                .child(if loading {
                    tr_str(
                        lang,
                        "正在从本地与插件市场同步 3D 世界、互动游戏与 UI 插件...",
                        "Syncing 3D worlds, interactive games, and UI plugins from local & Plugin Market...",
                    )
                } else {
                    tr_str(
                        lang,
                        "安装插件市场中的 3D 场景 / 游戏 / UI 插件，或点击「+ 发布」创作并立即在这里上下刷体验。",
                        "Install 3D scenes, games, or UI plugins from the Plugin Market, or click + Publish to create and browse them live here.",
                    )
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .pt(px(4.0))
                .child(
                    div()
                        .id("scenes-empty-publish-btn")
                        .px(px(16.0))
                        .h(px(34.0))
                        .rounded(px(999.0))
                        .bg(rgb(0xFE2C55))
                        .hover(|s| s.bg(rgb(0xE11D48)))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFFFFFF))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_publish_modal(cx);
                        }))
                        .child(tr_str(lang, "+ 发布互动插件 / 3D 世界", "+ Publish Interactive Plugin")),
                ),
        )
        .into_any_element()
}

/// Renders the non-WebView full-screen card for `Game`, `Book`, or `MomentPost` items.
pub(super) fn render_polymorphic_gpui_stage(
    ws: &ScenesWorkspace,
    item: &ImmersiveFeedItem,
    cx: &mut Context<ScenesWorkspace>,
) -> AnyElement {
    let lang = &ws.language_id;
    match &item.payload {
        ImmersiveItemPayload::Game {
            id,
            subtitle,
            cover_url,
            rating_text,
            install_count,
            is_installed,
            ..
        } => {
            let game_id = id.clone();
            let cover_src = cover_url
                .as_deref()
                .and_then(resolve_stage_image_source);
            let stats_line = match rating_text {
                Some(r) if !r.trim().is_empty() => format!(
                    "★ {r} · {} {}",
                    format_scene_count(*install_count as i64),
                    tr_str(lang, "次游玩", "plays")
                ),
                _ => format!(
                    "{} {}",
                    format_scene_count(*install_count as i64),
                    tr_str(lang, "次游玩", "plays")
                ),
            };
            div()
                .id("scenes-stage-game-card")
                .size_full()
                .relative()
                .bg(rgb(0x070913))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(18.0))
                .p(px(28.0))
                .child(
                    div()
                        .w(px(260.0))
                        .h(px(260.0))
                        .rounded(px(24.0))
                        .overflow_hidden()
                        .bg(rgba(0xFFFFFF0D))
                        .border_1()
                        .border_color(rgba(0xFFFFFF1E))
                        .flex()
                        .items_center()
                        .justify_center()
                        .map(|el| {
                            if let Some(src) = cover_src {
                                el.child(img(src).size_full().object_fit(ObjectFit::Cover))
                            } else {
                                el.child(
                                    svg()
                                        .path(IconName::HubGames.path())
                                        .size(px(64.0))
                                        .text_color(rgb(0x38BDF8)),
                                )
                            }
                        }),
                )
                .child(
                    div()
                        .max_w(px(460.0))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(22.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0xFFFFFF))
                                .child(item.title.clone()),
                        )
                        .when(!subtitle.trim().is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(px(13.5))
                                    .text_color(rgb(0xCBD5E1))
                                    .child(subtitle.clone()),
                            )
                        })
                        .child(
                            div()
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(999.0))
                                .bg(rgba(0xFFFFFF10))
                                .text_size(px(11.5))
                                .text_color(rgb(0x94A3B8))
                                .child(stats_line),
                        ),
                )
                .child(
                    div()
                        .id("scenes-game-launch-cta")
                        .px(px(24.0))
                        .h(px(42.0))
                        .rounded(px(999.0))
                        .bg(rgb(0xFE2C55))
                        .hover(|s| s.bg(rgb(0xE11D48)))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.emit_launch_game(game_id.clone(), cx);
                        }))
                        .child(
                            svg()
                                .path(IconName::Play.path())
                                .size(px(15.0))
                                .text_color(rgb(0xFFFFFF)),
                        )
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFFFFFF))
                                .child(if *is_installed {
                                    tr_str(lang, "立即游玩", "Play Now")
                                } else {
                                    tr_str(lang, "打开互动游戏", "Launch Game")
                                }),
                        ),
                )
                .into_any_element()
        }
        ImmersiveItemPayload::Book {
            creation_id,
            subtitle,
            excerpt,
            cover_url,
            chapter_count,
            read_progress_pct,
            ..
        } => {
            let cid = creation_id.clone();
            let cover_src = cover_url
                .as_deref()
                .and_then(resolve_stage_image_source);
            let excerpt_display = if !excerpt.trim().is_empty() {
                excerpt.clone()
            } else {
                item.description.clone()
            };
            let pct = (*read_progress_pct).min(100);
            div()
                .id("scenes-stage-book-card")
                .size_full()
                .bg(rgb(0x090B14))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(18.0))
                .p(px(28.0))
                .child(
                    div()
                        .max_w(px(560.0))
                        .w_full()
                        .p(px(22.0))
                        .rounded(px(20.0))
                        .bg(rgba(0xFFFFFF08))
                        .border_1()
                        .border_color(rgba(0xFFFFFF18))
                        .flex()
                        .flex_col()
                        .gap(px(16.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(16.0))
                                .child(
                                    div()
                                        .w(px(96.0))
                                        .h(px(134.0))
                                        .flex_shrink_0()
                                        .rounded(px(12.0))
                                        .overflow_hidden()
                                        .bg(rgba(0xFFFFFF0D))
                                        .border_1()
                                        .border_color(rgba(0xFFFFFF1C))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .map(|el| {
                                            if let Some(src) = cover_src {
                                                el.child(
                                                    img(src)
                                                        .size_full()
                                                        .object_fit(ObjectFit::Cover),
                                                )
                                            } else {
                                                el.child(
                                                    svg()
                                                        .path(IconName::HubBooks.path())
                                                        .size(px(34.0))
                                                        .text_color(rgb(0xFBBF24)),
                                                )
                                            }
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex()
                                        .flex_col()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .text_size(px(20.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(rgb(0xFFFFFF))
                                                .child(item.title.clone()),
                                        )
                                        .when(!subtitle.trim().is_empty(), |el| {
                                            el.child(
                                                div()
                                                    .text_size(px(13.0))
                                                    .text_color(rgb(0xCBD5E1))
                                                    .child(subtitle.clone()),
                                            )
                                        })
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(rgb(0x94A3B8))
                                                .child(format!(
                                                    "{} {} · {} {pct}%",
                                                    chapter_count,
                                                    tr_str(lang, "章", "chapters"),
                                                    tr_str(lang, "已读", "Read"),
                                                )),
                                        )
                                        .child(
                                            div()
                                                .w_full()
                                                .h(px(4.0))
                                                .rounded(px(999.0))
                                                .bg(rgba(0xFFFFFF16))
                                                .overflow_hidden()
                                                .child(
                                                    div()
                                                        .h_full()
                                                        .w(relative(f32::from(pct) / 100.0))
                                                        .bg(rgb(0xFBBF24)),
                                                ),
                                        ),
                                ),
                        )
                        .when(!excerpt_display.trim().is_empty(), |el| {
                            el.child(
                                div()
                                    .p(px(14.0))
                                    .rounded(px(12.0))
                                    .bg(rgba(0x00000044))
                                    .border_1()
                                    .border_color(rgba(0xFFFFFF10))
                                    .text_size(px(13.0))
                                    .line_height(px(21.0))
                                    .text_color(rgb(0xE2E8F0))
                                    .child(truncate_chars(&excerpt_display, 320)),
                            )
                        }),
                )
                .child(
                    div()
                        .id("scenes-book-read-cta")
                        .px(px(24.0))
                        .h(px(42.0))
                        .rounded(px(999.0))
                        .bg(rgb(0xFE2C55))
                        .hover(|s| s.bg(rgb(0xE11D48)))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.emit_open_book(cid.clone(), cx);
                        }))
                        .child(
                            svg()
                                .path(IconName::HubBooks.path())
                                .size(px(16.0))
                                .text_color(rgb(0xFFFFFF)),
                        )
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xFFFFFF))
                                .child(tr_str(lang, "开始阅读", "Start Reading")),
                        ),
                )
                .into_any_element()
        }
        ImmersiveItemPayload::MomentPost { media_urls, .. } => {
            let media_count = media_urls.len();
            let slide_idx = if media_count == 0 {
                0
            } else {
                ws.state.active_media_slide.min(media_count - 1)
            };
            let active_img = media_urls
                .get(slide_idx)
                .map(String::as_str)
                .and_then(resolve_stage_image_source);

            if let Some(src) = active_img {
                div()
                    .id("scenes-stage-moment-media")
                    .size_full()
                    .relative()
                    .bg(rgb(0x05060B))
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(px(16.0))
                    .child(img(src).size_full().object_fit(ObjectFit::Contain))
                    .when(media_count > 1, |el| {
                        el.child(
                            div()
                                .absolute()
                                .bottom(px(16.0))
                                .left_0()
                                .right_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .id("scenes-media-prev-btn")
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .rounded(px(999.0))
                                        .bg(rgba(0x000000AA))
                                        .border_1()
                                        .border_color(rgba(0xFFFFFF22))
                                        .cursor_pointer()
                                        .text_size(px(11.5))
                                        .text_color(rgb(0xFFFFFF))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.step_media_slide(-1, media_count, cx);
                                        }))
                                        .child("‹"),
                                )
                                .child(
                                    div()
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .rounded(px(999.0))
                                        .bg(rgba(0x000000AA))
                                        .text_size(px(11.5))
                                        .text_color(rgb(0xE2E8F0))
                                        .child(format!("{} / {}", slide_idx + 1, media_count)),
                                )
                                .child(
                                    div()
                                        .id("scenes-media-next-btn")
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .rounded(px(999.0))
                                        .bg(rgba(0x000000AA))
                                        .border_1()
                                        .border_color(rgba(0xFFFFFF22))
                                        .cursor_pointer()
                                        .text_size(px(11.5))
                                        .text_color(rgb(0xFFFFFF))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.step_media_slide(1, media_count, cx);
                                        }))
                                        .child("›"),
                                ),
                        )
                    })
                    .into_any_element()
            } else {
                div()
                    .id("scenes-stage-moment-text")
                    .size_full()
                    .bg(rgb(0x080A14))
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(px(36.0))
                    .child(
                        div()
                            .max_w(px(580.0))
                            .w_full()
                            .p(px(26.0))
                            .rounded(px(20.0))
                            .bg(rgba(0xFFFFFF08))
                            .border_1()
                            .border_color(rgba(0xFFFFFF18))
                            .flex()
                            .flex_col()
                            .gap(px(12.0))
                            .when(!item.title.trim().is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_size(px(22.0))
                                        .font_weight(FontWeight::BOLD)
                                        .line_height(px(30.0))
                                        .text_color(rgb(0xFFFFFF))
                                        .child(item.title.clone()),
                                )
                            })
                            .when(!item.description.trim().is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_size(px(15.0))
                                        .line_height(px(24.0))
                                        .text_color(rgb(0xE2E8F0))
                                        .child(truncate_chars(&item.description, 480)),
                                )
                            }),
                    )
                    .into_any_element()
            }
        }
        ImmersiveItemPayload::CodeScene(_) | ImmersiveItemPayload::UiPlugin { .. } => {
            div().size_full().into_any_element()
        }
    }
}

/// Renders an honest loading, download/unpack progress, or diagnostic error card inside the stage.
pub(super) fn render_code_scene_status_overlay(
    ws: &ScenesWorkspace,
    title: &str,
    loading_hint: Option<&str>,
    error_msg: Option<&str>,
    cx: &mut Context<ScenesWorkspace>,
) -> AnyElement {
    let lang = &ws.language_id;
    let is_error = error_msg.is_some();

    div()
        .id("scenes-stage-status-card")
        .size_full()
        .bg(rgb(0x05060C))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(12.0))
        .p(px(28.0))
        .child(
            div()
                .w(px(52.0))
                .h(px(52.0))
                .rounded_full()
                .bg(if is_error {
                    rgba(0xEF444424)
                } else {
                    rgba(0xFFFFFF10)
                })
                .border_1()
                .border_color(if is_error {
                    rgba(0xEF444466)
                } else {
                    rgba(0xFFFFFF22)
                })
                .flex()
                .items_center()
                .justify_center()
                .child(
                    svg()
                        .path(IconName::HubScenes.path())
                        .size(px(22.0))
                        .text_color(if is_error {
                            rgb(0xFCA5A5)
                        } else {
                            rgb(0x5EEAD4)
                        }),
                ),
        )
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(0xFFFFFF))
                .child(title.to_string()),
        )
        .child(
            div()
                .max_w(px(440.0))
                .text_size(px(12.5))
                .line_height(px(18.5))
                .text_color(if is_error {
                    rgb(0xFCA5A5)
                } else {
                    rgb(0x94A3B8)
                })
                .child(if let Some(err) = error_msg {
                    format!(
                        "{}: {err}",
                        tr_str(lang, "互动插件加载失败", "Interactive plugin failed to load")
                    )
                } else if let Some(hint) = loading_hint.filter(|s| !s.trim().is_empty()) {
                    hint.to_string()
                } else {
                    tr_str(
                        lang,
                        "正在启动实时渲染环境...",
                        "Starting live interactive runtime...",
                    )
                    .to_string()
                }),
        )
        .when(is_error, |el| {
            el.child(
                div()
                    .id("scenes-stage-retry-btn")
                    .px(px(18.0))
                    .h(px(34.0))
                    .rounded(px(999.0))
                    .bg(rgb(0xFE2C55))
                    .hover(|s| s.bg(rgb(0xE11D48)))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xFFFFFF))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.reload_active_stage(cx);
                    }))
                    .child(tr_str(lang, "重新加载", "Reload")),
            )
        })
        .into_any_element()
}

/// Renders the sleek bottom caption & Auto-Tour / Seamless Interactive Takeover control bar
/// positioned strictly outside the macOS `WKWebView` rect so it is never occluded.
pub(super) fn render_douyin_bottom_caption_bar(
    ws: &ScenesWorkspace,
    item: &ImmersiveFeedItem,
    cx: &mut Context<ScenesWorkspace>,
) -> AnyElement {
    use super::state::TourPlaybackState;

    let lang = &ws.language_id;
    let author_label = if !item.author.handle.trim().is_empty() {
        if item.author.handle.starts_with('@') {
            item.author.handle.clone()
        } else {
            format!("@{}", item.author.handle)
        }
    } else if !item.author.display_name.trim().is_empty() {
        format!("@{}", item.author.display_name)
    } else {
        "@Fabushi".to_string()
    };
    let actor_id = item.author.actor_id.clone();
    let bot_id = item.author.bot_id;
    let display_name = Some(item.author.display_name.clone()).filter(|s| !s.trim().is_empty());

    let code_scene = item.code_scene();
    let has_video = code_scene.is_some_and(|s| s.video_url.is_some());
    let is_video = ws.state.playback_mode == CodeScenePlaybackMode::Video && has_video;
    let is_explore =
        ws.state.interaction_mode == fabushi_harness::scenes::SceneInteractionMode::Explore;
    let is_hosted = item.is_hosted_url_plugin();
    let tour_supported = !is_hosted && (ws.state.tour_supported || item.supports_tour());
    let tour_state = ws.state.tour_state;
    let is_muted = ws.state.is_muted;

    let preview_line = if !item.description.trim().is_empty() {
        format!("{} · {}", item.title, item.description.replace('\n', " "))
    } else if let Some(hint) = item.controls_hint() {
        format!("{} · {hint}", item.title)
    } else {
        item.title.clone()
    };

    div()
        .id("scenes-douyin-bottom-caption")
        .h(px(72.0))
        .w_full()
        .flex_shrink_0()
        .px(px(18.0))
        .py(px(10.0))
        .bg(rgb(0x06070C))
        .border_t_1()
        .border_color(rgba(0xFFFFFF12))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(14.0))
        .child(
            // Left: @Author + BOT badge + kind pill / Title + 1-line description + Expand
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.0))
                        .child(
                            div()
                                .id("scenes-caption-author-btn")
                                .cursor_pointer()
                                .hover(|s| s.underline())
                                .text_size(px(13.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0xFFFFFF))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.emit_open_bot_chat(
                                        actor_id.clone(),
                                        bot_id,
                                        display_name.clone(),
                                        cx,
                                    );
                                }))
                                .child(author_label),
                        )
                        .when(item.author.is_bot, |el| {
                            el.child(
                                div()
                                    .px(px(5.0))
                                    .py(px(1.5))
                                    .rounded(px(4.0))
                                    .bg(rgba(0x38BDF824))
                                    .border_1()
                                    .border_color(rgba(0x38BDF866))
                                    .text_size(px(9.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0x7DD3FC))
                                    .child("BOT"),
                            )
                        })
                        .child(
                            div()
                                .px(px(7.0))
                                .py(px(1.5))
                                .rounded(px(999.0))
                                .bg(rgba(0xFFFFFF12))
                                .text_size(px(10.5))
                                .text_color(rgb(0xCBD5E1))
                                .child(item.kind_badge(lang)),
                        ),
                )
                .child(
                    div()
                        .id("scenes-caption-expand-trigger")
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_caption_expanded(cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(px(12.5))
                                .text_color(rgb(0xCBD5E1))
                                .truncate()
                                .child(preview_line),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0x94A3B8))
                                .child(tr_str(lang, "展开 ▾", "More ▾")),
                        ),
                ),
        )
        .child(
            // Right: Auto-Tour / Seamless Interactive Takeover & Runtime controls
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(6.0))
                .when(has_video, |row| {
                    row.child(
                        div()
                            .id("scenes-caption-video-toggle")
                            .px(px(10.0))
                            .h(px(28.0))
                            .rounded(px(999.0))
                            .bg(rgba(0xFFFFFF12))
                            .hover(|s| s.bg(rgba(0xFFFFFF20)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(11.0))
                            .text_color(rgb(0xE2E8F0))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_playback_mode(cx);
                            }))
                            .child(if is_video {
                                tr_str(lang, "切代码", "Live Code")
                            } else {
                                tr_str(lang, "切视频", "Video")
                            }),
                    )
                })
                .when(tour_supported && !is_explore && tour_state != TourPlaybackState::Paused, |row| {
                    row.child(
                        div()
                            .px(px(10.0))
                            .h(px(28.0))
                            .rounded(px(999.0))
                            .bg(rgba(0x10B98122))
                            .border_1()
                            .border_color(rgba(0x10B98166))
                            .flex()
                            .items_center()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0x6EE7B7))
                            .child(tr_str(
                                lang,
                                "自动游览中 · 拖动即可交互",
                                "Auto Tour · Drag to Interact",
                            )),
                    )
                    .child(
                        div()
                            .id("scenes-tour-pause-interact-btn")
                            .px(px(10.0))
                            .h(px(28.0))
                            .rounded(px(999.0))
                            .bg(rgba(0xFFFFFF14))
                            .hover(|s| s.bg(rgba(0xFFFFFF24)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xF8FAFC))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pause_tour_and_interact(cx);
                            }))
                            .child(tr_str(lang, "暂停并交互", "Pause & Interact")),
                    )
                    .child(
                        div()
                            .id("scenes-tour-restart-btn")
                            .px(px(9.0))
                            .h(px(28.0))
                            .rounded(px(999.0))
                            .bg(rgba(0xFFFFFF10))
                            .hover(|s| s.bg(rgba(0xFFFFFF20)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(11.0))
                            .text_color(rgb(0xCBD5E1))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.restart_tour(cx);
                            }))
                            .child(tr_str(lang, "重播", "Replay")),
                    )
                })
                .when(tour_supported && (is_explore || tour_state == TourPlaybackState::Interactive), |row| {
                    row.child(
                        div()
                            .px(px(10.0))
                            .h(px(28.0))
                            .rounded(px(999.0))
                            .bg(rgba(0xA855F72E))
                            .border_1()
                            .border_color(rgba(0xA855F780))
                            .flex()
                            .items_center()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xE9D5FF))
                            .child(tr_str(lang, "自由交互中", "Interactive")),
                    )
                    .child(
                        div()
                            .id("scenes-tour-resume-btn")
                            .px(px(11.0))
                            .h(px(28.0))
                            .rounded(px(999.0))
                            .bg(rgba(0x10B9812A))
                            .border_1()
                            .border_color(rgba(0x10B98177))
                            .hover(|s| s.bg(rgba(0x10B98140)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0x6EE7B7))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.resume_tour(cx);
                            }))
                            .child(tr_str(lang, "▶ 恢复游览", "▶ Resume Tour")),
                    )
                })
                .when(tour_supported && !is_explore && tour_state == TourPlaybackState::Paused, |row| {
                    row.child(
                        div()
                            .id("scenes-tour-continue-btn")
                            .px(px(11.0))
                            .h(px(28.0))
                            .rounded(px(999.0))
                            .bg(rgba(0x10B9812A))
                            .border_1()
                            .border_color(rgba(0x10B98177))
                            .hover(|s| s.bg(rgba(0x10B98140)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0x6EE7B7))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.resume_tour(cx);
                            }))
                            .child(tr_str(lang, "▶ 恢复游览", "▶ Resume Tour")),
                    )
                    .child(
                        div()
                            .id("scenes-tour-enter-explore-btn")
                            .px(px(10.0))
                            .h(px(28.0))
                            .rounded(px(999.0))
                            .bg(rgba(0xFFFFFF12))
                            .hover(|s| s.bg(rgba(0xFFFFFF22)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(11.0))
                            .text_color(rgb(0xF8FAFC))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pause_tour_and_interact(cx);
                            }))
                            .child(tr_str(lang, "自由交互", "Interact")),
                    )
                })
                .when(!tour_supported, |row| {
                    row.child(
                        div()
                            .px(px(10.0))
                            .h(px(28.0))
                            .rounded(px(999.0))
                            .bg(rgba(0x38BDF822))
                            .border_1()
                            .border_color(rgba(0x38BDF866))
                            .flex()
                            .items_center()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xBAE6FD))
                            .child(tr_str(
                                lang,
                                "实时交互中 · 右侧 ↑/↓ 切屏",
                                "Live Interactive · ↑/↓ to Swipe",
                            )),
                    )
                })
                .when(!is_hosted, |row| {
                    row.child(
                        div()
                            .id("scenes-caption-mute-btn")
                            .px(px(8.0))
                            .h(px(28.0))
                            .rounded(px(999.0))
                            .bg(rgba(0xFFFFFF10))
                            .hover(|s| s.bg(rgba(0xFFFFFF20)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .text_size(px(11.5))
                            .text_color(rgb(0xCBD5E1))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_mute(cx);
                            }))
                            .child(if is_muted { "🔇" } else { "🔊" }),
                    )
                })
                .child(
                    div()
                        .id("scenes-caption-reload-btn")
                        .px(px(9.0))
                        .h(px(28.0))
                        .rounded(px(999.0))
                        .bg(rgba(0xFFFFFF10))
                        .hover(|s| s.bg(rgba(0xFFFFFF20)))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .text_size(px(11.5))
                        .text_color(rgb(0xCBD5E1))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.reload_active_stage(cx);
                        }))
                        .child("↻"),
                ),
        )
        .into_any_element()
}

/// Renders the expanded Douyin description bottom sheet (uses BGRA8 freeze-frame occlusion on macOS).
pub(super) fn render_expanded_caption_sheet(
    ws: &ScenesWorkspace,
    item: &ImmersiveFeedItem,
    cx: &mut Context<ScenesWorkspace>,
) -> AnyElement {
    let lang = &ws.language_id;
    let actor_id = item.author.actor_id.clone();
    let bot_id = item.author.bot_id;
    let display_name = Some(item.author.display_name.clone()).filter(|s| !s.trim().is_empty());
    let code_scene = item.code_scene();
    let controls_hint = code_scene
        .map(|s| s.controls_hint.clone())
        .filter(|s| !s.trim().is_empty());
    let repo_url = code_scene.and_then(|s| s.source_repo_url.clone());

    div()
        .id("scenes-expanded-caption-backdrop")
        .absolute()
        .inset_0()
        .bg(rgba(0x00000088))
        .flex()
        .flex_col()
        .justify_end()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.close_caption_expanded(cx);
            }),
        )
        .child(
            div()
                .id("scenes-expanded-caption-sheet")
                .w_full()
                .max_h(px(420.0))
                .rounded_t(px(20.0))
                .bg(rgb(0x10121D))
                .border_t_1()
                .border_color(rgba(0xFFFFFF22))
                .p(px(20.0))
                .flex()
                .flex_col()
                .gap(px(12.0))
                .overflow_y_scroll()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .id("scenes-sheet-author-row")
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap(px(10.0))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.emit_open_bot_chat(
                                        actor_id.clone(),
                                        bot_id,
                                        display_name.clone(),
                                        cx,
                                    );
                                }))
                                .child(render_immersive_author_avatar(&item.author, 36.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(6.0))
                                                .child(
                                                    div()
                                                        .text_size(px(14.0))
                                                        .font_weight(FontWeight::BOLD)
                                                        .text_color(rgb(0xFFFFFF))
                                                        .child(item.author.display_name.clone()),
                                                )
                                                .when(item.author.is_bot, |el| {
                                                    el.child(
                                                        div()
                                                            .px(px(5.0))
                                                            .py(px(1.5))
                                                            .rounded(px(4.0))
                                                            .bg(rgba(0x38BDF824))
                                                            .text_size(px(9.5))
                                                            .font_weight(FontWeight::BOLD)
                                                            .text_color(rgb(0x7DD3FC))
                                                            .child("BOT"),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(rgb(0x94A3B8))
                                                .child(item.author.handle.clone()),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .id("scenes-sheet-collapse-btn")
                                .px(px(12.0))
                                .h(px(28.0))
                                .rounded(px(999.0))
                                .bg(rgba(0xFFFFFF12))
                                .hover(|s| s.bg(rgba(0xFFFFFF20)))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xE2E8F0))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_caption_expanded(cx);
                                }))
                                .child(tr_str(lang, "收起 ▴", "Collapse ▴")),
                        ),
                )
                .child(
                    div()
                        .text_size(px(17.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(0xFFFFFF))
                        .child(item.title.clone()),
                )
                .when(!item.description.trim().is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(px(13.0))
                            .line_height(px(20.0))
                            .text_color(rgb(0xCBD5E1))
                            .child(item.description.clone()),
                    )
                })
                .when(!item.tags.is_empty(), |el| {
                    el.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(6.0))
                            .children(item.tags.iter().take(10).map(|t| {
                                div()
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(999.0))
                                    .bg(rgba(0xFFFFFF10))
                                    .text_size(px(11.0))
                                    .text_color(rgb(0x94A3B8))
                                    .child(format!("#{}", t.trim_start_matches('#')))
                            })),
                    )
                })
                .when_some(controls_hint, |el, hint| {
                    el.child(
                        div()
                            .p(px(10.0))
                            .rounded(px(10.0))
                            .bg(rgba(0x25F4EE12))
                            .border_1()
                            .border_color(rgba(0x25F4EE30))
                            .text_size(px(11.5))
                            .text_color(rgb(0xCCFBF1))
                            .child(hint),
                    )
                })
                .when_some(repo_url, |el, url| {
                    el.child(
                        div()
                            .id("scenes-sheet-open-repo-btn")
                            .px(px(12.0))
                            .py(px(7.0))
                            .rounded(px(10.0))
                            .bg(rgba(0xFFFFFF0D))
                            .hover(|s| s.bg(rgba(0xFFFFFF1A)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_external_url(url.clone(), cx);
                            }))
                            .child(
                                svg()
                                    .path(IconName::BrandGitHub.path())
                                    .size(px(14.0))
                                    .text_color(rgb(0xE2E8F0)),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(rgb(0xE2E8F0))
                                    .child(tr_str(lang, "查看源码仓库", "Open Source Repo")),
                            ),
                    )
                }),
        )
        .into_any_element()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars).collect();
        format!("{head}…")
    }
}
