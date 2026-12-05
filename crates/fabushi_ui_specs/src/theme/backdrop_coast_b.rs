//! Pure-Rust procedural coast backdrop scenes: beach, chase, explosion, palms & entrypoint.

use super::backdrop_coast_a::{
    coast_helicopter, coast_layout, coast_sky, coast_skyline, coast_speedboat, coast_sun,
    coast_yacht, flame, headlights, palm, CoastLayout, PalmBase,
};
use super::backdrop_core::{
    cell, clamp01, disc, hash, js_round, line, sprite, wrap, ChatBackdropCells, ChatBackdropFrame,
    COAST_CAR, FLAMES, FLAMINGO, POLICE_CAR, ROAD_HEIGHT,
};

fn coast_beach<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    frame: &ChatBackdropFrame,
    layout: &CoastLayout,
) {
    let w = frame.width as f64;
    let t = frame.time;
    let dark = frame.dark;
    let sand = if dark { "#3a2440" } else { "#f6dcb4" };
    let curb = if dark { "#ff4fb8" } else { "#f39ac0" };
    cells.fill(
        0,
        layout.shore,
        frame.width,
        layout.road_top - layout.shore,
        sand,
        1.0,
    );
    let flamingo = [
        ('P', if dark { "#ff7ab8" } else { "#f58bb4" }),
        ('B', "#2a1a2a"),
        ('L', if dark { "#d0628f" } else { "#e07aa3" }),
    ];
    let flam_y = (layout.road_top - FLAMINGO.len() as i32) as f64;
    sprite(cells, &FLAMINGO, w * 0.25, flam_y, &flamingo, false, 1.0);
    let nod = if (t * 0.8).sin() > 0.7 { 1.0 } else { 0.0 };
    sprite(
        cells,
        &FLAMINGO,
        w * 0.25 + 6.0,
        flam_y + nod,
        &flamingo,
        true,
        1.0,
    );
    cells.fill(
        0,
        layout.road_top,
        frame.width,
        ROAD_HEIGHT,
        if dark { "#16101f" } else { "#c4b4c8" },
        1.0,
    );
    cells.fill(
        0,
        layout.road_bottom,
        frame.width,
        frame.height - layout.road_bottom,
        sand,
        1.0,
    );
    let curb_alpha = if dark { 0.8 } else { 0.9 };
    line(
        cells,
        0.0,
        layout.road_top as f64,
        w,
        layout.road_top as f64,
        curb,
        curb_alpha,
    );
    line(
        cells,
        0.0,
        layout.road_bottom as f64,
        w,
        layout.road_bottom as f64,
        curb,
        curb_alpha,
    );
    let dash_color = if dark { "#ffd27a" } else { "#fff6e0" };
    let mut x = 0_i32;
    while x < frame.width {
        line(
            cells,
            x as f64,
            layout.lane,
            (x + 3) as f64,
            layout.lane,
            dash_color,
            0.7,
        );
        x += 8;
    }
}

