//! Radial world bakers for `world-slices-xl*`, `time-slices-xl`, `spectrum-slices`, and
//! bounded `.fapp` ZIP manifest/tour Native 3D extraction.

use std::f32::consts::{PI, TAU};
use std::fs::File;
use std::io::{Cursor, Read};
use std::path::Path;

use serde_json::Value;

use super::bundle_codec::NativeSceneBakeOutput;
use super::bundle_format::{
    CameraTourKeyframe, CameraTourSpline, InstanceBatchRecord, LOD_MASK_ALL, LOD_MASK_FAR,
    LOD_MASK_MID, LOD_MASK_NEAR, MaterialKind, NativeSceneMetadata, SceneAnchorBookmark,
    SceneBundleError,
};
use super::spatial_light_grid::{PointLightSample, SpatialLightGrid};
use super::world_baker::{
    XXL_PALETTES, bake_flagship_native_scene, canonical_flagship_slug, is_native_3d_flagship_slug,
    world_slices_xxl_great_turn_phase, world_slices_xxl_train_arc_pos,
    world_slices_xxl_viaduct_track,
};
use super::world_primitives::{
    SceneMeshBuilder, bake_standard_texture_section, build_country_wedge_lod,
    build_tapered_prism_mesh, build_uv_sphere_or_dome_mesh, hash_u32_to_unorm, normalize3,
};

const MAX_FAPP_ENTRY_READ_BYTES: u64 = 8 * 1024 * 1024;

/// Inspects a `.fapp` ZIP archive on disk and bakes an authentic `.fbscene` Native 3D bundle.
pub fn bake_native_scene_from_fapp_path(
    path: &Path,
) -> Result<NativeSceneBakeOutput, SceneBundleError> {
    let mut file = File::open(path).map_err(|e| SceneBundleError::Io(e.to_string()))?;
    let mut bytes = Vec::new();
    (&mut file)
        .take(64 * 1024 * 1024)
        .read_to_end(&mut bytes)
        .map_err(|e| SceneBundleError::Io(e.to_string()))?;
    bake_native_scene_from_fapp_bytes(&bytes)
}

/// Extracts `manifest.json` & tour metadata from `.fapp` ZIP bytes and bakes a Native 3D bundle.
pub fn bake_native_scene_from_fapp_bytes(
    fapp_zip_bytes: &[u8],
) -> Result<NativeSceneBakeOutput, SceneBundleError> {
    let mut archive = zip::ZipArchive::new(Cursor::new(fapp_zip_bytes)).map_err(|e| {
        SceneBundleError::MalformedSection {
            section: "FappArchive",
            detail: format!("invalid .fapp zip: {e}"),
        }
    })?;

    let manifest_bytes = read_zip_entry_bounded(&mut archive, "manifest.json")?;
    let manifest: Value =
        serde_json::from_slice(&manifest_bytes).map_err(|e| SceneBundleError::MalformedSection {
            section: "FappManifest",
            detail: format!("invalid manifest.json: {e}"),
        })?;

    let app_id = manifest["id"].as_str().unwrap_or("io.fabushi.scene").to_string();
    let slug = manifest["slug"]
        .as_str()
        .unwrap_or_else(|| canonical_flagship_slug(&app_id))
        .to_string();
    let title = manifest["name"].as_str().unwrap_or(&slug).to_string();
    let subtitle = manifest["description"].as_str().unwrap_or("").to_string();
    let controls_hint = manifest["interactive"]["controlsHint"]
        .as_str()
        .unwrap_or("拖拽旋转 · 滚轮缩放 · WASD 漫游 · T 自动漫游")
        .to_string();
    let duration_secs = manifest["interactive"]["tour"]["durationSecs"]
        .as_f64()
        .map(|d| d as f32)
        .unwrap_or(60.0)
        .clamp(8.0, 600.0);
    let tour_loops = manifest["interactive"]["tour"]["loops"]
        .as_bool()
        .unwrap_or(true);

    if is_native_3d_flagship_slug(&slug) || is_native_3d_flagship_slug(&app_id) {
        let target = if is_native_3d_flagship_slug(&slug) {
            &slug
        } else {
            &app_id
        };
        let mut out = bake_flagship_native_scene(target)?;
        out.metadata.app_id = app_id;
        out.metadata.slug = slug;
        out.metadata.title = title;
        if !subtitle.is_empty() {
            out.metadata.subtitle = subtitle;
        }
        out.metadata.controls_hint = controls_hint;
        return Ok(out);
    }

    let web_index_path = manifest["entry"]["webIndex"]
        .as_str()
        .unwrap_or("ui/web/index.html")
        .to_string();
    let html_seed = read_zip_entry_bounded(&mut archive, &web_index_path)
        .map(|b| fnv1a_32(&b))
        .unwrap_or_else(|_| fnv1a_32(slug.as_bytes()));

    let districts = [
        "North Sector",
        "East Sector",
        "South Sector",
        "West Sector",
        "Zenith Plaza",
        "Harbor Ring",
    ];
    let mut out = bake_radial_slice_showcase(
        &slug,
        &app_id,
        &title,
        &subtitle,
        &controls_hint,
        &districts,
        [110, 188, 250, 255],
        duration_secs,
        html_seed,
    );
    out.metadata.tour_loops = tour_loops;
    Ok(out)
}

