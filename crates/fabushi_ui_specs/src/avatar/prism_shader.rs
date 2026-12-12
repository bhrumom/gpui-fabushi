//! Pure-Rust Multi-Stop Rainbow / CD-Foil / Obsidian Oil-Slick / Hyper-Jewel Fresnel Shader
//! and circular swatch renderer for Fabushi Prism Avatars (zero GPUI dependency).

use image::{Rgba, RgbaImage};

use super::prism_catalog::{PrismColorId, PrismFinish, PrismShaderMode};
use super::prism_sdf::PrismNormalSprite;

struct PaletteShaderData {
    mode: PrismShaderMode,
    stops: &'static [[f32; 3]],
    base_a: [f32; 3],
    base_b: [f32; 3],
    core_a: [f32; 3],
    core_b: [f32; 3],
    rim_a: [f32; 3],
    rim_b: [f32; 3],
    sheen: [f32; 3],
    freq: f32,
    fresnel_shift: f32,
    sheen_amt: f32,
}

pub(crate) const STOPS_PRISM_RAINBOW: &[[f32; 3]] = &[
    [255.0, 34.0, 132.0],
    [255.0, 118.0, 18.0],
    [255.0, 228.0, 24.0],
    [18.0, 242.0, 164.0],
    [0.0, 204.0, 255.0],
    [122.0, 68.0, 255.0],
    [255.0, 34.0, 132.0],
];
const STOPS_CANDY_HOLO: &[[f32; 3]] = &[
    [255.0, 52.0, 148.0],
    [255.0, 146.0, 54.0],
    [255.0, 232.0, 64.0],
    [46.0, 246.0, 204.0],
    [62.0, 138.0, 255.0],
    [204.0, 96.0, 255.0],
    [255.0, 52.0, 148.0],
];
const STOPS_LASER_CD: &[[f32; 3]] = &[
    [0.0, 245.0, 255.0],
    [148.0, 255.0, 36.0],
    [255.0, 224.0, 28.0],
    [255.0, 36.0, 192.0],
    [72.0, 96.0, 255.0],
    [0.0, 245.0, 255.0],
];
const STOPS_TROPICAL_NEON: &[[f32; 3]] = &[
    [255.0, 44.0, 96.0],
    [255.0, 134.0, 0.0],
    [184.0, 255.0, 20.0],
    [0.0, 242.0, 212.0],
    [24.0, 110.0, 255.0],
    [255.0, 44.0, 96.0],
];
const STOPS_OBSIDIAN_RAINBOW: &[[f32; 3]] = &[
    [255.0, 34.0, 148.0],
    [255.0, 184.0, 12.0],
    [32.0, 255.0, 162.0],
    [0.0, 228.0, 255.0],
    [146.0, 72.0, 255.0],
    [255.0, 34.0, 148.0],
];
const STOPS_AURORA_UNICORN: &[[f32; 3]] = &[
    [18.0, 244.0, 255.0],
    [72.0, 255.0, 178.0],
    [255.0, 232.0, 74.0],
    [255.0, 84.0, 186.0],
    [146.0, 84.0, 255.0],
    [18.0, 244.0, 255.0],
];
const STOPS_SUNSET_RAINBOW: &[[f32; 3]] = &[
    [255.0, 24.0, 108.0],
    [255.0, 104.0, 12.0],
    [255.0, 224.0, 26.0],
    [255.0, 58.0, 198.0],
    [46.0, 102.0, 255.0],
    [255.0, 24.0, 108.0],
];
const STOPS_CYBER_RAINBOW: &[[f32; 3]] = &[
    [0.0, 247.0, 255.0],
    [40.0, 92.0, 255.0],
    [156.0, 42.0, 255.0],
    [255.0, 28.0, 156.0],
    [184.0, 255.0, 26.0],
    [0.0, 247.0, 255.0],
];

