//! Pure-Rust procedural coast backdrop helpers: sky, sun, skyline, yacht, helicopter, speedboat.

use super::backdrop_core::{
    BURN_SECONDS, CHASE_SECONDS, ChatBackdropCells, ChatBackdropFrame, FLAMES, HELI_BODY,
    HELI_ROTOR, PARTY_COLORS, ROAD_HEIGHT, SPEEDBOAT, YACHT, cell, clamp01, count_for, disc, hash,
    js_round, lerp, line, rgb_mix, sprite, twinkling_stars, wrap,
};

pub(crate) struct CoastLayout {
    pub(crate) horizon: i32,
    pub(crate) shore: i32,
    pub(crate) road_top: i32,
    pub(crate) road_bottom: i32,
    pub(crate) lane: f64,
    pub(crate) crash_x: i32,
    pub(crate) crash_at: f64,
    pub(crate) speed: f64,
    pub(crate) after: f64,
    pub(crate) fade: f64,
}

pub(crate) fn coast_layout(frame: &ChatBackdropFrame) -> CoastLayout {
    let w = frame.width as f64;
    let h = frame.height as f64;
    let shore = (h * 0.58).floor() as i32;
    let road_top = shore + js_round(h * 0.03).max(1);
    let crash_x = js_round(w * 0.8);
    let crash_at = CHASE_SECONDS;
    let cycle = CHASE_SECONDS + BURN_SECONDS;
    let local = wrap(frame.time, cycle);
    CoastLayout {
        horizon: (h * 0.45).floor() as i32,
        shore,
        road_top,
        road_bottom: road_top + ROAD_HEIGHT,
        lane: road_top as f64 + (ROAD_HEIGHT as f64) / 2.0,
        crash_x,
        crash_at,
        speed: (crash_x as f64 + 28.0) / CHASE_SECONDS,
        after: local - crash_at,
        fade: clamp01((cycle - local) / 1.5),
    }
}

pub(crate) fn flame(t: f64, seed: f64) -> &'static str {
    let idx = (hash(seed + (t * 10.0).floor()) * (FLAMES.len() as f64)).floor() as isize;
    if idx >= 0 && (idx as usize) < FLAMES.len() {
        FLAMES[idx as usize]
    } else {
        FLAMES[0]
    }
}

pub(crate) fn party_color(index: f64) -> &'static str {
    let wrapped = wrap(index.floor(), PARTY_COLORS.len() as f64) as usize;
    PARTY_COLORS
        .get(wrapped)
        .copied()
        .unwrap_or(PARTY_COLORS[0])
}

pub(crate) fn headlights<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    front: f64,
    y: f64,
    direction: f64,
) {
    for step in 0..7 {
        let step_f = step as f64;
        let beam_x = front + step_f * direction;
        cell(cells, beam_x, y, "#fff3b0", 0.35 - step_f * 0.045);
        if step > 2 {
            cell(cells, beam_x, y + 1.0, "#fff3b0", 0.2 - step_f * 0.02);
        }
    }
}

pub(crate) struct PalmBase {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) height: i32,
    pub(crate) lean: f64,
    pub(crate) seed: f64,
}