fn coast_chase<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    frame: &ChatBackdropFrame,
    layout: &CoastLayout,
) {
    let t = frame.time;
    let dark = frame.dark;
    let local = layout.crash_at + layout.after;
    let crashed = layout.after > 0.0;
    let recoil = layout.after.clamp(0.0, 0.2) * 10.0;
    let lead_x = -20.0 + layout.speed * local;
    let police_x = if crashed {
        layout.crash_x as f64 - 12.0 - recoil
    } else {
        -40.0 + layout.speed * local
    };
    let police_y =
        js_round(layout.lane - 6.0 * clamp01((local - layout.crash_at + 0.7) / 0.7)) as f64;
    let oncoming_x = if crashed {
        layout.crash_x as f64 + recoil
    } else {
        layout.crash_x as f64 + 12.0 * (layout.crash_at - local)
    };
    let glass = if dark { "#9fd8ff" } else { "#e9f6ff" };
    let wheels = "#140c18";
    let burnt = if dark { "#5a4048" } else { "#5a4a50" };
    let wreck = [
        ('R', burnt),
        ('W', burnt),
        ('K', wheels),
        ('L', burnt),
        ('H', burnt),
        ('A', burnt),
        ('B', burnt),
        ('G', burnt),
        ('T', wheels),
    ];
    let flash = ((t * 6.0).floor() as i64).rem_euclid(2) == 0;
    let oncoming_live = [
        ('R', if dark { "#3fd9d0" } else { "#3aaeb8" }),
        ('W', glass),
        ('L', "#ff3b3b"),
        ('H', "#fff3b0"),
        ('K', wheels),
    ];
    sprite(
        cells,
        &COAST_CAR,
        oncoming_x,
        layout.lane - 5.0,
        if crashed { &wreck } else { &oncoming_live },
        true,
        if crashed { layout.fade } else { 1.0 },
    );
    let lead_palette = [
        ('R', if dark { "#ff4fb8" } else { "#f0609e" }),
        ('W', glass),
        ('L', "#ff3b3b"),
        ('H', "#fff3b0"),
        ('K', wheels),
    ];
    sprite(
        cells,
        &COAST_CAR,
        lead_x,
        layout.lane + 1.0,
        &lead_palette,
        false,
        1.0,
    );
    if dark {
        headlights(
            cells,
            lead_x + COAST_CAR[0].len() as f64,
            layout.lane + 3.0,
            1.0,
        );
        if !crashed {
            disc(
                cells,
                police_x + 4.5,
                police_y,
                4.0,
                if flash { "#ff2a4a" } else { "#3a6aff" },
                0.2,
            );
            headlights(cells, oncoming_x - 1.0, layout.lane - 3.0, -1.0);
            headlights(
                cells,
                police_x + POLICE_CAR[0].len() as f64,
                police_y + 3.0,
                1.0,
            );
        }
    }
    let police_live = [
        ('A', if flash { "#ff2a4a" } else { "#5a1020" }),
        ('B', if flash { "#1c2a6a" } else { "#3a6aff" }),
        ('W', if dark { "#e9e4f0" } else { "#ffffff" }),
        ('G', glass),
        ('K', if dark { "#1a1a2e" } else { "#2a2a40" }),
        ('L', "#ff3b3b"),
        ('H', "#fff3b0"),
        ('T', wheels),
    ];
    sprite(
        cells,
        &POLICE_CAR,
        police_x,
        police_y,
        if crashed { &wreck } else { &police_live },
        false,
        if crashed { layout.fade } else { 1.0 },
    );
}

fn coast_explosion<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    frame: &ChatBackdropFrame,
    layout: &CoastLayout,
) {
    let t = frame.time;
    let dark = frame.dark;
    let after = layout.after;
    let fade = layout.fade;
    if after <= 0.0 {
        return;
    }
    let x = layout.crash_x as f64;
    let y = layout.lane - 4.0;
    if after < 0.25 {
        disc(
            cells,
            x,
            y,
            4.0 + after * 60.0,
            "#fff6d8",
            0.8 * (1.0 - after / 0.25),
        );
    }
    if after > 0.4 {
        disc(
            cells,
            x,
            y - 1.0,
            12.0 + (t * 9.0).sin() * 1.5,
            "#ff8a1f",
            (if dark { 0.16 } else { 0.1 }) * fade,
        );
    }
    if after < 1.6 {
        let shrink = clamp01((1.6 - after) / 1.2);
        let radius = 13.0 * (after / 0.4).min(1.0) * shrink + 1.0;
        disc(cells, x, y - 1.0, radius + 2.0, "#ff3b1f", 0.55 * shrink);
        disc(cells, x, y - 1.0, radius, "#ff8a1f", 0.85 * shrink);
        disc(cells, x, y - 1.0, radius * 0.55, "#ffe14a", shrink);
    }
    if after > 0.4 {
        for index in 0..14 {
            let idx = index as f64;
            let fire_x = x - 10.0 + hash(idx + 890.0) * 20.0;
            let height = 1.0 + hash(idx + (t * 10.0).floor()) * 4.0;
            let mut step = 0_usize;
            while (step as f64) < height {
                let flame_color = FLAMES[2 - step.min(2)];
                cell(
                    cells,
                    fire_x,
                    y - 1.0 - step as f64,
                    flame_color,
                    fade * (1.0 - step as f64 / 6.0),
                );
                step += 1;
            }
        }
    }
    let debris = if dark { "#7a5a60" } else { "#5a4a50" };
    for piece in 0..16 {
        let p = piece as f64;
        let vx = (hash(p + 880.0) - 0.5) * 36.0;
        let vy = -(8.0 + hash(p + 881.0) * 18.0);
        let ground = layout.lane - 2.0 + hash(p + 882.0) * 6.0;
        let landing = (-vy + (vy * vy + 80.0 * (ground - y)).max(0.0).sqrt()) / 40.0;
        let flight = after.min(landing);
        let color = if piece % 3 == 0 && after < landing {
            flame(t, p)
        } else {
            debris
        };
        cell(
            cells,
            x + vx * flight,
            y + vy * flight + 20.0 * flight * flight,
            color,
            fade,
        );
    }
    if after < 0.3 {
        return;
    }
    let smoke = if dark { "#8a7a90" } else { "#8a8290" };
    for puff in 0..18 {
        let p = puff as f64;
        let age = wrap(after * 0.9 + (p / 18.0) * 4.0, 4.0);
        if age > after {
            continue;
        }
        let puff_x = x + (age * 1.5 + p).sin() * 2.0 + age * 4.0;
        disc(
            cells,
            puff_x,
            y - 4.0 - age * 8.0,
            1.5 + age * 1.5,
            smoke,
            0.45 * (1.0 - age / 4.0) * fade,
        );
    }
}

