//! Rich contextual category/entity icon badges for the Muse-style Fabushi Editorial Feed (`动态`).
//!
//! Renders crisp layered `34×34` (standalone) / `30×30` (docked) squircle vector badges for all
//! 12 [`FeedIconKind`] variants with theme-aware tinted depth across dark and light palettes,
//! replacing flat monochrome glyphs or bare text emoji without touching `IconName::ALL`.

use fabushi_harness::feed::{FeedIconKind, FeedSeverity};
use gpui::prelude::FluentBuilder;
use gpui::*;

use fabushi_desktop_ui::theme::TdesktopThemePalette;

/// Resolved multi-tone palette for a contextual [`FeedIconKind`] badge tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeedIconBadgePalette {
    pub tile_bg: u32,
    pub tile_border: u32,
    pub fg_primary: u32,
    pub fg_secondary: u32,
    pub accent_dot: u32,
}

/// Returns the dark- or light-theme color specification for each [`FeedIconKind`].
pub const fn icon_badge_palette(kind: FeedIconKind, is_dark: bool) -> FeedIconBadgePalette {
    if is_dark {
        match kind {
            // Cool slate-blue cloud/server tile (Muse Card 1)
            FeedIconKind::CloudServer => FeedIconBadgePalette {
                tile_bg: 0x1A283D,
                tile_border: 0x2B4366,
                fg_primary: 0x7CC4FA,
                fg_secondary: 0x3B82F6,
                accent_dot: 0x38BDF8,
            },
            // Warm bronze/amber policy shield tile (Muse Card 2)
            FeedIconKind::ShieldPolicy => FeedIconBadgePalette {
                tile_bg: 0x322416,
                tile_border: 0x563D22,
                fg_primary: 0xFBBF24,
                fg_secondary: 0xD97706,
                accent_dot: 0xF59E0B,
            },
            // Slate-indigo billing/payment card tile (Muse Card 3)
            FeedIconKind::BillingCard => FeedIconBadgePalette {
                tile_bg: 0x21243C,
                tile_border: 0x39406B,
                fg_primary: 0xA5B4FC,
                fg_secondary: 0x6366F1,
                accent_dot: 0x818CF8,
            },
            // Coral-crimson calendar deadline tile
            FeedIconKind::CalendarDeadline => FeedIconBadgePalette {
                tile_bg: 0x341D22,
                tile_border: 0x5B2E38,
                fg_primary: 0xFDA4AF,
                fg_secondary: 0xEF4444,
                accent_dot: 0xF26D63,
            },
            // Amber-rose workflow / blocker alert tile
            FeedIconKind::WorkflowAlert => FeedIconBadgePalette {
                tile_bg: 0x362019,
                tile_border: 0x5E3628,
                fg_primary: 0xFDBA74,
                fg_secondary: 0xF97316,
                accent_dot: 0xFB923C,
            },
            // Deep emerald-cyan git / deploy tile
            FeedIconKind::GitDeploy => FeedIconBadgePalette {
                tile_bg: 0x152E28,
                tile_border: 0x245246,
                fg_primary: 0x6EE7B7,
                fg_secondary: 0x10B981,
                accent_dot: 0x34D399,
            },
            // Sky-blue mail / notice tile
            FeedIconKind::MailNotice => FeedIconBadgePalette {
                tile_bg: 0x162A3E,
                tile_border: 0x264A6D,
                fg_primary: 0x7DD3FC,
                fg_secondary: 0x0EA5E9,
                accent_dot: 0x38BDF8,
            },
            // Violet-blue AI bot thread tile
            FeedIconKind::BotThread => FeedIconBadgePalette {
                tile_bg: 0x261F42,
                tile_border: 0x433673,
                fg_primary: 0xC4B5FD,
                fg_secondary: 0x8B5CF6,
                accent_dot: 0xA78BFA,
            },
            // Deep teal globe / market news tile
            FeedIconKind::MarketNews => FeedIconBadgePalette {
                tile_bg: 0x142D32,
                tile_border: 0x214F58,
                fg_primary: 0x5EEAD4,
                fg_secondary: 0x14B8A6,
                accent_dot: 0x2DD4BF,
            },
            // Crisp indigo checklist task tile
            FeedIconKind::ChecklistTask => FeedIconBadgePalette {
                tile_bg: 0x1E2242,
                tile_border: 0x363D73,
                fg_primary: 0xA5B4FC,
                fg_secondary: 0x6366F1,
                accent_dot: 0x818CF8,
            },
            // Warm gold security key / connector auth tile
            FeedIconKind::SecurityKey => FeedIconBadgePalette {
                tile_bg: 0x322614,
                tile_border: 0x574220,
                fg_primary: 0xFDE68A,
                fg_secondary: 0xF59E0B,
                accent_dot: 0xFBBF24,
            },
            // Sapphire sparkle insight tile
            FeedIconKind::SparkleInsight => FeedIconBadgePalette {
                tile_bg: 0x182740,
                tile_border: 0x2A456E,
                fg_primary: 0x93C5FD,
                fg_secondary: 0x3B82F6,
                accent_dot: 0x60A5FA,
            },
        }
    } else {
        match kind {
            FeedIconKind::CloudServer => FeedIconBadgePalette {
                tile_bg: 0xE6F1FC,
                tile_border: 0xC4DEF8,
                fg_primary: 0x1D6FD1,
                fg_secondary: 0x3B82F6,
                accent_dot: 0x0284C7,
            },
            FeedIconKind::ShieldPolicy => FeedIconBadgePalette {
                tile_bg: 0xFDF2DC,
                tile_border: 0xF5D9A6,
                fg_primary: 0xB45309,
                fg_secondary: 0xD97706,
                accent_dot: 0xD97706,
            },
            FeedIconKind::BillingCard => FeedIconBadgePalette {
                tile_bg: 0xECEEFE,
                tile_border: 0xCFD5FC,
                fg_primary: 0x4338CA,
                fg_secondary: 0x6366F1,
                accent_dot: 0x4F46E5,
            },
            FeedIconKind::CalendarDeadline => FeedIconBadgePalette {
                tile_bg: 0xFDE9EC,
                tile_border: 0xF9C6CE,
                fg_primary: 0xC81E3A,
                fg_secondary: 0xEF4444,
                accent_dot: 0xDC2626,
            },
            FeedIconKind::WorkflowAlert => FeedIconBadgePalette {
                tile_bg: 0xFEEFE6,
                tile_border: 0xFBD2BA,
                fg_primary: 0xC2410C,
                fg_secondary: 0xEA580C,
                accent_dot: 0xEA580C,
            },
            FeedIconKind::GitDeploy => FeedIconBadgePalette {
                tile_bg: 0xE2F7F0,
                tile_border: 0xB8EBD9,
                fg_primary: 0x047857,
                fg_secondary: 0x10B981,
                accent_dot: 0x059669,
            },
            FeedIconKind::MailNotice => FeedIconBadgePalette {
                tile_bg: 0xE3F3FE,
                tile_border: 0xBDE0FB,
                fg_primary: 0x0369A1,
                fg_secondary: 0x0EA5E9,
                accent_dot: 0x0284C7,
            },
            FeedIconKind::BotThread => FeedIconBadgePalette {
                tile_bg: 0xF0EBFE,
                tile_border: 0xD9CCFC,
                fg_primary: 0x6D28D9,
                fg_secondary: 0x8B5CF6,
                accent_dot: 0x7C3AED,
            },
            FeedIconKind::MarketNews => FeedIconBadgePalette {
                tile_bg: 0xE0F6F7,
                tile_border: 0xB5E8EB,
                fg_primary: 0x0F766E,
                fg_secondary: 0x14B8A6,
                accent_dot: 0x0D9488,
            },
            FeedIconKind::ChecklistTask => FeedIconBadgePalette {
                tile_bg: 0xEAEDFE,
                tile_border: 0xC9D1FC,
                fg_primary: 0x4338CA,
                fg_secondary: 0x6366F1,
                accent_dot: 0x4F46E5,
            },
            FeedIconKind::SecurityKey => FeedIconBadgePalette {
                tile_bg: 0xFEF4DC,
                tile_border: 0xF7DFA0,
                fg_primary: 0xB45309,
                fg_secondary: 0xD97706,
                accent_dot: 0xD97706,
            },
            FeedIconKind::SparkleInsight => FeedIconBadgePalette {
                tile_bg: 0xE6F0FF,
                tile_border: 0xC2D9FD,
                fg_primary: 0x1D4ED8,
                fg_secondary: 0x3B82F6,
                accent_dot: 0x2563EB,
            },
        }
    }
}

