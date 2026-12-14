//! Pre-baked mipmapped procedural texture bakers (`seed_tex` 2D noise, `cumulus_3d` volume
//! slice atlas, and distant terrain/architecture albedo+normal LOD tiles).

use super::bundle_format::{
    BakedTexelFormat, BakedTextureImage, BakedTextureKind, BakedTextureSection,
};

/// Pre-bakes all 4 canonical mipmapped procedural textures (`seed_tex`, `cumulus_3d` volume slice
/// atlas, distant terrain albedo+normal LOD tile, and distant architecture albedo+normal LOD tile).
pub fn bake_standard_texture_section(seed: u32) -> BakedTextureSection {
    // 1. 64x64 4-channel tileable `seed_tex` 2D noise (full 7-level mip chain).
    let w2 = 64usize;
    let mut seed_mip0 = vec![0u8; w2 * w2 * 4];
    for y in 0..w2 {
        for x in 0..w2 {
            let u = x as f32 / w2 as f32;
            let v = y as f32 / w2 as f32;
            let f1 = tileable_noise2(u * 8.0, v * 8.0, 8, seed);
            let f2 = tileable_noise2(u * 16.0, v * 16.0, 16, seed ^ 0x5A17);
            let worley = tileable_worley2(u * 8.0, v * 8.0, 8, seed ^ 0x9931);
            let grain = hash_u32_to_unorm(
                (x as u32).wrapping_mul(73856093) ^ (y as u32).wrapping_mul(19349663) ^ seed,
            );
            let o = (y * w2 + x) * 4;
            seed_mip0[o] = to_u8(0.62 * f1 + 0.38 * f2);
            seed_mip0[o + 1] = to_u8(worley);
            seed_mip0[o + 2] = to_u8(grain);
            seed_mip0[o + 3] = to_u8(1.0 - (f2 * 2.0 - 1.0).abs());
        }
    }

    // 2. 3D `cumulus_3d` volume slice atlas: 16 Z-slices of 32x32 packed into a 128x128 (4x4) atlas.
    let slice_dim = 32usize;
    let slices_z = 16usize;
    let atlas_cols = 4usize;
    let atlas_rows = 4usize;
    let aw = slice_dim * atlas_cols;
    let ah = slice_dim * atlas_rows;
    let mut cumulus_mip0 = vec![0u8; aw * ah * 4];
    for sz in 0..slices_z {
        let tile_x = (sz % atlas_cols) * slice_dim;
        let tile_y = (sz / atlas_cols) * slice_dim;
        let wz = sz as f32 / slices_z as f32;
        let alt_profile = (1.0 - (2.0 * wz - 0.85).abs()).clamp(0.0, 1.0);
        for sy in 0..slice_dim {
            for sx in 0..slice_dim {
                let wx = sx as f32 / slice_dim as f32;
                let wy = sy as f32 / slice_dim as f32;
                let base = fbm2(wx * 5.0 + wz * 3.1, wy * 5.0 - wz * 2.7, 3);
                let billow = tileable_worley2(
                    wx * 6.0 + wz * 2.0,
                    wy * 6.0,
                    6,
                    seed ^ (sz as u32 * 97),
                );
                let wisp = tileable_noise2(wx * 12.0, wy * 12.0, 12, seed.wrapping_add(sz as u32));
                let density = ((base * 0.65 + billow * 0.35) * alt_profile).clamp(0.0, 1.0);
                let o = ((tile_y + sy) * aw + (tile_x + sx)) * 4;
                cumulus_mip0[o] = to_u8(base);
                cumulus_mip0[o + 1] = to_u8(billow);
                cumulus_mip0[o + 2] = to_u8(wisp);
                cumulus_mip0[o + 3] = to_u8(density);
            }
        }
    }

    // 3. Distant terrain baked albedo + relief slope LOD tile (64x64 RGBA8).
    let mut terrain_mip0 = vec![0u8; w2 * w2 * 4];
    for y in 0..w2 {
        for x in 0..w2 {
            let u = x as f32 / w2 as f32;
            let v = y as f32 / w2 as f32;
            let strata = tileable_noise2(u * 6.0, v * 12.0, 12, seed ^ 0x1234);
            let moss = tileable_noise2(u * 10.0, v * 10.0, 10, seed ^ 0x7777);
            let o = (y * w2 + x) * 4;
            terrain_mip0[o] = to_u8(0.30 + 0.28 * strata);
            terrain_mip0[o + 1] = to_u8(0.42 + 0.26 * moss);
            terrain_mip0[o + 2] = to_u8(0.26 + 0.20 * strata);
            terrain_mip0[o + 3] = to_u8(0.5 + 0.5 * (strata - moss));
        }
    }

    // 4. Distant architecture facade/roof/lit-window baked LOD tile (64x64 RGBA8).
    let mut arch_mip0 = vec![0u8; w2 * w2 * 4];
    for y in 0..w2 {
        for x in 0..w2 {
            let is_win = (2..=5).contains(&(x % 8)) && (2..=6).contains(&(y % 8));
            let lit =
                hash_u32_to_unorm(((x / 8) as u32 * 131) ^ ((y / 8) as u32 * 977) ^ seed) > 0.42;
            let o = (y * w2 + x) * 4;
            let rgba = if is_win && lit {
                [248, 212, 142, 255]
            } else if is_win {
                [48, 64, 86, 32]
            } else {
                [176, 170, 162, 128]
            };
            arch_mip0[o..o + 4].copy_from_slice(&rgba);
        }
    }

    BakedTextureSection {
        textures: vec![
            BakedTextureImage {
                kind: BakedTextureKind::SeedNoise2D,
                format: BakedTexelFormat::Rgba8Unorm,
                width: w2 as u16,
                height: w2 as u16,
                depth_or_slices: 1,
                atlas_cols: 1,
                atlas_rows: 1,
                mips: build_rgba8_mip_chain(seed_mip0, w2, w2),
            },
            BakedTextureImage {
                kind: BakedTextureKind::CumulusVolume3DAtlas,
                format: BakedTexelFormat::Rgba8Unorm,
                width: aw as u16,
                height: ah as u16,
                depth_or_slices: slices_z as u16,
                atlas_cols: atlas_cols as u8,
                atlas_rows: atlas_rows as u8,
                mips: build_rgba8_mip_chain(cumulus_mip0, aw, ah),
            },
            BakedTextureImage {
                kind: BakedTextureKind::TerrainAlbedoNormalLod,
                format: BakedTexelFormat::Rgba8Srgb,
                width: w2 as u16,
                height: w2 as u16,
                depth_or_slices: 1,
                atlas_cols: 1,
                atlas_rows: 1,
                mips: build_rgba8_mip_chain(terrain_mip0, w2, w2),
            },
            BakedTextureImage {
                kind: BakedTextureKind::ArchitectureAlbedoNormalLod,
                format: BakedTexelFormat::Rgba8Srgb,
                width: w2 as u16,
                height: w2 as u16,
                depth_or_slices: 1,
                atlas_cols: 1,
                atlas_rows: 1,
                mips: build_rgba8_mip_chain(arch_mip0, w2, w2),
            },
        ],
    }
}

