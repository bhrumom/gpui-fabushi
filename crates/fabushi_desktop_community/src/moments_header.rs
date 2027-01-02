//! X/Twitter-style Sticky Top Bar, 3:1 Cover Banner, Left-Aligned Circular Overlapping Avatar,
//! Right-Aligned Pill Action Bar, Identity Block (`Name + BOT + @handle + Bio + Stats`),
//! X Underline Tabs, Identity Switcher (`切换身份 ▾`), Cover/Bio Picker, and Circular Actor Avatar.

use fabushi_harness::feed::{FeedAuthorKind, MomentRankMode};
use fabushi_ui_specs::contracts::avatar::AvatarMood;
use gpui::prelude::FluentBuilder;
use gpui::*;

use fabushi_desktop_ui::components::avatar::{parse_fabushi_hex_color, render_canonical_bot_avatar};
use fabushi_desktop_ui::components::bloub_avatar::clusters_and_editor::cached_custom_url_render_image;
use fabushi_desktop_ui::components::ui::{
    notify_caret_activity, render_unified_multiline_input, render_unified_single_line_input,
};
use fabushi_desktop_ui::i18n::tr_str;
use fabushi_desktop_ui::theme::{IconName, TdesktopThemePalette, tg_icon_rgba};
use fabushi_desktop_ui::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};
use fabushi_desktop_ui::rich_meta::resolve_image_source;

use super::editorial_feed_controls::{EditorialFeedDisplayMode, editorial_ime_anchor};
use super::moments_state::{
    MOMENT_COVER_PRESETS, MomentCoverPreset, MomentsEntryContext, MomentsIdentityOption,
    MomentsSubView,
};
use super::shared_widgets::{format_compact_count, resolve_community_media_url};
use super::state::{ActiveCommunityInput, CommunityWorkspaceAction};
use super::workspace::CommunityWorkspace;

const HUMAN_AVATAR_PALETTE: [u32; 8] = [
    0x3B82F6, 0x10B981, 0x8B5CF6, 0xF59E0B, 0xEC4899, 0x06B6D4, 0x6366F1, 0xEF4444,
];

fn deterministic_color_for_key(key: &str) -> u32 {
    let mut hash: u32 = 2_166_136_261;
    for b in key.as_bytes() {
        hash ^= *b as u32;
        hash = hash.wrapping_mul(16_777_619);
    }
    HUMAN_AVATAR_PALETTE[(hash as usize) % HUMAN_AVATAR_PALETTE.len()]
}

fn compact_avatar_initials(display_name: &str) -> String {
    let trimmed = display_name.trim();
    if trimmed.is_empty() {
        return "?".to_string();
    }
    let first = trimmed.chars().next().unwrap_or('?');
    if !first.is_ascii() {
        return first.to_string();
    }
    let mut parts = trimmed.split_whitespace();
    match (parts.next(), parts.next()) {
        (Some(a), Some(b)) => {
            let ca = a.chars().next().unwrap_or('?').to_ascii_uppercase();
            let cb = b.chars().next().unwrap_or('?').to_ascii_uppercase();
            format!("{ca}{cb}")
        }
        _ => trimmed
            .chars()
            .take(2)
            .collect::<String>()
            .to_ascii_uppercase(),
    }
}

/// Resolves an avatar, photo, or cover image reference (`data:image/`, local file, `/api/v1/media/...`, or HTTP(S)).
pub(super) fn resolve_moment_image_source(
    media_base_url: &str,
    url: Option<&str>,
    local_path: Option<&str>,
) -> Option<ImageSource> {
    if let Some(lp) = local_path.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(src) = resolve_image_source("", Some(lp)) {
            return Some(src);
        }
    }
    let raw = url.map(str::trim).filter(|s| !s.is_empty())?;
    if raw.to_ascii_lowercase().starts_with("data:image/") {
        if let Some(img_handle) = cached_custom_url_render_image(raw) {
            return Some(ImageSource::Render(img_handle));
        }
        return None;
    }
    if let Some(fid) = super::moments_sync::extract_moment_media_file_id(raw) {
        if let Some(cached) = fabushi_desktop_ui::rich_meta::lookup_local_media_path(&fid) {
            if let Some(src) = resolve_image_source("", cached.to_str()) {
                return Some(src);
            }
        }
        // `/api/v1/media/...` requires AuthBearer; wait for authenticated prefetch to populate
        // `lookup_local_media_path(&fid)` instead of triggering doomed unauthenticated 401 fetches.
        return None;
    }
    if let Some(resolved) = resolve_community_media_url(media_base_url, None, Some(raw)) {
        if let Some(fid) = super::moments_sync::extract_moment_media_file_id(&resolved) {
            if let Some(cached) = fabushi_desktop_ui::rich_meta::lookup_local_media_path(&fid) {
                if let Some(src) = resolve_image_source("", cached.to_str()) {
                    return Some(src);
                }
            }
            return None;
        }
        if let Some(src) = resolve_image_source(&resolved, None) {
            return Some(src);
        }
    }
    resolve_image_source(raw, None)
}

/// Renders any Human, Bot, or SystemEditorial actor avatar as a crisp X/Twitter circle
/// with 1:1 ChatSidebar bot-avatar visual parity.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_moment_actor_avatar(
    actor_id: &str,
    actor_kind: FeedAuthorKind,
    display_name: &str,
    avatar_seed: &str,
    avatar_shape: Option<&str>,
    avatar_color: Option<&str>,
    avatar_url: Option<&str>,
    media_base_url: &str,
    size_px: f32,
    pal: &TdesktopThemePalette,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let dark_scheme = pal.mode.is_dark();

    if actor_kind == FeedAuthorKind::SystemEditorial {
        return div()
            .w(px(size_px))
            .h(px(size_px))
            .flex_shrink_0()
            .rounded_full()
            .bg(ob.accent_soft())
            .border_1()
            .border_color(ob.border_hairline())
            .flex()
            .items_center()
            .justify_center()
            .child(openbot_stage_icon(
                OpenBotStageIcon::Sparkles,
                (size_px * 0.48).clamp(12.0, 28.0),
                ob.accent_text(),
            ))
            .into_any_element();
    }

    if let Some(src) = resolve_moment_image_source(media_base_url, avatar_url, None) {
        return div()
            .w(px(size_px))
            .h(px(size_px))
            .flex_shrink_0()
            .rounded_full()
            .overflow_hidden()
            .bg(ob.bg_surface())
            .child(img(src).size_full().object_fit(ObjectFit::Cover))
            .into_any_element();
    }

    if actor_kind == FeedAuthorKind::Bot {
        let seed = if !avatar_seed.trim().is_empty() {
            avatar_seed
        } else if !actor_id.trim().is_empty() {
            actor_id
        } else {
            display_name
        };
        let bot_div = render_canonical_bot_avatar(
            seed,
            avatar_shape,
            avatar_color,
            size_px,
            AvatarMood::Idle,
            None,
            dark_scheme,
        );
        return div()
            .w(px(size_px))
            .h(px(size_px))
            .flex_shrink_0()
            .rounded_full()
            .overflow_hidden()
            .bg(ob.bg_surface())
            .flex()
            .items_center()
            .justify_center()
            .child(bot_div)
            .into_any_element();
    }

    let bg_hex = avatar_color
        .and_then(parse_fabushi_hex_color)
        .unwrap_or_else(|| {
            deterministic_color_for_key(if actor_id.is_empty() {
                display_name
            } else {
                actor_id
            })
        });
    let initials = compact_avatar_initials(display_name);
    let font_px = (size_px * 0.38).clamp(10.0, 24.0);
    div()
        .w(px(size_px))
        .h(px(size_px))
        .flex_shrink_0()
        .rounded_full()
        .bg(rgb(bg_hex))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(font_px))
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(0xFFFFFF))
        .child(initials)
        .into_any_element()
}