fn stroke_pts(
    window: &mut Window,
    origin: Point<Pixels>,
    scale: f32,
    stroke_px: f32,
    pts: &[(f32, f32)],
    color: Rgba,
) {
    if pts.len() < 2 {
        return;
    }
    let ox = f32::from(origin.x);
    let oy = f32::from(origin.y);
    let mut b = PathBuilder::stroke(px(stroke_px));
    for (idx, &(x, y)) in pts.iter().enumerate() {
        let p = point(px(ox + x * scale), px(oy + y * scale));
        if idx == 0 {
            b.move_to(p);
        } else {
            b.line_to(p);
        }
    }
    if let Ok(path) = b.build() {
        window.paint_path(path, color);
    }
}

fn fill_pts(
    window: &mut Window,
    origin: Point<Pixels>,
    scale: f32,
    pts: &[(f32, f32)],
    color: Rgba,
) {
    if pts.len() < 3 {
        return;
    }
    let ox = f32::from(origin.x);
    let oy = f32::from(origin.y);
    let mut b = PathBuilder::fill();
    for (idx, &(x, y)) in pts.iter().enumerate() {
        let p = point(px(ox + x * scale), px(oy + y * scale));
        if idx == 0 {
            b.move_to(p);
        } else {
            b.line_to(p);
        }
    }
    b.close();
    if let Ok(path) = b.build() {
        window.paint_path(path, color);
    }
}