fn build_rgba8_mip_chain(mip0: Vec<u8>, width: usize, height: usize) -> Vec<Vec<u8>> {
    let mut mips = Vec::with_capacity(9);
    let mut cur_w = width;
    let mut cur_h = height;
    mips.push(mip0);
    while cur_w > 1 || cur_h > 1 {
        let prev = mips.last().expect("mip0 present");
        let next_w = (cur_w / 2).max(1);
        let next_h = (cur_h / 2).max(1);
        let mut next = vec![0u8; next_w * next_h * 4];
        for ny in 0..next_h {
            for nx in 0..next_w {
                let x0 = (nx * 2).min(cur_w - 1);
                let x1 = (nx * 2 + 1).min(cur_w - 1);
                let y0 = (ny * 2).min(cur_h - 1);
                let y1 = (ny * 2 + 1).min(cur_h - 1);
                let idxs = [
                    (y0 * cur_w + x0) * 4,
                    (y0 * cur_w + x1) * 4,
                    (y1 * cur_w + x0) * 4,
                    (y1 * cur_w + x1) * 4,
                ];
                let dst = (ny * next_w + nx) * 4;
                for c in 0..4 {
                    let sum: u32 = idxs.iter().map(|&i| u32::from(prev[i + c])).sum();
                    next[dst + c] = ((sum + 2) / 4) as u8;
                }
            }
        }
        mips.push(next);
        cur_w = next_w;
        cur_h = next_h;
    }
    mips
}

#[inline]
pub fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len < 1e-8 {
        [0.0, 1.0, 0.0]
    } else {
        [v[0] / len, v[1] / len, v[2] / len]
    }
}

#[inline]
fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[inline]
pub fn hash_u32_to_unorm(mut x: u32) -> f32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^= x >> 16;
    (x >> 8) as f32 / ((1u32 << 24) as f32)
}

pub(super) fn tileable_noise2(x: f32, y: f32, period: i32, seed: u32) -> f32 {
    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let fx = x - ix as f32;
    let fy = y - iy as f32;
    let ux = fx * fx * (3.0 - 2.0 * fx);
    let uy = fy * fy * (3.0 - 2.0 * fy);
    let h = |gx: i32, gy: i32| -> f32 {
        let px = gx.rem_euclid(period) as u32;
        let py = gy.rem_euclid(period) as u32;
        hash_u32_to_unorm(px.wrapping_mul(374761393) ^ py.wrapping_mul(668265263) ^ seed)
    };
    let ab = h(ix, iy) + (h(ix.wrapping_add(1), iy) - h(ix, iy)) * ux;
    let cd = h(ix, iy.wrapping_add(1))
        + (h(ix.wrapping_add(1), iy.wrapping_add(1)) - h(ix, iy.wrapping_add(1))) * ux;
    ab + (cd - ab) * uy
}

pub(super) fn tileable_worley2(x: f32, y: f32, period: i32, seed: u32) -> f32 {
    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let mut min_d2 = 4.0f32;
    for dy in -1..=1 {
        for dx in -1..=1 {
            let cx = ix.wrapping_add(dx);
            let cy = iy.wrapping_add(dy);
            let px = cx.rem_euclid(period) as u32;
            let py = cy.rem_euclid(period) as u32;
            let jx =
                hash_u32_to_unorm(px.wrapping_mul(1103515245) ^ py.wrapping_mul(12345) ^ seed);
            let jy = hash_u32_to_unorm(px.wrapping_mul(214013) ^ py.wrapping_mul(2531011) ^ seed);
            let rx = (cx as f32 + jx) - x;
            let ry = (cy as f32 + jy) - y;
            min_d2 = min_d2.min(rx * rx + ry * ry);
        }
    }
    (1.0 - min_d2.sqrt()).clamp(0.0, 1.0)
}

pub(super) fn fbm2(mut x: f32, mut y: f32, octaves: usize) -> f32 {
    let mut sum = 0.0f32;
    let mut amp = 0.5f32;
    let mut norm = 0.0f32;
    for oct in 0..octaves {
        sum += amp * tileable_noise2(x, y, 64, (oct as u32).wrapping_mul(0x9E37));
        norm += amp;
        x = x * 2.03 + 7.1;
        y = y * 2.01 - 3.4;
        amp *= 0.5;
    }
    (sum / norm.max(1e-6)).clamp(0.0, 1.0)
}