pub(crate) fn palm<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    frame: &ChatBackdropFrame,
    base: PalmBase,
    burning: f64,
) {
    let t = frame.time;
    let dark = frame.dark;
    let trunk = if dark { "#3a2433" } else { "#b98d6e" };
    let frond = if dark { "#1d4a45" } else { "#4f9f7a" };
    let frond_tip = if dark { "#2a6359" } else { "#73bd92" };
    let height_f = base.height as f64;
    let mut top_x = base.x;
    for step in 0..=base.height {
        let share = (step as f64) / height_f;
        let x = base.x + base.lean * share * share * height_f * 0.35;
        let y = base.y - step as f64;
        cell(cells, x, y, trunk, 1.0);
        cell(
            cells,
            x + 1.0,
            y,
            trunk,
            if step % 3 == 0 { 0.6 } else { 1.0 },
        );
        top_x = x;
    }
    let top_y = base.y - height_f;
    let sway = (t * 1.1 + base.seed).sin() * (0.08 + burning * 0.1);
    let angles = [-2.9, -2.4, -1.9, -1.2, -0.7, -0.2];
    for (index, &angle) in angles.iter().enumerate() {
        let idx = index as f64;
        let length = height_f * (0.45 + hash(base.seed + idx) * 0.2);
        let mut step = 0_i32;
        while (step as f64) < length {
            let step_f = step as f64;
            let bend = angle + sway * (step_f / length);
            let x = top_x + 0.5 + bend.cos() * step_f;
            let y = top_y + bend.sin() * step_f * 0.55 + step_f * step_f * 0.035;
            cell(
                cells,
                x,
                y,
                if step_f > length * 0.7 {
                    frond_tip
                } else {
                    frond
                },
                1.0,
            );
            if step % 2 == 0 && step > 2 {
                cell(cells, x, y + 1.0, frond, 0.7);
            }
            let spark = base.seed + idx * 40.0 + step_f;
            if burning > 0.0 && hash(spark) > 0.3 {
                cell(cells, x, y - 1.0, flame(t, spark), burning);
            }
            step += 1;
        }
    }
    disc(cells, top_x + 0.5, top_y + 1.0, 1.3, trunk, 1.0);
    if burning <= 0.0 {
        return;
    }
    for ember in 0..10 {
        let emb = ember as f64;
        let age = wrap(t * 0.8 + hash(base.seed + emb + 300.0), 1.0);
        let x = top_x + (hash(base.seed + emb + 301.0) - 0.5) * 12.0 + age * 4.0;
        cell(
            cells,
            x,
            top_y - 2.0 - age * 12.0,
            flame(t, base.seed + emb),
            burning * (1.0 - age),
        );
    }
}

pub(crate) fn coast_sky<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    frame: &ChatBackdropFrame,
    layout: &CoastLayout,
) {
    let w = frame.width as f64;
    let t = frame.time;
    let dark = frame.dark;
    let horizon = layout.horizon;
    let horizon_f = horizon as f64;
    let glow = if dark { "#ff5c8c" } else { "#ffbaa0" };
    let glow_start = (horizon_f * 0.3).floor() as i32;
    if dark {
        twinkling_stars(cells, frame, "#ffd9f0", horizon_f * 0.45, 800.0);
    }
    let denom = (horizon - glow_start).max(1) as f64;
    for y in glow_start..horizon {
        let share = (y - glow_start) as f64 / denom;
        cells.fill(
            0,
            y,
            frame.width,
            1,
            glow,
            share * share * if dark { 0.75 } else { 0.8 },
        );
    }
    let bird = if dark { "#f4c3dc" } else { "#7a5168" };
    for index in 0..3 {
        let idx = index as f64;
        let x = wrap(
            hash(idx + 810.0) * (w + 20.0) + t * (1.2 + hash(idx + 811.0)),
            w + 20.0,
        ) - 10.0;
        let y = horizon_f * (0.18 + hash(idx + 812.0) * 0.3) + (t * 0.6 + idx).sin() * 1.5;
        let flap = if ((t * 3.0 + idx).floor() as i64).rem_euclid(2) == 0 {
            -1.0
        } else {
            0.0
        };
        cell(cells, x - 1.0, y + flap, bird, 0.8);
        cell(cells, x, y, bird, 0.8);
        cell(cells, x + 1.0, y + flap, bird, 0.8);
    }
}

