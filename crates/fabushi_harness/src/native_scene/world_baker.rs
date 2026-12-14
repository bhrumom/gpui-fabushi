//! Authentic AOT 3D world baker for `world-slices-xxl` (16 double-sided country wedges,
//! central whale ocean hub, curved sky-bridge viaduct, 8-car bullet train, water, cloud dome,
//! spatial light grid, and 192s tour spline) plus flagship routing.

use std::f32::consts::{PI, TAU};

use super::bundle_codec::NativeSceneBakeOutput;
use super::bundle_format::{
    InstanceBatchRecord, LOD_MASK_ALL, LOD_MASK_FAR, LOD_MASK_MID, LOD_MASK_NEAR, MaterialKind,
    NativeSceneMetadata, SceneAnchorBookmark, SceneBundleError,
};
use super::spatial_light_grid::{PointLightSample, SpatialLightGrid};
pub use super::world_baker_variants::{
    bake_native_scene_from_fapp_bytes, bake_native_scene_from_fapp_path,
};
use super::world_baker_variants::{
    bake_time_slices_xl, bake_world_slices_xl, build_world_slices_xxl_tour_spline,
};
use super::world_primitives::{
    SceneMeshBuilder, bake_standard_texture_section, build_box_mesh, build_bullet_train_car_mesh,
    build_country_wedge_lod, build_humpback_whale_mesh, build_tapered_prism_mesh,
    build_uv_sphere_or_dome_mesh, hash_u32_to_unorm, normalize3,
};

/// Canonical slugs of built-in flagship Native 3D worlds.
pub const FLAGSHIP_NATIVE_3D_SLUGS: &[&str] = &[
    "world-slices-xxl",
    "world-slices-xl",
    "world-slices-xl-sonnet",
    "world-slices-xl-gemini",
    "time-slices-xl",
    "spectrum-slices",
];

/// Exact 16 countries in `world-slices-xxl` (`0..8` upper ring, `8..16` inverted ring).
pub const WORLD_SLICES_XXL_COUNTRIES: [&str; 16] = [
    "Japan",
    "Egypt",
    "Iceland",
    "Brazil",
    "United States",
    "India",
    "Australia",
    "Kenya",
    "Italy",
    "Norway",
    "Indonesia",
    "China",
    "Peru",
    "Mexico",
    "France",
    "Canada",
];

#[derive(Clone, Copy)]
pub(super) struct CountryPalette {
    pub(super) low: [u8; 3],
    pub(super) mid: [u8; 3],
    pub(super) high: [u8; 3],
    pub(super) cliff: [u8; 3],
    pub(super) accent: [u8; 4],
    pub(super) lamp_rgb: [f32; 3],
    pub(super) ridge_amp: f32,
    pub(super) monument_sides: usize,
}

const fn pal(
    low: [u8; 3],
    mid: [u8; 3],
    high: [u8; 3],
    cliff: [u8; 3],
    accent: [u8; 4],
    lamp_rgb: [f32; 3],
    ridge_amp: f32,
    monument_sides: usize,
) -> CountryPalette {
    CountryPalette {
        low,
        mid,
        high,
        cliff,
        accent,
        lamp_rgb,
        ridge_amp,
        monument_sides,
    }
}

