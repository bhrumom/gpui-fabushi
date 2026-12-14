//! Procedural multi-LOD 3D mesh builders and mipmapped noise/volume/LOD texture bakers
//! for Fabushi Native 3D `.fbscene` worlds.

use std::f32::consts::{PI, TAU};

use super::bundle_format::{MaterialKind, PackedVertex32, SubmeshRange};
use super::texture_baker::fbm2;
pub use super::texture_baker::{bake_standard_texture_section, hash_u32_to_unorm, normalize3};

/// Shared vertex/index buffer accumulator tracking submesh ranges and local/world bounds.
#[derive(Debug, Default)]
pub struct SceneMeshBuilder {
    pub vertices: Vec<PackedVertex32>,
    pub indices: Vec<u32>,
    pub submeshes: Vec<SubmeshRange>,
}

impl SceneMeshBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a complete submesh from `verts` and 0-based `local_indices`, returning its `mesh_id`.
    pub fn push_submesh(
        &mut self,
        lod_level: u8,
        material_kind: MaterialKind,
        label: impl Into<String>,
        verts: &[PackedVertex32],
        local_indices: &[u32],
    ) -> u16 {
        let mesh_id = self.submeshes.len() as u16;
        let vertex_offset = self.vertices.len() as u32;
        let first_index = self.indices.len() as u32;
        let mut max_r2 = 0.01f32;
        for v in verts {
            let r2 = v.pos[0] * v.pos[0] + v.pos[1] * v.pos[1] + v.pos[2] * v.pos[2];
            if r2 > max_r2 {
                max_r2 = r2;
            }
            self.vertices.push(*v);
        }
        for &li in local_indices {
            self.indices.push(vertex_offset + li);
        }
        self.submeshes.push(SubmeshRange {
            mesh_id,
            lod_level,
            material_kind,
            first_index,
            index_count: local_indices.len() as u32,
            vertex_offset,
            vertex_count: verts.len() as u32,
            local_bounding_radius: max_r2.sqrt(),
            label: label.into(),
        });
        mesh_id
    }
}