/// Paints an atmospheric cosmic nebula / scenic 3:1 cover banner backdrop with zero external assets.
fn render_preset_cover_canvas(preset: &'static MomentCoverPreset) -> AnyElement {
    let base = preset.base_hex;
    let mid = preset.mid_hex;
    let glow_a = preset.glow_a_hex;
    let glow_b = preset.glow_b_hex;
    let accent = preset.accent_hex;

    canvas(
        |_bounds, _window, _cx| {},
        move |bounds, _, window, _cx| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let w = f32::from(bounds.size.width).max(1.0);
            let h = f32::from(bounds.size.height).max(1.0);

            window.paint_quad(gpui::fill(bounds, rgb(base)));

            let bands = 10usize;
            for idx in 0..bands {
                let t0 = idx as f32 / bands as f32;
                let t1 = (idx + 1) as f32 / bands as f32;
                let band_bounds = Bounds::new(
                    point(px(ox), px(oy + h * t0)),
                    size(px(w), px(h * (t1 - t0) + 1.0)),
                );
                let alpha = (0.14 + 0.40 * (1.0 - (t0 - 0.50).abs() * 1.4).max(0.0)).min(0.62);
                window.paint_quad(gpui::fill(
                    band_bounds,
                    TdesktopThemePalette::rgba_with_alpha(mid, alpha),
                ));
            }

            let paint_glow =
                |window: &mut Window, cx: f32, cy: f32, rx: f32, ry: f32, hex: u32, max_a: f32| {
                    for step in 0..5 {
                        let frac = 1.0 - (step as f32 * 0.17);
                        let gw = rx * 2.0 * frac;
                        let gh = ry * 2.0 * frac;
                        let radius = (gw.min(gh) * 0.48).max(8.0);
                        let b = Bounds::new(
                            point(px(cx - gw * 0.5), px(cy - gh * 0.5)),
                            size(px(gw), px(gh)),
                        );
                        let a = max_a * (0.22 + 0.16 * step as f32);
                        window.paint_quad(
                            gpui::fill(b, TdesktopThemePalette::rgba_with_alpha(hex, a))
                                .corner_radii(px(radius)),
                        );
                    }
                };

            paint_glow(window, ox + w * 0.24, oy + h * 0.34, w * 0.30, h * 0.50, glow_a, 0.22);
            paint_glow(window, ox + w * 0.74, oy + h * 0.28, w * 0.26, h * 0.46, glow_b, 0.22);
            paint_glow(window, ox + w * 0.52, oy + h * 0.78, w * 0.38, h * 0.34, accent, 0.12);

            let stars: [(f32, f32, f32, f32); 18] = [
                (0.08, 0.20, 1.5, 0.55),
                (0.16, 0.48, 1.2, 0.35),
                (0.22, 0.24, 2.0, 0.72),
                (0.30, 0.64, 1.2, 0.30),
                (0.35, 0.16, 1.6, 0.50),
                (0.42, 0.38, 1.3, 0.42),
                (0.48, 0.24, 2.0, 0.75),
                (0.55, 0.56, 1.2, 0.34),
                (0.60, 0.18, 1.5, 0.58),
                (0.66, 0.42, 1.8, 0.52),
                (0.72, 0.22, 1.3, 0.42),
                (0.78, 0.54, 1.4, 0.38),
                (0.83, 0.16, 2.0, 0.70),
                (0.89, 0.36, 1.4, 0.46),
                (0.93, 0.22, 1.6, 0.58),
                (0.12, 0.74, 1.2, 0.26),
                (0.52, 0.80, 1.4, 0.30),
                (0.86, 0.68, 1.3, 0.28),
            ];
            for (sx, sy, sz, alpha) in stars {
                let sb = Bounds::new(
                    point(px(ox + w * sx), px(oy + h * sy)),
                    size(px(sz), px(sz)),
                );
                window.paint_quad(
                    gpui::fill(sb, TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, alpha))
                        .corner_radii(px(sz * 0.5)),
                );
            }
        },
    )
    .size_full()
    .into_any_element()
}