pub(super) const XXL_PALETTES: [CountryPalette; 16] = [
    pal([82, 146, 94], [218, 138, 164], [244, 248, 255], [84, 90, 104], [204, 48, 44, 255], [1.0, 0.72, 0.42], 235.0, 4),
    pal([216, 178, 112], [232, 196, 128], [246, 224, 168], [164, 126, 78], [228, 188, 110, 255], [1.0, 0.80, 0.45], 145.0, 4),
    pal([76, 112, 118], [142, 182, 206], [236, 248, 255], [54, 62, 74], [158, 220, 248, 255], [0.55, 0.88, 1.0], 260.0, 6),
    pal([38, 124, 58], [64, 158, 74], [134, 186, 112], [92, 84, 74], [228, 232, 224, 255], [1.0, 0.86, 0.50], 210.0, 8),
    pal([176, 108, 72], [198, 134, 88], [232, 212, 188], [138, 74, 52], [176, 192, 214, 255], [0.95, 0.90, 0.78], 225.0, 4),
    pal([128, 158, 86], [204, 152, 98], [246, 236, 216], [148, 92, 72], [246, 240, 228, 255], [1.0, 0.75, 0.38], 175.0, 10),
    pal([196, 94, 54], [214, 118, 68], [236, 178, 124], [148, 64, 38], [244, 246, 250, 255], [1.0, 0.84, 0.62], 140.0, 5),
    pal([178, 158, 78], [146, 138, 68], [240, 244, 250], [116, 96, 68], [98, 144, 64, 255], [1.0, 0.76, 0.40], 250.0, 7),
    pal([64, 138, 148], [212, 168, 132], [238, 214, 188], [128, 108, 94], [208, 114, 82, 255], [1.0, 0.78, 0.46], 120.0, 4),
    pal([48, 98, 92], [96, 136, 132], [238, 246, 255], [58, 68, 82], [132, 78, 52, 255], [0.98, 0.82, 0.54], 280.0, 6),
    pal([46, 138, 74], [86, 168, 88], [184, 192, 176], [78, 74, 70], [124, 114, 104, 255], [1.0, 0.74, 0.40], 230.0, 8),
    pal([74, 142, 88], [126, 164, 116], [226, 232, 228], [96, 102, 104], [188, 58, 46, 255], [1.0, 0.68, 0.36], 265.0, 6),
    pal([72, 136, 68], [118, 148, 86], [216, 214, 206], [104, 98, 88], [168, 162, 148, 255], [1.0, 0.80, 0.48], 275.0, 4),
    pal([168, 146, 84], [198, 142, 86], [228, 198, 148], [134, 98, 68], [204, 134, 76, 255], [1.0, 0.76, 0.42], 165.0, 4),
    pal([108, 152, 92], [166, 148, 182], [234, 232, 228], [118, 114, 112], [112, 124, 142, 255], [1.0, 0.88, 0.64], 150.0, 4),
    pal([52, 116, 84], [98, 144, 126], [242, 248, 255], [76, 84, 96], [64, 118, 78, 255], [0.96, 0.84, 0.58], 270.0, 7),
];

/// Normalizes a `.fapp` ID or scene slug to its canonical lowercase flagship stem.
pub fn canonical_flagship_slug(slug_or_app_id: &str) -> &str {
    let trimmed = slug_or_app_id.trim();
    let tail = trimmed
        .strip_prefix("io.fabushi.showcase.")
        .or_else(|| trimmed.strip_prefix("io.fabushi."))
        .unwrap_or(trimmed);
    match tail {
        "world-slices-xxl" => "world-slices-xxl",
        "world-slices-xl" => "world-slices-xl",
        "world-slices-xl-sonnet" => "world-slices-xl-sonnet",
        "world-slices-xl-gemini" => "world-slices-xl-gemini",
        "time-slices-xl" => "time-slices-xl",
        "spectrum-slices" => "spectrum-slices",
        other => other,
    }
}

/// Returns `true` when `slug_or_app_id` identifies one of the built-in flagship 3D worlds.
pub fn is_native_3d_flagship_slug(slug_or_app_id: &str) -> bool {
    let c = canonical_flagship_slug(slug_or_app_id);
    FLAGSHIP_NATIVE_3D_SLUGS.contains(&c)
}

