//! Pure-Rust procedural backdrop scenes: pond, jellyfish, sunset, snowfall, fireflies.

use super::backdrop_core::{
    ChatBackdropCells, ChatBackdropFrame, ChatBackdropScene, JELLY_FRAMES, KOI_FRAMES, cell,
    count_for, disc, hash, js_round, line, rgb_mix, sprite, twinkling_stars, wrap,
};
use super::tokens::OpenBotColorScheme;

pub(crate) fn paint_pond<C: ChatBackdropCells + ?Sized>(cells: &mut C, frame: &ChatBackdropFrame) {
    let w = frame.width as f64;
    let h = frame.height as f64;
    let t = frame.time;
    let dark = frame.dark;
    let water = if dark { "#1c4245" } else { "#bfe6e0" };
    let pad = if dark { "#2d6847" } else { "#7cc48a" };
    let pad_dark = if dark { "#21503a" } else { "#5ea96d" };
    let flower = if dark { "#e7a3c4" } else { "#f39ac0" };
    let koi = [
        ('B', if dark { "#e9eef0" } else { "#ffffff" }),
        ('W', if dark { "#e9eef0" } else { "#ffffff" }),
        ('O', if dark { "#e8823a" } else { "#f28a3c" }),
        ('F', if dark { "#c96f33" } else { "#f6ad74" }),
        ('T', if dark { "#c96f33" } else { "#f6ad74" }),
        ('E', "#1f1f1f"),
    ];

    let glints = count_for(frame, 140.0, 16, 120);
    for index in 0..glints {
        let idx = index as f64;
        let glow = (t * (0.5 + hash(idx) * 0.8) + hash(idx + 1.0) * 6.28).sin();
        if glow <= 0.2 {
            continue;
        }
        let x = wrap(hash(idx + 2.0) * w + t * 0.4, w);
        let y = hash(idx + 3.0) * h;
        cell(cells, x, y, water, glow);
        cell(cells, x + 1.0, y, water, glow * 0.6);
    }

    let period = 7.0;
    for index in 0..4 {
        let idx = index as f64;
        let clock = t + (idx * period) / 4.0;
        let round = (clock / period).floor();
        let progress = wrap(clock, period) / period;
        let cx = hash(round * 13.0 + idx) * w;
        let cy = hash(round * 17.0 + idx + 5.0) * h;
        let radius = 1.0 + progress * 7.0;
        let mut angle = 0.0_f64;
        while angle < 6.28 {
            cell(
                cells,
                cx + angle.cos() * radius,
                cy + angle.sin() * radius * 0.6,
                water,
                1.0 - progress,
            );
            angle += 1.0 / radius;
        }
    }

    let fish = count_for(frame, 1_100.0, 3, 8);
    let span = w + 30.0;
    for index in 0..fish {
        let idx = index as f64;
        let direction = if hash(idx + 20.0) > 0.5 { 1.0 } else { -1.0 };
        let speed = 2.0 + hash(idx + 10.0) * 2.5;
        let x = wrap(hash(idx + 30.0) * span + t * speed * direction, span) - 15.0;
        let y = hash(idx + 40.0) * (h - 6.0) + (t * 0.7 + idx).sin() * 2.0;
        let frame_idx = (t * 4.0 + idx).floor() as isize;
        let tail = if frame_idx >= 0 {
            &KOI_FRAMES[(frame_idx as usize) % 2]
        } else {
            &KOI_FRAMES[0]
        };
        sprite(cells, tail, x, y, &koi, direction < 0.0, 1.0);
    }

    let pads: [[f64; 3]; 5] = [
        [0.07, 0.16, 4.5],
        [0.92, 0.82, 5.5],
        [0.12, 0.86, 3.5],
        [0.88, 0.2, 3.5],
        [0.95, 0.5, 2.5],
    ];
    let pond_base = ChatBackdropScene::Pond.base_hex(if dark {
        OpenBotColorScheme::Dark
    } else {
        OpenBotColorScheme::Light
    });
    for (index, &[px_norm, py_norm, radius]) in pads.iter().enumerate() {
        let cx = px_norm * w;
        let cy = py_norm * h + (t * 0.5 + index as f64).sin() * 0.6;
        disc(cells, cx, cy, radius, pad, 1.0);
        disc(cells, cx + 1.0, cy + 1.0, radius - 1.5, pad_dark, 0.5);
        let mut notch = 0_i32;
        while (notch as f64) <= radius {
            cell(
                cells,
                cx + notch as f64,
                cy - (notch as f64) * 0.4,
                pond_base,
                1.0,
            );
            notch += 1;
        }
        if index == 1 {
            disc(cells, cx - 1.0, cy - 1.0, 1.2, flower, 1.0);
        }
    }
}