/// Renders the pinned X/Twitter-style sticky top navigation bar (`46px`, `border_b_1`).
pub(super) fn render_x_sticky_top_bar(
    ws: &CommunityWorkspace,
    mode: EditorialFeedDisplayMode,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.as_str();
    let is_zh = lang.starts_with("zh");
    let docked = mode == EditorialFeedDisplayMode::DockedSidebar;
    let moments = &ws.state.moments;
    let ed = &ws.state.editorial;

    let in_profile = matches!(moments.sub_view, MomentsSubView::ProfileAlbum { .. });
    let is_bot_context = matches!(moments.entry_context, MomentsEntryContext::Bot { .. });
    let is_global_mode = matches!(moments.entry_context, MomentsEntryContext::Global);
    let show_identity_switcher = is_global_mode && !moments.identities.is_empty();

    let header_actor = moments.header_actor(is_zh);
    let active_identity = moments.active_identity(is_zh);
    let (actor_posts_count, _, _) = moments.actor_stats(&header_actor.actor_id);

    let controls_open = ed.controls_open;
    let side_pad = if docked { 10.0 } else { 14.0 };

    // Left controls: Back arrow (in Profile subview) + `[| ]` dock toggle + Title / Subtitle
    let left_nav = div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .when(in_profile, |row| {
            row.child(
                div()
                    .id("moments-x-back-btn")
                    .cursor_pointer()
                    .w(px(30.0))
                    .h(px(30.0))
                    .flex_shrink_0()
                    .rounded_full()
                    .hover(|s| s.bg(ob.hover()))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.return_to_moments_feed(cx);
                        }),
                    )
                    .child(tg_icon_rgba(IconName::BackArrow, 15.0, ob.text_primary())),
            )
        })
        .when(!in_profile, |row| {
            row.child(
                div()
                    .id(if docked {
                        "moments-undock-btn"
                    } else {
                        "moments-dock-btn"
                    })
                    .cursor_pointer()
                    .w(px(30.0))
                    .h(px(30.0))
                    .flex_shrink_0()
                    .rounded_full()
                    .hover(|s| s.bg(ob.hover()))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_dock_feed_to_messages(cx);
                        }),
                    )
                    .child(openbot_stage_icon(
                        OpenBotStageIcon::PanelLeft,
                        15.5,
                        ob.text_muted(),
                    )),
            )
        })
        .child(if in_profile || is_bot_context {
            let subtitle = if is_zh {
                format!("{actor_posts_count} 条动态")
            } else if actor_posts_count == 1 {
                "1 post".to_string()
            } else {
                format!("{actor_posts_count} posts")
            };
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .min_w(px(0.0))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(14.5))
                                .line_height(px(18.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(ob.text_primary())
                                .child(header_actor.display_name.clone()),
                        )
                        .when(header_actor.is_bot(), |r| {
                            r.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(4.5))
                                    .py(px(0.5))
                                    .rounded(px(4.0))
                                    .bg(ob.accent_soft())
                                    .text_size(px(9.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.accent_text())
                                    .child("BOT"),
                            )
                        }),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(11.0))
                        .line_height(px(14.0))
                        .text_color(ob.text_muted())
                        .child(subtitle),
                )
                .into_any_element()
        } else {
            let self_aid = active_identity.actor_id.clone();
            let mini_avatar = render_moment_actor_avatar(
                &active_identity.actor_id,
                active_identity.actor_kind,
                &active_identity.display_name,
                &active_identity.avatar_seed,
                active_identity.avatar_shape.as_deref(),
                active_identity.avatar_color.as_deref(),
                active_identity.avatar_url.as_deref(),
                &ws.media_base_url,
                22.0,
                &pal,
            );
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(16.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(ob.text_primary())
                        .child(tr_str(lang, "动态", "Feed")),
                )
                .child(
                    div()
                        .id("moments-topbar-self-profile-btn")
                        .cursor_pointer()
                        .min_w(px(0.0))
                        .px(px(7.0))
                        .py(px(3.0))
                        .rounded_full()
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.open_moment_profile_album(self_aid.clone(), cx);
                            }),
                        )
                        .child(mini_avatar)
                        .child(
                            div()
                                .max_w(px(if docked { 96.0 } else { 150.0 }))
                                .truncate()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_secondary())
                                .child(active_identity.display_name.clone()),
                        ),
                )
                .into_any_element()
        });

    let rank_mode = moments.rank_mode;
    let reco_profile_open = moments.reco_profile_open;
    let show_rank_toggle = !in_profile;

    // Right controls: Immersive Douyin Browse pill, For You / Latest segmented toggle, Profile pill, `切换身份 ▾`, Refresh, Sliders
    let right_controls = div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(4.0))
        .child(
            div()
                .id(if docked {
                    "moments-immersive-browse-btn-docked"
                } else {
                    "moments-immersive-browse-btn-standalone"
                })
                .cursor_pointer()
                .h(px(26.0))
                .px(px(9.0))
                .rounded_full()
                .bg(ob.accent_soft())
                .border_1()
                .border_color(ob.accent())
                .hover(|s| s.bg(ob.bg_control_hover()))
                .flex()
                .items_center()
                .gap(px(4.5))
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ob.accent_text())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.emit_action(
                            CommunityWorkspaceAction::OpenImmersiveBrowse {
                                filter: fabushi_desktop_ui::shared_helpers::ImmersiveFeedFilter::All,
                                focus_item_id: None,
                            },
                            cx,
                        );
                    }),
                )
                .child(tg_icon_rgba(IconName::HubScenes, 12.0, ob.accent_text()))
                .child(if docked {
                    tr_str(lang, "刷一刷", "Swipe")
                } else {
                    tr_str(lang, "视界 · 刷一刷", "Swipe Feed")
                }),
        )
        .when(show_rank_toggle, |row| {
            let is_reco = rank_mode == MomentRankMode::Recommended;
            row.child(
                div()
                    .id(if docked {
                        "moments-rank-toggle-docked"
                    } else {
                        "moments-rank-toggle-standalone"
                    })
                    .h(px(26.0))
                    .p(px(2.0))
                    .rounded_full()
                    .bg(ob.bg_surface())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .items_center()
                    .gap(px(1.0))
                    .child(
                        div()
                            .id(if docked {
                                "moments-rank-reco-docked"
                            } else {
                                "moments-rank-reco-standalone"
                            })
                            .cursor_pointer()
                            .h(px(20.0))
                            .px(px(8.0))
                            .rounded_full()
                            .bg(if is_reco {
                                ob.accent_soft()
                            } else {
                                Rgba::default()
                            })
                            .flex()
                            .items_center()
                            .text_size(px(11.0))
                            .font_weight(if is_reco {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if is_reco {
                                ob.accent_text()
                            } else {
                                ob.text_muted()
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.set_moment_rank_mode(MomentRankMode::Recommended, cx);
                                }),
                            )
                            .child(tr_str(lang, "推荐", "For You")),
                    )
                    .child(
                        div()
                            .id(if docked {
                                "moments-rank-latest-docked"
                            } else {
                                "moments-rank-latest-standalone"
                            })
                            .cursor_pointer()
                            .h(px(20.0))
                            .px(px(8.0))
                            .rounded_full()
                            .bg(if !is_reco {
                                ob.accent_soft()
                            } else {
                                Rgba::default()
                            })
                            .flex()
                            .items_center()
                            .text_size(px(11.0))
                            .font_weight(if !is_reco {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if !is_reco {
                                ob.accent_text()
                            } else {
                                ob.text_muted()
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.set_moment_rank_mode(MomentRankMode::Latest, cx);
                                }),
                            )
                            .child(tr_str(lang, "最新", "Latest")),
                    ),
            )
            .child(
                div()
                    .id(if docked {
                        "moments-reco-profile-btn-docked"
                    } else {
                        "moments-reco-profile-btn-standalone"
                    })
                    .cursor_pointer()
                    .h(px(26.0))
                    .px(px(8.0))
                    .rounded_full()
                    .bg(if reco_profile_open {
                        ob.accent_soft()
                    } else {
                        ob.bg_surface()
                    })
                    .border_1()
                    .border_color(if reco_profile_open {
                        ob.accent()
                    } else {
                        ob.border_hairline()
                    })
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if reco_profile_open {
                        ob.accent_text()
                    } else {
                        ob.text_secondary()
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_moment_reco_profile_panel(cx);
                        }),
                    )
                    .child(openbot_stage_icon(
                        OpenBotStageIcon::Sparkles,
                        11.5,
                        if reco_profile_open {
                            ob.accent_text()
                        } else {
                            ob.text_muted()
                        },
                    ))
                    .child(tr_str(lang, "画像", "Profile")),
            )
        })
        .when(show_identity_switcher, |row| {
            let sw_avatar = render_moment_actor_avatar(
                &active_identity.actor_id,
                active_identity.actor_kind,
                &active_identity.display_name,
                &active_identity.avatar_seed,
                active_identity.avatar_shape.as_deref(),
                active_identity.avatar_color.as_deref(),
                active_identity.avatar_url.as_deref(),
                &ws.media_base_url,
                16.0,
                &pal,
            );
            row.child(
                div()
                    .id("moments-identity-switcher-trigger")
                    .cursor_pointer()
                    .h(px(28.0))
                    .px(px(9.0))
                    .rounded_full()
                    .bg(if moments.identity_switcher_open {
                        ob.accent_soft()
                    } else {
                        ob.bg_surface()
                    })
                    .border_1()
                    .border_color(if moments.identity_switcher_open {
                        ob.accent()
                    } else {
                        ob.border_strong_hairline()
                    })
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if moments.identity_switcher_open {
                        ob.accent_text()
                    } else {
                        ob.text_primary()
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_moment_identity_switcher(cx);
                        }),
                    )
                    .child(sw_avatar)
                    .child(tr_str(lang, "切换身份 ▾", "Switch ▾")),
            )
        })
        .child(
            div()
                .id(if docked {
                    "moments-organize-btn-docked"
                } else {
                    "moments-organize-btn-standalone"
                })
                .cursor_pointer()
                .h(px(26.0))
                .px(px(9.0))
                .rounded_full()
                .bg(if moments.butler_status.is_organizing || ws.state.editorial.is_generating {
                    ob.accent_soft()
                } else {
                    ob.bg_surface()
                })
                .border_1()
                .border_color(if moments.butler_status.is_organizing || ws.state.editorial.is_generating {
                    ob.accent()
                } else {
                    ob.border_strong_hairline()
                })
                .hover(|s| s.bg(ob.bg_control_hover()))
                .when(
                    moments.butler_status.is_organizing || ws.state.editorial.is_generating,
                    |el| el.opacity(0.72),
                )
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if moments.butler_status.is_organizing || ws.state.editorial.is_generating {
                    ob.accent_text()
                } else {
                    ob.text_primary()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.trigger_organize_living_moments_now(cx);
                    }),
                )
                .child(openbot_stage_icon(
                    OpenBotStageIcon::Sparkles,
                    11.5,
                    ob.accent_text(),
                ))
                .child(if moments.butler_status.is_organizing || ws.state.editorial.is_generating {
                    tr_str(lang, "整理中…", "Organizing…")
                } else if docked {
                    tr_str(lang, "整理动态", "Organize")
                } else {
                    tr_str(lang, "立即整理动态", "Organize Feed")
                }),
        )
        .child(
            div()
                .id(if docked {
                    "moments-refresh-btn-docked"
                } else {
                    "moments-refresh-btn-standalone"
                })
                .cursor_pointer()
                .w(px(30.0))
                .h(px(30.0))
                .rounded_full()
                .hover(|s| s.bg(ob.hover()))
                .when(moments.is_syncing, |el| el.opacity(0.5))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.refresh_moments_with_sync(cx);
                    }),
                )
                .child(openbot_stage_icon(
                    OpenBotStageIcon::RotateCcw,
                    14.0,
                    ob.text_muted(),
                )),
        )
        .child(
            div()
                .id(if docked {
                    "moments-controls-btn-docked"
                } else {
                    "moments-controls-btn-standalone"
                })
                .cursor_pointer()
                .w(px(30.0))
                .h(px(30.0))
                .rounded_full()
                .bg(if controls_open {
                    ob.accent_soft()
                } else {
                    Rgba::default()
                })
                .hover(|s| s.bg(ob.hover()))
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_editorial_controls(cx);
                    }),
                )
                .child(openbot_stage_icon(
                    OpenBotStageIcon::Sliders,
                    14.5,
                    if controls_open {
                        ob.accent_text()
                    } else {
                        ob.text_muted()
                    },
                )),
        );

    div()
        .id(if docked {
            "moments-x-topbar-docked"
        } else {
            "moments-x-topbar-standalone"
        })
        .w_full()
        .min_w(px(0.0))
        .h(px(46.0))
        .px(px(side_pad))
        .flex_shrink_0()
        .bg(ob.bg_canvas())
        .border_b_1()
        .border_color(ob.border_hairline())
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(left_nav)
        .child(right_controls)
        .into_any_element()
}