/// Builds a 3D displaced tectonic country slice wedge (`z in [r_inner..r_outer]`,
/// `angle in [-half_angle..+half_angle]`) with top biome relief, cliff side-skirts, and base slab.
#[allow(clippy::too_many_arguments)]
pub fn build_country_wedge_lod(
    builder: &mut SceneMeshBuilder,
    r_inner: f32,
    r_outer: f32,
    half_angle: f32,
    radial_segs: usize,
    angular_segs: usize,
    biome_seed: u32,
    ridge_amp: f32,
    low_rgb: [u8; 3],
    mid_rgb: [u8; 3],
    high_rgb: [u8; 3],
    cliff_rgb: [u8; 3],
    lod_level: u8,
    label: &str,
) -> u16 {
    let rs = radial_segs.max(2);
    let asg = angular_segs.max(2);
    let cols = asg + 1;
    let mut verts = Vec::with_capacity((rs + 1) * cols * 2 + (rs + asg) * 4);
    let mut idxs = Vec::with_capacity(rs * asg * 12 + (rs + asg) * 12);

    let sample_h = |u: f32, v: f32| -> f32 {
        let r = r_inner + (r_outer - r_inner) * v;
        let ang = (-half_angle) + (2.0 * half_angle) * u;
        let wx = r * ang.sin() * 0.0022;
        let wz = r * ang.cos() * 0.0022;
        let edge_fade = (u * (1.0 - u) * 4.0).clamp(0.0, 1.0).sqrt()
            * (v * (1.0 - v) * 4.0).clamp(0.08, 1.0);
        let seed_phase = (biome_seed & 1023) as f32;
        let n1 = fbm2(wx + seed_phase * 3.17, wz + seed_phase * 1.91, 4);
        let ridge = 1.0 - (fbm2(wx * 1.9 + 11.3, wz * 1.9 - 5.7, 3) * 2.0 - 1.0).abs();
        (n1 * 0.55 + ridge * ridge * 0.65) * ridge_amp * edge_fade
    };

    // 1. Displaced upper biome terrain grid centered around local origin (for compact bounding radius)
    // Note: local coordinates are relative to wedge center `(0, 0, r_mid)` so GPU culling spheres are tight!
    let r_mid = 0.5 * (r_inner + r_outer);
    for iv in 0..=rs {
        let v = iv as f32 / rs as f32;
        let r = r_inner + (r_outer - r_inner) * v;
        for iu in 0..=asg {
            let u = iu as f32 / asg as f32;
            let ang = (-half_angle) + (2.0 * half_angle) * u;
            let h = sample_h(u, v);
            let du = 0.015;
            let dv = 0.015;
            let hx = sample_h((u + du).min(1.0), v) - sample_h((u - du).max(0.0), v);
            let hz = sample_h(u, (v + dv).min(1.0)) - sample_h(u, (v - dv).max(0.0));
            let span_x = (2.0 * half_angle * r * 2.0 * du).max(1.0);
            let span_z = ((r_outer - r_inner) * 2.0 * dv).max(1.0);
            let n = normalize3([-hx / span_x, 1.0, -hz / span_z]);

            let h_norm = (h / ridge_amp.max(1.0)).clamp(0.0, 1.0);
            let rgb = if h_norm < 0.48 {
                lerp_rgb(low_rgb, mid_rgb, h_norm / 0.48)
            } else {
                lerp_rgb(mid_rgb, high_rgb, (h_norm - 0.48) / 0.52)
            };
            let pos = [r * ang.sin(), h, r * ang.cos() - r_mid];
            verts.push(PackedVertex32::new(
                pos,
                n,
                [u, v],
                [rgb[0], rgb[1], rgb[2], 255],
                0.78 - 0.18 * h_norm,
                0.04,
                0.72 + 0.28 * h_norm,
                if h_norm > 0.76 {
                    MaterialKind::SnowIce
                } else {
                    MaterialKind::Terrain
                },
            ));
        }
    }
    for iv in 0..rs {
        for iu in 0..asg {
            let a = (iv * cols + iu) as u32;
            let b = a + cols as u32;
            let c = a + 1;
            let d = b + 1;
            idxs.extend_from_slice(&[a, b, c, c, b, d]);
        }
    }

    // 2. Tectonic cliff side-skirts + bottom rock plate (`y = -82.0`) so slices are solid 3D blocks.
    let skirt_depth = -82.0f32;
    let bottom_base = verts.len() as u32;
    for iv in 0..=rs {
        let v = iv as f32 / rs as f32;
        let r = r_inner + (r_outer - r_inner) * v;
        for iu in 0..=asg {
            let u = iu as f32 / asg as f32;
            let ang = (-half_angle) + (2.0 * half_angle) * u;
            let pos = [r * ang.sin(), skirt_depth, r * ang.cos() - r_mid];
            verts.push(PackedVertex32::new(
                pos,
                [0.0, -1.0, 0.0],
                [u, v],
                [cliff_rgb[0], cliff_rgb[1], cliff_rgb[2], 255],
                0.88,
                0.05,
                0.65,
                MaterialKind::RockCliff,
            ));
        }
    }
    for iv in 0..rs {
        for iu in 0..asg {
            let a = bottom_base + (iv * cols + iu) as u32;
            let b = a + cols as u32;
            let c = a + 1;
            let d = b + 1;
            idxs.extend_from_slice(&[a, c, b, c, d, b]);
        }
    }

    // Stitch left/right radial cliff walls (`iu = 0` and `iu = asg`).
    for &(iu, nx_sign) in &[(0usize, -1.0f32), (asg, 1.0f32)] {
        for iv in 0..rs {
            let top0 = (iv * cols + iu) as u32;
            let top1 = ((iv + 1) * cols + iu) as u32;
            let bot0 = bottom_base + top0;
            let bot1 = bottom_base + top1;
            if nx_sign < 0.0 {
                idxs.extend_from_slice(&[top0, bot0, top1, top1, bot0, bot1]);
            } else {
                idxs.extend_from_slice(&[top0, top1, bot0, top1, bot1, bot0]);
            }
        }
    }
    // Stitch inner/outer arc cliff walls (`iv = 0` and `iv = rs`).
    for &(iv, nz_sign) in &[(0usize, -1.0f32), (rs, 1.0f32)] {
        for iu in 0..asg {
            let top0 = (iv * cols + iu) as u32;
            let top1 = top0 + 1;
            let bot0 = bottom_base + top0;
            let bot1 = bottom_base + top1;
            if nz_sign < 0.0 {
                idxs.extend_from_slice(&[top0, top1, bot0, top1, bot1, bot0]);
            } else {
                idxs.extend_from_slice(&[top0, bot0, top1, top1, bot0, bot1]);
            }
        }
    }

    builder.push_submesh(lod_level, MaterialKind::Terrain, label, &verts, &idxs)
}