pub(crate) fn paint_jellyfish<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    frame: &ChatBackdropFrame,
) {
    let w = frame.width as f64;
    let h = frame.height as f64;
    let t = frame.time;
    let dark = frame.dark;
    let kelp = if dark { "#1f5a47" } else { "#86c9a1" };
    let bubble = if dark { "#35598a" } else { "#a9cbe8" };
    let tones = if dark {
        ["#ff8fc6", "#a493ff", "#6fd3ff"]
    } else {
        ["#f29cc3", "#ad97ee", "#79c3ea"]
    };

    let bubbles = count_for(frame, 200.0, 10, 70);
    for index in 0..bubbles {
        let idx = index as f64;
        let y = h - wrap(hash(idx) * h + t * (2.0 + hash(idx + 1.0) * 3.0), h + 4.0);
        let x = hash(idx + 2.0) * w + (t * 2.0 + idx).sin() * 0.8;
        cell(cells, x, y, bubble, 0.8);
    }

    let stalks = js_round(w / 30.0).max(4) as usize;
    for index in 0..stalks {
        let idx = index as f64;
        let side = index % 2 == 0;
        let base = if side {
            hash(idx + 60.0) * w * 0.14
        } else {
            w - 1.0 - hash(idx + 60.0) * w * 0.14
        };
        let height = h * (0.22 + hash(idx + 61.0) * 0.25);
        let mut step = 0_i32;
        while (step as f64) < height {
            let step_f = step as f64;
            let sway = (t * 0.8 + step_f * 0.15 + idx).sin() * (step_f / height) * 3.0;
            cell(cells, base + sway, h - 1.0 - step_f, kelp, 1.0);
            if step % 5 == 2 {
                let offset = if step % 10 == 2 { 1.0 } else { -1.0 };
                cell(cells, base + sway + offset, h - 1.0 - step_f, kelp, 0.8);
            }
            step += 1;
        }
    }

    let jellies = count_for(frame, 1_500.0, 3, 7);
    let span = h + 24.0;
    let highlight = if dark { "#ffffff" } else { "#fff6fb" };
    for index in 0..jellies {
        let idx = index as f64;
        let tone = tones[index % tones.len()];
        let pulse_idx = (t * 1.5 + idx).floor() as isize;
        let jelly_frame = if pulse_idx >= 0 {
            &JELLY_FRAMES[(pulse_idx as usize) % 2]
        } else {
            &JELLY_FRAMES[0]
        };
        let rise = if (t * 1.5 * std::f64::consts::PI + idx).sin() > 0.0 {
            1.6
        } else {
            0.8
        };
        let y = h + 8.0 - wrap(hash(idx + 70.0) * span + t * rise, span);
        let x = hash(idx + 71.0) * (w - 8.0) + (t * 0.35 + idx * 2.0).sin() * 3.0;
        if dark {
            disc(cells, x + 3.0, y + 2.0, 5.0, tone, 0.1);
        }
        let palette = [('X', tone), ('H', highlight)];
        sprite(cells, jelly_frame, x, y, &palette, false, 1.0);
        for strand in 0..3 {
            let strand_f = strand as f64;
            let length = 5 + js_round(hash((index * 3 + strand) as f64) * 4.0);
            for step in 0..length {
                let step_f = step as f64;
                let sway =
                    (t * 2.0 + step_f * 0.6 + strand_f + idx).sin() * (step_f / 3.0).min(1.0);
                cell(
                    cells,
                    x + 1.0 + strand_f * 2.0 + sway,
                    y + 4.0 + step_f,
                    tone,
                    0.75 - step_f * 0.06,
                );
            }
        }
    }
}