/// Renders the calm, compact Living Butler status strip at the top of the Moments timeline,
/// showing live watched commitments, today's Moments cadence budget, quiet-hours indicator,
/// and a 1-click "立即整理动态" action.
pub(super) fn render_moments_butler_status_bar(
    ws: &CommunityWorkspace,
    mode: EditorialFeedDisplayMode,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.as_str();
    let is_zh = lang.starts_with("zh");
    let docked = mode == EditorialFeedDisplayMode::DockedSidebar;
    let status = &ws.state.moments.butler_status;
    let busy = status.is_organizing || ws.state.editorial.is_generating;
    let side_pad = if docked { 12.0 } else { 16.0 };

    let dot_color: Rgba = if !status.proactive_enabled {
        ob.text_dim()
    } else if status.waiting_user_commitments > 0 {
        rgb(0xF59E0B)
    } else if status.quiet_hours_active {
        rgb(0x8B5CF6)
    } else {
        rgb(0x22C55E)
    };

    let cap = status.moments_cap.max(1);
    let summary_text = if !status.proactive_enabled {
        tr_str(
            lang,
            "主动管家已暂停 · 仍可手动整理动态",
            "Proactive butler paused · Manual organize ready",
        )
        .to_string()
    } else if is_zh {
        format!(
            "主动跟进中 {} 项 · 今日动态 {}/{}",
            status.active_commitments, status.moments_today, cap
        )
    } else {
        format!(
            "Watching {} items · Moments today {}/{}",
            status.active_commitments, status.moments_today, cap
        )
    };

    let waiting_badge = (status.waiting_user_commitments > 0).then(|| {
        if is_zh {
            format!("待你处理 {}", status.waiting_user_commitments)
        } else {
            format!("{} need action", status.waiting_user_commitments)
        }
    });

    let quiet_badge = status.quiet_hours_active.then(|| {
        if is_zh {
            format!("勿扰中 {}", status.quiet_window_label)
        } else {
            format!("Quiet {}", status.quiet_window_label)
        }
    });

    div()
        .id(if docked {
            "moments-butler-status-bar-docked"
        } else {
            "moments-butler-status-bar-standalone"
        })
        .w_full()
        .min_w(px(0.0))
        .px(px(side_pad))
        .py(px(7.0))
        .bg(ob.bg_surface())
        .border_b_1()
        .border_color(ob.border_hairline())
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(dot_color))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_secondary())
                        .child(summary_text),
                )
                .when_some(waiting_badge, |row, badge| {
                    row.child(
                        div()
                            .px(px(6.0))
                            .py(px(1.5))
                            .rounded_full()
                            .bg(TdesktopThemePalette::rgba_with_alpha(0xF59E0B, 0.16))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xD97706))
                            .child(badge),
                    )
                })
                .when_some(quiet_badge, |row, badge| {
                    row.child(
                        div()
                            .px(px(6.0))
                            .py(px(1.5))
                            .rounded_full()
                            .bg(TdesktopThemePalette::rgba_with_alpha(0x8B5CF6, 0.14))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0x8B5CF6))
                            .child(badge),
                    )
                }),
        )
        .child(
            div()
                .id(if docked {
                    "moments-butler-bar-organize-docked"
                } else {
                    "moments-butler-bar-organize-standalone"
                })
                .flex_shrink_0()
                .cursor_pointer()
                .px(px(9.0))
                .py(px(3.0))
                .rounded_full()
                .bg(ob.accent_soft())
                .hover(|s| s.bg(ob.bg_control_hover()))
                .when(busy, |el| el.opacity(0.65))
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ob.accent_text())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.trigger_organize_living_moments_now(cx);
                    }),
                )
                .child(if busy {
                    tr_str(lang, "正在整理…", "Organizing…")
                } else {
                    tr_str(lang, "立即整理动态", "Organize Now")
                }),
        )
        .into_any_element()
}

/// Renders the X/Twitter Profile Header (3:1 cover banner, left-aligned circular overlapping avatar,
/// right-aligned pill action row, left-aligned bold name + `BOT` badge + `@handle` + editable bio
/// + live stats row, and attached cover/bio picker popover).
pub(super) fn render_x_profile_header(
    ws: &CommunityWorkspace,
    actor: &MomentsIdentityOption,
    mode: EditorialFeedDisplayMode,
    in_profile_page: bool,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.as_str();
    let is_zh = lang.starts_with("zh");
    let docked = mode == EditorialFeedDisplayMode::DockedSidebar;
    let moments = &ws.state.moments;

    let can_edit_profile = moments.is_controlled_actor(&actor.actor_id);
    let is_controlled_bot = actor.is_bot() && can_edit_profile;
    let active_identity = moments.active_identity(is_zh);
    let is_own_active = actor.actor_id == active_identity.actor_id;

    let cover_preset = moments.cover_preset_for_actor(&actor.actor_id);
    let cover_img_src = moments
        .cover_image_url_for_actor(&actor.actor_id)
        .and_then(|u| resolve_moment_image_source(&ws.media_base_url, Some(u), None));
    let bio_text = moments.bio_for_actor(&actor.actor_id, &actor.bio);
    let (posts_count, media_count, likes_received) = moments.actor_stats(&actor.actor_id);

    let banner_h = if docked { 116.0 } else { 148.0 };
    let avatar_sz = if docked { 66.0 } else { 82.0 };
    let ring_pad = 3.0;
    let frame_sz = avatar_sz + ring_pad * 2.0;
    let avatar_top = banner_h - frame_sz * 0.5;
    let side_pad = if docked { 14.0 } else { 16.0 };

    let actor_avatar = render_moment_actor_avatar(
        &actor.actor_id,
        actor.actor_kind,
        &actor.display_name,
        &actor.avatar_seed,
        actor.avatar_shape.as_deref(),
        actor.avatar_color.as_deref(),
        actor.avatar_url.as_deref(),
        &ws.media_base_url,
        avatar_sz,
        &pal,
    );

    // 1. 3:1 Cover Banner
    let cover_banner = div()
        .id("moments-x-cover-banner")
        .relative()
        .w_full()
        .h(px(banner_h))
        .overflow_hidden()
        .when(can_edit_profile, |el| {
            el.cursor_pointer().on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.toggle_moment_cover_picker(cx);
                }),
            )
        })
        .child(if let Some(src) = cover_img_src {
            div()
                .size_full()
                .child(img(src).size_full().object_fit(ObjectFit::Cover))
                .into_any_element()
        } else {
            render_preset_cover_canvas(cover_preset)
        })
        .when(can_edit_profile, |el| {
            el.child(
                div()
                    .absolute()
                    .right(px(10.0))
                    .bottom(px(10.0))
                    .px(px(9.0))
                    .py(px(3.0))
                    .rounded_full()
                    .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.46))
                    .border_1()
                    .border_color(TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.18))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xFFFFFF))
                    .child(tg_icon_rgba(IconName::Camera, 11.0, rgb(0xFFFFFF)))
                    .child(tr_str(lang, "更换封面", "Edit cover")),
            )
        });

    // 2. Left-aligned circular overlapping avatar cutout ring (matching actor_profile_view.rs & X.com)
    let avatar_click_aid = actor.actor_id.clone();
    let overlapping_avatar = div()
        .id("moments-x-avatar-cutout")
        .absolute()
        .top(px(avatar_top))
        .left(px(side_pad))
        .w(px(frame_sz))
        .h(px(frame_sz))
        .rounded_full()
        .bg(ob.bg_canvas())
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                if !in_profile_page {
                    this.open_moment_profile_album(avatar_click_aid.clone(), cx);
                } else if can_edit_profile {
                    this.toggle_moment_cover_picker(cx);
                }
            }),
        )
        .child(actor_avatar);

    // 3. Right-aligned X pill action row sitting beside lower half of avatar
    let ask_bot_id = actor.bot_id;
    let ask_chat_id = actor.chat_id;
    let ask_name = actor.display_name.clone();
    let action_bar = div()
        .w_full()
        .min_h(px(frame_sz * 0.5 + 10.0))
        .pl(px(side_pad + frame_sz + 8.0))
        .pr(px(side_pad))
        .pt(px(8.0))
        .pb(px(4.0))
        .flex()
        .items_center()
        .justify_end()
        .flex_wrap()
        .gap(px(6.0))
        .when(is_controlled_bot, |row| {
            row.child(
                div()
                    .id("moments-x-profile-ask-bot-btn")
                    .cursor_pointer()
                    .px(px(11.0))
                    .py(px(5.5))
                    .rounded_full()
                    .bg(ob.accent_soft())
                    .border_1()
                    .border_color(ob.accent())
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .flex()
                    .items_center()
                    .gap(px(4.5))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.accent_text())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if let Some(bid) = ask_bot_id {
                                this.ask_specific_bot_publish_moment(
                                    bid,
                                    ask_chat_id,
                                    ask_name.clone(),
                                    cx,
                                );
                            } else {
                                this.ask_active_bot_publish_moment(cx);
                            }
                        }),
                    )
                    .child(openbot_stage_icon(
                        OpenBotStageIcon::Sparkles,
                        12.0,
                        ob.accent_text(),
                    ))
                    .child(if docked {
                        tr_str(lang, "总结发动态", "AI Post")
                    } else {
                        tr_str(lang, "让该 Bot 总结发动态", "Ask Bot to Post")
                    }),
            )
        })
        .when(can_edit_profile, |row| {
            row.child(
                div()
                    .id("moments-x-profile-edit-btn")
                    .cursor_pointer()
                    .px(px(12.0))
                    .py(px(5.5))
                    .rounded_full()
                    .bg(if moments.cover_picker_open {
                        ob.bg_control_hover()
                    } else {
                        ob.bg_canvas()
                    })
                    .border_1()
                    .border_color(ob.border_strong_hairline())
                    .hover(|s| s.bg(ob.hover()))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_primary())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_moment_cover_picker(cx);
                        }),
                    )
                    .child(tr_str(lang, "编辑资料", "Edit profile")),
            )
        })
        .when(in_profile_page && is_own_active && !moments.composer_open, |row| {
            row.child(
                div()
                    .id("moments-x-profile-compose-btn")
                    .cursor_pointer()
                    .px(px(13.0))
                    .py(px(5.5))
                    .rounded_full()
                    .bg(ob.accent())
                    .hover(|s| s.bg(ob.accent_hover()))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xFFFFFF))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_moment_composer(cx);
                        }),
                    )
                    .child(tr_str(lang, "发动态", "Post")),
            )
        });

    // 4. Bio / inline CJK IME editor
    let bio_focused = ws.state.active_input == ActiveCommunityInput::MomentProfileBio;
    let bio_el: Option<AnyElement> = if moments.editing_bio && can_edit_profile {
        let anchor = editorial_ime_anchor(mode);
        let preedit = ws.state.ime_preedit.as_deref();
        Some(
            div()
                .w_full()
                .pt(px(2.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .id("moments-bio-input-box")
                        .flex_1()
                        .min_w(px(0.0))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .bg(ob.bg_surface())
                        .border_1()
                        .border_color(if bio_focused {
                            ob.accent()
                        } else {
                            ob.border_strong_hairline()
                        })
                        .cursor_text()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                notify_caret_activity();
                                this.focus_editorial_input(
                                    ActiveCommunityInput::MomentProfileBio,
                                    cx,
                                );
                            }),
                        )
                        .child(render_unified_single_line_input(
                            &moments.bio_draft,
                            if bio_focused { preedit } else { None },
                            tr_str(lang, "介绍一下自己或 Bot 的专长…", "Add a short bio…"),
                            bio_focused,
                            false,
                            false,
                            12.5,
                            anchor,
                            &pal,
                        )),
                )
                .child(
                    div()
                        .id("moments-bio-save-btn")
                        .cursor_pointer()
                        .px(px(11.0))
                        .py(px(5.0))
                        .rounded_full()
                        .bg(ob.accent())
                        .hover(|s| s.bg(ob.accent_hover()))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.save_moment_profile_bio(cx);
                            }),
                        )
                        .child(tr_str(lang, "保存", "Save")),
                )
                .child(
                    div()
                        .id("moments-bio-cancel-btn")
                        .cursor_pointer()
                        .w(px(24.0))
                        .h(px(24.0))
                        .rounded_full()
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(13.0))
                        .text_color(ob.text_muted())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.cancel_edit_moment_bio(cx);
                            }),
                        )
                        .child("×"),
                )
                .into_any_element(),
        )
    } else if !bio_text.is_empty() {
        Some(
            div()
                .id("moments-header-bio-text")
                .w_full()
                .min_w(px(0.0))
                .whitespace_normal()
                .text_size(px(13.5))
                .line_height(px(19.5))
                .text_color(ob.text_primary())
                .when(can_edit_profile, |el| {
                    el.cursor_pointer()
                        .hover(|s| s.opacity(0.84))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.begin_edit_moment_bio(cx);
                            }),
                        )
                })
                .child(bio_text)
                .into_any_element(),
        )
    } else if can_edit_profile {
        Some(
            div()
                .id("moments-header-bio-placeholder")
                .cursor_pointer()
                .text_size(px(12.5))
                .text_color(ob.text_dim())
                .hover(|s| s.text_color(ob.text_muted()))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.begin_edit_moment_bio(cx);
                    }),
                )
                .child(tr_str(lang, "点击添加个人简介…", "Add a bio…"))
                .into_any_element(),
        )
    } else {
        None
    };

    // 5. Left-aligned Identity Stack: Bold Display Name + BOT badge + @handle + Bio + X Stats Row
    let name_click_aid = actor.actor_id.clone();
    let render_stat = |id: &'static str, val: usize, label: &'static str| {
        div()
            .id(id)
            .flex()
            .items_baseline()
            .gap(px(4.0))
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(ob.text_primary())
                    .child(format_compact_count(val as i64)),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(ob.text_muted())
                    .child(label),
            )
    };

    let identity_block = div()
        .w_full()
        .min_w(px(0.0))
        .px(px(side_pad))
        .pt(px(4.0))
        .pb(px(12.0))
        .flex()
        .flex_col()
        .gap(px(5.0))
        // Display Name + BOT badge
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(6.0))
                .child(
                    div()
                        .id("moments-header-name-btn")
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(if docked { 17.5 } else { 20.0 }))
                        .line_height(px(if docked { 22.0 } else { 25.0 }))
                        .font_weight(FontWeight::BOLD)
                        .text_color(ob.text_primary())
                        .when(!in_profile_page, |el| {
                            el.cursor_pointer()
                                .hover(|s| s.opacity(0.82))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.open_moment_profile_album(
                                            name_click_aid.clone(),
                                            cx,
                                        );
                                    }),
                                )
                        })
                        .child(actor.display_name.clone()),
                )
                .when(actor.is_bot(), |row| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(1.5))
                            .rounded(px(5.0))
                            .bg(ob.accent_soft())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .text_size(px(10.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(ob.accent_text())
                            .child("BOT"),
                    )
                }),
        )
        // @handle row
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(13.0))
                .line_height(px(17.0))
                .text_color(ob.text_muted())
                .child(actor.display_handle()),
        )
        // Optional Bio / Inline Editor
        .when_some(bio_el, |col, el| col.child(div().pt(px(2.0)).child(el)))
        // X Stats Row (`N 动态 · M 图文 · K 获赞`)
        .child(
            div()
                .w_full()
                .pt(px(4.0))
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(14.0))
                .child(render_stat(
                    "moments-x-stat-posts",
                    posts_count,
                    tr_str(lang, "动态", "Posts"),
                ))
                .child(render_stat(
                    "moments-x-stat-media",
                    media_count,
                    tr_str(lang, "图文", "Media"),
                ))
                .child(render_stat(
                    "moments-x-stat-likes",
                    likes_received,
                    tr_str(lang, "获赞", "Likes"),
                )),
        );

    let mut wrapper = div()
        .relative()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .bg(ob.bg_canvas())
        .child(cover_banner)
        .child(overlapping_avatar)
        .child(action_bar)
        .child(identity_block);

    if moments.cover_picker_open && can_edit_profile {
        wrapper = wrapper.child(render_moments_cover_picker_popover(
            ws,
            actor,
            cover_preset.id,
            docked,
            cx,
        ));
    }

    wrapper.into_any_element()
}