fn read_zip_entry_bounded(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    entry_name: &str,
) -> Result<Vec<u8>, SceneBundleError> {
    let entry =
        archive
            .by_name(entry_name)
            .map_err(|e| SceneBundleError::MalformedSection {
                section: "FappArchive",
                detail: format!("missing `{entry_name}`: {e}"),
            })?;
    if entry.size() > MAX_FAPP_ENTRY_READ_BYTES {
        return Err(SceneBundleError::BundleTooLarge {
            actual: entry.size() as usize,
            max: MAX_FAPP_ENTRY_READ_BYTES as usize,
        });
    }
    let mut buf = Vec::with_capacity((entry.size() as usize).min(2 * 1024 * 1024));
    entry
        .take(MAX_FAPP_ENTRY_READ_BYTES)
        .read_to_end(&mut buf)
        .map_err(|e| SceneBundleError::Io(e.to_string()))?;
    Ok(buf)
}

pub(super) fn bake_world_slices_xl(slug: &str) -> NativeSceneBakeOutput {
    let countries = [
        "Japan",
        "Egypt",
        "Norway",
        "Brazil",
        "United States",
        "India",
        "Italy",
        "China",
    ];
    bake_radial_slice_showcase(
        slug,
        &format!("io.fabushi.showcase.{slug}"),
        "世界切片 XL · 八国地核漫游",
        "八国板块围绕炽热地核与环形海洋悬浮，含 100 秒全球与地核潜入漫游。",
        "拖拽旋转 · 滚轮缩放 · 1-8 飞往八国 · C 潜入地核 · T 100秒漫游",
        &countries,
        [252, 118, 36, 255],
        100.0,
        0x2660_0008,
    )
}

pub(super) fn bake_time_slices_xl(slug: &str) -> NativeSceneBakeOutput {
    let eras = [
        "Prehistoric",
        "Ancient Egypt",
        "Classical Greece",
        "Imperial Tang",
        "Medieval Europe",
        "Renaissance",
        "Industrial Steam",
        "Atomic Space Age",
        "Cyberpunk Metropolis",
        "Orbital Solarpunk",
    ];
    let title = if slug == "spectrum-slices" {
        "光谱切片 · 棱镜十界"
    } else {
        "时空切片 XL · 十纪元漫游"
    };
    bake_radial_slice_showcase(
        slug,
        &format!("io.fabushi.showcase.{slug}"),
        title,
        "十个历史与未来纪元围绕中央星盘时计环绕展开，含 100 秒时空漫游。",
        "拖拽旋转 · 滚轮缩放 · 1-9/0 跳转十个时代 · T 100秒时空漫游",
        &eras,
        [92, 196, 255, 255],
        100.0,
        0x2660_0010,
    )
}