/// Builds an axis-aligned 24-vertex crisp-normal 3D box centered at `(0, 0, 0)`.
pub fn build_box_mesh(
    builder: &mut SceneMeshBuilder,
    half: [f32; 3],
    rgba: [u8; 4],
    material: MaterialKind,
    roughness: f32,
    metallic: f32,
    label: &str,
) -> u16 {
    let [hx, hy, hz] = half;
    let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
        (
            [0.0, 0.0, 1.0],
            [[-hx, -hy, hz], [hx, -hy, hz], [hx, hy, hz], [-hx, hy, hz]],
        ),
        (
            [0.0, 0.0, -1.0],
            [[hx, -hy, -hz], [-hx, -hy, -hz], [-hx, hy, -hz], [hx, hy, -hz]],
        ),
        (
            [1.0, 0.0, 0.0],
            [[hx, -hy, hz], [hx, -hy, -hz], [hx, hy, -hz], [hx, hy, hz]],
        ),
        (
            [-1.0, 0.0, 0.0],
            [[-hx, -hy, -hz], [-hx, -hy, hz], [-hx, hy, hz], [-hx, hy, -hz]],
        ),
        (
            [0.0, 1.0, 0.0],
            [[-hx, hy, hz], [hx, hy, hz], [hx, hy, -hz], [-hx, hy, -hz]],
        ),
        (
            [0.0, -1.0, 0.0],
            [[-hx, -hy, -hz], [hx, -hy, -hz], [hx, -hy, hz], [-hx, -hy, hz]],
        ),
    ];
    let uvs = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    let mut verts = Vec::with_capacity(24);
    let mut idxs = Vec::with_capacity(36);
    for (fi, (n, corners)) in faces.iter().enumerate() {
        let base = (fi * 4) as u32;
        for (ci, &pos) in corners.iter().enumerate() {
            verts.push(PackedVertex32::new(
                pos, *n, uvs[ci], rgba, roughness, metallic, 0.9, material,
            ));
        }
        idxs.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    builder.push_submesh(0, material, label, &verts, &idxs)
}

