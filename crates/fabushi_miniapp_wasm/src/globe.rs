//! Pure-Rust spherical projection slices for the 2D/3D Global Dharma globe canvas.

use fabushi_miniapp::scene_math::{normalize_longitude, shortest_longitude_delta};

pub const GLOBE_COLS: usize = 20;
pub const GLOBE_ROWS: usize = 14;

fn inv_project_disc(
    nx: f64,
    ny: f64,
    rot_lon_deg: f64,
    cos_t: f64,
    sin_t: f64,
) -> (f64, f64) {
    let r2 = (nx * nx + ny * ny).min(0.9999);
    let z1 = (1.0 - r2).max(0.0).sqrt();
    let y0 = ny * cos_t + z1 * sin_t;
    let z0 = -ny * sin_t + z1 * cos_t;
    let lat = y0.clamp(-1.0, 1.0).asin().to_degrees();
    let rel_lng = nx.atan2(z0).to_degrees();
    let lon = normalize_longitude(rot_lon_deg + rel_lng);
    (lat, lon)
}

/// Fast 2D globe texture projection emitting only 1-2 clipped equirectangular scroll rects
/// (`[sx, sy, sw, sh, dx, dy, dw, dh]` with `sx/sy/sw/sh` normalized in `[0, 1]`) instead of
/// hundreds of per-cell blits.
pub fn compute_globe_2d_slices(
    cx: f64,
    cy: f64,
    radius: f64,
    rot_lon_deg: f64,
    out: &mut Vec<f32>,
) -> usize {
    out.clear();
    if radius <= 1.0 || !radius.is_finite() {
        return 0;
    }

    let u_center = (normalize_longitude(rot_lon_deg) + 180.0) / 360.0;
    let sw = 0.5_f64;
    let sx = (u_center - sw * 0.5).rem_euclid(1.0);
    let dx = cx - radius;
    let dy = cy - radius;
    let dw = 2.0 * radius;
    let dh = 2.0 * radius;

    if sx + sw <= 1.0 {
        out.extend_from_slice(&[
            sx as f32,
            0.0_f32,
            sw as f32,
            1.0_f32,
            dx as f32,
            dy as f32,
            dw as f32,
            dh as f32,
        ]);
        1
    } else {
        let first_w = (1.0 - sx).max(1.0 / 1024.0);
        let first_ratio = (first_w / sw).clamp(0.0, 1.0);
        let second_w = (sw - first_w).max(1.0 / 1024.0);
        out.extend_from_slice(&[
            sx as f32,
            0.0_f32,
            first_w as f32,
            1.0_f32,
            dx as f32,
            dy as f32,
            (dw * first_ratio + 0.75) as f32,
            dh as f32,
        ]);
        out.extend_from_slice(&[
            0.0_f32,
            0.0_f32,
            second_w as f32,
            1.0_f32,
            (dx + dw * first_ratio) as f32,
            dy as f32,
            (dw * (1.0 - first_ratio)) as f32,
            dh as f32,
        ]);
        2
    }
}

/// Computes equirectangular 3D spherical texture slice rects (`[sx, sy, sw, sh, dx, dy, dw, dh]`,
/// with `sx/sy/sw/sh` normalized in `[0, 1]`) in pure Rust so JS performs zero trig.
pub fn compute_globe_slices(
    cx: f64,
    cy: f64,
    radius: f64,
    rot_lon_deg: f64,
    tilt_lat_deg: f64,
    out: &mut Vec<f32>,
) -> usize {
    out.clear();
    if radius <= 1.0 || !radius.is_finite() {
        return 0;
    }

    let tilt = tilt_lat_deg.to_radians();
    let cos_t = tilt.cos();
    let sin_t = tilt.sin();
    let cell_w = (2.0 * radius) / GLOBE_COLS as f64;
    let cell_h = (2.0 * radius) / GLOBE_ROWS as f64;
    let mut count = 0usize;

    for col in 0..GLOBE_COLS {
        let x0 = -radius + col as f64 * cell_w;
        let x1 = x0 + cell_w + 1.0;
        let nx0 = (x0 / radius).clamp(-0.995, 0.995);
        let nx1 = ((x0 + cell_w) / radius).clamp(-0.995, 0.995);
        let mid_x = ((nx0 + nx1) * 0.5).clamp(-0.995, 0.995);

        for row in 0..GLOBE_ROWS {
            let y0 = -radius + row as f64 * cell_h;
            let y1 = y0 + cell_h + 1.0;
            let ny0 = -(y0 / radius).clamp(-0.995, 0.995);
            let ny1 = -((y0 + cell_h) / radius).clamp(-0.995, 0.995);
            let mid_y = ((ny0 + ny1) * 0.5).clamp(-0.995, 0.995);

            if mid_x * mid_x + mid_y * mid_y > 1.02 {
                continue;
            }

            let (lat_c, lon_c) = inv_project_disc(mid_x, mid_y, rot_lon_deg, cos_t, sin_t);
            let (_, lon_l) = inv_project_disc(nx0, mid_y, rot_lon_deg, cos_t, sin_t);
            let (_, lon_r) = inv_project_disc(nx1, mid_y, rot_lon_deg, cos_t, sin_t);
            let (lat_t, _) = inv_project_disc(mid_x, ny0, rot_lon_deg, cos_t, sin_t);
            let (lat_b, _) = inv_project_disc(mid_x, ny1, rot_lon_deg, cos_t, sin_t);

            let sw = ((shortest_longitude_delta(lon_l, lon_r).abs() / 360.0) * 1.25)
                .clamp(1.0 / 512.0, 0.25);
            let sh = (((lat_t - lat_b).abs() / 180.0) * 1.18).clamp(1.0 / 256.0, 0.25);

            let u_center = (lon_c + 180.0) / 360.0;
            let v_center = (90.0 - lat_c) / 180.0;
            let sx = (u_center - sw * 0.5).rem_euclid(1.0);
            let sy = (v_center - sh * 0.5).clamp(0.0, (1.0 - sh).max(0.0));
            let dx = cx + x0;
            let dy = cy + y0;
            let dw = x1 - x0;
            let dh = y1 - y0;

            if sx + sw <= 1.0 {
                out.extend_from_slice(&[
                    sx as f32, sy as f32, sw as f32, sh as f32, dx as f32, dy as f32, dw as f32,
                    dh as f32,
                ]);
                count += 1;
            } else {
                let first_w = (1.0 - sx).max(1.0 / 1024.0);
                let first_ratio = (first_w / sw).clamp(0.0, 1.0);
                let second_w = (sw - first_w).max(1.0 / 1024.0);
                out.extend_from_slice(&[
                    sx as f32,
                    sy as f32,
                    first_w as f32,
                    sh as f32,
                    dx as f32,
                    dy as f32,
                    (dw * first_ratio) as f32,
                    dh as f32,
                ]);
                out.extend_from_slice(&[
                    0.0_f32,
                    sy as f32,
                    second_w as f32,
                    sh as f32,
                    (dx + dw * first_ratio) as f32,
                    dy as f32,
                    (dw * (1.0 - first_ratio)) as f32,
                    dh as f32,
                ]);
                count += 2;
            }
        }
    }

    count
}