#[allow(clippy::too_many_arguments)]
fn bake_radial_slice_showcase(
    slug: &str,
    app_id: &str,
    title: &str,
    subtitle: &str,
    controls_hint: &str,
    slice_names: &[&str],
    core_rgba: [u8; 4],
    duration_secs: f32,
    seed: u32,
) -> NativeSceneBakeOutput {
    let mut builder = SceneMeshBuilder::new();
    let n = slice_names.len().max(4);
    let half_ang = (PI / n as f32) * 0.88;
    let r_inner = 340.0f32;
    let r_outer = 2460.0f32;
    let r_mid = 0.5 * (r_inner + r_outer);

    let mut instances = Vec::with_capacity(n * 44 + 8);
    let mut lights = Vec::with_capacity(n * 24 + 8);
    let mut bookmarks = Vec::with_capacity(n);

    let core_mesh = build_uv_sphere_or_dome_mesh(
        &mut builder,
        185.0,
        20,
        28,
        false,
        false,
        core_rgba,
        MaterialKind::EmissiveLamp,
        0.25,
        0.35,
        "central-planetary-core",
    );
    instances.push(InstanceBatchRecord::from_trs(
        [0.0, 0.0, 0.0],
        0.0,
        0.0,
        [1.0, 1.0, 1.0],
        core_rgba,
        core_mesh,
        MaterialKind::EmissiveLamp,
        LOD_MASK_ALL,
        186.0,
    ));
    lights.push(PointLightSample::new(
        [0.0, 0.0, 0.0],
        650.0,
        [
            f32::from(core_rgba[0]) / 255.0,
            f32::from(core_rgba[1]) / 255.0,
            f32::from(core_rgba[2]) / 255.0,
        ],
        4.2,
    ));

    let tree_mesh = build_tapered_prism_mesh(
        &mut builder,
        6,
        7.0,
        0.5,
        22.0,
        [62, 144, 78, 255],
        MaterialKind::Foliage,
        0.8,
        0.02,
        "slice-foliage",
    );

    let mut kfs = Vec::with_capacity(n * 2 + 6);
    let up = [0.0, 1.0, 0.0];
    kfs.push(CameraTourKeyframe::look_at(
        0.0,
        [980.0, 3600.0, 3850.0],
        [0.0, 0.0, 0.0],
        up,
        52.0,
        0.0,
    ));

    let slice_window = (duration_secs * 0.78) / n as f32;
    for (i, &name) in slice_names.iter().enumerate() {
        let pal = XXL_PALETTES[(i + (seed as usize)) % XXL_PALETTES.len()];
        let yaw = -(i as f32) * (TAU / n as f32);
        let (sy, cy) = yaw.sin_cos();

        let lod0 = build_country_wedge_lod(
            &mut builder,
            r_inner,
            r_outer,
            half_ang,
            14,
            8,
            seed.wrapping_add(i as u32),
            pal.ridge_amp * 0.82,
            pal.low,
            pal.mid,
            pal.high,
            pal.cliff,
            0,
            &format!("{slug}-wedge-{i}-lod0"),
        );
        let lod1 = build_country_wedge_lod(
            &mut builder,
            r_inner,
            r_outer,
            half_ang,
            7,
            4,
            seed.wrapping_add(i as u32),
            pal.ridge_amp * 0.82,
            pal.low,
            pal.mid,
            pal.high,
            pal.cliff,
            1,
            &format!("{slug}-wedge-{i}-lod1"),
        );
        let spire = build_tapered_prism_mesh(
            &mut builder,
            pal.monument_sides,
            22.0,
            4.0,
            62.0,
            pal.accent,
            MaterialKind::Architecture,
            0.42,
            0.22,
            &format!("{slug}-monument-{i}"),
        );

        let wpos = [r_mid * sy, 0.0, r_mid * cy];
        instances.push(InstanceBatchRecord::from_trs(
            wpos,
            yaw,
            0.0,
            [1.0, 1.0, 1.0],
            [255, 255, 255, 255],
            lod0,
            MaterialKind::Terrain,
            LOD_MASK_NEAR | LOD_MASK_MID,
            1200.0,
        ));
        instances.push(InstanceBatchRecord::from_trs(
            wpos,
            yaw,
            0.0,
            [1.0, 1.0, 1.0],
            [255, 255, 255, 255],
            lod1,
            MaterialKind::Terrain,
            LOD_MASK_FAR,
            1200.0,
        ));

        for k in 0..28u32 {
            let h1 = hash_u32_to_unorm(seed ^ (i as u32 * 977 + k * 131));
            let h2 = hash_u32_to_unorm(seed ^ (i as u32 * 2311 + k * 313));
            let r = r_inner + 140.0 + h1 * (r_outer - r_inner - 280.0);
            let ang = yaw + (h2 * 2.0 - 1.0) * (half_ang * 0.75);
            let (as_sin, ac_cos) = ang.sin_cos();
            let pos = [r * as_sin, 16.0 + 38.0 * (1.0 - h1), r * ac_cos];
            let (mesh, mat) = if k < 12 {
                (spire, MaterialKind::Architecture)
            } else {
                (tree_mesh, MaterialKind::Foliage)
            };
            instances.push(InstanceBatchRecord::from_trs(
                pos,
                ang,
                0.0,
                [0.8 + 0.6 * h2; 3],
                pal.accent,
                mesh,
                mat,
                LOD_MASK_NEAR | LOD_MASK_MID,
                55.0,
            ));
            if k < 18 {
                lights.push(PointLightSample::new(
                    [pos[0], pos[1] + 18.0, pos[2]],
                    160.0,
                    pal.lamp_rgb,
                    2.2,
                ));
            }
        }

        let t_focus = 6.0 + (i as f32) * slice_window;
        let focus = [1550.0 * sy, 75.0, 1550.0 * cy];
        bookmarks.push(SceneAnchorBookmark {
            index: i as u16,
            name: name.to_string(),
            ring_layer: 0,
            tour_t_secs: t_focus,
            focus_pos: focus,
        });
        kfs.push(CameraTourKeyframe::look_at(
            t_focus,
            [2250.0 * sy + 240.0 * cy, 420.0, 2250.0 * cy - 240.0 * sy],
            focus,
            up,
            51.0,
            0.0,
        ));
    }

    kfs.push(CameraTourKeyframe::look_at(
        duration_secs * 0.88,
        [120.0, 145.0, 310.0],
        [0.0, 0.0, 0.0],
        up,
        62.0,
        0.0,
    ));
    kfs.push(CameraTourKeyframe::look_at(
        duration_secs * 0.96,
        [820.0, 2950.0, 3420.0],
        [0.0, 0.0, 0.0],
        up,
        53.0,
        0.0,
    ));

    let cloud_dome = build_uv_sphere_or_dome_mesh(
        &mut builder,
        9600.0,
        14,
        28,
        true,
        true,
        [232, 240, 252, 165],
        MaterialKind::CloudVolume,
        0.95,
        0.0,
        "slice-cloud-dome",
    );
    instances.push(InstanceBatchRecord::from_trs(
        [0.0, -900.0, 0.0],
        0.0,
        0.0,
        [1.0, 1.0, 1.0],
        [238, 244, 255, 175],
        cloud_dome,
        MaterialKind::CloudVolume,
        LOD_MASK_ALL,
        9610.0,
    ));

    NativeSceneBakeOutput {
        metadata: NativeSceneMetadata {
            slug: slug.to_string(),
            app_id: app_id.to_string(),
            title: title.to_string(),
            subtitle: subtitle.to_string(),
            controls_hint: controls_hint.to_string(),
            tour_duration_secs: duration_secs,
            tour_loops: true,
            has_great_turn: false,
            default_fov_deg: 52.0,
            sun_direction: normalize3([0.42, 0.78, 0.46]),
            sun_color_rgb: [1.0, 0.96, 0.88],
            sky_zenith_rgb: [0.14, 0.32, 0.64],
            sky_horizon_rgb: [0.68, 0.82, 0.95],
            water_level_y: -260.0,
            fog_density: 0.000_07,
            submeshes: builder.submeshes,
            bookmarks,
        },
        vertices: builder.vertices,
        indices: builder.indices,
        instances,
        textures: bake_standard_texture_section(seed),
        tour_spline: CameraTourSpline::new(kfs, duration_secs, true),
        light_grid: SpatialLightGrid::bake(&lights, 150.0),
        world_bounds_min: [-9700.0, -1200.0, -9700.0],
        world_bounds_max: [9700.0, 9700.0, 9700.0],
    }
}

fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut h = 0x811C_9DC5u32;
    for &b in bytes {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Builds the authentic 192.0-second `d2(t)` + `Xl(t)` camera tour spline for `world-slices-xxl`.
pub(super) fn build_world_slices_xxl_tour_spline() -> CameraTourSpline {
    let up = [0.0, 1.0, 0.0];
    let mut kfs = Vec::with_capacity(64);
    let mut push = |t: f32, eye: [f32; 3], target: [f32; 3], fov: f32| {
        kfs.push(CameraTourKeyframe::look_at(
            t,
            eye,
            target,
            up,
            fov,
            world_slices_xxl_great_turn_phase(t),
        ));
    };

    let (train0, _) = world_slices_xxl_viaduct_track(world_slices_xxl_train_arc_pos(0.0));
    push(0.0, [train0[0] + 20.8, train0[1] + 9.6, train0[2] + 30.4], [train0[0] + 4.9, train0[1] - 4.0, train0[2] + 0.2], 55.9);
    push(1.5, [train0[0] + 3.04, train0[1] + 5.6, train0[2] + 4.0], [train0[0] + 1.63, train0[1] + 4.6, train0[2] + 18.0], 43.0);
    push(3.13, [train0[0] + 22.0, train0[1] + 22.0, train0[2] + 17.0], [train0[0] + 4.0, train0[1] - 2.0, train0[2] - 2.0], 59.0);
    push(4.22, [94.0, -88.0, 3934.0], [2.0, -160.0, 3648.0], 66.0);
    push(5.64, [136.0, -552.0, 3554.0], [158.0, -497.0, 3234.0], 46.0);
    push(6.77, [793.0, -322.0, 5124.0], [93.0, -144.0, 3295.0], 64.0);
    push(7.83, [2040.0, 3610.0, 8390.0], [0.0, 0.0, 0.0], 55.0);
    push(9.25, [1250.0, 7510.0, 5960.0], [0.0, 0.0, 0.0], 49.0);
    push(10.89, [880.0, 7460.0, 6100.0], [0.0, 0.0, 0.0], 49.0);
    push(11.82, [480.0, 2190.0, 4660.0], [0.0, 470.0, 2920.0], 55.0);

    for arm in 0..8usize {
        let base_t = 12.0 + (arm as f32) * 8.0;
        let yaw = -(arm as f32) * (PI / 4.0);
        let (sy, cy) = yaw.sin_cos();
        let rot = |lx: f32, ly: f32, lz: f32| [lx * cy + lz * sy, ly, -lx * sy + lz * cy];
        push(base_t + 0.6, rot(380.0, 960.0, 3820.0), rot(0.0, 490.0, 2650.0), 56.0);
        push(base_t + 3.6, rot(160.0, 610.0, 2480.0), rot(-20.0, 470.0, 1850.0), 50.0);
        push(base_t + 6.8, rot(-260.0, 780.0, 3120.0), rot(0.0, 480.0, 2150.0), 54.0);
    }

    push(78.0, [5300.0, 4100.0, 6290.0], [0.0, 0.0, 0.0], 65.0);
    push(82.0, [2850.0, 9340.0, 8460.0], [0.0, -240.0, 0.0], 61.0);
    push(86.0, [-470.0, 11760.0, 9360.0], [0.0, -250.0, 0.0], 59.0);
    push(89.42, [806.0, 5050.0, 5150.0], [1300.0, 340.0, 5450.0], 66.0);
    push(93.48, [1095.0, 295.0, 7150.0], [138.0, 20.0, 6940.0], 59.0);
    push(96.05, [710.0, 12060.0, 4666.0], [0.0, -300.0, 0.0], 69.0);
    push(97.03, [592.0, 3230.0, 1560.0], [0.0, 0.0, 0.0], 71.0);

    push(97.5, [105.0, 365.0, 473.0], [0.0, 0.0, 18.0], 68.0);
    push(99.27, [24.0, 33.0, 402.0], [0.0, 1.0, 321.0], 55.0);
    push(101.08, [12.0, 8.0, 358.0], [-4.0, 0.0, 328.0], 48.0);
    push(103.39, [-28.0, 24.0, 405.0], [0.0, 0.0, 294.0], 61.0);
    push(106.0, [-680.0, 266.0, 1020.0], [4320.0, 0.0, -1890.0], 73.0);

    push(108.36, [-1850.0, 320.0, 4380.0], [-3830.0, 0.0, 5190.0], 65.0);
    push(112.65, [-2080.0, 1350.0, 7030.0], [0.0, 265.0, 6530.0], 62.0);
    push(116.0, [2390.0, 12130.0, 10420.0], [0.0, -200.0, 0.0], 61.0);
    push(119.5, [2060.0, 9860.0, 8350.0], [0.0, 0.0, 0.0], 58.0);
    push(123.09, [1090.0, 7460.0, 6100.0], [0.0, 0.0, 0.0], 51.0);

    for step in 0..7usize {
        let ci = 15 - step;
        let arm = ci % 8;
        let base_t = 124.0 + (step as f32) * 8.0;
        let yaw = -(arm as f32) * (PI / 4.0);
        let (sy, cy) = yaw.sin_cos();
        let rot = |lx: f32, ly: f32, lz: f32| [lx * cy + lz * sy, ly, -lx * sy + lz * cy];
        push(base_t + 1.0, rot(360.0, 940.0, 3720.0), rot(0.0, 485.0, 2550.0), 55.0);
        push(base_t + 5.2, rot(-180.0, 620.0, 2420.0), rot(15.0, 470.0, 1820.0), 50.0);
    }
    push(180.2, [390.0, 940.0, 4070.0], [0.0, 505.0, 3000.0], 54.0);
    push(182.84, [-68.0, 486.0, 3290.0], [0.0, 458.0, 3160.0], 55.0);
    push(185.5, [train0[0] + 31.0, train0[1] + 14.0, train0[2] + 18.0], [train0[0], train0[1] + 2.0, train0[2]], 51.0);
    push(189.2, [train0[0] + 14.5, train0[1] + 8.0, train0[2] + 22.0], [train0[0] + 3.5, train0[1] - 1.5, train0[2] + 0.5], 48.0);

    CameraTourSpline::new(kfs, 192.0, true)
}