const fn palette_data(color: PrismColorId) -> PaletteShaderData {
    let z = [0.0; 3];
    match color {
        PrismColorId::PrismRainbow => PaletteShaderData {
            mode: PrismShaderMode::Rainbow,
            stops: STOPS_PRISM_RAINBOW,
            base_a: z,
            base_b: z,
            core_a: z,
            core_b: z,
            rim_a: z,
            rim_b: z,
            sheen: [255.0, 255.0, 255.0],
            freq: 0.72,
            fresnel_shift: 0.34,
            sheen_amt: 0.42,
        },
        PrismColorId::CandyHolo => PaletteShaderData {
            mode: PrismShaderMode::Rainbow,
            stops: STOPS_CANDY_HOLO,
            base_a: z,
            base_b: z,
            core_a: z,
            core_b: z,
            rim_a: z,
            rim_b: z,
            sheen: [255.0, 250.0, 242.0],
            freq: 0.64,
            fresnel_shift: 0.28,
            sheen_amt: 0.48,
        },
        PrismColorId::LaserCd => PaletteShaderData {
            mode: PrismShaderMode::CdFoil,
            stops: STOPS_LASER_CD,
            base_a: [212.0, 226.0, 248.0],
            base_b: [244.0, 249.0, 255.0],
            core_a: z,
            core_b: z,
            rim_a: z,
            rim_b: z,
            sheen: [255.0, 255.0, 255.0],
            freq: 1.05,
            fresnel_shift: 0.55,
            sheen_amt: 0.58,
        },
        PrismColorId::TropicalNeon => PaletteShaderData {
            mode: PrismShaderMode::Rainbow,
            stops: STOPS_TROPICAL_NEON,
            base_a: z,
            base_b: z,
            core_a: z,
            core_b: z,
            rim_a: z,
            rim_b: z,
            sheen: [255.0, 255.0, 224.0],
            freq: 0.68,
            fresnel_shift: 0.36,
            sheen_amt: 0.40,
        },
        PrismColorId::ObsidianRainbow => PaletteShaderData {
            mode: PrismShaderMode::OilSlick,
            stops: STOPS_OBSIDIAN_RAINBOW,
            base_a: [18.0, 22.0, 38.0],
            base_b: [36.0, 42.0, 72.0],
            core_a: z,
            core_b: z,
            rim_a: z,
            rim_b: z,
            sheen: [232.0, 248.0, 255.0],
            freq: 0.92,
            fresnel_shift: 0.48,
            sheen_amt: 0.50,
        },
        PrismColorId::AuroraUnicorn => PaletteShaderData {
            mode: PrismShaderMode::Rainbow,
            stops: STOPS_AURORA_UNICORN,
            base_a: z,
            base_b: z,
            core_a: z,
            core_b: z,
            rim_a: z,
            rim_b: z,
            sheen: [255.0, 252.0, 255.0],
            freq: 0.62,
            fresnel_shift: 0.30,
            sheen_amt: 0.46,
        },
        PrismColorId::SunsetRainbow => PaletteShaderData {
            mode: PrismShaderMode::Rainbow,
            stops: STOPS_SUNSET_RAINBOW,
            base_a: z,
            base_b: z,
            core_a: z,
            core_b: z,
            rim_a: z,
            rim_b: z,
            sheen: [255.0, 248.0, 224.0],
            freq: 0.66,
            fresnel_shift: 0.32,
            sheen_amt: 0.44,
        },
        PrismColorId::CyberRainbow => PaletteShaderData {
            mode: PrismShaderMode::Rainbow,
            stops: STOPS_CYBER_RAINBOW,
            base_a: z,
            base_b: z,
            core_a: z,
            core_b: z,
            rim_a: z,
            rim_b: z,
            sheen: [235.0, 255.0, 255.0],
            freq: 0.74,
            fresnel_shift: 0.38,
            sheen_amt: 0.46,
        },
        PrismColorId::HyperCobalt => PaletteShaderData {
            mode: PrismShaderMode::Jewel,
            stops: &[],
            base_a: z,
            base_b: z,
            core_a: [24.0, 72.0, 255.0],
            core_b: [54.0, 146.0, 255.0],
            rim_a: [0.0, 250.0, 255.0],
            rim_b: [232.0, 68.0, 255.0],
            sheen: [210.0, 252.0, 255.0],
            freq: 1.0,
            fresnel_shift: 0.0,
            sheen_amt: 0.5,
        },
        PrismColorId::SolarTangerine => PaletteShaderData {
            mode: PrismShaderMode::Jewel,
            stops: &[],
            base_a: z,
            base_b: z,
            core_a: [255.0, 74.0, 10.0],
            core_b: [255.0, 162.0, 18.0],
            rim_a: [255.0, 240.0, 56.0],
            rim_b: [255.0, 36.0, 158.0],
            sheen: [255.0, 248.0, 200.0],
            freq: 1.0,
            fresnel_shift: 0.0,
            sheen_amt: 0.5,
        },
        PrismColorId::NeonEmerald => PaletteShaderData {
            mode: PrismShaderMode::Jewel,
            stops: &[],
            base_a: z,
            base_b: z,
            core_a: [0.0, 208.0, 136.0],
            core_b: [28.0, 242.0, 196.0],
            rim_a: [198.0, 255.0, 32.0],
            rim_b: [0.0, 192.0, 255.0],
            sheen: [222.0, 255.0, 240.0],
            freq: 1.0,
            fresnel_shift: 0.0,
            sheen_amt: 0.5,
        },
        PrismColorId::ShockMagenta => PaletteShaderData {
            mode: PrismShaderMode::Jewel,
            stops: &[],
            base_a: z,
            base_b: z,
            core_a: [255.0, 18.0, 116.0],
            core_b: [255.0, 78.0, 162.0],
            rim_a: [255.0, 216.0, 42.0],
            rim_b: [0.0, 236.0, 255.0],
            sheen: [255.0, 226.0, 248.0],
            freq: 1.0,
            fresnel_shift: 0.0,
            sheen_amt: 0.5,
        },
        PrismColorId::UltraViolet => PaletteShaderData {
            mode: PrismShaderMode::Jewel,
            stops: &[],
            base_a: z,
            base_b: z,
            core_a: [108.0, 38.0, 255.0],
            core_b: [164.0, 86.0, 255.0],
            rim_a: [18.0, 248.0, 255.0],
            rim_b: [255.0, 68.0, 196.0],
            sheen: [234.0, 240.0, 255.0],
            freq: 1.0,
            fresnel_shift: 0.0,
            sheen_amt: 0.5,
        },
        PrismColorId::SunburstGold => PaletteShaderData {
            mode: PrismShaderMode::Jewel,
            stops: &[],
            base_a: z,
            base_b: z,
            core_a: [255.0, 148.0, 0.0],
            core_b: [255.0, 222.0, 36.0],
            rim_a: [255.0, 72.0, 188.0],
            rim_b: [32.0, 248.0, 224.0],
            sheen: [255.0, 252.0, 210.0],
            freq: 1.0,
            fresnel_shift: 0.0,
            sheen_amt: 0.5,
        },
        PrismColorId::ElectricCyan => PaletteShaderData {
            mode: PrismShaderMode::Jewel,
            stops: &[],
            base_a: z,
            base_b: z,
            core_a: [0.0, 174.0, 255.0],
            core_b: [36.0, 242.0, 255.0],
            rim_a: [174.0, 255.0, 46.0],
            rim_b: [184.0, 76.0, 255.0],
            sheen: [226.0, 254.0, 255.0],
            freq: 1.0,
            fresnel_shift: 0.0,
            sheen_amt: 0.5,
        },
        PrismColorId::CherryLaser => PaletteShaderData {
            mode: PrismShaderMode::Jewel,
            stops: &[],
            base_a: z,
            base_b: z,
            core_a: [255.0, 28.0, 68.0],
            core_b: [255.0, 92.0, 82.0],
            rim_a: [255.0, 226.0, 52.0],
            rim_b: [46.0, 240.0, 255.0],
            sheen: [255.0, 238.0, 224.0],
            freq: 1.0,
            fresnel_shift: 0.0,
            sheen_amt: 0.5,
        },
    }
}

