//! WeChat-Moments-style Cover Banner, Top-Right Overlapping Avatar, Identity Switcher Popover,
//! Cover Preset/Image Picker, and 1:1 Sidebar-Parity Actor Avatar Renderer.

use fabushi_harness::feed::FeedAuthorKind;
use fabushi_ui_specs::contracts::avatar::AvatarMood;
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::components::avatar::{parse_fabushi_hex_color, render_canonical_bot_avatar};
use crate::components::bloub_avatar::clusters_and_editor::cached_custom_url_render_image;
use crate::components::ui::{notify_caret_activity, render_unified_single_line_input};
use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette, tg_icon_rgba};
use crate::views::stage::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};
use crate::views::stage::rich_meta::resolve_image_source;

use super::editorial_feed_controls::{EditorialFeedDisplayMode, editorial_ime_anchor};
use super::moments_state::{
    MOMENT_COVER_PRESETS, MomentCoverPreset, MomentsEntryContext, MomentsIdentityOption,
    MomentsSubView,
};
use super::shared_widgets::resolve_community_media_url;
use super::state::ActiveCommunityInput;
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
        if let Some(cached) = crate::views::stage::rich_meta::lookup_local_media_path(&fid) {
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
            if let Some(cached) = crate::views::stage::rich_meta::lookup_local_media_path(&fid) {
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

/// Renders any Human, Bot, or SystemEditorial actor avatar with 1:1 ChatSidebar visual parity.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_moment_actor_avatar(
    actor_id: &str,
    actor_kind: FeedAuthorKind,
    display_name: &str,
    avatar_seed: &str,
    avatar_shape: Option<&str>,
    avatar_color: Option<&str>,
    avatar_url: Option<&str>,
    media_base_url: &str,
    size_px: f32,
    radius_px: f32,
    pal: &TdesktopThemePalette,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let dark_scheme = pal.mode.is_dark();

    if actor_kind == FeedAuthorKind::SystemEditorial {
        return div()
            .w(px(size_px))
            .h(px(size_px))
            .flex_shrink_0()
            .rounded(px(radius_px))
            .bg(ob.accent_soft())
            .border_1()
            .border_color(ob.border_hairline())
            .flex()
            .items_center()
            .justify_center()
            .child(openbot_stage_icon(
                OpenBotStageIcon::Sparkles,
                (size_px * 0.48).clamp(14.0, 28.0),
                ob.accent_text(),
            ))
            .into_any_element();
    }

    if let Some(src) = resolve_moment_image_source(media_base_url, avatar_url, None) {
        return div()
            .w(px(size_px))
            .h(px(size_px))
            .flex_shrink_0()
            .rounded(px(radius_px))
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
            .rounded(px(radius_px))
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
        .unwrap_or_else(|| deterministic_color_for_key(if actor_id.is_empty() { display_name } else { actor_id }));
    let initials = compact_avatar_initials(display_name);
    let font_px = (size_px * 0.38).clamp(11.0, 24.0);
    div()
        .w(px(size_px))
        .h(px(size_px))
        .flex_shrink_0()
        .rounded(px(radius_px))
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

/// Paints an atmospheric dark cosmic nebula / scenic cover backdrop with zero external asset dependency.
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

            // Base deep night canvas
            window.paint_quad(gpui::fill(bounds, rgb(base)));

            // Smooth vertical atmospheric depth bands
            let bands = 12usize;
            for idx in 0..bands {
                let t0 = idx as f32 / bands as f32;
                let t1 = (idx + 1) as f32 / bands as f32;
                let band_bounds = Bounds::new(
                    point(px(ox), px(oy + h * t0)),
                    size(px(w), px(h * (t1 - t0) + 1.0)),
                );
                let alpha = (0.12 + 0.42 * (1.0 - (t0 - 0.52).abs() * 1.4).max(0.0)).min(0.65);
                window.paint_quad(gpui::fill(
                    band_bounds,
                    TdesktopThemePalette::rgba_with_alpha(mid, alpha),
                ));
            }

            // Layered cosmic nebula cloud blooms (soft nested elliptical quads)
            let paint_glow = |window: &mut Window, cx: f32, cy: f32, rx: f32, ry: f32, hex: u32, max_a: f32| {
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

            paint_glow(window, ox + w * 0.24, oy + h * 0.34, w * 0.30, h * 0.46, glow_a, 0.20);
            paint_glow(window, ox + w * 0.72, oy + h * 0.28, w * 0.26, h * 0.42, glow_b, 0.20);
            paint_glow(window, ox + w * 0.52, oy + h * 0.74, w * 0.38, h * 0.32, accent, 0.10);

            // Subtle deterministic starfield dots
            let stars: [(f32, f32, f32, f32); 22] = [
                (0.08, 0.18, 1.5, 0.55),
                (0.14, 0.44, 1.2, 0.35),
                (0.19, 0.22, 2.0, 0.75),
                (0.26, 0.62, 1.2, 0.30),
                (0.31, 0.14, 1.6, 0.50),
                (0.37, 0.36, 1.3, 0.40),
                (0.43, 0.24, 2.2, 0.80),
                (0.48, 0.54, 1.2, 0.32),
                (0.55, 0.16, 1.5, 0.60),
                (0.60, 0.40, 1.8, 0.55),
                (0.66, 0.22, 1.3, 0.42),
                (0.71, 0.52, 1.4, 0.38),
                (0.76, 0.15, 2.0, 0.72),
                (0.82, 0.34, 1.4, 0.48),
                (0.88, 0.20, 1.6, 0.60),
                (0.92, 0.46, 1.2, 0.36),
                (0.11, 0.72, 1.2, 0.26),
                (0.28, 0.80, 1.5, 0.28),
                (0.51, 0.78, 1.4, 0.30),
                (0.68, 0.72, 1.6, 0.34),
                (0.85, 0.64, 1.3, 0.28),
                (0.95, 0.12, 1.5, 0.48),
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

            // Bottom subtle dark readability scrim for white Display Name
            let scrim = Bounds::new(
                point(px(ox), px(oy + h * 0.58)),
                size(px(w), px(h * 0.42 + 1.0)),
            );
            window.paint_quad(gpui::fill(
                scrim,
                TdesktopThemePalette::rgba_with_alpha(0x000000, 0.32),
            ));
        },
    )
    .size_full()
    .into_any_element()
}

/// Renders the WeChat-Moments-style top Cover Banner + overlapping top-right Avatar, Display Name,
/// Global Identity Switcher (`切换身份 ▾`), Bio line, and attached Switcher/Cover popovers.
pub(super) fn render_moments_cover_banner(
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

    let in_album = matches!(moments.sub_view, MomentsSubView::ProfileAlbum { .. });
    let header_actor = moments.header_actor(is_zh);
    let active_identity = moments.active_identity(is_zh);
    let can_edit_profile = moments.is_controlled_actor(&header_actor.actor_id);
    let is_global_mode = matches!(moments.entry_context, MomentsEntryContext::Global);
    let show_identity_switcher = is_global_mode && !moments.identities.is_empty();

    let cover_preset = moments.cover_preset_for_actor(&header_actor.actor_id);
    let cover_img_src = moments
        .cover_image_url_for_actor(&header_actor.actor_id)
        .and_then(|u| resolve_moment_image_source(&ws.media_base_url, Some(u), None));
    let bio_text = moments.bio_for_actor(&header_actor.actor_id, &header_actor.bio);

    let banner_h = if docked { 164.0 } else { 216.0 };
    let avatar_sz = if docked { 56.0 } else { 64.0 };
    let avatar_overlap = 18.0;
    let side_pad = if docked { 14.0 } else { 20.0 };

    let pill_bg = TdesktopThemePalette::rgba_with_alpha(0x000000, 0.36);
    let pill_hover = TdesktopThemePalette::rgba_with_alpha(0x000000, 0.56);
    let pill_active = TdesktopThemePalette::rgba_with_alpha(0x007CF7, 0.72);
    let white_rgba: Rgba = rgb(0xFFFFFF);

    // Top-left floating bar: back button in Profile Album + `[| ]` dock toggle.
    let top_left_bar = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .when(in_album, |row| {
            row.child(
                div()
                    .id("moments-album-back-btn")
                    .cursor_pointer()
                    .h(px(28.0))
                    .px(px(10.0))
                    .rounded_full()
                    .bg(pill_bg)
                    .hover(move |s| s.bg(pill_hover))
                    .flex()
                    .items_center()
                    .gap(px(3.0))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xFFFFFF))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.return_to_moments_feed(cx);
                        }),
                    )
                    .child(tr_str(lang, "‹ 返回动态", "‹ Back")),
            )
        })
        .child(
            div()
                .id(if docked {
                    "moments-undock-btn"
                } else {
                    "moments-dock-btn"
                })
                .cursor_pointer()
                .w(px(28.0))
                .h(px(28.0))
                .rounded_full()
                .bg(pill_bg)
                .hover(move |s| s.bg(pill_hover))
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
                    15.0,
                    white_rgba,
                )),
        );

    // Top-right floating icon controls: Refresh, Editorial Brief/Controls, Camera Compose.
    let controls_open = ed.controls_open;
    let composer_open = moments.composer_open;
    let top_right_bar = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(
            div()
                .id(if docked {
                    "moments-refresh-btn-docked"
                } else {
                    "moments-refresh-btn-standalone"
                })
                .cursor_pointer()
                .w(px(28.0))
                .h(px(28.0))
                .rounded_full()
                .bg(pill_bg)
                .hover(move |s| s.bg(pill_hover))
                .when(moments.is_syncing, |el| el.opacity(0.6))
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
                    13.5,
                    white_rgba,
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
                .w(px(28.0))
                .h(px(28.0))
                .rounded_full()
                .bg(if controls_open { pill_active } else { pill_bg })
                .hover(move |s| s.bg(if controls_open { pill_active } else { pill_hover }))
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
                    14.0,
                    white_rgba,
                )),
        )
        .child(
            div()
                .id(if docked {
                    "moments-compose-btn-docked"
                } else {
                    "moments-compose-btn-standalone"
                })
                .cursor_pointer()
                .w(px(28.0))
                .h(px(28.0))
                .rounded_full()
                .bg(if composer_open {
                    pill_active
                } else {
                    pill_bg
                })
                .hover(move |s| {
                    s.bg(if composer_open {
                        pill_active
                    } else {
                        pill_hover
                    })
                })
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_moment_composer(cx);
                    }),
                )
                .child(tg_icon_rgba(IconName::Camera, 14.5, white_rgba)),
        );

    let header_avatar = render_moment_actor_avatar(
        &header_actor.actor_id,
        header_actor.actor_kind,
        &header_actor.display_name,
        &header_actor.avatar_seed,
        header_actor.avatar_shape.as_deref(),
        header_actor.avatar_color.as_deref(),
        header_actor.avatar_url.as_deref(),
        &ws.media_base_url,
        avatar_sz - 4.0,
        6.0,
        &pal,
    );

    let header_actor_id_click = header_actor.actor_id.clone();

    // Bottom-right WeChat signature seam: Name + (切换身份 ▾ in Global mode / Bot badge in Bot mode) + overlapping rounded-square Avatar.
    let overlapping_identity_cluster = div()
        .absolute()
        .right(px(side_pad))
        .top(px(banner_h - avatar_sz + avatar_overlap))
        .flex()
        .items_start()
        .gap(px(10.0))
        .child(
            div()
                .pt(px(if docked { 10.0 } else { 14.0 }))
                .flex()
                .flex_col()
                .items_end()
                .gap(px(4.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .when(show_identity_switcher, |row| {
                            row.child(
                                div()
                                    .id("moments-identity-switcher-trigger")
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(2.5))
                                    .rounded_full()
                                    .bg(if moments.identity_switcher_open {
                                        pill_active
                                    } else {
                                        TdesktopThemePalette::rgba_with_alpha(0x000000, 0.50)
                                    })
                                    .border_1()
                                    .border_color(TdesktopThemePalette::rgba_with_alpha(
                                        0xFFFFFF, 0.24,
                                    ))
                                    .hover(move |s| s.bg(pill_active))
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.toggle_moment_identity_switcher(cx);
                                        }),
                                    )
                                    .child(tr_str(lang, "切换身份 ▾", "Switch ▾")),
                            )
                        })
                        .when(!show_identity_switcher && header_actor.is_bot(), |row| {
                            row.child(
                                div()
                                    .px(px(6.5))
                                    .py(px(1.5))
                                    .rounded_full()
                                    .bg(TdesktopThemePalette::rgba_with_alpha(0x007CF7, 0.52))
                                    .border_1()
                                    .border_color(TdesktopThemePalette::rgba_with_alpha(
                                        0xFFFFFF, 0.22,
                                    ))
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .child("Bot"),
                            )
                        })
                        .child(
                            div()
                                .id("moments-header-name-btn")
                                .cursor_pointer()
                                .max_w(px(if docked { 150.0 } else { 240.0 }))
                                .truncate()
                                .text_size(px(if docked { 14.5 } else { 16.5 }))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(0xFFFFFF))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener({
                                        let aid = header_actor_id_click.clone();
                                        move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            if matches!(
                                                this.state.moments.sub_view,
                                                MomentsSubView::Feed
                                            ) {
                                                this.open_moment_profile_album(aid.clone(), cx);
                                            }
                                        }
                                    }),
                                )
                                .child(header_actor.display_name.clone()),
                        ),
                ),
        )
        .child(
            div()
                .id("moments-header-avatar-btn")
                .relative()
                .cursor_pointer()
                .w(px(avatar_sz))
                .h(px(avatar_sz))
                .rounded(px(8.0))
                .bg(ob.bg_canvas())
                .border_2()
                .border_color(ob.bg_canvas())
                .flex()
                .items_center()
                .justify_center()
                .overflow_hidden()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        if matches!(this.state.moments.sub_view, MomentsSubView::Feed) {
                            this.open_moment_profile_album(header_actor_id_click.clone(), cx);
                        } else if can_edit_profile {
                            this.toggle_moment_cover_picker(cx);
                        }
                    }),
                )
                .child(header_avatar),
        );

    // Cover background canvas or custom photo
    let cover_backdrop = div()
        .id("moments-cover-banner")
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
                .relative()
                .size_full()
                .child(img(src).size_full().object_fit(ObjectFit::Cover))
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .h(px(banner_h * 0.45))
                        .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.36)),
                )
                .into_any_element()
        } else {
            render_preset_cover_canvas(cover_preset)
        })
        // Top overlay floating controls
        .child(
            div()
                .absolute()
                .top(px(10.0))
                .left(px(12.0))
                .right(px(12.0))
                .flex()
                .items_center()
                .justify_between()
                .child(top_left_bar)
                .child(top_right_bar),
        )
        // Subtle cover-edit chip at bottom-left when controllable
        .when(can_edit_profile, |el| {
            el.child(
                div()
                    .absolute()
                    .left(px(12.0))
                    .bottom(px(10.0))
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded_full()
                    .bg(TdesktopThemePalette::rgba_with_alpha(0x000000, 0.28))
                    .text_size(px(10.5))
                    .text_color(TdesktopThemePalette::rgba_with_alpha(0xFFFFFF, 0.72))
                    .child(tr_str(lang, "更换封面", "Cover")),
            )
        });

    // Bio / signature row sitting right underneath the overlapping avatar
    let bio_focused = ws.state.active_input == ActiveCommunityInput::MomentProfileBio;
    let bio_section: AnyElement = if moments.editing_bio && can_edit_profile {
        let anchor = editorial_ime_anchor(mode);
        let preedit = ws.state.ime_preedit.as_deref();
        div()
            .w_full()
            .pt(px(avatar_overlap + 6.0))
            .px(px(side_pad))
            .pb(px(8.0))
            .flex()
            .items_center()
            .justify_end()
            .gap(px(6.0))
            .child(
                div()
                    .id("moments-bio-input-box")
                    .flex_1()
                    .max_w(px(if docked { 260.0 } else { 360.0 }))
                    .px(px(9.0))
                    .py(px(5.0))
                    .rounded(px(7.0))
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
                            this.focus_editorial_input(ActiveCommunityInput::MomentProfileBio, cx);
                        }),
                    )
                    .child(render_unified_single_line_input(
                        &moments.bio_draft,
                        if bio_focused { preedit } else { None },
                        tr_str(lang, "输入个性签名…", "Write a short bio…"),
                        bio_focused,
                        false,
                        false,
                        12.0,
                        anchor,
                        &pal,
                    )),
            )
            .child(
                div()
                    .id("moments-bio-save-btn")
                    .cursor_pointer()
                    .px(px(9.0))
                    .py(px(4.5))
                    .rounded(px(6.0))
                    .bg(ob.accent())
                    .hover(|s| s.bg(ob.accent_hover()))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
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
                    .px(px(6.0))
                    .py(px(4.5))
                    .rounded(px(6.0))
                    .hover(|s| s.bg(ob.hover()))
                    .text_size(px(12.0))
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
            .into_any_element()
    } else {
        let display_bio = if !bio_text.is_empty() {
            Some(bio_text)
        } else if in_album && can_edit_profile {
            Some(tr_str(lang, "点击添加个性签名…", "Add a bio…").to_string())
        } else {
            None
        };
        div()
            .w_full()
            .pt(px(avatar_overlap + 6.0))
            .px(px(side_pad))
            .pb(px(10.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                // Left compact context hint (when in Bot docked mode or Profile Album)
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .when(in_album, |row| {
                        row.child(
                            div()
                                .text_size(px(11.5))
                                .text_color(ob.text_dim())
                                .child(if is_zh {
                                    format!("{} 的动态相册", header_actor.display_name)
                                } else {
                                    format!("{}'s Moments", header_actor.display_name)
                                }),
                        )
                    }),
            )
            .when_some(display_bio, |row, bio_str| {
                let is_placeholder = moments
                    .bio_for_actor(&header_actor.actor_id, &header_actor.bio)
                    .is_empty();
                row.child(
                    div()
                        .id("moments-header-bio-text")
                        .max_w(px(if docked { 260.0 } else { 380.0 }))
                        .truncate()
                        .text_size(px(12.0))
                        .text_color(if is_placeholder {
                            ob.text_dim()
                        } else {
                            ob.text_muted()
                        })
                        .when(can_edit_profile, |el| {
                            el.cursor_pointer()
                                .hover(|s| s.text_color(ob.text_secondary()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.begin_edit_moment_bio(cx);
                                    }),
                                )
                        })
                        .child(bio_str),
                )
            })
            .into_any_element()
    };

    let mut wrapper = div()
        .relative()
        .w_full()
        .flex()
        .flex_col()
        .child(cover_backdrop)
        .child(overlapping_identity_cluster)
        .child(bio_section);

    // Inline dropdown popover: Identity Switcher (Global mode)
    if moments.identity_switcher_open && show_identity_switcher {
        wrapper = wrapper.child(render_moments_identity_switcher_popover(
            ws,
            &active_identity,
            docked,
            cx,
        ));
    }

    // Inline dropdown popover: Cover Preset / Custom Image Picker
    if moments.cover_picker_open && can_edit_profile {
        wrapper = wrapper.child(render_moments_cover_picker_popover(
            ws,
            &header_actor,
            cover_preset.id,
            docked,
            cx,
        ));
    }

    wrapper.into_any_element()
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
            28.0,
            6.0,
            &pal,
        );
        list = list.child(
            div()
                .id(SharedString::from(format!("moments-ident-opt-{idx}")))
                .cursor_pointer()
                .w_full()
                .px(px(9.0))
                .py(px(6.5))
                .rounded(px(8.0))
                .bg(if is_selected {
                    ob.accent_soft()
                } else {
                    TdesktopThemePalette::rgba_with_alpha(0x000000, 0.0)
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
                        .gap(px(8.0))
                        .child(avatar_el)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .font_weight(if is_selected {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(ob.text_primary())
                                        .child(ident.display_name.clone()),
                                )
                                .child(
                                    div()
                                        .px(px(5.0))
                                        .py(px(1.0))
                                        .rounded(px(4.0))
                                        .bg(if ident.is_bot() {
                                            ob.accent_soft()
                                        } else {
                                            ob.bg_control()
                                        })
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if ident.is_bot() {
                                            ob.accent_text()
                                        } else {
                                            ob.text_muted()
                                        })
                                        .child(if ident.is_bot() {
                                            "Bot"
                                        } else {
                                            tr_str(lang, "本人", "Me")
                                        }),
                                ),
                        ),
                )
                .when(is_selected, |row| {
                    row.child(openbot_stage_icon(
                        OpenBotStageIcon::Check,
                        13.5,
                        ob.accent_text(),
                    ))
                }),
        );
    }

    div()
        .id("moments-identity-switcher-popover")
        .mx(px(if docked { 12.0 } else { 20.0 }))
        .mb(px(10.0))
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
                            "Switch Moments Identity (You / Bots)",
                        )),
                )
                .child(
                    div()
                        .id("moments-ident-switcher-close")
                        .cursor_pointer()
                        .px(px(5.0))
                        .rounded(px(5.0))
                        .hover(|s| s.bg(ob.hover()))
                        .text_size(px(12.0))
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
                .px(px(9.0))
                .py(px(5.0))
                .rounded(px(8.0))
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
                        .w(px(10.0))
                        .h(px(10.0))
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
        .mx(px(if docked { 12.0 } else { 20.0 }))
        .mb(px(10.0))
        .p(px(11.0))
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
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(tr_str(lang, "个性化封面与签名", "Customize Cover & Bio")),
                )
                .child(
                    div()
                        .id("moments-cover-picker-close")
                        .cursor_pointer()
                        .px(px(5.0))
                        .rounded(px(5.0))
                        .hover(|s| s.bg(ob.hover()))
                        .text_size(px(12.0))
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
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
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
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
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
                        .child(tr_str(lang, "编辑签名", "Edit Bio")),
                )
                .when(has_custom_cover, |row| {
                    row.child(
                        div()
                            .id("moments-cover-clear-btn")
                            .cursor_pointer()
                            .px(px(9.0))
                            .py(px(5.0))
                            .rounded(px(7.0))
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