/// Renders the X/Twitter-style horizontal underline tabs bar (`border_b_1` + active `ob.accent()` underline).
pub(super) struct XUnderlineTabItem {
    pub id: SharedString,
    pub label: String,
    pub active: bool,
    pub on_select: Box<dyn Fn(&mut CommunityWorkspace, &mut Context<CommunityWorkspace>)>,
}

pub(super) fn render_x_underline_tabs_bar(
    tabs: Vec<XUnderlineTabItem>,
    docked: bool,
    pal: &TdesktopThemePalette,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let bar_px = if docked { 4.0 } else { 6.0 };
    let tab_gap = if docked { 1.0 } else { 2.0 };
    let tab_px = if docked { 8.5 } else { 12.0 };
    let tab_text_px = if docked { 13.0 } else { 13.5 };
    let underline_w = if docked { 20.0 } else { 24.0 };
    let mut bar = div()
        .id("moments-x-underline-tabs-scroll")
        .w_full()
        .min_w(px(0.0))
        .border_b_1()
        .border_color(ob.border_hairline())
        .bg(ob.bg_canvas())
        .px(px(bar_px))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(tab_gap))
        .overflow_x_scroll();

    for tab in tabs {
        let on_select = tab.on_select;
        let is_active = tab.active;
        bar = bar.child(
            div()
                .id(tab.id)
                .flex_shrink_0()
                .cursor_pointer()
                .relative()
                .h(px(42.0))
                .px(px(tab_px))
                .hover(|s| s.bg(ob.hover()))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        on_select(this, cx);
                    }),
                )
                .child(
                    div()
                        .whitespace_nowrap()
                        .text_size(px(tab_text_px))
                        .font_weight(if is_active {
                            FontWeight::BOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if is_active {
                            ob.text_primary()
                        } else {
                            ob.text_muted()
                        })
                        .child(tab.label),
                )
                .when(is_active, |el| {
                    el.child(
                        div()
                            .absolute()
                            .bottom_0()
                            .w(px(underline_w))
                            .h(px(2.5))
                            .rounded_full()
                            .bg(ob.accent()),
                    )
                }),
        );
    }

    bar.into_any_element()
}

/// Renders the inline X/Twitter Identity Switcher card right below the sticky top bar in Global mode.
pub(super) fn render_x_identity_switcher_if_open(
    ws: &CommunityWorkspace,
    mode: EditorialFeedDisplayMode,
    cx: &mut Context<CommunityWorkspace>,
) -> Option<AnyElement> {
    let moments = &ws.state.moments;
    let is_global_mode = matches!(moments.entry_context, MomentsEntryContext::Global);
    if !moments.identity_switcher_open || !is_global_mode || moments.identities.is_empty() {
        return None;
    }
    let is_zh = ws.language_id.starts_with("zh");
    let active = moments.active_identity(is_zh);
    let docked = mode == EditorialFeedDisplayMode::DockedSidebar;
    Some(render_moments_identity_switcher_popover(
        ws, &active, docked, cx,
    ))
}