pub(crate) fn coast_sun<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    frame: &ChatBackdropFrame,
    layout: &CoastLayout,
) {
    let w = frame.width as f64;
    let h = frame.height as f64;
    let t = frame.time;
    let dark = frame.dark;
    let horizon = layout.horizon;
    let shore = layout.shore;
    let horizon_f = horizon as f64;
    let radius = (w.min(h) * 0.14).clamp(5.0, 18.0);
    let sx = w * 0.2;
    let (sun_top, sun_bottom): ([u8; 3], [u8; 3]) = if dark {
        ([255, 208, 96], [255, 70, 130])
    } else {
        ([255, 214, 130], [255, 120, 110])
    };
    let halo_color = rgb_mix(sun_top, sun_bottom, 0.6);
    disc(
        cells,
        sx,
        horizon_f,
        radius + 4.0,
        &halo_color,
        if dark { 0.12 } else { 0.16 },
    );
    for dy in -(radius.ceil() as i32)..=0 {
        let dy_f = dy as f64;
        let half = (radius * radius - dy_f * dy_f).max(0.0).sqrt();
        let row_color = rgb_mix(sun_top, sun_bottom, (dy_f + radius) / radius);
        line(
            cells,
            sx - half,
            horizon_f + dy_f,
            sx + half,
            horizon_f + dy_f,
            &row_color,
            1.0,
        );
    }
    let water_top: [u8; 3] = if dark { [70, 32, 96] } else { [247, 200, 196] };
    let water_bottom: [u8; 3] = if dark { [18, 44, 74] } else { [143, 211, 208] };
    let span_water = (shore - horizon).max(1) as f64;
    for y in (horizon + 1)..shore {
        let row_color = rgb_mix(water_top, water_bottom, (y - horizon) as f64 / span_water);
        cells.fill(0, y, frame.width, 1, &row_color, 1.0);
    }
    let mut y = horizon + 1;
    while y < shore {
        let y_f = y as f64;
        let depth = (y - horizon) as f64 / span_water;
        let length = radius * (1.0 - depth * 0.6) * (0.5 + 0.5 * hash(y_f + (t * 3.0).floor()));
        let drift = (t * 1.6 + y_f * 0.7).sin() * 1.5;
        let shimmer_color = rgb_mix(sun_top, sun_bottom, depth);
        line(
            cells,
            sx - length + drift,
            y_f,
            sx + length + drift,
            y_f,
            &shimmer_color,
            0.7 - depth * 0.4,
        );
        y += 2;
    }
    let glints = count_for(frame, 220.0, 8, 60);
    for index in 0..glints {
        let idx = index as f64;
        let shine = (t * (0.7 + hash(idx + 830.0)) + hash(idx + 831.0) * 6.28).sin();
        if shine <= 0.3 {
            continue;
        }
        let x = wrap(hash(idx + 832.0) * w + t * 0.5, w);
        let gy = horizon_f + 1.0 + hash(idx + 833.0) * ((shore - horizon - 2) as f64);
        line(
            cells,
            x,
            gy,
            x + 1.0,
            gy,
            "#ffffff",
            shine * if dark { 0.5 } else { 0.7 },
        );
    }
}

pub(crate) fn coast_skyline<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    frame: &ChatBackdropFrame,
    layout: &CoastLayout,
) {
    let w = frame.width as f64;
    let h = frame.height as f64;
    let t = frame.time;
    let dark = frame.dark;
    let horizon = layout.horizon;
    let skyline_start = (w * 0.68).floor() as i32;
    let skyline_end = (w * 0.98).floor() as i32;
    let building = if dark { "#2b1745" } else { "#e6b3c0" };
    let window_lights = if dark {
        ["#ffd27a", "#4ff0e0", "#ff7ad1"]
    } else {
        ["#fff4e6", "#fff4e6", "#ffe0ec"]
    };
    for x in skyline_start..=skyline_end {
        let block = ((x - skyline_start) as f64 / 4.0).floor();
        let tall = hash(block + 820.0);
        let height = js_round(h * (0.04 + tall * tall * 0.16));
        cells.fill(x, horizon - height, 1, height + 1, building, 1.0);
        if (x - skyline_start) % 4 == 3 {
            continue;
        }
        let mut y = horizon - height + 2;
        while y < horizon - 1 {
            let lit = hash((x * 31 + y * 7) as f64 + (t * 0.25 + hash((x + y) as f64)).floor());
            if lit >= 0.55 {
                let l_idx = ((lit * 10.0).floor() as usize) % window_lights.len();
                cell(
                    cells,
                    x as f64,
                    y as f64,
                    window_lights[l_idx],
                    if dark { 0.9 } else { 0.8 },
                );
            }
            y += 2;
        }
    }
    let tower_x =
        js_round(skyline_start as f64 + (skyline_end - skyline_start) as f64 * 0.55) as f64;
    let tower_top = (horizon - js_round(h * 0.24)) as f64;
    line(
        cells,
        tower_x,
        tower_top,
        tower_x,
        horizon as f64,
        building,
        1.0,
    );
    line(
        cells,
        tower_x + 1.0,
        tower_top + 3.0,
        tower_x + 1.0,
        horizon as f64,
        building,
        1.0,
    );
    if (t * 3.0).sin() > 0.0 {
        cell(cells, tower_x, tower_top - 1.0, "#ff3b5c", 1.0);
    }
}