fn paint_feed_entity_vector(
    kind: FeedIconKind,
    window: &mut Window,
    bounds: Bounds<Pixels>,
    spec: FeedIconBadgePalette,
) {
    let o = bounds.origin;
    let s = f32::from(bounds.size.width).min(f32::from(bounds.size.height)) / 24.0;
    let w = (1.75 * s).max(1.25);
    let fg: Rgba = rgb(spec.fg_primary).into();
    let sec: Rgba = rgb(spec.fg_secondary).into();
    let mut soft_fill: Rgba = rgb(spec.fg_secondary).into();
    soft_fill.a = 0.28;
    let dot: Rgba = rgb(spec.accent_dot).into();

    match kind {
        FeedIconKind::CloudServer => {
            // Layered server-box chassis + top status bay + LED indicator
            fill_pts(
                window,
                o,
                s,
                &[(4.0, 4.5), (20.0, 4.5), (20.0, 10.5), (4.0, 10.5)],
                soft_fill,
            );
            fill_pts(
                window,
                o,
                s,
                &[(4.0, 13.5), (20.0, 13.5), (20.0, 19.5), (4.0, 19.5)],
                soft_fill,
            );
            stroke_pts(
                window,
                o,
                s,
                w,
                &[
                    (5.0, 4.5),
                    (19.0, 4.5),
                    (20.0, 5.5),
                    (20.0, 9.5),
                    (19.0, 10.5),
                    (5.0, 10.5),
                    (4.0, 9.5),
                    (4.0, 5.5),
                    (5.0, 4.5),
                ],
                fg,
            );
            stroke_pts(
                window,
                o,
                s,
                w,
                &[
                    (5.0, 13.5),
                    (19.0, 13.5),
                    (20.0, 14.5),
                    (20.0, 18.5),
                    (19.0, 19.5),
                    (5.0, 19.5),
                    (4.0, 18.5),
                    (4.0, 14.5),
                    (5.0, 13.5),
                ],
                fg,
            );
            // Status LEDs + horizontal vent slots
            fill_pts(
                window,
                o,
                s,
                &[(6.8, 6.6), (8.6, 6.6), (8.6, 8.4), (6.8, 8.4)],
                dot,
            );
            fill_pts(
                window,
                o,
                s,
                &[(6.8, 15.6), (8.6, 15.6), (8.6, 17.4), (6.8, 17.4)],
                dot,
            );
            stroke_pts(window, o, s, w * 0.9, &[(11.5, 7.5), (17.2, 7.5)], fg);
            stroke_pts(window, o, s, w * 0.9, &[(11.5, 16.5), (17.2, 16.5)], fg);
        }
        FeedIconKind::ShieldPolicy => {
            // Layered bronze shield with inner verification check / policy seal
            let shield = [
                (12.0, 2.8),
                (19.2, 5.6),
                (19.2, 11.8),
                (17.2, 16.8),
                (12.0, 21.0),
                (6.8, 16.8),
                (4.8, 11.8),
                (4.8, 5.6),
                (12.0, 2.8),
            ];
            fill_pts(window, o, s, &shield, soft_fill);
            stroke_pts(window, o, s, w, &shield, fg);
            stroke_pts(
                window,
                o,
                s,
                w * 1.05,
                &[(8.8, 12.2), (11.1, 14.5), (15.6, 9.6)],
                fg,
            );
        }
        FeedIconKind::BillingCard => {
            // Rounded payment card with dark magnetic stripe & luminous chip
            let card = [
                (4.2, 5.5),
                (19.8, 5.5),
                (21.0, 6.7),
                (21.0, 17.3),
                (19.8, 18.5),
                (4.2, 18.5),
                (3.0, 17.3),
                (3.0, 6.7),
                (4.2, 5.5),
            ];
            fill_pts(window, o, s, &card, soft_fill);
            fill_pts(
                window,
                o,
                s,
                &[(3.3, 8.6), (20.7, 8.6), (20.7, 11.2), (3.3, 11.2)],
                sec,
            );
            stroke_pts(window, o, s, w, &card, fg);
            fill_pts(
                window,
                o,
                s,
                &[(6.0, 13.6), (9.8, 13.6), (9.8, 16.0), (6.0, 16.0)],
                fg,
            );
            stroke_pts(window, o, s, w * 0.85, &[(12.8, 15.0), (17.8, 15.0)], fg);
        }
        FeedIconKind::CalendarDeadline => {
            // Mini calendar with filled crimson header bar and crisp date marks
            fill_pts(
                window,
                o,
                s,
                &[(4.0, 5.5), (20.0, 5.5), (20.0, 9.8), (4.0, 9.8)],
                sec,
            );
            stroke_pts(
                window,
                o,
                s,
                w,
                &[
                    (5.2, 5.5),
                    (18.8, 5.5),
                    (20.0, 6.7),
                    (20.0, 18.8),
                    (18.8, 20.0),
                    (5.2, 20.0),
                    (4.0, 18.8),
                    (4.0, 6.7),
                    (5.2, 5.5),
                ],
                fg,
            );
            stroke_pts(window, o, s, w, &[(8.5, 3.0), (8.5, 6.5)], fg);
            stroke_pts(window, o, s, w, &[(15.5, 3.0), (15.5, 6.5)], fg);
            fill_pts(
                window,
                o,
                s,
                &[(8.0, 13.0), (11.2, 13.0), (11.2, 16.2), (8.0, 16.2)],
                fg,
            );
            stroke_pts(window, o, s, w * 0.9, &[(13.5, 14.6), (16.8, 14.6)], fg);
        }
        FeedIconKind::WorkflowAlert => {
            // Warning triangle with inner exclamation mark
            let tri = [(12.0, 3.6), (20.6, 19.2), (3.4, 19.2), (12.0, 3.6)];
            fill_pts(window, o, s, &tri, soft_fill);
            stroke_pts(window, o, s, w, &tri, fg);
            stroke_pts(window, o, s, w * 1.1, &[(12.0, 9.2), (12.0, 13.8)], fg);
            fill_pts(
                window,
                o,
                s,
                &[(11.0, 15.6), (13.0, 15.6), (13.0, 17.6), (11.0, 17.6)],
                fg,
            );
        }
        FeedIconKind::GitDeploy => {
            // Crisp git branch & merge nodes
            stroke_pts(window, o, s, w, &[(7.5, 6.5), (7.5, 17.5)], fg);
            stroke_pts(
                window,
                o,
                s,
                w,
                &[(16.5, 8.5), (16.5, 12.0), (13.5, 14.5), (7.5, 14.5)],
                fg,
            );
            for (cx, cy) in [(7.5_f32, 5.5_f32), (7.5, 18.5), (16.5, 7.2)] {
                fill_pts(
                    window,
                    o,
                    s,
                    &[
                        (cx - 2.1, cy - 2.1),
                        (cx + 2.1, cy - 2.1),
                        (cx + 2.1, cy + 2.1),
                        (cx - 2.1, cy + 2.1),
                    ],
                    dot,
                );
            }
        }
        FeedIconKind::MailNotice => {
            let env = [
                (4.0, 5.8),
                (20.0, 5.8),
                (20.8, 6.8),
                (20.8, 17.2),
                (20.0, 18.2),
                (4.0, 18.2),
                (3.2, 17.2),
                (3.2, 6.8),
                (4.0, 5.8),
            ];
            fill_pts(window, o, s, &env, soft_fill);
            stroke_pts(window, o, s, w, &env, fg);
            stroke_pts(
                window,
                o,
                s,
                w,
                &[(4.0, 7.2), (12.0, 13.2), (20.0, 7.2)],
                fg,
            );
        }
        FeedIconKind::BotThread => {
            let bubble = [
                (5.2, 4.5),
                (18.8, 4.5),
                (20.2, 5.9),
                (20.2, 15.2),
                (18.8, 16.6),
                (9.6, 16.6),
                (5.4, 20.2),
                (6.0, 16.6),
                (5.2, 16.6),
                (3.8, 15.2),
                (3.8, 5.9),
                (5.2, 4.5),
            ];
            fill_pts(window, o, s, &bubble, soft_fill);
            stroke_pts(window, o, s, w, &bubble, fg);
            fill_pts(
                window,
                o,
                s,
                &[(8.3, 9.6), (10.3, 9.6), (10.3, 11.6), (8.3, 11.6)],
                fg,
            );
            fill_pts(
                window,
                o,
                s,
                &[(13.7, 9.6), (15.7, 9.6), (15.7, 11.6), (13.7, 11.6)],
                fg,
            );
        }
        FeedIconKind::MarketNews => {
            // Crisp globe + meridian rings
            let ring = [
                (12.0, 3.2),
                (17.5, 5.2),
                (20.6, 10.2),
                (20.6, 13.8),
                (17.5, 18.8),
                (12.0, 20.8),
                (6.5, 18.8),
                (3.4, 13.8),
                (3.4, 10.2),
                (6.5, 5.2),
                (12.0, 3.2),
            ];
            fill_pts(window, o, s, &ring, soft_fill);
            stroke_pts(window, o, s, w, &ring, fg);
            stroke_pts(window, o, s, w * 0.85, &[(3.8, 12.0), (20.2, 12.0)], fg);
            stroke_pts(
                window,
                o,
                s,
                w * 0.85,
                &[(12.0, 3.5), (15.0, 8.2), (15.0, 15.8), (12.0, 20.5)],
                fg,
            );
            stroke_pts(
                window,
                o,
                s,
                w * 0.85,
                &[(12.0, 3.5), (9.0, 8.2), (9.0, 15.8), (12.0, 20.5)],
                fg,
            );
        }
        FeedIconKind::ChecklistTask => {
            let box_pts = [
                (5.2, 3.8),
                (18.8, 3.8),
                (20.0, 5.0),
                (20.0, 19.0),
                (18.8, 20.2),
                (5.2, 20.2),
                (4.0, 19.0),
                (4.0, 5.0),
                (5.2, 3.8),
            ];
            fill_pts(window, o, s, &box_pts, soft_fill);
            stroke_pts(window, o, s, w, &box_pts, fg);
            stroke_pts(
                window,
                o,
                s,
                w * 0.95,
                &[(7.2, 9.2), (8.8, 10.8), (11.4, 7.8)],
                fg,
            );
            stroke_pts(window, o, s, w * 0.9, &[(13.2, 9.4), (17.2, 9.4)], fg);
            stroke_pts(
                window,
                o,
                s,
                w * 0.95,
                &[(7.2, 14.8), (8.8, 16.4), (11.4, 13.4)],
                fg,
            );
            stroke_pts(window, o, s, w * 0.9, &[(13.2, 15.0), (17.2, 15.0)], fg);
        }
        FeedIconKind::SecurityKey => {
            // Key ring head + shaft + notched teeth
            let head = [
                (8.6, 5.4),
                (11.8, 6.8),
                (12.6, 10.0),
                (11.4, 13.0),
                (8.2, 13.8),
                (5.0, 12.4),
                (4.2, 9.2),
                (5.4, 6.2),
                (8.6, 5.4),
            ];
            fill_pts(window, o, s, &head, soft_fill);
            stroke_pts(window, o, s, w, &head, fg);
            stroke_pts(window, o, s, w, &[(12.2, 10.6), (20.2, 18.6)], fg);
            stroke_pts(window, o, s, w, &[(16.2, 14.6), (18.4, 12.4)], fg);
            stroke_pts(window, o, s, w, &[(18.6, 17.0), (20.6, 15.0)], fg);
        }
        FeedIconKind::SparkleInsight => {
            let star = [
                (12.0, 3.2),
                (14.3, 9.7),
                (20.8, 12.0),
                (14.3, 14.3),
                (12.0, 20.8),
                (9.7, 14.3),
                (3.2, 12.0),
                (9.7, 9.7),
                (12.0, 3.2),
            ];
            fill_pts(window, o, s, &star, soft_fill);
            stroke_pts(window, o, s, w, &star, fg);
            fill_pts(
                window,
                o,
                s,
                &[(17.8, 4.0), (19.6, 5.8), (17.8, 7.6), (16.0, 5.8)],
                dot,
            );
        }
    }
}