/// Builds a multi-sided tapered architectural monument / pyramid / pagoda tower / tree cone (`y in [0..height]`).
#[allow(clippy::too_many_arguments)]
pub fn build_tapered_prism_mesh(
    builder: &mut SceneMeshBuilder,
    sides: usize,
    base_radius: f32,
    top_radius: f32,
    height: f32,
    rgba: [u8; 4],
    material: MaterialKind,
    roughness: f32,
    metallic: f32,
    label: &str,
) -> u16 {
    let n_sides = sides.max(3);
    let mut verts = Vec::with_capacity(n_sides * 4 + 2);
    let mut idxs = Vec::with_capacity(n_sides * 12);
    let slope_y = (base_radius - top_radius) / height.max(0.01);

    for i in 0..n_sides {
        let a0 = (i as f32 / n_sides as f32) * TAU;
        let a1 = ((i + 1) as f32 / n_sides as f32) * TAU;
        let amid = 0.5 * (a0 + a1);
        let n = normalize3([amid.cos(), slope_y, amid.sin()]);
        let base = verts.len() as u32;
        let p0 = [base_radius * a0.cos(), 0.0, base_radius * a0.sin()];
        let p1 = [base_radius * a1.cos(), 0.0, base_radius * a1.sin()];
        let p2 = [top_radius * a1.cos(), height, top_radius * a1.sin()];
        let p3 = [top_radius * a0.cos(), height, top_radius * a0.sin()];
        verts.push(PackedVertex32::new(p0, n, [0.0, 0.0], rgba, roughness, metallic, 0.85, material));
        verts.push(PackedVertex32::new(p1, n, [1.0, 0.0], rgba, roughness, metallic, 0.85, material));
        verts.push(PackedVertex32::new(p2, n, [1.0, 1.0], rgba, roughness, metallic, 0.95, material));
        verts.push(PackedVertex32::new(p3, n, [0.0, 1.0], rgba, roughness, metallic, 0.95, material));
        idxs.extend_from_slice(&[base, base + 2, base + 1, base, base + 3, base + 2]);
    }
    if top_radius > 0.02 {
        let center_idx = verts.len() as u32;
        verts.push(PackedVertex32::new(
            [0.0, height, 0.0],
            [0.0, 1.0, 0.0],
            [0.5, 0.5],
            rgba,
            roughness,
            metallic,
            1.0,
            material,
        ));
        let ring_base = verts.len() as u32;
        for i in 0..n_sides {
            let a = (i as f32 / n_sides as f32) * TAU;
            verts.push(PackedVertex32::new(
                [top_radius * a.cos(), height, top_radius * a.sin()],
                [0.0, 1.0, 0.0],
                [0.5 + 0.5 * a.cos(), 0.5 + 0.5 * a.sin()],
                rgba,
                roughness,
                metallic,
                1.0,
                material,
            ));
        }
        for i in 0..n_sides {
            let next = (i + 1) % n_sides;
            idxs.extend_from_slice(&[center_idx, ring_base + next as u32, ring_base + i as u32]);
        }
    }
    builder.push_submesh(0, material, label, &verts, &idxs)
}