pub(crate) fn coast_yacht<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    frame: &ChatBackdropFrame,
    layout: &CoastLayout,
) {
    let w = frame.width as f64;
    let t = frame.time;
    let dark = frame.dark;
    let horizon_f = layout.horizon as f64;
    let length = YACHT[0].len() as f64;
    let span = w + length * 2.0;
    let x = wrap(hash(870.0) * span - t * 2.0, span) - length;
    let y = horizon_f + js_round((layout.shore - layout.horizon) as f64 * 0.3) as f64
        - (YACHT.len() as f64)
        + 2.0;
    let bottom = y + YACHT.len() as f64;
    let mast_col = YACHT[0].find('M').unwrap_or(14) as f64;
    let mast_x = x + length - 1.0 - mast_col;
    let blink = (t * 4.0).floor();
    for end in [x, x + length - 1.0] {
        let steps = (end - mast_x).abs().max(6.0);
        let mut step = 0_i32;
        while (step as f64) <= steps {
            let share = (step as f64) / steps;
            cell(
                cells,
                lerp(mast_x, end, share),
                lerp(y, y + 6.0, share),
                party_color((step as f64) / 2.0 + blink),
                0.9,
            );
            step += 2;
        }
    }
    let yacht_palette = [
        ('M', if dark { "#c9c0d8" } else { "#9a86a0" }),
        ('W', if dark { "#e9e4f0" } else { "#ffffff" }),
        ('G', if dark { "#ffd27a" } else { "#bfe9f0" }),
        ('P', if dark { "#ff4fb8" } else { "#f0609e" }),
        ('H', if dark { "#2a2050" } else { "#3a4a7a" }),
    ];
    sprite(cells, &YACHT, x, y, &yacht_palette, true, 1.0);
    for index in 0..12 {
        let idx = index as f64;
        let ripple = (t * 2.0 + idx * 1.7).sin();
        if ripple <= 0.0 {
            continue;
        }
        cell(
            cells,
            x + hash(idx + 871.0) * length,
            bottom + 1.0 + hash(idx + 872.0) * 3.0,
            party_color(idx + blink),
            ripple * 0.45,
        );
    }
    for shot in 0..3 {
        let shot_f = shot as f64;
        let clock = t + shot_f * 0.9;
        let round = (clock / 2.7).floor();
        let phase = wrap(clock, 2.7);
        let launch_x = x + 4.0 + hash(round * 5.0 + shot_f) * (length - 8.0);
        let burst_y = (horizon_f * (0.15 + hash(round * 5.0 + shot_f + 1.0) * 0.35)).max(4.0);
        let color = party_color(hash(round * 5.0 + shot_f + 2.0) * (PARTY_COLORS.len() as f64));
        if phase < 0.8 {
            let rocket_y = lerp(y, burst_y, phase / 0.8);
            cell(cells, launch_x, rocket_y, "#fff3b0", 1.0);
            cell(cells, launch_x, rocket_y + 1.0, color, 0.6);
            cell(cells, launch_x, rocket_y + 2.0, color, 0.3);
            continue;
        }
        let burst = phase - 0.8;
        let alpha = clamp01(1.0 - burst / 1.6);
        if burst < 0.15 {
            disc(cells, launch_x, burst_y, 3.0, "#ffffff", 0.5);
        }
        for spark in 0..24 {
            let angle = (spark as f64 / 24.0) * std::f64::consts::TAU;
            let reach = burst * if spark % 2 == 0 { 13.0 } else { 8.0 };
            let spark_x = launch_x + angle.cos() * reach;
            let spark_y = burst_y + angle.sin() * reach * 0.85 + burst * burst * 5.0;
            cell(cells, spark_x, spark_y, color, alpha);
            cell(
                cells,
                spark_x - angle.cos(),
                spark_y - angle.sin(),
                color,
                alpha * 0.4,
            );
        }
    }
}