pub(crate) fn paint_sunset<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    frame: &ChatBackdropFrame,
) {
    let w = frame.width as f64;
    let h = frame.height as f64;
    let t = frame.time;
    let dark = frame.dark;
    let horizon = (h * 0.68).floor();
    let grid = if dark { "#ff4fb8" } else { "#f4bdd9" };
    let ridge = if dark { "#3b2160" } else { "#ecc9e2" };
    let ridge_far = if dark { "#2a1a45" } else { "#f3dbea" };

    if dark {
        twinkling_stars(cells, frame, "#ffffff", horizon * 0.8, 400.0);
    } else {
        for index in 0..4 {
            let idx = index as f64;
            let length = 8.0 + hash(idx + 300.0) * 10.0;
            let x = wrap(hash(idx + 301.0) * (w + 30.0) + t * 0.6, w + 30.0) - 20.0;
            let y = 3.0 + hash(idx + 302.0) * horizon * 0.5;
            line(cells, x, y, x + length, y, "#ffffff", 0.9);
            line(
                cells,
                x + 2.0,
                y - 1.0,
                x + length - 3.0,
                y - 1.0,
                "#ffffff",
                0.9,
            );
        }
    }

    let radius = (w.min(h) * 0.18).clamp(6.0, 22.0);
    let sx = w * 0.74;
    let sy = horizon - 2.0;
    let top: [u8; 3] = if dark {
        [255, 214, 92]
    } else {
        [255, 196, 120]
    };
    let bottom: [u8; 3] = if dark {
        [255, 79, 139]
    } else {
        [255, 120, 170]
    };
    for dy in -(radius.ceil() as i32)..=0 {
        let dy_f = dy as f64;
        let share = (dy_f + radius) / radius;
        if dy_f > -radius * 0.55 {
            let band = wrap(dy_f + t * 1.5, 5.0);
            if band < 1.0 + share * 1.5 {
                continue;
            }
        }
        let half = (radius * radius - dy_f * dy_f).max(0.0).sqrt();
        let color = rgb_mix(top, bottom, share);
        line(
            cells,
            sx - half,
            sy + dy_f,
            sx + half,
            sy + dy_f,
            &color,
            1.0,
        );
    }

    for x in 0..frame.width {
        let x_f = x as f64;
        let far = ((x_f * 0.09 + 2.0).sin() + (x_f * 0.033).sin()) * h * 0.04 + h * 0.06;
        let near = (((x_f * 0.14).sin() + (x_f * 0.05 + 1.0).sin()) * h * 0.05 + h * 0.03).max(0.0)
            * if x_f < w * 0.5 { 1.0 } else { 0.4 };
        line(cells, x_f, horizon - far, x_f, horizon, ridge_far, 1.0);
        line(cells, x_f, horizon - near, x_f, horizon, ridge, 1.0);
    }

    let depth = h - horizon;
    let rows = 8.0;
    for row in 0..8 {
        let z = wrap(row as f64 + t * 0.6, rows) / rows;
        let y = horizon + depth * z * z;
        line(cells, 0.0, y, w, y, grid, 0.2 + 0.35 * z);
    }
    let vanish = w * 0.5;
    for column in -12..=12 {
        let col = column as f64;
        line(
            cells,
            vanish + col * 2.0,
            horizon,
            vanish + col * w * 0.12,
            h + 2.0,
            grid,
            0.3,
        );
    }
    line(cells, 0.0, horizon, w, horizon, grid, 0.7);
}