/// Renders a layered Muse-grade contextual category/entity icon badge with an optional unread dot.
pub fn render_editorial_icon_badge(
    icon_kind: FeedIconKind,
    severity: FeedSeverity,
    is_unread: bool,
    docked: bool,
    pal: &TdesktopThemePalette,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let is_dark = pal.mode.is_dark();
    let spec = icon_badge_palette(icon_kind, is_dark);
    let tile_px = if docked { 30.0 } else { 34.0 };
    let icon_px = if docked { 17.5 } else { 20.0 };
    let radius_px = if docked { 9.0 } else { 10.5 };

    let unread_dot_color: Rgba = match severity {
        FeedSeverity::Urgent => rgb(0xF26D63).into(),
        FeedSeverity::High => ob.warning(),
        FeedSeverity::Normal | FeedSeverity::Info => ob.accent(),
    };

    let vec_canvas = canvas(
        |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            paint_feed_entity_vector(icon_kind, window, bounds, spec);
        },
    )
    .w(px(icon_px))
    .h(px(icon_px));

    div()
        .relative()
        .w(px(tile_px))
        .h(px(tile_px))
        .flex_shrink_0()
        .rounded(px(radius_px))
        .bg(rgb(spec.tile_bg))
        .border_1()
        .border_color(rgb(spec.tile_border))
        .flex()
        .items_center()
        .justify_center()
        .child(vec_canvas)
        .when(is_unread, |tile| {
            tile.child(
                div()
                    .absolute()
                    .top(px(-2.0))
                    .right(px(-2.0))
                    .w(px(7.5))
                    .h(px(7.5))
                    .rounded_full()
                    .bg(unread_dot_color)
                    .border_1()
                    .border_color(ob.bg_canvas()),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn all_twelve_feed_icon_kinds_have_valid_dark_and_light_palettes() {
        let all = [
            FeedIconKind::CloudServer,
            FeedIconKind::ShieldPolicy,
            FeedIconKind::BillingCard,
            FeedIconKind::CalendarDeadline,
            FeedIconKind::WorkflowAlert,
            FeedIconKind::GitDeploy,
            FeedIconKind::MailNotice,
            FeedIconKind::BotThread,
            FeedIconKind::MarketNews,
            FeedIconKind::ChecklistTask,
            FeedIconKind::SecurityKey,
            FeedIconKind::SparkleInsight,
        ];
        for kind in all {
            let dark = icon_badge_palette(kind, true);
            let light = icon_badge_palette(kind, false);
            assert_ne!(dark.tile_bg, light.tile_bg);
            assert_ne!(dark.tile_bg, dark.fg_primary);
            assert_ne!(light.tile_bg, light.fg_primary);
        }
    }
}