pub(crate) fn coast_helicopter<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    frame: &ChatBackdropFrame,
    layout: &CoastLayout,
) {
    let w = frame.width as f64;
    let h = frame.height as f64;
    let t = frame.time;
    let dark = frame.dark;
    let horizon_f = layout.horizon as f64;
    let shore_f = layout.shore as f64;
    let track = clamp01(layout.after / 2.0) * layout.fade;
    let patrol_x = w * 0.78 + (t * 0.25).sin() * w * 0.07;
    let x = lerp(patrol_x, layout.crash_x as f64 - 16.0, track);
    let y = (horizon_f - h * 0.42).max(3.0) + (t * 0.9).sin() * 1.2;
    let flip = track > 0.5 || (t * 0.25).cos() > 0.0;
    if dark {
        let beam_x = x + 6.5;
        let beam_top = y + 6.0;
        let target_y = lerp(
            horizon_f + (shore_f - horizon_f) * 0.5,
            layout.lane - 3.0,
            track,
        );
        let beam_length = (target_y - beam_top).max(1.0);
        let target_x = lerp(
            beam_x + (t * 0.7).sin() * 0.45 * beam_length,
            layout.crash_x as f64,
            track,
        );
        let mut step = 0_i32;
        while (step as f64) < beam_length {
            let step_f = step as f64;
            let half = 0.5 + step_f * 0.16;
            let center = lerp(beam_x, target_x, step_f / beam_length);
            cells.fill(
                js_round(center - half),
                js_round(beam_top + step_f),
                js_round(half * 2.0).max(1),
                1,
                "#fff6d8",
                0.16 - (step_f / beam_length) * 0.08,
            );
            step += 1;
        }
    }
    let body = if dark { "#0d0816" } else { "#6b5270" };
    let rotor_idx = (t * 12.0).floor() as isize;
    let rotor_row = if rotor_idx >= 0 {
        HELI_ROTOR[(rotor_idx as usize) % 2]
    } else {
        HELI_ROTOR[0]
    };
    let heli_rows = [
        rotor_row,
        HELI_BODY[0],
        HELI_BODY[1],
        HELI_BODY[2],
        HELI_BODY[3],
        HELI_BODY[4],
        HELI_BODY[5],
    ];
    let heli_palette = [
        ('R', if dark { "#4a3a5a" } else { "#9a86a0" }),
        ('M', body),
        ('B', body),
        ('S', body),
        ('G', if dark { "#4ff0e0" } else { "#bfe9f0" }),
    ];
    sprite(cells, &heli_rows, x, y, &heli_palette, flip, 1.0);
    if (t * 4.0).sin() > 0.6 {
        cell(
            cells,
            if flip { x } else { x + 12.0 },
            y + 3.0,
            "#ff3b5c",
            1.0,
        );
    }
}

pub(crate) fn coast_speedboat<C: ChatBackdropCells + ?Sized>(
    cells: &mut C,
    frame: &ChatBackdropFrame,
    layout: &CoastLayout,
) {
    let w = frame.width as f64;
    let t = frame.time;
    let dark = frame.dark;
    let span = w + 40.0;
    let x = wrap(hash(860.0) * span + t * 5.0, span) - 20.0;
    let bounce = if (t * 3.0).sin() > 0.5 { 1.0 } else { 0.0 };
    let y = layout.horizon as f64
        + js_round((layout.shore - layout.horizon) as f64 * 0.55) as f64
        + bounce;
    for step in 1..16 {
        let step_f = step as f64;
        let spread = step_f * 0.22;
        let alpha = 0.6 - step_f * 0.035;
        cell(cells, x - step_f, y + 2.0 - spread, "#ffffff", alpha);
        cell(cells, x - step_f, y + 2.0 + spread, "#ffffff", alpha);
    }
    let boat_palette = [
        ('W', if dark { "#e9e4f0" } else { "#ffffff" }),
        ('P', if dark { "#ff4fb8" } else { "#f0609e" }),
        ('G', if dark { "#4ff0e0" } else { "#9fd8ff" }),
    ];
    sprite(cells, &SPEEDBOAT, x, y, &boat_palette, false, 1.0);
}