/// Exact Great Turn phase `Xl(t)` from `world-slices-xxl` (`0.0` upper world -> `0.5` ocean hub -> `1.0` inverted world).
pub fn world_slices_xxl_great_turn_phase(t_secs: f32) -> f32 {
    if t_secs < 88.0 {
        0.27 * smoothstep(72.0, 88.0, t_secs)
    } else if t_secs < 96.0 {
        0.27 + 0.23 * (t_secs - 88.0) / 8.0
    } else if t_secs < 106.0 {
        0.5
    } else if t_secs < 116.0 {
        0.5 + 0.23 * (t_secs - 106.0) / 10.0
    } else {
        0.73 + 0.27 * smoothstep(116.0, 124.0, t_secs)
    }
}

/// Exact curved sky-bridge viaduct loop `pn(s)` from `world-slices-xxl` (`([0, y, z], pitch_x)`).
pub fn world_slices_xxl_viaduct_track(mut s: f32) -> ([f32; 3], f32) {
    let hn = 220.0f32;
    let fo = PI * hn * 0.5;
    let l2 = 474.0f32;
    let zi = 2.0 * fo + l2;
    let zo = zi + 1969.0;
    let lr = zo + PI * 457.0;
    let c2 = lr + 1969.0;

    s = s.rem_euclid(c2);
    if s >= zo {
        if s < lr {
            let ang = PI + (s - zo) / 457.0;
            return ([0.0, 457.0 * ang.cos(), 1420.0 + 457.0 * ang.sin()], ang);
        }
        s -= c2;
    }
    let pitch =
        (s / fo).clamp(0.0, 1.0) * (PI * 0.5) + ((s - fo - l2) / fo).clamp(0.0, 1.0) * (PI * 0.5);
    let y = if s < 0.0 {
        457.0
    } else if s < fo {
        237.0 + hn * pitch.cos()
    } else if s < fo + l2 {
        237.0 - s + fo
    } else if s < zi {
        -237.0 + hn * pitch.cos()
    } else {
        -457.0
    };
    let z = if s < 0.0 {
        3389.0 + s
    } else if s < fo {
        3389.0 + hn * pitch.sin()
    } else if s < fo + l2 {
        3609.0
    } else if s < zi {
        3389.0 + hn * pitch.sin()
    } else {
        3389.0 - s + zi
    };
    ([0.0, y, z], pitch)
}

/// Exact bullet train head arc position `cr(t)` along the `pn(s)` viaduct track in `world-slices-xxl`.
pub fn world_slices_xxl_train_arc_pos(t_secs: f32) -> f32 {
    let t = t_secs.clamp(0.0, 192.0);
    if t < 55.0 {
        let u = 1.0 - t / 55.0;
        390.0 + 292.0 * (1.0 - u * u)
    } else if t < 148.0 {
        682.0
    } else {
        let e = t - 148.0;
        let b = (e - 28.0).max(0.0);
        let accel = if e < 10.0 { 1.3 * e * e } else { 26.0 * (e - 5.0) };
        let decel = if b < 10.0 { 1.02 * b * b } else { 20.4 * (b - 5.0) };
        682.0 + accel - decel
    }
}

/// Bakes a complete ready-to-encode [`NativeSceneBakeOutput`] for a flagship 3D world slug.
pub fn bake_flagship_native_scene(
    slug_or_app_id: &str,
) -> Result<NativeSceneBakeOutput, SceneBundleError> {
    match canonical_flagship_slug(slug_or_app_id) {
        "world-slices-xxl" => Ok(bake_world_slices_xxl()),
        "world-slices-xl" | "world-slices-xl-sonnet" | "world-slices-xl-gemini" => {
            Ok(bake_world_slices_xl(canonical_flagship_slug(slug_or_app_id)))
        }
        "time-slices-xl" | "spectrum-slices" => {
            Ok(bake_time_slices_xl(canonical_flagship_slug(slug_or_app_id)))
        }
        other => Err(SceneBundleError::MalformedSection {
            section: "WorldBaker",
            detail: format!("unknown flagship native 3D slug `{other}`"),
        }),
    }
}