#[inline]
pub(crate) fn clamp01(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

#[inline]
fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
pub(crate) fn mix_f(a: f32, b: f32, t: f32) -> f32 {
    mix(a, b, t)
}

#[inline]
pub(crate) fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = clamp01((x - e0) / (e1 - e0));
    t * t * (3.0 - 2.0 * t)
}

#[inline]
pub(crate) fn sample_stops(stops: &[[f32; 3]], t: f32) -> [f32; 3] {
    let u = t.rem_euclid(1.0);
    let n = stops.len() - 1;
    let scaled = u * n as f32;
    let i = (scaled.floor() as usize).min(n - 1);
    let f = scaled - i as f32;
    let sf = f * f * (3.0 - 2.0 * f);
    let a = stops[i];
    let b = stops[i + 1];
    [
        a[0] + (b[0] - a[0]) * sf,
        a[1] + (b[1] - a[1]) * sf,
        a[2] + (b[2] - a[2]) * sf,
    ]
}

/// Shades only active pixels of a pre-baked `PrismNormalSprite` into a flat `res × res` RGBA buffer.
pub(crate) fn shade_sprite_buffer(
    sprite: &PrismNormalSprite,
    color: PrismColorId,
    finish: PrismFinish,
    phase_shift: f32,
    tilt_x: f32,
    tilt_y: f32,
) -> Vec<u8> {
    let res = sprite.res as usize;
    let mut data = vec![0u8; res * res * 4];
    let pal = palette_data(color);
    let is_flat = finish == PrismFinish::MinimalFlat;
    let is_prism = finish == PrismFinish::LiquidPrism;
    let p_boost = if is_prism { 1.32 } else { 1.0 };
    let sin_phase_07 = (phase_shift * 0.7).sin() * 0.14;
    let sin_phase_08 = (phase_shift * 0.8).sin() * 0.14;

    for i in 0..sprite.count() {
        let p = sprite.idx[i] as usize;
        let a = sprite.alpha[i];
        let u = sprite.u[i];
        let v = sprite.v[i];
        let nx = sprite.nx[i];
        let ny = sprite.ny[i];
        let nz = sprite.nz[i];
        let inv_n = 1.0 - nz;
        let fresnel = inv_n.powf(if is_prism { 1.22 } else { 1.45 });
        let diag = (nx + tilt_x * 0.28) * 0.65 - (ny + tilt_y * 0.28) * 0.76;

        let (r, g, b) = match pal.mode {
            PrismShaderMode::Rainbow => {
                let normal_term = if is_flat {
                    0.0
                } else {
                    ((nx + tilt_x * 0.35) * 0.28 - (ny + tilt_y * 0.35) * 0.24) * 0.55
                        + inv_n * pal.fresnel_shift
                };
                let coord =
                    (u * 0.62 + v * 0.56) * pal.freq * p_boost + normal_term + phase_shift * 0.22;
                let [mut r, mut g, mut b] = sample_stops(pal.stops, coord);
                if !is_flat {
                    let [r2, g2, b2] =
                        sample_stops(pal.stops, coord + if is_prism { 0.34 } else { 0.26 });
                    let rim_w = (fresnel * if is_prism { 0.80 } else { 0.68 }).clamp(0.0, 0.82);
                    r = mix(r, r2, rim_w);
                    g = mix(g, g2, rim_w);
                    b = mix(b, b2, rim_w);
                    let d_rib = (diag + 0.24 + sin_phase_07) * if is_prism { 4.2 } else { 3.8 };
                    let ribbon = (-d_rib * d_rib).exp() * (0.26 + 0.34 * nz);
                    let rw = (ribbon * pal.sheen_amt * if is_prism { 1.75 } else { 1.38 })
                        .clamp(0.0, if is_prism { 0.64 } else { 0.52 });
                    r = mix(r, pal.sheen[0], rw);
                    g = mix(g, pal.sheen[1], rw);
                    b = mix(b, pal.sheen[2], rw);
                    let glow = inv_n * inv_n * inv_n * if is_prism { 0.38 } else { 0.28 };
                    r = (r + r2 * glow).min(255.0);
                    g = (g + g2 * glow).min(255.0);
                    b = (b + b2 * glow).min(255.0);
                }
                (r, g, b)
            }
            PrismShaderMode::CdFoil => {
                let coord = (u * 0.55 - v * 0.55) * pal.freq * p_boost
                    + ((nx + tilt_x * 0.38) * 0.55 - (ny + tilt_y * 0.38) * 0.52) * 0.75
                    + inv_n * pal.fresnel_shift
                    + phase_shift * 0.28;
                let [sr, sg, sb] = sample_stops(pal.stops, coord);
                if is_flat {
                    (mix(232.0, sr, 0.72), mix(238.0, sg, 0.72), mix(250.0, sb, 0.72))
                } else {
                    let tone_t = clamp01(0.5 + nx * 0.35 - ny * 0.42);
                    let r = mix(pal.base_a[0], pal.base_b[0], tone_t);
                    let g = mix(pal.base_a[1], pal.base_b[1], tone_t);
                    let b = mix(pal.base_a[2], pal.base_b[2], tone_t);
                    let wave = 0.5
                        + 0.5
                            * (((nx + tilt_x * 0.3) * 2.2 - (ny + tilt_y * 0.3) * 2.0
                                + inv_n * 3.0
                                + phase_shift)
                                * 2.4)
                                .sin();
                    let ir_w = ((if is_prism { 0.46 } else { 0.32 }) + fresnel * 0.74 + wave * 0.32)
                        .clamp(0.0, 0.96);
                    let r = mix(r, sr, ir_w);
                    let g = mix(g, sg, ir_w);
                    let b = mix(b, sb, ir_w);
                    let d_rib = (diag + 0.20 + sin_phase_08) * 4.4;
                    let rw = ((-d_rib * d_rib).exp() * (0.45 + 0.35 * nz))
                        .clamp(0.0, if is_prism { 0.78 } else { 0.68 });
                    (mix(r, 255.0, rw), mix(g, 255.0, rw), mix(b, 255.0, rw))
                }
            }
            PrismShaderMode::OilSlick => {
                let coord = (u * 0.50 + v * 0.50) * pal.freq * p_boost
                    + ((nx + tilt_x * 0.38) * 0.55 - (ny + tilt_y * 0.38) * 0.50) * 0.70
                    + inv_n * pal.fresnel_shift
                    + phase_shift * 0.26;
                let [sr, sg, sb] = sample_stops(pal.stops, coord);
                if is_flat {
                    (mix(24.0, sr, 0.48), mix(28.0, sg, 0.48), mix(46.0, sb, 0.48))
                } else {
                    let tone_t = clamp01(0.5 + nx * 0.35 - ny * 0.42);
                    let r = mix(pal.base_a[0], pal.base_b[0], tone_t);
                    let g = mix(pal.base_a[1], pal.base_b[1], tone_t);
                    let b = mix(pal.base_a[2], pal.base_b[2], tone_t);
                    let ir_w = (inv_n.powf(if is_prism { 1.02 } else { 1.18 })
                        * if is_prism { 1.22 } else { 1.08 }
                        + smoothstep(0.08, 0.90, 0.5 + 0.5 * (diag * 3.5 + phase_shift).sin())
                            * if is_prism { 0.34 } else { 0.22 })
                    .clamp(0.0, 0.97);
                    let r = mix(r, sr, ir_w);
                    let g = mix(g, sg, ir_w);
                    let b = mix(b, sb, ir_w);
                    let d_rib = (diag + 0.22 + sin_phase_07) * 4.5;
                    let rw = ((-d_rib * d_rib).exp() * (0.35 + 0.30 * nz))
                        .clamp(0.0, if is_prism { 0.62 } else { 0.52 });
                    let glow = inv_n.powf(2.8) * 0.36;
                    (
                        (mix(r, pal.sheen[0], rw) + sr * glow).min(255.0),
                        (mix(g, pal.sheen[1], rw) + sg * glow).min(255.0),
                        (mix(b, pal.sheen[2], rw) + sb * glow).min(255.0),
                    )
                }
            }
            PrismShaderMode::Jewel => {
                if is_flat {
                    let t = clamp01(u * 0.55 + v * 0.55);
                    (
                        mix(pal.core_a[0], pal.core_b[0], t),
                        mix(pal.core_a[1], pal.core_b[1], t),
                        mix(pal.core_a[2], pal.core_b[2], t),
                    )
                } else {
                    let tone_t = clamp01(0.5 + nx * 0.36 - ny * 0.42);
                    let r = mix(pal.core_a[0], pal.core_b[0], tone_t);
                    let g = mix(pal.core_a[1], pal.core_b[1], tone_t);
                    let b = mix(pal.core_a[2], pal.core_b[2], tone_t);
                    let opd = inv_n * if is_prism { 3.2 } else { 2.4 }
                        + ((nx + tilt_x * 0.34) * 0.80 - (ny + tilt_y * 0.34) * 0.74)
                            * if is_prism { 2.1 } else { 1.65 }
                        + phase_shift;
                    let band_a = 0.5 + 0.5 * (opd * 2.4 + 0.4).sin();
                    let band_b = 0.5 + 0.5 * (opd * 1.9 - 0.7).cos();
                    let ir_r = mix(pal.rim_a[0], pal.rim_b[0], band_a);
                    let ir_g = mix(pal.rim_a[1], pal.rim_b[1], band_a);
                    let ir_b = mix(pal.rim_a[2], pal.rim_b[2], band_a);
                    let ir_w = (fresnel * if is_prism { 0.98 } else { 0.94 }
                        + smoothstep(0.30, 0.94, band_b) * if is_prism { 0.48 } else { 0.32 })
                    .clamp(0.0, 0.95);
                    let r = mix(r, ir_r, ir_w);
                    let g = mix(g, ir_g, ir_w);
                    let b = mix(b, ir_b, ir_w);
                    let d_rib = (diag + 0.22 + sin_phase_07) * 3.8;
                    let rw = ((-d_rib * d_rib).exp() * (0.30 + 0.34 * nz))
                        .clamp(0.0, if is_prism { 0.68 } else { 0.58 });
                    let r = mix(r, pal.sheen[0], rw);
                    let g = mix(g, pal.sheen[1], rw);
                    let b = mix(b, pal.sheen[2], rw);
                    let glow = inv_n.powf(3.2) * if is_prism { 0.56 } else { 0.45 };
                    (
                        (r + ir_r * glow * 0.45).min(255.0),
                        (g + ir_g * glow * 0.45).min(255.0),
                        (b + ir_b * glow * 0.45).min(255.0),
                    )
                }
            }
        };

        data[p] = r.round().clamp(0.0, 255.0) as u8;
        data[p + 1] = g.round().clamp(0.0, 255.0) as u8;
        data[p + 2] = b.round().clamp(0.0, 255.0) as u8;
        data[p + 3] = a;
    }

    data
}