fn coast_palms<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    frame: &ChatBackdropFrame,
    layout: &CoastLayout,
) {
    let w = frame.width as f64;
    let h = frame.height as f64;
    let ground =
        (layout.road_bottom + js_round((frame.height - layout.road_bottom) as f64 * 0.35)) as f64;
    let burning = clamp01((layout.after - 1.2) / 0.5) * layout.fade;
    let palms: [[f64; 3]; 4] = [
        [0.035, 0.34, 0.6],
        [0.1, 0.25, -0.4],
        [0.9, 0.27, 0.5],
        [0.965, 0.36, -0.6],
    ];
    for (index, &[px_norm, size_norm, lean]) in palms.iter().enumerate() {
        let base = PalmBase {
            x: px_norm * w,
            y: ground,
            height: js_round(h.min(w * 0.75) * size_norm).max(8),
            lean,
            seed: 850.0 + (index * 7) as f64,
        };
        palm(cells, frame, base, if index == 2 { burning } else { 0.0 });
    }
}

struct ShakenCells<'a, C: ChatBackdropCells + ?Sized> {
    inner: &'a mut C,
    dx: i32,
    dy: i32,
}

impl<C: ChatBackdropCells + ?Sized> ChatBackdropCells for ShakenCells<'_, C> {
    fn fill(&mut self, x: i32, y: i32, width: i32, height: i32, color: &str, alpha: f64) {
        self.inner
            .fill(x + self.dx, y + self.dy, width, height, color, alpha);
    }
}

pub(crate) fn paint_coast<C: ChatBackdropCells + ?Sized>(base: &mut C, frame: &ChatBackdropFrame) {
    let layout = coast_layout(frame);
    coast_sky(base, frame, &layout);
    coast_sun(base, frame, &layout);
    coast_skyline(base, frame, &layout);
    coast_yacht(base, frame, &layout);
    coast_helicopter(base, frame, &layout);
    coast_speedboat(base, frame, &layout);
    coast_beach(base, frame, &layout);

    let strength = if layout.after > 0.0 && layout.after < 0.7 {
        (1.0 - layout.after / 0.7) * 2.5
    } else {
        0.0
    };
    if strength == 0.0 {
        coast_chase(base, frame, &layout);
        coast_palms(base, frame, &layout);
        coast_explosion(base, frame, &layout);
    } else {
        let mut shaken = ShakenCells {
            inner: base,
            dx: js_round((frame.time * 90.0).sin() * strength),
            dy: js_round((frame.time * 77.0).cos() * strength),
        };
        coast_chase(&mut shaken, frame, &layout);
        coast_palms(&mut shaken, frame, &layout);
        coast_explosion(&mut shaken, frame, &layout);
    }
}