fn render_moments_identity_switcher_popover(
    ws: &CommunityWorkspace,
    active: &MomentsIdentityOption,
    docked: bool,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.as_str();
    let moments = &ws.state.moments;

    let mut list = div().w_full().flex().flex_col().gap(px(2.0));
    for (idx, ident) in moments.identities.iter().enumerate() {
        let is_selected = ident.actor_id == active.actor_id;
        let aid = ident.actor_id.clone();
        let avatar_el = render_moment_actor_avatar(
            &ident.actor_id,
            ident.actor_kind,
            &ident.display_name,
            &ident.avatar_seed,
            ident.avatar_shape.as_deref(),
            ident.avatar_color.as_deref(),
            ident.avatar_url.as_deref(),
            &ws.media_base_url,
            32.0,
            &pal,
        );
        list = list.child(
            div()
                .id(SharedString::from(format!("moments-ident-opt-{idx}")))
                .cursor_pointer()
                .w_full()
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(10.0))
                .bg(if is_selected {
                    ob.accent_soft()
                } else {
                    Rgba::default()
                })
                .hover(|s| s.bg(ob.hover()))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.select_moment_identity(aid.clone(), cx);
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(9.0))
                        .child(avatar_el)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(13.0))
                                                .font_weight(if is_selected {
                                                    FontWeight::BOLD
                                                } else {
                                                    FontWeight::MEDIUM
                                                })
                                                .text_color(ob.text_primary())
                                                .child(ident.display_name.clone()),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .px(px(5.0))
                                                .py(px(0.5))
                                                .rounded(px(4.0))
                                                .bg(if ident.is_bot() {
                                                    ob.accent_soft()
                                                } else {
                                                    ob.bg_control()
                                                })
                                                .text_size(px(9.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(if ident.is_bot() {
                                                    ob.accent_text()
                                                } else {
                                                    ob.text_muted()
                                                })
                                                .child(if ident.is_bot() {
                                                    "BOT"
                                                } else {
                                                    tr_str(lang, "本人", "Me")
                                                }),
                                        ),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(11.5))
                                        .text_color(ob.text_muted())
                                        .child(ident.display_handle()),
                                ),
                        ),
                )
                .when(is_selected, |row| {
                    row.child(openbot_stage_icon(
                        OpenBotStageIcon::Check,
                        14.0,
                        ob.accent_text(),
                    ))
                }),
        );
    }

    div()
        .id("moments-identity-switcher-popover")
        .mx(px(if docked { 10.0 } else { 14.0 }))
        .my(px(10.0))
        .p(px(10.0))
        .rounded(px(12.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(ob.border_strong_hairline())
        .flex()
        .flex_col()
        .gap(px(6.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .px(px(4.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_muted())
                        .child(tr_str(
                            lang,
                            "切换当前动态身份（本人 / AI Bot）",
                            "Switch active account (You / AI Bots)",
                        )),
                )
                .child(
                    div()
                        .id("moments-ident-switcher-close")
                        .cursor_pointer()
                        .w(px(22.0))
                        .h(px(22.0))
                        .rounded_full()
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.5))
                        .text_color(ob.text_muted())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.moments.identity_switcher_open = false;
                                cx.notify();
                            }),
                        )
                        .child("×"),
                ),
        )
        .child(list)
        .into_any_element()
}

fn render_moments_cover_picker_popover(
    ws: &CommunityWorkspace,
    actor: &MomentsIdentityOption,
    active_preset_id: &str,
    docked: bool,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.as_str();
    let is_zh = lang.starts_with("zh");
    let has_custom_cover = ws
        .state
        .moments
        .cover_image_url_for_actor(&actor.actor_id)
        .is_some();

    let mut swatches = div().flex().flex_wrap().items_center().gap(px(6.0));
    for preset in MOMENT_COVER_PRESETS {
        let selected = !has_custom_cover && preset.id == active_preset_id;
        let pid = preset.id.to_string();
        swatches = swatches.child(
            div()
                .id(SharedString::from(format!("moments-cover-preset-{}", preset.id)))
                .cursor_pointer()
                .px(px(10.0))
                .py(px(5.0))
                .rounded_full()
                .bg(rgb(preset.mid_hex))
                .border_1()
                .border_color(if selected {
                    ob.accent()
                } else {
                    TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.16)
                })
                .flex()
                .items_center()
                .gap(px(5.0))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.set_moment_cover_preset(pid.clone(), cx);
                    }),
                )
                .child(
                    div()
                        .w(px(9.0))
                        .h(px(9.0))
                        .rounded_full()
                        .bg(rgb(preset.accent_hex)),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0xFFFFFF))
                        .child(if is_zh {
                            preset.label_zh
                        } else {
                            preset.label_en
                        }),
                ),
        );
    }

    div()
        .id("moments-cover-picker-popover")
        .mx(px(if docked { 12.0 } else { 16.0 }))
        .mb(px(10.0))
        .p(px(12.0))
        .rounded(px(12.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(ob.border_strong_hairline())
        .flex()
        .flex_col()
        .gap(px(9.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(tr_str(lang, "编辑主页封面与简介", "Edit Profile Cover & Bio")),
                )
                .child(
                    div()
                        .id("moments-cover-picker-close")
                        .cursor_pointer()
                        .w(px(22.0))
                        .h(px(22.0))
                        .rounded_full()
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.5))
                        .text_color(ob.text_muted())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.moments.cover_picker_open = false;
                                cx.notify();
                            }),
                        )
                        .child("×"),
                ),
        )
        .child(swatches)
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id("moments-cover-pick-file-btn")
                        .cursor_pointer()
                        .px(px(11.0))
                        .py(px(5.0))
                        .rounded_full()
                        .bg(ob.bg_control())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .border_1()
                        .border_color(ob.border_hairline())
                        .text_size(px(11.5))
                        .text_color(ob.text_primary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.pick_moment_cover_image(cx);
                            }),
                        )
                        .child(tr_str(lang, "选择本地图片…", "Choose Image…")),
                )
                .child(
                    div()
                        .id("moments-cover-edit-bio-btn")
                        .cursor_pointer()
                        .px(px(11.0))
                        .py(px(5.0))
                        .rounded_full()
                        .bg(ob.bg_control())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .border_1()
                        .border_color(ob.border_hairline())
                        .text_size(px(11.5))
                        .text_color(ob.text_secondary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.state.moments.cover_picker_open = false;
                                this.begin_edit_moment_bio(cx);
                            }),
                        )
                        .child(tr_str(lang, "编辑简介", "Edit Bio")),
                )
                .when(has_custom_cover, |row| {
                    row.child(
                        div()
                            .id("moments-cover-clear-btn")
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded_full()
                            .hover(|s| s.bg(ob.hover()))
                            .text_size(px(11.5))
                            .text_color(ob.text_muted())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.clear_moment_cover_image(cx);
                                }),
                            )
                        .child(tr_str(lang, "恢复默认封面", "Reset Cover")),
                    )
                }),
        )
        .into_any_element()
}

/// Shared accent text action link used across the top bar of Moments Music/Books/Games/Shop tabs.
pub(super) fn render_moments_action_link(
    id: &'static str,
    label: &'static str,
    emphasized: bool,
    primary_tone: bool,
    pal: &TdesktopThemePalette,
    on_click: Box<dyn Fn(&mut CommunityWorkspace, &mut Context<CommunityWorkspace>)>,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    div()
        .id(id)
        .cursor_pointer()
        .px(px(2.0))
        .py(px(2.0))
        .text_size(px(13.0))
        .font_weight(if emphasized {
            FontWeight::BOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(if primary_tone {
            ob.text_primary()
        } else {
            ob.accent_text()
        })
        .hover(|s| s.opacity(0.78))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                on_click(this, cx);
            }),
        )
        .child(label)
        .into_any_element()
}

/// Shared muted refresh trigger for Moments Music/Books/Games/Shop tabs.
pub(super) fn render_moments_refresh_chip(
    id: &'static str,
    action: CommunityWorkspaceAction,
    loading: bool,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    div()
        .id(id)
        .cursor_pointer()
        .px(px(8.0))
        .py(px(4.0))
        .rounded_full()
        .hover(|s| s.bg(ob.hover()))
        .when(loading, |el| el.opacity(0.5))
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(px(12.0))
        .text_color(ob.text_muted())
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.emit_action(action.clone(), cx);
            }),
        )
        .child(openbot_stage_icon(
            OpenBotStageIcon::RotateCcw,
            12.5,
            ob.text_muted(),
        ))
        .child(tr_str(lang, "刷新", "Refresh"))
        .into_any_element()
}

/// Shared IME-wired single-line text input field for inline Moments forms.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_moments_single_line_field(
    id: &'static str,
    label: impl Into<SharedString>,
    val: &str,
    placeholder: &str,
    target: ActiveCommunityInput,
    disabled: bool,
    ws: &CommunityWorkspace,
    mode: EditorialFeedDisplayMode,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let focused = ws.state.active_input == target;
    let preedit = if focused {
        ws.state.ime_preedit.as_deref()
    } else {
        None
    };

    div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ob.text_muted())
                .child(label.into()),
        )
        .child(
            div()
                .id(id)
                .w_full()
                .px(px(10.0))
                .py(px(6.5))
                .rounded(px(8.0))
                .bg(ob.bg_canvas())
                .border_1()
                .border_color(if focused {
                    ob.accent()
                } else {
                    ob.border_hairline()
                })
                .cursor_text()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        notify_caret_activity();
                        this.focus_editorial_input(target, cx);
                    }),
                )
                .child(render_unified_single_line_input(
                    val,
                    preedit,
                    placeholder,
                    focused,
                    false,
                    disabled,
                    12.5,
                    editorial_ime_anchor(mode),
                    &pal,
                )),
        )
        .into_any_element()
}