pub(crate) fn paint_snowfall<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    frame: &ChatBackdropFrame,
) {
    let w = frame.width as f64;
    let h = frame.height as f64;
    let t = frame.time;
    let dark = frame.dark;
    let tree = if dark { "#1f3b35" } else { "#8db7a6" };
    let tree_shade = if dark { "#18302b" } else { "#73a08e" };
    let snow = if dark { "#dfe8f5" } else { "#ffffff" };
    let flake = if dark { "#dfe8f5" } else { "#a7bed3" };
    let trunk = if dark { "#2d2420" } else { "#9a8676" };

    if dark {
        twinkling_stars(cells, frame, "#c9d6ff", h * 0.5, 500.0);
        let mx = w * 0.84;
        let my = h * 0.16;
        disc(cells, mx, my, 4.5, "#f3ecd2", 1.0);
        cell(cells, mx - 1.0, my - 1.0, "#d9cfae", 1.0);
        cell(cells, mx + 2.0, my + 1.0, "#d9cfae", 1.0);
    }

    let ground = js_round(h * 0.03).max(2);
    cells.fill(0, frame.height - ground, frame.width, ground, snow, 1.0);

    let pines = js_round(w / 18.0).max(6) as usize;
    let bottom = (frame.height - ground) as f64;
    for index in 0..pines {
        let idx = index as f64;
        let side = index % 2 == 0;
        let offset = hash(idx + 80.0) * w * 0.2;
        let x = if side { offset } else { w - 1.0 - offset };
        let height = js_round(10.0 + hash(idx + 81.0) * 14.0);
        line(cells, x, bottom - 2.0, x, bottom, trunk, 1.0);
        let tier_div = js_round(height as f64 / 3.0).max(4);
        for step in 0..height {
            let y = bottom - 2.0 - step as f64;
            let tier = step % tier_div;
            let half = js_round(((height - step) as f64 / height as f64) * 6.0 - tier as f64 * 0.6)
                .max(0) as f64;
            let row_color = if step % 2 == 0 { tree } else { tree_shade };
            line(cells, x - half, y, x + half, y, row_color, 1.0);
            if tier == 0 && half > 0.0 {
                cell(cells, x - half, y, snow, 1.0);
                cell(cells, x + half, y, snow, 1.0);
            }
        }
        cell(cells, x, bottom - 2.0 - height as f64, snow, 1.0);
    }

    let flakes = count_for(frame, 70.0, 30, 260);
    for index in 0..flakes {
        let idx = index as f64;
        let near = hash(idx + 90.0);
        let y = wrap(hash(idx + 91.0) * h + t * (1.5 + near * 3.0), h);
        let x = wrap(
            hash(idx + 92.0) * w + (t * (0.5 + near) + idx).sin() * 1.5 + t * 0.4,
            w,
        );
        cell(cells, x, y, flake, 0.35 + near * 0.6);
    }
}

pub(crate) fn paint_fireflies<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    frame: &ChatBackdropFrame,
) {
    let w = frame.width as f64;
    let h = frame.height as f64;
    let t = frame.time;
    let dark = frame.dark;
    let grass = if dark { "#1f3a22" } else { "#a6cf88" };
    let grass_tip = if dark { "#2a4d2c" } else { "#88bb67" };
    let glow = if dark { "#e9ff8a" } else { "#e3b23c" };

    if dark {
        twinkling_stars(cells, frame, "#d8e2c0", h * 0.4, 600.0);
    }

    for x in 0..frame.width {
        let x_f = x as f64;
        let edge = (x_f / w - 0.5).abs() * 2.0;
        let height = js_round((2.0 + hash(x_f + 700.0) * 5.0) * (0.6 + edge * 1.2));
        for step in 0..height {
            let step_f = step as f64;
            let height_f = height as f64;
            let sway = if step_f > height_f * 0.5 {
                js_round((t * 1.2 + x_f * 0.3).sin() * (step_f / height_f))
            } else {
                0
            };
            let color = if step > height - 2 { grass_tip } else { grass };
            cell(
                cells,
                (x + sway) as f64,
                (frame.height - 1 - step) as f64,
                color,
                1.0,
            );
        }
    }

    let flies = count_for(frame, 500.0, 8, 28);
    let halo_scale = if dark { 0.12 } else { 0.18 };
    for index in 0..flies {
        let idx = index as f64;
        let x = wrap(
            hash(idx + 710.0) * w + (t * 0.25 * (1.0 + hash(idx + 711.0)) + idx).sin() * w * 0.06,
            w,
        );
        let y = h * 0.3
            + hash(idx + 712.0) * h * 0.62
            + (t * 0.45 * (1.0 + hash(idx + 713.0)) + idx * 2.0).sin() * 4.0;
        let blink = (t * (0.8 + hash(idx + 714.0)) + idx * 1.7).sin().max(0.0);
        if blink <= 0.05 {
            continue;
        }
        disc(cells, x, y, 2.2, glow, blink * halo_scale);
        cell(cells, x - 1.0, y, glow, blink * 0.35);
        cell(cells, x + 1.0, y, glow, blink * 0.35);
        cell(cells, x, y - 1.0, glow, blink * 0.35);
        cell(cells, x, y + 1.0, glow, blink * 0.35);
        cell(cells, x, y, glow, blink);
    }
}