/// Builds an aerodynamic Shinkansen bullet-train carriage (`length = 23.6m`, `width = 3.3m`, `height = 3.6m`).
pub fn build_bullet_train_car_mesh(
    builder: &mut SceneMeshBuilder,
    has_aerodynamic_nose: bool,
    glass_band_only: bool,
    label: &str,
) -> u16 {
    let slices = 14usize;
    let ring_pts = 12usize;
    let half_len = 11.8f32;
    let mut verts = Vec::with_capacity((slices + 1) * ring_pts);
    let mut idxs = Vec::with_capacity(slices * ring_pts * 6);
    let mat = if glass_band_only {
        MaterialKind::BulletTrainGlass
    } else {
        MaterialKind::BulletTrainBody
    };

    for is in 0..=slices {
        let t = is as f32 / slices as f32;
        let z = -half_len + 2.0 * half_len * t;
        let nose_taper = if has_aerodynamic_nose && t > 0.62 {
            let u = (t - 0.62) / 0.38;
            (1.0 - u * u).max(0.06).sqrt()
        } else {
            1.0
        };
        let rx = (if glass_band_only { 1.67 } else { 1.64 }) * nose_taper;
        let ry = (if glass_band_only { 1.55 } else { 1.78 }) * (0.45 + 0.55 * nose_taper);
        let y_drop = if has_aerodynamic_nose && t > 0.62 {
            -0.65 * ((t - 0.62) / 0.38).powi(2)
        } else {
            0.0
        };

        for ir in 0..ring_pts {
            let ang = (ir as f32 / ring_pts as f32) * TAU;
            let (sa, ca) = ang.sin_cos();
            let pos = [rx * ca, 1.85 + y_drop + ry * sa, z];
            let n = normalize3([ca, sa, if has_aerodynamic_nose && t > 0.65 { 0.35 } else { 0.0 }]);
            let rgba = if glass_band_only {
                [168, 224, 248, 196]
            } else if sa.abs() < 0.24 {
                [24, 118, 210, 255] // signature cobalt Shinkansen stripe
            } else if sa < -0.55 {
                [46, 54, 68, 255] // dark undercarriage bogie skirt
            } else {
                [244, 247, 252, 255] // crisp ceramic ivory body
            };
            verts.push(PackedVertex32::new(
                pos,
                n,
                [ir as f32 / ring_pts as f32, t],
                rgba,
                if glass_band_only { 0.08 } else { 0.22 },
                if glass_band_only { 0.15 } else { 0.35 },
                0.94,
                mat,
            ));
        }
    }
    for is in 0..slices {
        for ir in 0..ring_pts {
            let next_r = (ir + 1) % ring_pts;
            let a = (is * ring_pts + ir) as u32;
            let b = (is * ring_pts + next_r) as u32;
            let c = ((is + 1) * ring_pts + ir) as u32;
            let d = ((is + 1) * ring_pts + next_r) as u32;
            idxs.extend_from_slice(&[a, b, c, b, d, c]);
        }
    }
    builder.push_submesh(0, mat, label, &verts, &idxs)
}

/// Builds the authentic parametric humpback whale (`Ed(...)` profile from `world-slices-xxl`)
/// complete with body, ventral pleats, swept pectoral flippers, and tail flukes.
pub fn build_humpback_whale_mesh(
    builder: &mut SceneMeshBuilder,
    lod_level: u8,
    label: &str,
) -> u16 {
    let (u_segs, v_segs) = if lod_level == 0 { (24, 36) } else { (12, 18) };
    let mut verts = Vec::new();
    let mut idxs = Vec::new();

    for iv in 0..=v_segs {
        let v = iv as f32 / v_segs as f32;
        let z = v * 14.0 - 7.0;
        let sin_v = (v * PI).sin().max(0.0);
        let rad = 1.73 * sin_v.powf(0.46) * (0.33 + 0.92 * v);
        let ry = rad * (0.89 + 0.08 * sin_v);
        let cy = 0.18 * sin_v;
        for iu in 0..=u_segs {
            let u = iu as f32 / u_segs as f32;
            let ang = u * TAU;
            let (sa, ca) = ang.sin_cos();
            let pos = [rad * ca, sa * ry + cy, z];
            let n = normalize3([ca, sa, (0.5 - v) * 0.25]);
            let rgba = if sa < -0.31 && v > 0.49 {
                [197, 213, 223, 255] // pale ventral throat pleats
            } else if sa > 0.12 {
                [17, 29, 58, 255] // deep indigo dorsal back
            } else {
                [36, 51, 84, 255]
            };
            verts.push(PackedVertex32::new(
                pos,
                n,
                [u, v],
                rgba,
                0.38,
                0.06,
                0.9,
                MaterialKind::WhaleSkin,
            ));
        }
    }
    let cols = u_segs + 1;
    for iv in 0..v_segs {
        for iu in 0..u_segs {
            let a = (iv * cols + iu) as u32;
            let b = a + cols as u32;
            let c = a + 1;
            let d = b + 1;
            idxs.extend_from_slice(&[a, c, b, c, d, b]);
        }
    }

    // Swept pectoral flippers + tail flukes (`side = -1, +1`).
    for &side in &[-1.0f32, 1.0f32] {
        let base = verts.len() as u32;
        let pts = [
            [side * 1.05, -0.15, 1.8],
            [side * 5.45, -1.25, -0.95],
            [side * 5.10, -1.32, -1.65],
            [side * 0.95, -0.25, 0.55],
        ];
        for p in pts {
            verts.push(PackedVertex32::new(
                p,
                [0.0, 1.0, 0.0],
                [0.5, 0.5],
                [215, 228, 238, 255],
                0.42,
                0.05,
                0.92,
                MaterialKind::WhaleSkin,
            ));
        }
        idxs.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        idxs.extend_from_slice(&[base, base + 2, base + 1, base, base + 3, base + 2]);

        // Tail flukes at z = -6.7
        let fbase = verts.len() as u32;
        let fpts = [
            [0.0, 0.05, -6.3],
            [side * 3.2, 0.14, -7.45],
            [side * 2.8, 0.08, -8.05],
            [0.0, 0.02, -7.25],
        ];
        for p in fpts {
            verts.push(PackedVertex32::new(
                p,
                [0.0, 1.0, 0.0],
                [0.5, 0.5],
                [28, 44, 76, 255],
                0.40,
                0.05,
                0.92,
                MaterialKind::WhaleSkin,
            ));
        }
        idxs.extend_from_slice(&[fbase, fbase + 1, fbase + 2, fbase, fbase + 2, fbase + 3]);
        idxs.extend_from_slice(&[fbase, fbase + 2, fbase + 1, fbase, fbase + 3, fbase + 2]);
    }

    builder.push_submesh(lod_level, MaterialKind::WhaleSkin, label, &verts, &idxs)
}