/// Shared IME-wired multiline text input field for inline Moments forms.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_moments_multiline_field(
    id: &'static str,
    label: impl Into<SharedString>,
    val: &str,
    placeholder: &str,
    min_h_px: f32,
    target: ActiveCommunityInput,
    disabled: bool,
    ws: &CommunityWorkspace,
    mode: EditorialFeedDisplayMode,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let focused = ws.state.active_input == target;
    let preedit = if focused {
        ws.state.ime_preedit.as_deref()
    } else {
        None
    };

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ob.text_muted())
                .child(label.into()),
        )
        .child(
            div()
                .id(id)
                .w_full()
                .min_h(px(min_h_px))
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(8.0))
                .bg(ob.bg_canvas())
                .border_1()
                .border_color(if focused {
                    ob.accent()
                } else {
                    ob.border_hairline()
                })
                .cursor_text()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        notify_caret_activity();
                        this.focus_editorial_input(target, cx);
                    }),
                )
                .child(render_unified_multiline_input(
                    val,
                    preedit,
                    placeholder,
                    focused,
                    disabled,
                    12.5,
                    editorial_ime_anchor(mode),
                    &pal,
                )),
        )
        .into_any_element()
}

/// Shared inline form header (`title` + optional badge + `×` close button).
#[allow(clippy::too_many_arguments)]
pub(super) fn render_moments_form_header(
    close_id: &'static str,
    title: &'static str,
    badge: Option<String>,
    pal: &TdesktopThemePalette,
    on_close: Box<dyn Fn(&mut CommunityWorkspace, &mut Context<CommunityWorkspace>)>,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(ob.text_primary())
                        .child(title),
                )
                .when_some(badge, |row, b| {
                    row.child(
                        div()
                            .px(px(7.0))
                            .py(px(1.5))
                            .rounded_full()
                            .bg(ob.bg_control())
                            .text_size(px(10.5))
                            .text_color(ob.text_muted())
                            .child(b),
                    )
                }),
        )
        .child(
            div()
                .id(close_id)
                .cursor_pointer()
                .w(px(24.0))
                .h(px(24.0))
                .rounded_full()
                .hover(|s| s.bg(ob.hover()))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.5))
                .text_color(ob.text_muted())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        on_close(this, cx);
                    }),
                )
                .child("×"),
        )
        .into_any_element()
}

/// Shared Cancel + Primary Submit action button pair for inline Moments forms.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_moments_form_actions(
    cancel_id: &'static str,
    submit_id: &'static str,
    submit_label: &'static str,
    can_submit: bool,
    pal: &TdesktopThemePalette,
    lang: &str,
    on_cancel: Box<dyn Fn(&mut CommunityWorkspace, &mut Context<CommunityWorkspace>)>,
    on_submit: Box<dyn Fn(&mut CommunityWorkspace, &mut Context<CommunityWorkspace>)>,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .id(cancel_id)
                .cursor_pointer()
                .px(px(12.0))
                .py(px(5.5))
                .rounded_full()
                .hover(|s| s.bg(ob.hover()))
                .text_size(px(12.0))
                .text_color(ob.text_muted())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        on_cancel(this, cx);
                    }),
                )
                .child(tr_str(lang, "取消", "Cancel")),
        )
        .child(
            div()
                .id(submit_id)
                .px(px(16.0))
                .py(px(6.0))
                .rounded_full()
                .bg(if can_submit {
                    ob.accent()
                } else {
                    ob.bg_control()
                })
                .when(can_submit, |el| {
                    el.cursor_pointer()
                        .hover(|s| s.bg(ob.accent_hover()))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                on_submit(this, cx);
                            }),
                        )
                })
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if can_submit {
                    rgb(0xFFFFFF)
                } else {
                    ob.text_dim()
                })
                .child(submit_label),
        )
        .into_any_element()
}

/// Shared compact rounded filter pill used by Games and Shop Moments tabs.
pub(super) fn render_moments_filter_pill(
    id: &'static str,
    label: &'static str,
    selected: bool,
    pal: &TdesktopThemePalette,
    on_select: Box<dyn Fn(&mut CommunityWorkspace, &mut Context<CommunityWorkspace>)>,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    div()
        .id(id)
        .cursor_pointer()
        .px(px(9.0))
        .py(px(3.0))
        .rounded_full()
        .bg(if selected { ob.accent_soft() } else { ob.bg_control() })
        .border_1()
        .border_color(if selected { ob.accent() } else { ob.border_hairline() })
        .text_size(px(11.0))
        .font_weight(if selected { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
        .text_color(if selected { ob.accent_text() } else { ob.text_muted() })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                on_select(this, cx);
            }),
        )
        .child(label)
        .into_any_element()
}

/// Shared minimalist empty-state block for Moments Music/Books/Games/Shop tabs.
pub(super) fn render_moments_empty_card(
    emblem: AnyElement,
    title: impl Into<SharedString>,
    subtitle: impl Into<SharedString>,
    actions: Vec<AnyElement>,
    pal: &TdesktopThemePalette,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let title = title.into();
    let subtitle = subtitle.into();
    let mut btn_row = div()
        .pt(px(4.0))
        .flex()
        .flex_wrap()
        .items_center()
        .justify_center()
        .gap(px(8.0));
    for act in actions {
        btn_row = btn_row.child(act);
    }
    div()
        .w_full()
        .py(px(46.0))
        .px(px(20.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(10.0))
        .child(emblem)
        .child(
            div()
                .text_size(px(14.5))
                .font_weight(FontWeight::BOLD)
                .text_color(ob.text_primary())
                .child(title),
        )
        .child(
            div()
                .max_w(px(330.0))
                .text_center()
                .text_size(px(12.5))
                .line_height(px(18.5))
                .text_color(ob.text_muted())
                .child(subtitle),
        )
        .child(btn_row)
        .into_any_element()
}

/// Shared primary/secondary rounded pill button for Moments tab empty states and actions.
pub(super) fn render_moments_pill_button(
    id: &'static str,
    label: &'static str,
    primary: bool,
    pal: &TdesktopThemePalette,
    on_click: Box<dyn Fn(&mut CommunityWorkspace, &mut Context<CommunityWorkspace>)>,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let hover_bg = if primary {
        ob.accent_hover()
    } else {
        ob.bg_control_hover()
    };
    div()
        .id(id)
        .cursor_pointer()
        .px(px(if primary { 16.0 } else { 14.0 }))
        .py(px(if primary { 6.5 } else { 6.0 }))
        .rounded_full()
        .bg(if primary { ob.accent() } else { ob.bg_control() })
        .hover(move |s| s.bg(hover_bg))
        .text_size(px(if primary { 12.5 } else { 12.0 }))
        .font_weight(if primary {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(if primary {
            rgb(0xFFFFFF)
        } else {
            ob.text_primary()
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                on_click(this, cx);
            }),
        )
        .child(label)
        .into_any_element()
}

/// Shared subtle dismissible error/info banner for Moments vertical tabs.
pub(super) fn render_moments_dismissible_notice(
    close_id: &'static str,
    text: String,
    side_pad: f32,
    pal: &TdesktopThemePalette,
    on_dismiss: Box<dyn Fn(&mut CommunityWorkspace, &mut Context<CommunityWorkspace>)>,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    div()
        .w_full()
        .px(px(side_pad))
        .pt(px(8.0))
        .child(
            div()
                .px(px(10.0))
                .py(px(6.0))
                .rounded(px(8.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(11.5))
                        .text_color(ob.text_muted())
                        .child(text),
                )
                .child(
                    div()
                        .id(close_id)
                        .cursor_pointer()
                        .px(px(4.0))
                        .text_size(px(12.0))
                        .text_color(ob.text_dim())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                on_dismiss(this, cx);
                            }),
                        )
                        .child("×"),
                ),
        )
        .into_any_element()
}

/// Shared hairline-bordered top action bar (`left` action items + `right` refresh chip).
pub(super) fn render_moments_action_bar(
    left_items: Vec<AnyElement>,
    right_el: AnyElement,
    side_pad: f32,
    pal: &TdesktopThemePalette,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let mut left_row = div().flex().items_center().flex_wrap().gap(px(12.0));
    for item in left_items {
        left_row = left_row.child(item);
    }
    div()
        .w_full()
        .min_w(px(0.0))
        .px(px(side_pad))
        .py(px(10.0))
        .border_b_1()
        .border_color(ob.border_hairline())
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(left_row)
        .child(right_el)
        .into_any_element()
}