/// Renders a crisp multi-stop rainbow/jewel circular swatch orb for UI color pickers.
pub fn render_prism_swatch_rgba(color: PrismColorId, pixel_size: u32) -> RgbaImage {
    let sz = pixel_size.clamp(12, 128);
    let mut img = RgbaImage::new(sz, sz);
    let pal = palette_data(color);
    let half = sz as f32 * 0.5;
    let rad = half - 0.75;

    for py in 0..sz {
        let dy = py as f32 + 0.5 - half;
        let v = py as f32 / sz as f32;
        for px in 0..sz {
            let dx = px as f32 + 0.5 - half;
            let dist = dx.hypot(dy);
            let cov = clamp01(0.5 + (rad - dist));
            if cov <= 0.01 {
                continue;
            }
            let u = px as f32 / sz as f32;
            let t = clamp01((u + v) * 0.5);
            let (r, g, b) = match pal.mode {
                PrismShaderMode::Rainbow => {
                    let [r, g, b] = sample_stops(pal.stops, t * 0.86);
                    (r, g, b)
                }
                PrismShaderMode::CdFoil => {
                    let [sr, sg, sb] = sample_stops(pal.stops, t * 1.15);
                    let w = 0.42 + 0.52 * (t * std::f32::consts::PI).sin();
                    (mix(234.0, sr, w), mix(240.0, sg, w), mix(252.0, sb, w))
                }
                PrismShaderMode::OilSlick => {
                    let [sr, sg, sb] = sample_stops(pal.stops, t * 0.95);
                    let edge = ((dist / rad).powf(1.55) * 1.12).clamp(0.0, 0.96);
                    (mix(22.0, sr, edge), mix(26.0, sg, edge), mix(44.0, sb, edge))
                }
                PrismShaderMode::Jewel => {
                    let mid = if t < 0.5 {
                        let k = t * 2.0;
                        [
                            mix(pal.rim_a[0], pal.core_a[0], k),
                            mix(pal.rim_a[1], pal.core_a[1], k),
                            mix(pal.rim_a[2], pal.core_a[2], k),
                        ]
                    } else {
                        let k = (t - 0.5) * 2.0;
                        [
                            mix(pal.core_b[0], pal.rim_b[0], k),
                            mix(pal.core_b[1], pal.rim_b[1], k),
                            mix(pal.core_b[2], pal.rim_b[2], k),
                        ]
                    };
                    (mid[0], mid[1], mid[2])
                }
            };
            let spec = (-((u - 0.30).powi(2) + (v - 0.28).powi(2)) * 9.5).exp() * 0.28;
            img.put_pixel(
                px,
                py,
                Rgba([
                    mix(r, 255.0, spec).round().clamp(0.0, 255.0) as u8,
                    mix(g, 255.0, spec).round().clamp(0.0, 255.0) as u8,
                    mix(b, 255.0, spec).round().clamp(0.0, 255.0) as u8,
                    (cov * 255.0).round().clamp(0.0, 255.0) as u8,
                ]),
            );
        }
    }
    img
}