fn bake_world_slices_xxl() -> NativeSceneBakeOutput {
    let mut builder = SceneMeshBuilder::new();
    let mut instances: Vec<InstanceBatchRecord> = Vec::with_capacity(1500);
    let mut lights: Vec<PointLightSample> = Vec::with_capacity(720);
    let mut bookmarks: Vec<SceneAnchorBookmark> = Vec::with_capacity(16);

    let r_inner = 520.0f32;
    let r_outer = 3560.0f32;
    let r_mid = 0.5 * (r_inner + r_outer);
    let half_ang = (PI / 8.0) * 0.90;
    let hub_z_offset = 104.0f32;

    let foliage_mesh = build_tapered_prism_mesh(
        &mut builder,
        7,
        8.5,
        0.4,
        26.0,
        [56, 134, 72, 255],
        MaterialKind::Foliage,
        0.82,
        0.02,
        "biome-tree-canopy",
    );
    let tower_box_mesh = build_box_mesh(
        &mut builder,
        [14.0, 36.0, 14.0],
        [218, 214, 206, 255],
        MaterialKind::Architecture,
        0.48,
        0.16,
        "city-tower-block",
    );
    let lamp_orb_mesh = build_box_mesh(
        &mut builder,
        [1.8, 3.2, 1.8],
        [255, 224, 156, 255],
        MaterialKind::EmissiveLamp,
        0.12,
        0.0,
        "street-lantern-orb",
    );

    // 1. 16 double-sided country wedges (3 LODs each) + landmarks + foliage + lanterns.
    for (ci, &country_name) in WORLD_SLICES_XXL_COUNTRIES.iter().enumerate() {
        let p = XXL_PALETTES[ci];
        let arm = ci % 8;
        let is_inverted = ci >= 8;
        let arm_yaw = -(arm as f32) * (PI / 4.0);
        let (sy, cy) = arm_yaw.sin_cos();
        let slice_y = if is_inverted { -450.0 } else { 450.0 };
        let roll_z = if is_inverted { PI } else { 0.0 };
        let up_sign = if is_inverted { -1.0f32 } else { 1.0f32 };

        let lod0 = build_country_wedge_lod(
            &mut builder, r_inner, r_outer, half_ang, 18, 10, ci as u32 + 1, p.ridge_amp,
            p.low, p.mid, p.high, p.cliff, 0, &format!("wedge-{country_name}-lod0"),
        );
        let lod1 = build_country_wedge_lod(
            &mut builder, r_inner, r_outer, half_ang, 10, 6, ci as u32 + 1, p.ridge_amp,
            p.low, p.mid, p.high, p.cliff, 1, &format!("wedge-{country_name}-lod1"),
        );
        let lod2 = build_country_wedge_lod(
            &mut builder, r_inner, r_outer, half_ang, 5, 3, ci as u32 + 1, p.ridge_amp,
            p.low, p.mid, p.high, p.cliff, 2, &format!("wedge-{country_name}-lod2"),
        );
        let monument_mesh = build_tapered_prism_mesh(
            &mut builder,
            p.monument_sides,
            28.0,
            if p.monument_sides == 4 { 2.5 } else { 9.0 },
            74.0,
            p.accent,
            MaterialKind::Architecture,
            0.44,
            0.18,
            &format!("monument-{country_name}"),
        );

        let local_z = hub_z_offset + r_mid;
        let wedge_pos = [local_z * sy, slice_y, local_z * cy];
        for &(mesh_id, mask) in &[
            (lod0, LOD_MASK_NEAR),
            (lod1, LOD_MASK_MID),
            (lod2, LOD_MASK_FAR),
        ] {
            instances.push(InstanceBatchRecord::from_trs(
                wedge_pos, arm_yaw, roll_z, [1.0, 1.0, 1.0], [255, 255, 255, 255],
                mesh_id, MaterialKind::Terrain, mask, 1650.0,
            ));
        }

        let tour_t = if !is_inverted {
            12.0 + (arm as f32) * 8.0 + 3.0
        } else if ci == 8 {
            181.5
        } else {
            124.0 + 8.0 * ((15 - ci) as f32) + 3.0
        };
        let focus_r = hub_z_offset + 2150.0;
        bookmarks.push(SceneAnchorBookmark {
            index: ci as u16,
            name: country_name.to_string(),
            ring_layer: u8::from(is_inverted),
            tour_t_secs: tour_t,
            focus_pos: [focus_r * sy, slice_y + up_sign * 85.0, focus_r * cy],
        });

        for item in 0..48u32 {
            let h1 = hash_u32_to_unorm((ci as u32) * 1999 + item * 137 + 17);
            let h2 = hash_u32_to_unorm((ci as u32) * 4099 + item * 293 + 53);
            let r = hub_z_offset + r_inner + 180.0 + h1 * (r_outer - r_inner - 360.0);
            let world_ang = arm_yaw + (h2 * 2.0 - 1.0) * (half_ang * 0.78);
            let (ws, wc) = world_ang.sin_cos();
            let elev = 18.0 + p.ridge_amp * 0.24 * (1.0 - (h2 * 2.0 - 1.0).abs());
            let pos = [r * ws, slice_y + up_sign * elev, r * wc];

            if item < 10 {
                let sc = 0.8 + 0.75 * h2;
                instances.push(InstanceBatchRecord::from_trs(
                    pos, world_ang, roll_z, [sc, sc, sc], p.accent, monument_mesh,
                    MaterialKind::Architecture, LOD_MASK_NEAR | LOD_MASK_MID, 82.0,
                ));
            } else if item < 24 {
                let sc = 0.65 + 0.8 * h1;
                instances.push(InstanceBatchRecord::from_trs(
                    pos, world_ang + 0.4, roll_z, [sc, sc * (0.7 + h2), sc], p.accent,
                    tower_box_mesh, MaterialKind::Architecture, LOD_MASK_NEAR | LOD_MASK_MID, 44.0,
                ));
            } else {
                let sc = 0.75 + 0.9 * h2;
                instances.push(InstanceBatchRecord::from_trs(
                    pos, world_ang, roll_z, [sc, sc, sc], [p.low[0], p.low[1], p.low[2], 255],
                    foliage_mesh, MaterialKind::Foliage, LOD_MASK_NEAR | LOD_MASK_MID, 28.0,
                ));
            }

            if item < 32 {
                let lamp_pos = [pos[0], pos[1] + up_sign * 14.0, pos[2]];
                instances.push(InstanceBatchRecord::from_trs(
                    lamp_pos, world_ang, roll_z, [1.0, 1.0, 1.0], [255, 226, 162, 255],
                    lamp_orb_mesh, MaterialKind::EmissiveLamp, LOD_MASK_NEAR, 4.0,
                ));
                lights.push(PointLightSample::new(lamp_pos, 185.0, p.lamp_rgb, 2.4));
            }
        }
    }

    // 2. Central Whale Ocean Hub (`radius = 325m` suspended water sphere + swimming whale pod).
    let ocean_hub_mesh = build_uv_sphere_or_dome_mesh(
        &mut builder, 325.0, 24, 36, false, false, [26, 108, 168, 214],
        MaterialKind::Water, 0.09, 0.12, "central-whale-ocean-sphere",
    );
    instances.push(InstanceBatchRecord::from_trs(
        [0.0, 0.0, 0.0], 0.0, 0.0, [1.0, 1.0, 1.0], [34, 128, 192, 220],
        ocean_hub_mesh, MaterialKind::Water, LOD_MASK_ALL, 326.0,
    ));

    let whale_lod0 = build_humpback_whale_mesh(&mut builder, 0, "humpback-whale-lod0");
    let whale_lod1 = build_humpback_whale_mesh(&mut builder, 1, "humpback-whale-lod1");
    for wi in 0..8usize {
        let ang = (wi as f32 / 8.0) * TAU;
        let is_calf = wi % 2 == 1;
        let orbit_r = if is_calf { 342.0 } else { 354.0 };
        let wpos = [orbit_r * ang.sin(), ((wi as f32) * 1.3).sin() * 48.0, orbit_r * ang.cos()];
        let scale = if is_calf { 5.2 } else { 9.8 };
        instances.push(InstanceBatchRecord::from_trs(
            wpos, ang + PI * 0.5, 0.08 * (wi as f32).cos(), [scale; 3], [255; 4],
            whale_lod0, MaterialKind::WhaleSkin, LOD_MASK_NEAR | LOD_MASK_MID, 9.0 * scale,
        ));
        instances.push(InstanceBatchRecord::from_trs(
            wpos, ang + PI * 0.5, 0.0, [scale; 3], [255; 4],
            whale_lod1, MaterialKind::WhaleSkin, LOD_MASK_FAR, 9.0 * scale,
        ));
        lights.push(PointLightSample::new(wpos, 160.0, [0.32, 0.86, 1.0], 2.1));
    }

    // 3. Curved Sky-Bridge Viaduct (`pn(s)` loop across `c2 = 6685.6m`).
    let viaduct_girder_mesh = build_box_mesh(
        &mut builder, [3.4, 1.25, 18.0], [94, 108, 128, 255],
        MaterialKind::ViaductSteel, 0.36, 0.72, "sky-bridge-viaduct-girder",
    );
    let total_track_len = 2.0 * (PI * 110.0) + 474.0 + 1969.0 + PI * 457.0 + 1969.0;
    let girder_steps = 196usize;
    for gi in 0..girder_steps {
        let s = (gi as f32 / girder_steps as f32) * total_track_len;
        let (pt, pitch) = world_slices_xxl_viaduct_track(s);
        let (sp, cp) = pitch.sin_cos();
        instances.push(InstanceBatchRecord {
            model_cols_3x4: [1.0, 0.0, 0.0, pt[0], 0.0, cp, -sp, pt[1], 0.0, sp, cp, pt[2]],
            color_rgba8: [106, 120, 140, 255],
            uniform_scale: 1.0,
            bounding_radius: 19.0,
            mesh_id: viaduct_girder_mesh,
            material_kind: MaterialKind::ViaductSteel as u8,
            lod_mask: LOD_MASK_ALL,
        });
        if gi % 4 == 0 {
            lights.push(PointLightSample::new(
                [pt[0] + 3.6, pt[1] + 2.8 * cp, pt[2] + 2.8 * sp], 95.0, [0.86, 0.92, 1.0], 1.65,
            ));
        }
    }

    // 4. Multi-Car Aerodynamic Bullet Train (8 cars spaced by `kd = 25.2m`).
    let train_nose_mesh = build_bullet_train_car_mesh(&mut builder, true, false, "shinkansen-nose-car");
    let train_coach_mesh = build_bullet_train_car_mesh(&mut builder, false, false, "shinkansen-coach-car");
    let train_glass_mesh = build_bullet_train_car_mesh(&mut builder, false, true, "shinkansen-panoramic-glass");
    let head_s = world_slices_xxl_train_arc_pos(0.0);
    for car_idx in 0..8usize {
        let s_car = head_s - (car_idx as f32) * 25.2;
        let (p_back, _) = world_slices_xxl_viaduct_track(s_car - 8.75);
        let (p_front, _) = world_slices_xxl_viaduct_track(s_car + 8.75);
        let mid = [0.5 * (p_back[0] + p_front[0]), 0.5 * (p_back[1] + p_front[1]) + 2.2, 0.5 * (p_back[2] + p_front[2])];
        let pitch_x = (p_back[1] - p_front[1]).atan2(p_front[2] - p_back[2]);
        let (sp, cp) = pitch_x.sin_cos();
        let body_mesh = if car_idx == 0 || car_idx == 7 { train_nose_mesh } else { train_coach_mesh };
        let z_flip = if car_idx == 7 { -1.0f32 } else { 1.0f32 };
        for &(m_id, mat) in &[
            (body_mesh, MaterialKind::BulletTrainBody),
            (train_glass_mesh, MaterialKind::BulletTrainGlass),
        ] {
            instances.push(InstanceBatchRecord {
                model_cols_3x4: [1.0, 0.0, 0.0, mid[0], 0.0, cp, -sp * z_flip, mid[1], 0.0, sp, cp * z_flip, mid[2]],
                color_rgba8: [255; 4],
                uniform_scale: 1.0,
                bounding_radius: 14.0,
                mesh_id: m_id,
                material_kind: mat as u8,
                lod_mask: LOD_MASK_ALL,
            });
        }
        lights.push(PointLightSample::new([mid[0], mid[1] + 1.8, mid[2]], 65.0, [1.0, 0.92, 0.76], 2.8));
    }

    // 5. Distant Water Horizon Disc & Atmospheric Cloud Dome.
    let water_disc_mesh = build_tapered_prism_mesh(
        &mut builder, 36, 14500.0, 14500.0, 2.0, [18, 68, 118, 235],
        MaterialKind::Water, 0.07, 0.10, "distant-ocean-horizon",
    );
    instances.push(InstanceBatchRecord::from_trs(
        [0.0, -1450.0, 0.0], 0.0, 0.0, [1.0; 3], [22, 82, 138, 240],
        water_disc_mesh, MaterialKind::Water, LOD_MASK_ALL, 14505.0,
    ));

    let cloud_dome_mesh = build_uv_sphere_or_dome_mesh(
        &mut builder, 16200.0, 16, 32, true, true, [236, 242, 252, 168],
        MaterialKind::CloudVolume, 0.95, 0.0, "volumetric-cloud-dome",
    );
    instances.push(InstanceBatchRecord::from_trs(
        [0.0, -1600.0, 0.0], 0.0, 0.0, [1.0; 3], [242, 246, 255, 180],
        cloud_dome_mesh, MaterialKind::CloudVolume, LOD_MASK_ALL, 16210.0,
    ));

    NativeSceneBakeOutput {
        metadata: NativeSceneMetadata {
            slug: "world-slices-xxl".to_string(),
            app_id: "io.fabushi.showcase.world-slices-xxl".to_string(),
            title: "世界切片 XXL · 大翻转十六国".to_string(),
            subtitle: "双面十六国切片围绕悬空鲸鱼海洋大翻转，可乘观光列车穿越日本与倒悬威尼斯，含 192 秒漫游。".to_string(),
            controls_hint: "拖拽旋转 · 1-8 / Shift+1-8 飞往十六国 · B 翻转世界 · R 登车观光 · WASD 自由飞行 · T 返回漫游".to_string(),
            tour_duration_secs: 192.0,
            tour_loops: true,
            has_great_turn: true,
            default_fov_deg: 53.0,
            sun_direction: normalize3([0.48, 0.74, 0.47]),
            sun_color_rgb: [1.0, 0.95, 0.86],
            sky_zenith_rgb: [0.16, 0.36, 0.68],
            sky_horizon_rgb: [0.72, 0.84, 0.96],
            water_level_y: -1450.0,
            fog_density: 0.000_045,
            submeshes: builder.submeshes,
            bookmarks,
        },
        vertices: builder.vertices,
        indices: builder.indices,
        instances,
        textures: bake_standard_texture_section(0xFABC_2660),
        tour_spline: build_world_slices_xxl_tour_spline(),
        light_grid: SpatialLightGrid::bake(&lights, 180.0),
        world_bounds_min: [-16250.0, -4800.0, -16250.0],
        world_bounds_max: [16250.0, 16250.0, 16250.0],
    }
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0).max(1e-6)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