/// Shared rounded cover/icon artwork container with resolved image or colored emoji fallback.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_moments_cover_box(
    media_base_url: &str,
    url: Option<&str>,
    accent_hex: u32,
    fallback_hex: u32,
    emoji: &str,
    fallback_emoji: &str,
    emoji_px: f32,
    border: Rgba,
) -> Div {
    let cover_src = resolve_moment_image_source(media_base_url, url, None);
    let has_src = cover_src.is_some();
    let bg_hex = if accent_hex == 0 {
        fallback_hex
    } else {
        accent_hex
    };
    let glyph = if emoji.trim().is_empty() {
        fallback_emoji
    } else {
        emoji
    };
    div()
        .relative()
        .overflow_hidden()
        .bg(rgb(bg_hex))
        .border_1()
        .border_color(border)
        .flex()
        .items_center()
        .justify_center()
        .when_some(cover_src, |el, src| {
            el.child(img(src).size_full().object_fit(ObjectFit::Cover))
        })
        .when(!has_src, |el| {
            el.child(div().text_size(px(emoji_px)).child(glyph.to_string()))
        })
}

/// Compact collapsible "推荐画像" / "For You Profile" panel surfacing top short/long-term
/// interests, avoided/muted topics with quick-unmute chips, and profile warmth.
pub(super) fn render_moments_reco_profile_panel(
    ws: &CommunityWorkspace,
    mode: EditorialFeedDisplayMode,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.as_str();
    let is_zh = lang.starts_with("zh");
    let docked = mode == EditorialFeedDisplayMode::DockedSidebar;
    let pad = if docked { 12.0 } else { 16.0 };
    let brief_opt = ws.state.moments.recommendation_brief.as_ref();

    let warmth_pct = brief_opt
        .map(|b| (b.profile_warmth * 100.0).round().clamp(0.0, 100.0) as u32)
        .unwrap_or(0);
    let short_topics: Vec<String> = brief_opt
        .map(|b| b.short_term_focuses.iter().take(6).map(|(t, _)| t.clone()).collect())
        .unwrap_or_default();
    let long_topics: Vec<String> = brief_opt
        .map(|b| b.long_term_interests.iter().take(8).map(|(t, _)| t.clone()).collect())
        .unwrap_or_default();
    let avoid_topics: Vec<String> = brief_opt
        .map(|b| b.avoid_topics.iter().take(6).map(|(t, _)| t.clone()).collect())
        .unwrap_or_default();
    let muted_topics: Vec<String> = brief_opt
        .map(|b| b.muted_topics.clone())
        .unwrap_or_default();
    let muted_authors: Vec<String> = brief_opt
        .map(|b| b.muted_authors.clone())
        .unwrap_or_default();

    let mut card = div()
        .id("moments-reco-profile-panel")
        .w_full()
        .px(px(pad))
        .py(px(10.0))
        .bg(ob.bg_surface())
        .border_b_1()
        .border_color(ob.border_hairline())
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(openbot_stage_icon(
                            OpenBotStageIcon::Sparkles,
                            13.0,
                            ob.accent_text(),
                        ))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(tr_str(lang, "Fabushi 推荐画像", "Fabushi For You Profile")),
                        )
                        .child(
                            div()
                                .px(px(6.0))
                                .py(px(1.5))
                                .rounded_full()
                                .bg(ob.accent_soft())
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.accent_text())
                                .child(if is_zh {
                                    format!("画像成熟度 {warmth_pct}%")
                                } else {
                                    format!("Warmth {warmth_pct}%")
                                }),
                        ),
                )
                .child(
                    div()
                        .id("moments-reco-profile-close")
                        .cursor_pointer()
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(ob.hover()))
                        .text_size(px(12.0))
                        .text_color(ob.text_muted())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_moment_reco_profile_panel(cx);
                            }),
                        )
                        .child("×"),
                ),
        );

    if short_topics.is_empty()
        && long_topics.is_empty()
        && avoid_topics.is_empty()
        && muted_topics.is_empty()
        && muted_authors.is_empty()
    {
        card = card.child(
            div()
                .text_size(px(11.5))
                .text_color(ob.text_muted())
                .child(tr_str(
                    lang,
                    "仍在学习你的兴趣偏好。点赞、收藏、评论、发动态或使用「不感兴趣」后，Fabushi 会实时优化推荐与自主洞察。",
                    "Learning your preferences. Likes, bookmarks, comments, posts, and Not Interested feedback continuously tune Fabushi recommendations.",
                )),
        );
        return card.into_any_element();
    }

    if !short_topics.is_empty() || !long_topics.is_empty() {
        let mut combined = short_topics;
        for t in long_topics {
            if !combined.iter().any(|x| x.eq_ignore_ascii_case(&t)) && combined.len() < 10 {
                combined.push(t);
            }
        }
        let mut chips = div().flex().flex_wrap().items_center().gap(px(5.0));
        for (idx, topic) in combined.into_iter().enumerate() {
            let mute_topic = topic.clone();
            chips = chips.child(
                div()
                    .id(SharedString::from(format!("moments-quick-mute-topic-{idx}")))
                    .cursor_pointer()
                    .px(px(7.5))
                    .py(px(2.5))
                    .rounded_full()
                    .bg(ob.accent_soft())
                    .hover(|s| s.opacity(0.85))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ob.accent_text())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.submit_moment_feedback(
                                String::new(),
                                fabushi_harness::feed::MomentFeedbackKind::MuteTopic {
                                    topic: mute_topic.clone(),
                                },
                                None,
                                cx,
                            );
                        }),
                    )
                    .child(format!("#{topic}"))
                    .child(div().text_size(px(10.0)).opacity(0.75).child("×")),
            );
        }
        card = card.child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .child(tr_str(
                            lang,
                            "近期与长期兴趣（点击 × 少看）",
                            "Active Interests (click × to mute)",
                        )),
                )
                .child(chips),
        );
    }

    if !avoid_topics.is_empty() || !muted_topics.is_empty() {
        let mut chips = div().flex().flex_wrap().items_center().gap(px(5.0));
        for (idx, topic) in muted_topics.iter().enumerate() {
            let unmute_topic = topic.clone();
            chips = chips.child(
                div()
                    .id(SharedString::from(format!("moments-unmute-topic-{idx}")))
                    .cursor_pointer()
                    .px(px(7.5))
                    .py(px(2.5))
                    .rounded_full()
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .hover(|s| s.bg(ob.hover()))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.0))
                    .text_color(ob.text_secondary())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.unmute_moment_topic(unmute_topic.clone(), cx);
                        }),
                    )
                    .child(format!("#{topic}"))
                    .child(div().text_color(ob.text_dim()).child("×")),
            );
        }
        for (idx, topic) in avoid_topics.into_iter().enumerate() {
            if muted_topics.iter().any(|m| m.eq_ignore_ascii_case(&topic)) {
                continue;
            }
            let clear_topic = topic.clone();
            chips = chips.child(
                div()
                    .id(SharedString::from(format!("moments-clear-avoid-topic-{idx}")))
                    .cursor_pointer()
                    .px(px(7.5))
                    .py(px(2.5))
                    .rounded_full()
                    .bg(ob.bg_control())
                    .hover(|s| s.bg(ob.hover()))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.0))
                    .text_color(ob.text_muted())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.clear_avoided_moment_topic(clear_topic.clone(), cx);
                        }),
                    )
                    .child(format!("- {topic}"))
                    .child(div().text_color(ob.text_dim()).child("×")),
            );
        }
        card = card.child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .child(tr_str(
                            lang,
                            "少看与屏蔽话题（点击 × 恢复）",
                            "Avoided & Muted Topics (click × to restore)",
                        )),
                )
                .child(chips),
        );
    }

    if !muted_authors.is_empty() {
        let mut chips = div().flex().flex_wrap().items_center().gap(px(5.0));
        for (idx, author_id) in muted_authors.into_iter().enumerate() {
            let label = ws
                .state
                .moments
                .resolve_actor(&author_id, is_zh)
                .display_name;
            let unmute_author = author_id.clone();
            chips = chips.child(
                div()
                    .id(SharedString::from(format!("moments-unmute-author-{idx}")))
                    .cursor_pointer()
                    .px(px(7.5))
                    .py(px(2.5))
                    .rounded_full()
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .hover(|s| s.bg(ob.hover()))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.0))
                    .text_color(ob.text_secondary())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.unmute_moment_author(unmute_author.clone(), cx);
                        }),
                    )
                    .child(label)
                    .child(div().text_color(ob.text_dim()).child("×")),
            );
        }
        card = card.child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .child(tr_str(
                            lang,
                            "已屏蔽自动总结的作者（点击 × 恢复）",
                            "Muted Auto-Insight Authors (click × to restore)",
                        )),
                )
                .child(chips),
        );
    }

    card.into_any_element()
}