/// Builds a UV sphere or upper sky dome (`hemisphere_only = true`) for the Central Whale Ocean Sphere,
/// planetary core, or atmospheric Cloud Dome.
#[allow(clippy::too_many_arguments)]
pub fn build_uv_sphere_or_dome_mesh(
    builder: &mut SceneMeshBuilder,
    radius: f32,
    rings: usize,
    sectors: usize,
    hemisphere_only: bool,
    inward_normals: bool,
    rgba: [u8; 4],
    material: MaterialKind,
    roughness: f32,
    metallic: f32,
    label: &str,
) -> u16 {
    let nr = rings.max(4);
    let ns = sectors.max(8);
    let max_phi = if hemisphere_only { PI * 0.52 } else { PI };
    let mut verts = Vec::with_capacity((nr + 1) * (ns + 1));
    let mut idxs = Vec::with_capacity(nr * ns * 6);

    for ir in 0..=nr {
        let v = ir as f32 / nr as f32;
        let phi = v * max_phi;
        let (sp, cp) = phi.sin_cos();
        for is in 0..=ns {
            let u = is as f32 / ns as f32;
            let theta = u * TAU;
            let (st, ct) = theta.sin_cos();
            let dir = [sp * ct, cp, sp * st];
            let n = if inward_normals {
                [-dir[0], -dir[1], -dir[2]]
            } else {
                dir
            };
            verts.push(PackedVertex32::new(
                [radius * dir[0], radius * dir[1], radius * dir[2]],
                n,
                [u, v],
                rgba,
                roughness,
                metallic,
                0.96,
                material,
            ));
        }
    }
    let cols = ns + 1;
    for ir in 0..nr {
        for is in 0..ns {
            let a = (ir * cols + is) as u32;
            let b = a + cols as u32;
            let c = a + 1;
            let d = b + 1;
            if inward_normals {
                idxs.extend_from_slice(&[a, c, b, c, d, b]);
            } else {
                idxs.extend_from_slice(&[a, b, c, c, b, d]);
            }
        }
    }
    builder.push_submesh(0, material, label, &verts, &idxs)
}

#[inline]
fn lerp_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        (a[0] as f32 + (b[0] as f32 - a[0] as f32) * t).round() as u8,
        (a[1] as f32 + (b[1] as f32 - a[1] as f32) * t).round() as u8,
        (a[2] as f32 + (b[2] as f32 - a[2] as f32) * t).round() as u8,
    ]
}
