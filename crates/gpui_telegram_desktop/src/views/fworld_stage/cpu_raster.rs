//! Cross-platform tile-binned parallel CPU rasterizer for real extracted `.fworld` v2 geometry.
//!
//! Renders actual `OwnedFWorld` meshes, vertices, indices, and animated `InstancedMesh`
//! instances with 6-plane Gribb-Hartmann frustum culling, near-plane Sutherland-Hodgman
//! clipping, `32x32` tile binning, `f32` depth buffering, all 24 canonical materials,
//! directional sun + hemisphere sky lighting, atmospheric sky dome, cloud deck, and ACES
//! filmic tonemapping. Powers Linux/Windows live frames AND deterministic PNG snapshot tests.

use std::path::Path;
use std::time::Instant;

use fabushi_harness::fworld::{
    CameraPose, FWorldInstance64, FWorldMeshDesc, MESH_FLAG_ADDITIVE, MESH_FLAG_DOUBLE_SIDED,
    MESH_FLAG_NO_CULL, MESH_FLAG_TRANSPARENT, OwnedFWorld, decode_oct_normal,
    mat4_from_row_major_3x4, mat4_mul_col_major, srgb_u8_to_linear,
};

const TILE_SIZE: usize = 32;

/// Tuning parameters for [`render_fworld_frame_rgba`] / [`render_fworld_frame_bgra`].
#[derive(Debug, Clone, Copy)]
pub struct CpuRasterConfig {
    /// Soft cap on rasterized screen-space triangles (sorted hero/foreground first).
    pub max_triangles: usize,
    /// Minimum projected bounding-sphere radius in pixels to survive screen-size culling.
    pub min_screen_px: f32,
    /// Enable volumetric horizon cloud deck when `header.has_clouds()`.
    pub enable_clouds: bool,
    /// Enable height-aware aerial haze.
    pub enable_fog: bool,
    /// Tone-mapping exposure multiplier.
    pub exposure: f32,
}

impl CpuRasterConfig {
    /// Fast real-time interactive profile for live Linux/Windows viewport playback.
    pub const fn interactive() -> Self {
        Self {
            max_triangles: 140_000,
            min_screen_px: 0.90,
            enable_clouds: true,
            enable_fog: true,
            exposure: 1.08,
        }
    }

    /// High-fidelity snapshot profile for full-detail PNG verification renders.
    pub const fn high_quality_snapshot() -> Self {
        Self {
            max_triangles: 650_000,
            min_screen_px: 0.35,
            enable_clouds: true,
            enable_fog: true,
            exposure: 1.08,
        }
    }
}

impl Default for CpuRasterConfig {
    fn default() -> Self {
        Self::interactive()
    }
}

/// Telemetry returned by each CPU rasterization pass.
#[derive(Debug, Clone, Copy, Default)]
pub struct CpuRasterStats {
    pub total_instances: usize,
    pub visible_instances: usize,
    pub culled_instances: usize,
    pub drawn_triangles: usize,
    pub non_sky_pixels: usize,
    pub render_ms: f32,
}

#[derive(Clone, Copy)]
struct ClipVert {
    clip: [f32; 4],
    rgb: [f32; 3],
    alpha: f32,
    fog: f32,
}

#[derive(Clone, Copy)]
struct ScreenTri {
    x: [f32; 3],
    y: [f32; 3],
    z: [f32; 3],
    rgb: [[f32; 3]; 3],
    alpha: f32,
    fog: [f32; 3],
    blend_mode: u8, // 0 = opaque, 1 = alpha, 2 = additive
    min_x: i32,
    max_x: i32,
    min_y: i32,
    max_y: i32,
    inv_area: f32,
}

struct VisibleInst {
    inst: FWorldInstance64,
    world_mat: [f32; 16],
    det_neg: bool,
    is_transparent: bool,
    blend_mode: u8,
    score: f32,
    cam_dist: f32,
}

/// Renders an [`OwnedFWorld`] into tightly packed `RGBA8` bytes (`width * height * 4`).
pub fn render_fworld_frame_rgba(
    world: &OwnedFWorld,
    pose: &CameraPose,
    node_matrices: &[[f32; 16]],
    width: u32,
    height: u32,
    config: CpuRasterConfig,
    out_rgba: &mut Vec<u8>,
) -> CpuRasterStats {
    render_fworld_frame_impl(world, pose, node_matrices, width, height, config, false, out_rgba)
}

/// Renders an [`OwnedFWorld`] into tightly packed `BGRA8` bytes (`width * height * 4`)
/// ready for zero-swizzle [`gpui::RenderImage`] presentation.
pub fn render_fworld_frame_bgra(
    world: &OwnedFWorld,
    pose: &CameraPose,
    node_matrices: &[[f32; 16]],
    width: u32,
    height: u32,
    config: CpuRasterConfig,
    out_bgra: &mut Vec<u8>,
) -> CpuRasterStats {
    render_fworld_frame_impl(world, pose, node_matrices, width, height, config, true, out_bgra)
}

/// Renders a high-detail PNG preview of `world` at tour timestamp `t_secs` directly to `out_path`.
pub fn render_fworld_snapshot_png(
    world: &OwnedFWorld,
    t_secs: f32,
    width: u32,
    height: u32,
    out_path: &Path,
) -> Result<CpuRasterStats, String> {
    let pose = world.sample_camera_pose(t_secs);
    let node_matrices = world.evaluate_node_matrices(t_secs, None);
    render_fworld_snapshot_png_with_pose(world, &pose, &node_matrices, width, height, out_path)
}

/// Renders a high-detail PNG preview of `world` from an explicit [`CameraPose`] and rig matrices.
pub fn render_fworld_snapshot_png_with_pose(
    world: &OwnedFWorld,
    pose: &CameraPose,
    node_matrices: &[[f32; 16]],
    width: u32,
    height: u32,
    out_path: &Path,
) -> Result<CpuRasterStats, String> {
    if width == 0 || height == 0 {
        return Err("snapshot dimensions must be > 0".to_string());
    }
    let mut rgba = Vec::new();
    let stats = render_fworld_frame_rgba(
        world,
        pose,
        node_matrices,
        width,
        height,
        CpuRasterConfig::high_quality_snapshot(),
        &mut rgba,
    );
    let img = image::RgbaImage::from_raw(width, height, rgba)
        .ok_or_else(|| "failed to build RgbaImage from rendered pixels".to_string())?;
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create_dir_all {}: {e}", parent.display()))?;
        }
    }
    img.save(out_path)
        .map_err(|e| format!("save PNG {}: {e}", out_path.display()))?;
    Ok(stats)
}

#[allow(clippy::too_many_arguments)]
fn render_fworld_frame_impl(
    world: &OwnedFWorld,
    pose: &CameraPose,
    node_matrices: &[[f32; 16]],
    width: u32,
    height: u32,
    config: CpuRasterConfig,
    swap_rb_to_bgra: bool,
    out_bytes: &mut Vec<u8>,
) -> CpuRasterStats {
    let start = Instant::now();
    let w = width.clamp(16, 4096) as usize;
    let h = height.clamp(16, 4096) as usize;
    let pixel_count = w * h;
    out_bytes.resize(pixel_count * 4, 0);

    let header = world.header();
    let meta = world.meta();
    let aspect = w as f32 / h as f32;
    let cam_origin_dist =
        (pose.pos[0] * pose.pos[0] + pose.pos[1] * pose.pos[1] + pose.pos[2] * pose.pos[2]).sqrt();
    let near = (cam_origin_dist * 0.00025).clamp(0.35, 8.0);
    let far = (cam_origin_dist * 4.0 + 12_000.0).max(28_000.0);
    let view_proj = pose.view_proj_metal_col_major(aspect, near, far);
    let planes = extract_frustum_planes_metal(&view_proj);

    let sun_dir = sanitize_sun_dir(header.sun_dir);
    let sky_zenith = sanitize_rgb(header.sky_zenith_rgb, [0.16, 0.42, 0.84]);
    let sky_horizon = sanitize_rgb(header.sky_horizon_rgb, [0.76, 0.86, 0.96]);
    let fog_rgb = sanitize_rgb(meta.fog_rgb, sky_horizon);
    let water_rgb = sanitize_rgb(meta.water_rgb, [0.03, 0.22, 0.34]);
    let fog_density = if config.enable_fog && header.fog_density.is_finite() {
        header.fog_density.clamp(0.0, 0.05)
    } else {
        0.0
    };
    let has_clouds = config.enable_clouds && header.has_clouds();
    let cloud_alt = if meta.cloud_altitude.is_finite() && meta.cloud_altitude.abs() > 0.01 {
        meta.cloud_altitude
    } else {
        -35.0
    };

    let half_tan = (pose.fov_deg.clamp(15.0, 120.0).to_radians() * 0.5).tan();
    let proj_scale_px = (h as f32 * 0.5) / half_tan.max(0.1);
    let cam_pos = pose.pos;
    let cam_fwd = pose.forward();
    let cam_right = pose.right();
    let cam_up = pose.up();

    // 1. Instance frustum + screen-size culling
    let meshes = world.meshes();
    let num_nodes = node_matrices.len().max(1);
    let total_instances = world.num_instances();
    let mut visible_opaque: Vec<VisibleInst> = Vec::new();
    let mut visible_trans: Vec<VisibleInst> = Vec::new();

    for inst in world.instances_iter() {
        let Some(mesh) = meshes.get(inst.mesh_id as usize) else {
            continue;
        };
        if mesh.index_count < 3 {
            continue;
        }
        let node_idx = (inst.node_id as usize).min(num_nodes - 1);
        let local_m = mat4_from_row_major_3x4(&inst.local_mat_3x4);
        let world_m = if node_matrices.is_empty() {
            local_m
        } else {
            mat4_mul_col_major(&node_matrices[node_idx], &local_m)
        };

        let center_w = transform_point(&world_m, mesh.bounds_center);
        let full_scale = max_axis_scale(&world_m);
        let node_scale = if node_matrices.is_empty() {
            1.0
        } else {
            max_axis_scale(&node_matrices[node_idx])
        };
        let radius_w = (mesh.bounds_radius * full_scale)
            .max(inst.bounds_radius * node_scale)
            .max(0.15);

        let dx = center_w[0] - cam_pos[0];
        let dy = center_w[1] - cam_pos[1];
        let dz = center_w[2] - cam_pos[2];
        let cam_dist = (dx * dx + dy * dy + dz * dz).sqrt();

        let no_cull = (mesh.flags & MESH_FLAG_NO_CULL) != 0;
        if !no_cull {
            let test_r = radius_w * 1.08;
            let mut outside = false;
            for pl in &planes {
                if pl[0] * center_w[0] + pl[1] * center_w[1] + pl[2] * center_w[2] + pl[3] < -test_r
                {
                    outside = true;
                    break;
                }
            }
            if outside {
                continue;
            }
            if mesh.lod_max_dist > 0.0 && cam_dist > mesh.lod_max_dist + radius_w {
                continue;
            }
            let proj_px = (radius_w * proj_scale_px) / cam_dist.max(0.25);
            if proj_px < config.min_screen_px {
                continue;
            }
        }

        let mat_id = resolve_material_id(inst.material_id, mesh.material_id);
        let is_add = (mesh.flags & MESH_FLAG_ADDITIVE) != 0;
        let is_trans = !is_add
            && ((mesh.flags & MESH_FLAG_TRANSPARENT) != 0
                || mat_id == 6
                || mat_id == 11
                || mat_id == 20);
        let blend_mode = if is_add {
            2
        } else if is_trans {
            1
        } else {
            0
        };

        let proj_px = (radius_w * proj_scale_px) / cam_dist.max(0.25);
        // Prioritize visually prominent landmarks & foreground geometry
        let score = proj_px * (1.0 + 30.0 / (cam_dist + 20.0));
        let det_neg = upper_3x3_det(&world_m) < 0.0;
        let vi = VisibleInst {
            inst,
            world_mat: world_m,
            det_neg,
            is_transparent: blend_mode != 0,
            blend_mode,
            score,
            cam_dist,
        };
        if vi.is_transparent {
            visible_trans.push(vi);
        } else {
            visible_opaque.push(vi);
        }
    }

    let visible_instances = visible_opaque.len() + visible_trans.len();
    let culled_instances = total_instances.saturating_sub(visible_instances);

    // Sort opaque instances by visual importance (and front-to-back tie-break) so hero
    // landmarks, buildings, terrain, and trains are 100% preserved within triangle budget.
    visible_opaque.sort_by(|a, b| b.score.total_cmp(&a.score));
    // Sort transparent/water surfaces back-to-front for clean alpha blending.
    visible_trans.sort_by(|a, b| b.cam_dist.total_cmp(&a.cam_dist));

    // 2. Transform, shade, clip, and project triangles
    let verts_raw = world.vertices_raw_bytes();
    let indices_raw = world.indices_raw_bytes();
    let nearest_lights = world.query_nearest_4_lights(cam_pos);

    let mut tris: Vec<ScreenTri> = Vec::with_capacity(config.max_triangles.min(131_072));
    let opaque_budget = (config.max_triangles * 85) / 100;

    let shade_ctx = ShadeContext {
        cam_pos,
        sun_dir,
        sky_zenith,
        sky_horizon,
        fog_rgb,
        water_rgb,
        fog_density,
        lights: nearest_lights,
    };

    for vi in &visible_opaque {
        if tris.len() >= opaque_budget {
            break;
        }
        let mesh = &meshes[vi.inst.mesh_id as usize];
        emit_instance_triangles(
            vi,
            mesh,
            verts_raw,
            indices_raw,
            &view_proj,
            &shade_ctx,
            w as f32,
            h as f32,
            opaque_budget,
            &mut tris,
        );
    }

    for vi in &visible_trans {
        if tris.len() >= config.max_triangles {
            break;
        }
        let mesh = &meshes[vi.inst.mesh_id as usize];
        emit_instance_triangles(
            vi,
            mesh,
            verts_raw,
            indices_raw,
            &view_proj,
            &shade_ctx,
            w as f32,
            h as f32,
            config.max_triangles,
            &mut tris,
        );
    }

    let drawn_triangles = tris.len();

    // 3. Tile binning (32x32 tiles)
    let tiles_x = w.div_ceil(TILE_SIZE);
    let tiles_y = h.div_ceil(TILE_SIZE);
    let total_tiles = tiles_x * tiles_y;
    let mut tile_bins: Vec<Vec<u32>> = vec![Vec::new(); total_tiles];
    for (ti, tri) in tris.iter().enumerate() {
        let tx0 = (tri.min_x.max(0) as usize) / TILE_SIZE;
        let tx1 = ((tri.max_x.min(w as i32 - 1)).max(0) as usize) / TILE_SIZE;
        let ty0 = (tri.min_y.max(0) as usize) / TILE_SIZE;
        let ty1 = ((tri.max_y.min(h as i32 - 1)).max(0) as usize) / TILE_SIZE;
        let idx = ti as u32;
        for ty in ty0..=ty1 {
            let row = ty * tiles_x;
            for tx in tx0..=tx1 {
                tile_bins[row + tx].push(idx);
            }
        }
    }

    // 4. Parallel tile rasterization across horizontal tile rows via `std::thread::scope`
    let num_threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 8))
        .unwrap_or(4)
        .min(tiles_y.max(1));
    let rows_per_band = tiles_y.div_ceil(num_threads);
    let pixels_per_tile_row = TILE_SIZE * w * 4;
    let non_sky_counter = std::sync::atomic::AtomicUsize::new(0);

    let tris_ref = &tris;
    let bins_ref = &tile_bins;

    std::thread::scope(|scope| {
        let mut remaining: &mut [u8] = out_bytes.as_mut_slice();
        for band in 0..num_threads {
            let ty_start = band * rows_per_band;
            if ty_start >= tiles_y {
                break;
            }
            let ty_end = (ty_start + rows_per_band).min(tiles_y);
            let py_start = ty_start * TILE_SIZE;
            let py_end = (ty_end * TILE_SIZE).min(h);
            let band_bytes = (py_end - py_start) * w * 4;
            let (band_slice, rest) = remaining.split_at_mut(band_bytes.min(remaining.len()));
            remaining = rest;
            let _ = pixels_per_tile_row;

            let non_sky_ref = &non_sky_counter;
            scope.spawn(move || {
                let mut tile_rgb = [[0.0f32; 3]; TILE_SIZE * TILE_SIZE];
                let mut tile_z = [1.0f32; TILE_SIZE * TILE_SIZE];
                let mut local_non_sky = 0usize;

                for ty in ty_start..ty_end {
                    let y0 = ty * TILE_SIZE;
                    let y1 = (y0 + TILE_SIZE).min(h);
                    let th = y1 - y0;

                    for tx in 0..tiles_x {
                        let x0 = tx * TILE_SIZE;
                        let x1 = (x0 + TILE_SIZE).min(w);
                        let tw = x1 - x0;

                        // Fill tile background with atmospheric sky + sun + clouds
                        for ly in 0..th {
                            let py = y0 + ly;
                            let ndc_y = 1.0 - 2.0 * ((py as f32 + 0.5) / h as f32);
                            for lx in 0..tw {
                                let px = x0 + lx;
                                let ndc_x = 2.0 * ((px as f32 + 0.5) / w as f32) - 1.0;
                                let rd = normalize3([
                                    cam_fwd[0]
                                        + cam_right[0] * (ndc_x * aspect * half_tan)
                                        + cam_up[0] * (ndc_y * half_tan),
                                    cam_fwd[1]
                                        + cam_right[1] * (ndc_x * aspect * half_tan)
                                        + cam_up[1] * (ndc_y * half_tan),
                                    cam_fwd[2]
                                        + cam_right[2] * (ndc_x * aspect * half_tan)
                                        + cam_up[2] * (ndc_y * half_tan),
                                ]);
                                let idx = ly * TILE_SIZE + lx;
                                tile_rgb[idx] = eval_sky_and_cloud_pixel(
                                    cam_pos,
                                    rd,
                                    sun_dir,
                                    sky_zenith,
                                    sky_horizon,
                                    has_clouds,
                                    cloud_alt,
                                );
                                tile_z[idx] = 1.0;
                            }
                        }

                        // Rasterize binned triangles overlapping this tile
                        let bin = &bins_ref[ty * tiles_x + tx];
                        for &tri_idx in bin {
                            let t = &tris_ref[tri_idx as usize];
                            let rx0 = (t.min_x.max(x0 as i32) - x0 as i32).max(0) as usize;
                            let rx1 = (t.max_x.min(x1 as i32 - 1) - x0 as i32) as isize;
                            let ry0 = (t.min_y.max(y0 as i32) - y0 as i32).max(0) as usize;
                            let ry1 = (t.max_y.min(y1 as i32 - 1) - y0 as i32) as isize;
                            if rx1 < rx0 as isize || ry1 < ry0 as isize {
                                continue;
                            }
                            let rx1 = rx1 as usize;
                            let ry1 = ry1 as usize;

                            let x0f = t.x[0];
                            let y0f = t.y[0];
                            let x1f = t.x[1];
                            let y1f = t.y[1];
                            let x2f = t.x[2];
                            let y2f = t.y[2];

                            let dx12 = y1f - y2f;
                            let dy12 = x2f - x1f;
                            let dx20 = y2f - y0f;
                            let dy20 = x0f - x2f;
                            let dx01 = y0f - y1f;
                            let dy01 = x1f - x0f;

                            for ly in ry0..=ry1 {
                                let pyf = (y0 + ly) as f32 + 0.5;
                                let px_start = (x0 + rx0) as f32 + 0.5;
                                let mut w0 = (px_start - x2f) * dx12 + (pyf - y2f) * dy12;
                                let mut w1 = (px_start - x0f) * dx20 + (pyf - y0f) * dy20;
                                let mut w2 = (px_start - x1f) * dx01 + (pyf - y1f) * dy01;

                                for lx in rx0..=rx1 {
                                    let inside = if t.inv_area > 0.0 {
                                        w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0
                                    } else {
                                        w0 <= 0.0 && w1 <= 0.0 && w2 <= 0.0
                                    };
                                    if inside {
                                        let b0 = w0 * t.inv_area;
                                        let b1 = w1 * t.inv_area;
                                        let b2 = 1.0 - b0 - b1;
                                        let z = b0 * t.z[0] + b1 * t.z[1] + b2 * t.z[2];
                                        let pidx = ly * TILE_SIZE + lx;
                                        if z >= 0.0 && z < tile_z[pidx] {
                                            let r = b0 * t.rgb[0][0]
                                                + b1 * t.rgb[1][0]
                                                + b2 * t.rgb[2][0];
                                            let g = b0 * t.rgb[0][1]
                                                + b1 * t.rgb[1][1]
                                                + b2 * t.rgb[2][1];
                                            let b = b0 * t.rgb[0][2]
                                                + b1 * t.rgb[1][2]
                                                + b2 * t.rgb[2][2];
                                            let fog = (b0 * t.fog[0]
                                                + b1 * t.fog[1]
                                                + b2 * t.fog[2])
                                                .clamp(0.0, 0.92);
                                            let fr = r + (fog_rgb[0] - r) * fog;
                                            let fg = g + (fog_rgb[1] - g) * fog;
                                            let fb = b + (fog_rgb[2] - b) * fog;

                                            match t.blend_mode {
                                                0 => {
                                                    tile_z[pidx] = z;
                                                    tile_rgb[pidx] = [fr, fg, fb];
                                                }
                                                1 => {
                                                    let a = t.alpha;
                                                    let inv_a = 1.0 - a;
                                                    let dst = tile_rgb[pidx];
                                                    tile_rgb[pidx] = [
                                                        dst[0] * inv_a + fr * a,
                                                        dst[1] * inv_a + fg * a,
                                                        dst[2] * inv_a + fb * a,
                                                    ];
                                                }
                                                _ => {
                                                    let a = t.alpha;
                                                    let dst = tile_rgb[pidx];
                                                    tile_rgb[pidx] = [
                                                        dst[0] + fr * a,
                                                        dst[1] + fg * a,
                                                        dst[2] + fb * a,
                                                    ];
                                                }
                                            }
                                        }
                                    }
                                    w0 += dx12;
                                    w1 += dx20;
                                    w2 += dx01;
                                }
                            }
                        }

                        // ACES filmic tonemap + sRGB encode tile into output band slice
                        for ly in 0..th {
                            let global_y = y0 + ly;
                            let band_y = global_y - py_start;
                            let row_off = (band_y * w + x0) * 4;
                            for lx in 0..tw {
                                let pidx = ly * TILE_SIZE + lx;
                                if tile_z[pidx] < 1.0 {
                                    local_non_sky += 1;
                                }
                                let c = tile_rgb[pidx];
                                let r8 = aces_to_srgb_u8(c[0] * config.exposure);
                                let g8 = aces_to_srgb_u8(c[1] * config.exposure);
                                let b8 = aces_to_srgb_u8(c[2] * config.exposure);
                                let off = row_off + lx * 4;
                                if swap_rb_to_bgra {
                                    band_slice[off] = b8;
                                    band_slice[off + 1] = g8;
                                    band_slice[off + 2] = r8;
                                    band_slice[off + 3] = 255;
                                } else {
                                    band_slice[off] = r8;
                                    band_slice[off + 1] = g8;
                                    band_slice[off + 2] = b8;
                                    band_slice[off + 3] = 255;
                                }
                            }
                        }
                    }
                }
                non_sky_ref.fetch_add(local_non_sky, std::sync::atomic::Ordering::Relaxed);
            });
        }
    });

    CpuRasterStats {
        total_instances,
        visible_instances,
        culled_instances,
        drawn_triangles,
        non_sky_pixels: non_sky_counter.load(std::sync::atomic::Ordering::Relaxed),
        render_ms: start.elapsed().as_secs_f32() * 1000.0,
    }
}

struct ShadeContext {
    cam_pos: [f32; 3],
    sun_dir: [f32; 3],
    sky_zenith: [f32; 3],
    sky_horizon: [f32; 3],
    fog_rgb: [f32; 3],
    water_rgb: [f32; 3],
    fog_density: f32,
    lights: [fabushi_harness::fworld::FWorldLight; 4],
}

#[allow(clippy::too_many_arguments)]
fn emit_instance_triangles(
    vi: &VisibleInst,
    mesh: &FWorldMeshDesc,
    verts_raw: &[u8],
    indices_raw: &[u8],
    view_proj: &[f32; 16],
    ctx: &ShadeContext,
    w: f32,
    h: f32,
    max_tris: usize,
    out: &mut Vec<ScreenTri>,
) {
    let double_sided = (mesh.flags & MESH_FLAG_DOUBLE_SIDED) != 0 || vi.det_neg || vi.is_transparent;
    let mat_id = resolve_material_id(vi.inst.material_id, mesh.material_id);
    let inst_rgb = [
        srgb_u8_to_linear(vi.inst.color_rgba8[0]),
        srgb_u8_to_linear(vi.inst.color_rgba8[1]),
        srgb_u8_to_linear(vi.inst.color_rgba8[2]),
    ];
    let inst_alpha = f32::from(vi.inst.color_rgba8[3]) / 255.0;

    // Precompute cofactor matrix for exact non-uniform-scale normals
    let cof = cofactor_3x3_col_major(&vi.world_mat);
    let norm_sign = if vi.det_neg { -1.0 } else { 1.0 };

    let first_idx = mesh.first_index as usize;
    let tri_count = (mesh.index_count / 3) as usize;
    let vtx_base = mesh.vertex_offset as usize;
    let max_vtx = verts_raw.len() / 24;

    for t in 0..tri_count {
        if out.len() >= max_tris {
            break;
        }
        let idx_byte = (first_idx + t * 3) * 4;
        if idx_byte + 12 > indices_raw.len() {
            break;
        }
        let i0 = u32::from_le_bytes(indices_raw[idx_byte..idx_byte + 4].try_into().unwrap()) as usize;
        let i1 = u32::from_le_bytes(indices_raw[idx_byte + 4..idx_byte + 8].try_into().unwrap()) as usize;
        let i2 = u32::from_le_bytes(indices_raw[idx_byte + 8..idx_byte + 12].try_into().unwrap()) as usize;

        let g0 = vtx_base + i0;
        let g1 = vtx_base + i1;
        let g2 = vtx_base + i2;
        if g0 >= max_vtx || g1 >= max_vtx || g2 >= max_vtx {
            continue;
        }

        let cv0 = shade_and_project_vertex(
            &verts_raw[g0 * 24..g0 * 24 + 24],
            &vi.world_mat,
            &cof,
            norm_sign,
            view_proj,
            inst_rgb,
            inst_alpha,
            mat_id,
            ctx,
        );
        let cv1 = shade_and_project_vertex(
            &verts_raw[g1 * 24..g1 * 24 + 24],
            &vi.world_mat,
            &cof,
            norm_sign,
            view_proj,
            inst_rgb,
            inst_alpha,
            mat_id,
            ctx,
        );
        let cv2 = shade_and_project_vertex(
            &verts_raw[g2 * 24..g2 * 24 + 24],
            &vi.world_mat,
            &cof,
            norm_sign,
            view_proj,
            inst_rgb,
            inst_alpha,
            mat_id,
            ctx,
        );

        // Quick clip reject: all 3 outside any single clip plane
        if (cv0.clip[2] < 0.0 && cv1.clip[2] < 0.0 && cv2.clip[2] < 0.0)
            || (cv0.clip[0] < -cv0.clip[3] && cv1.clip[0] < -cv1.clip[3] && cv2.clip[0] < -cv2.clip[3])
            || (cv0.clip[0] > cv0.clip[3] && cv1.clip[0] > cv1.clip[3] && cv2.clip[0] > cv2.clip[3])
            || (cv0.clip[1] < -cv0.clip[3] && cv1.clip[1] < -cv1.clip[3] && cv2.clip[1] < -cv2.clip[3])
            || (cv0.clip[1] > cv0.clip[3] && cv1.clip[1] > cv1.clip[3] && cv2.clip[1] > cv2.clip[3])
        {
            continue;
        }

        // Near-plane clipping (`z_clip >= 0.0`)
        let mut poly = [cv0; 4];
        let poly_len = clip_triangle_near([cv0, cv1, cv2], &mut poly);
        if poly_len < 3 {
            continue;
        }

        for fan in 0..(poly_len - 2) {
            if out.len() >= max_tris {
                break;
            }
            if let Some(st) = finish_screen_tri(
                poly[0],
                poly[fan + 1],
                poly[fan + 2],
                w,
                h,
                double_sided,
                vi.blend_mode,
            ) {
                out.push(st);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn shade_and_project_vertex(
    vbytes: &[u8],
    world_mat: &[f32; 16],
    cof: &[f32; 9],
    norm_sign: f32,
    view_proj: &[f32; 16],
    inst_rgb: [f32; 3],
    inst_alpha: f32,
    mat_id: u16,
    ctx: &ShadeContext,
) -> ClipVert {
    let lx = f32::from_le_bytes(vbytes[0..4].try_into().unwrap());
    let ly = f32::from_le_bytes(vbytes[4..8].try_into().unwrap());
    let lz = f32::from_le_bytes(vbytes[8..12].try_into().unwrap());
    let ox = i16::from_le_bytes([vbytes[12], vbytes[13]]);
    let oy = i16::from_le_bytes([vbytes[14], vbytes[15]]);
    let vr = srgb_u8_to_linear(vbytes[20]);
    let vg = srgb_u8_to_linear(vbytes[21]);
    let vb = srgb_u8_to_linear(vbytes[22]);
    let va = f32::from(vbytes[23]) / 255.0;

    let wp = transform_point(world_mat, [lx, ly, lz]);
    let clip = transform_clip(view_proj, wp);

    let ln = decode_oct_normal([ox, oy]);
    let wn_raw = [
        (cof[0] * ln[0] + cof[3] * ln[1] + cof[6] * ln[2]) * norm_sign,
        (cof[1] * ln[0] + cof[4] * ln[1] + cof[7] * ln[2]) * norm_sign,
        (cof[2] * ln[0] + cof[5] * ln[1] + cof[8] * ln[2]) * norm_sign,
    ];
    let n = normalize3_or(wn_raw, [0.0, 1.0, 0.0]);

    let to_cam = [
        ctx.cam_pos[0] - wp[0],
        ctx.cam_pos[1] - wp[1],
        ctx.cam_pos[2] - wp[2],
    ];
    let dist = (to_cam[0] * to_cam[0] + to_cam[1] * to_cam[1] + to_cam[2] * to_cam[2]).sqrt();
    let v = if dist > 1e-4 {
        [to_cam[0] / dist, to_cam[1] / dist, to_cam[2] / dist]
    } else {
        [0.0, 0.0, 1.0]
    };

    // Flip normal if facing away so double-sided foliage/cloth/mirrored geometry shades cleanly
    let n = if dot3(n, v) < 0.0 {
        [-n[0], -n[1], -n[2]]
    } else {
        n
    };

    let mut albedo = [vr * inst_rgb[0], vg * inst_rgb[1], vb * inst_rgb[2]];
    let mut alpha = va * inst_alpha;
    let mut spec_pow = 24.0f32;
    let mut spec_strength = 0.14f32;
    let mut emissive = [0.0f32; 3];
    let mut subsurface = 0.0f32;

    match mat_id {
        1 | 22 => {
            // Iron / Train metallic
            spec_pow = 64.0;
            spec_strength = 0.65;
        }
        4 => {
            // Lit emissive
            emissive = [
                albedo[0].max(0.45) * 1.9,
                albedo[1].max(0.38) * 1.9,
                albedo[2].max(0.24) * 1.9,
            ];
        }
        5 => {
            // Leaf backlit subsurface
            subsurface = 0.40;
            spec_strength = 0.06;
        }
        6 => {
            // Glass reflective clearcoat
            spec_pow = 96.0;
            spec_strength = 0.85;
            let glass_a = if alpha < 0.98 { alpha } else { 0.55 };
            alpha = glass_a.clamp(0.25, 0.88);
        }
        9 | 14 | 21 => {
            // Wet / Marble / Whale glossy
            spec_pow = 48.0;
            spec_strength = 0.45;
        }
        11 => {
            // Water: Beer-Lambert cyan-teal volume + Fresnel sky glint (respecting explicit alpha)
            let ndv = dot3(n, v).clamp(0.0, 1.0);
            let fresnel = 0.10 + 0.76 * (1.0 - ndv).powi(4);
            let mesh_sum = albedo[0] + albedo[1] + albedo[2];
            let base_water = if mesh_sum > 0.03 {
                [
                    lerp(ctx.water_rgb[0], albedo[0], 0.65),
                    lerp(ctx.water_rgb[1], albedo[1], 0.65),
                    lerp(ctx.water_rgb[2], albedo[2], 0.65),
                ]
            } else {
                ctx.water_rgb
            };
            albedo = [
                lerp(base_water[0], ctx.sky_horizon[0], fresnel * 0.48),
                lerp(base_water[1], ctx.sky_horizon[1], fresnel * 0.48),
                lerp(base_water[2], ctx.sky_horizon[2], fresnel * 0.48),
            ];
            emissive = [
                base_water[0] * 0.16,
                base_water[1] * 0.26,
                base_water[2] * 0.30,
            ];
            spec_pow = 96.0;
            spec_strength = 0.90;
            let base_a = if alpha < 0.98 {
                alpha
            } else {
                lerp(0.84, 0.58, ndv)
            };
            alpha = base_a.clamp(0.28, 0.92);
        }
        12 => {
            // Foam
            albedo = [
                lerp(albedo[0], 0.95, 0.55),
                lerp(albedo[1], 0.98, 0.55),
                lerp(albedo[2], 1.0, 0.55),
            ];
        }
        18 => {
            // Town warm sunlit facade sparkle
            let hval = ((wp[0] * 0.73).sin() * (wp[1] * 0.91).cos() * (wp[2] * 0.67).sin()).abs();
            if hval > 0.62 && n[1].abs() < 0.55 {
                emissive = [0.65, 0.48, 0.22];
            }
            spec_strength = 0.22;
        }
        19 => {
            // Lava molten glow
            emissive = [2.4, 0.75, 0.10];
        }
        20 => {
            let mist_a = if alpha < 0.98 { alpha } else { 0.38 };
            alpha = mist_a.clamp(0.08, 0.60);
        }
        23 => {
            emissive = [albedo[0] * 0.15, albedo[1] * 0.15, albedo[2] * 0.15];
        }
        _ => {}
    }

    let l = ctx.sun_dir;
    let ndl = dot3(n, l).max(0.0);
    let h_vec = normalize3([l[0] + v[0], l[1] + v[1], l[2] + v[2]]);
    let ndh = dot3(n, h_vec).max(0.0);
    let spec = ndh.powf(spec_pow) * spec_strength * (0.25 + 0.75 * ndl);

    let hemi = n[1] * 0.5 + 0.5;
    let amb = [
        lerp(ctx.fog_rgb[0] * 0.22, ctx.sky_zenith[0].max(0.14) * 0.55, hemi),
        lerp(ctx.fog_rgb[1] * 0.22, ctx.sky_zenith[1].max(0.20) * 0.55, hemi),
        lerp(ctx.fog_rgb[2] * 0.22, ctx.sky_zenith[2].max(0.28) * 0.55, hemi),
    ];

    let sun_col = [1.18 * 1.72, 1.12 * 1.72, 1.02 * 1.72];
    let back = if subsurface > 0.0 {
        (-dot3(v, l)).max(0.0).powi(3) * subsurface
    } else {
        0.0
    };

    let mut rgb = [
        albedo[0] * (amb[0] + sun_col[0] * (ndl + back)) + sun_col[0] * spec + emissive[0],
        albedo[1] * (amb[1] + sun_col[1] * (ndl + back)) + sun_col[1] * spec + emissive[1],
        albedo[2] * (amb[2] + sun_col[2] * (ndl + back)) + sun_col[2] * spec + emissive[2],
    ];

    // Nearest 4 spatial point lights
    for lt in &ctx.lights {
        if lt.intensity <= 0.0 || lt.radius <= 0.0 {
            continue;
        }
        let dpx = lt.pos[0] - wp[0];
        let dpy = lt.pos[1] - wp[1];
        let dpz = lt.pos[2] - wp[2];
        let d2 = dpx * dpx + dpy * dpy + dpz * dpz;
        let r2 = lt.radius * lt.radius;
        if d2 < r2 {
            let atten = (1.0 - d2 / r2).powi(2) * lt.intensity / (1.0 + d2 * 0.04);
            rgb[0] += albedo[0] * lt.color_rgb[0] * atten;
            rgb[1] += albedo[1] * lt.color_rgb[1] * atten;
            rgb[2] += albedo[2] * lt.color_rgb[2] * atten;
        }
    }

    // Authentic Three.js FogExp2 (`1 - exp(-(dist * density)^2)`)
    let fog = if ctx.fog_density > 1e-6 && mat_id != 23 {
        let fd = dist * ctx.fog_density;
        (1.0 - (-(fd * fd)).exp()).clamp(0.0, 0.85)
    } else {
        0.0
    };

    ClipVert {
        clip,
        rgb,
        alpha,
        fog,
    }
}

/// Clips a triangle against Metal near plane (`clip.z >= 0.0 && clip.w >= 0.05`).
fn clip_triangle_near(tri: [ClipVert; 3], out: &mut [ClipVert; 4]) -> usize {
    let mut count = 0usize;
    for i in 0..3 {
        let a = tri[i];
        let b = tri[(i + 1) % 3];
        let da = a.clip[2];
        let db = b.clip[2];
        let a_in = da >= 0.0 && a.clip[3] >= 0.05;
        let b_in = db >= 0.0 && b.clip[3] >= 0.05;

        if a_in {
            out[count] = a;
            count += 1;
        }
        if a_in != b_in {
            let denom = da - db;
            let t = if denom.abs() > 1e-6 {
                (da / denom).clamp(0.0, 1.0)
            } else {
                0.5
            };
            out[count] = lerp_clip_vert(a, b, t);
            count += 1;
        }
    }
    count
}

#[inline]
fn lerp_clip_vert(a: ClipVert, b: ClipVert, t: f32) -> ClipVert {
    ClipVert {
        clip: [
            lerp(a.clip[0], b.clip[0], t),
            lerp(a.clip[1], b.clip[1], t),
            lerp(a.clip[2], b.clip[2], t),
            lerp(a.clip[3], b.clip[3], t),
        ],
        rgb: [
            lerp(a.rgb[0], b.rgb[0], t),
            lerp(a.rgb[1], b.rgb[1], t),
            lerp(a.rgb[2], b.rgb[2], t),
        ],
        alpha: lerp(a.alpha, b.alpha, t),
        fog: lerp(a.fog, b.fog, t),
    }
}

#[inline]
fn finish_screen_tri(
    v0: ClipVert,
    v1: ClipVert,
    v2: ClipVert,
    w: f32,
    h: f32,
    double_sided: bool,
    blend_mode: u8,
) -> Option<ScreenTri> {
    if v0.clip[3] <= 1e-4 || v1.clip[3] <= 1e-4 || v2.clip[3] <= 1e-4 {
        return None;
    }
    let inv0 = 1.0 / v0.clip[3];
    let inv1 = 1.0 / v1.clip[3];
    let inv2 = 1.0 / v2.clip[3];

    let x0 = (v0.clip[0] * inv0 * 0.5 + 0.5) * w;
    let y0 = (0.5 - v0.clip[1] * inv0 * 0.5) * h;
    let z0 = v0.clip[2] * inv0;

    let x1 = (v1.clip[0] * inv1 * 0.5 + 0.5) * w;
    let y1 = (0.5 - v1.clip[1] * inv1 * 0.5) * h;
    let z1 = v1.clip[2] * inv1;

    let x2 = (v2.clip[0] * inv2 * 0.5 + 0.5) * w;
    let y2 = (0.5 - v2.clip[1] * inv2 * 0.5) * h;
    let z2 = v2.clip[2] * inv2;

    // Signed 2x screen area (`+` = CCW in top-down screen coords after Y flip -> back-face;
    // `-` = CCW in bottom-up NDC -> front-face).
    let area = (x0 - x2) * (y1 - y2) - (y0 - y2) * (x1 - x2);
    if area.abs() < 0.05 {
        return None;
    }
    if !double_sided && area > 0.0 {
        return None;
    }

    let min_x = x0.min(x1).min(x2).floor() as i32;
    let max_x = x0.max(x1).max(x2).ceil() as i32;
    let min_y = y0.min(y1).min(y2).floor() as i32;
    let max_y = y0.max(y1).max(y2).ceil() as i32;
    if max_x < 0 || max_y < 0 || min_x >= w as i32 || min_y >= h as i32 {
        return None;
    }

    Some(ScreenTri {
        x: [x0, x1, x2],
        y: [y0, y1, y2],
        z: [z0, z1, z2],
        rgb: [v0.rgb, v1.rgb, v2.rgb],
        alpha: ((v0.alpha + v1.alpha + v2.alpha) / 3.0).clamp(0.05, 1.0),
        fog: [v0.fog, v1.fog, v2.fog],
        blend_mode,
        min_x,
        max_x,
        min_y,
        max_y,
        inv_area: 1.0 / area,
    })
}

#[inline]
fn eval_sky_and_cloud_pixel(
    cam_pos: [f32; 3],
    rd: [f32; 3],
    sun_dir: [f32; 3],
    zenith: [f32; 3],
    horizon: [f32; 3],
    has_clouds: bool,
    cloud_alt: f32,
) -> [f32; 3] {
    let mut col = if rd[1] >= 0.0 {
        let u = rd[1].clamp(0.0, 1.0).powf(0.55);
        [
            lerp(horizon[0], zenith[0], u),
            lerp(horizon[1], zenith[1], u),
            lerp(horizon[2], zenith[2], u),
        ]
    } else {
        let u = (-rd[1] * 2.2).clamp(0.0, 1.0);
        [
            lerp(horizon[0], zenith[0] * 0.48, u),
            lerp(horizon[1], zenith[1] * 0.54, u),
            lerp(horizon[2], zenith[2] * 0.64, u),
        ]
    };

    let sun_cos = dot3(rd, sun_dir).max(0.0);
    let mie = sun_cos.powi(8) * 0.25 + sun_cos.powi(48) * 0.70;
    let disc = if sun_cos > 0.9985 { 3.2 } else { 0.0 };
    col[0] += (mie + disc) * 1.00;
    col[1] += (mie + disc) * 0.93;
    col[2] += (mie + disc) * 0.78;

    // Soft sunlit volumetric cumulus cloud layer below floating world slices
    if has_clouds && rd[1] < -0.02 {
        let t = (cloud_alt - cam_pos[1]) / rd[1];
        let cloud_scale = (cloud_alt.abs() * 0.16).max(24.0);
        let max_cloud_t = (cloud_scale * 130.0).max(22_000.0);
        if t > 5.0 && t < max_cloud_t {
            let wx = (cam_pos[0] + rd[0] * t) / cloud_scale;
            let wz = (cam_pos[2] + rd[2] * t) / cloud_scale;
            let c1 = (wx * 0.35).sin() * (wz * 0.41).cos();
            let c2 = ((wx * 0.85 + wz * 0.62).sin()) * 0.5;
            let c3 = ((wx * 1.70 - wz * 1.35).cos()) * 0.25;
            let dens = ((c1 + c2 + c3) * 0.45 + 0.42).clamp(0.0, 1.0);
            let fade = (-(t / max_cloud_t) * 2.2).exp();
            let cloud_alpha = ((dens - 0.36).max(0.0) * 1.55).min(0.85) * fade;
            let lit = [
                lerp(horizon[0] * 0.82, 1.04, dens),
                lerp(horizon[1] * 0.86, 1.01, dens),
                lerp(horizon[2] * 0.92, 0.98, dens),
            ];
            col[0] = lerp(col[0], lit[0], cloud_alpha);
            col[1] = lerp(col[1], lit[1], cloud_alpha);
            col[2] = lerp(col[2], lit[2], cloud_alpha);
        }
    }
    col
}

#[inline]
fn resolve_material_id(inst_mat: u16, mesh_mat: u16) -> u16 {
    if inst_mat < 24 {
        inst_mat
    } else if mesh_mat < 24 {
        mesh_mat
    } else {
        0
    }
}

#[inline]
fn aces_to_srgb_u8(x: f32) -> u8 {
    let x = x.max(0.0);
    let mapped = ((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)).clamp(0.0, 1.0);
    let srgb = if mapped <= 0.0031308 {
        12.92 * mapped
    } else {
        1.055 * mapped.powf(1.0 / 2.4) - 0.055
    };
    (srgb.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

#[inline]
fn extract_frustum_planes_metal(vp: &[f32; 16]) -> [[f32; 4]; 6] {
    let r0 = [vp[0], vp[4], vp[8], vp[12]];
    let r1 = [vp[1], vp[5], vp[9], vp[13]];
    let r2 = [vp[2], vp[6], vp[10], vp[14]];
    let r3 = [vp[3], vp[7], vp[11], vp[15]];
    let mut planes = [
        [r3[0] + r0[0], r3[1] + r0[1], r3[2] + r0[2], r3[3] + r0[3]],
        [r3[0] - r0[0], r3[1] - r0[1], r3[2] - r0[2], r3[3] - r0[3]],
        [r3[0] + r1[0], r3[1] + r1[1], r3[2] + r1[2], r3[3] + r1[3]],
        [r3[0] - r1[0], r3[1] - r1[1], r3[2] - r1[2], r3[3] - r1[3]],
        r2,
        [r3[0] - r2[0], r3[1] - r2[1], r3[2] - r2[2], r3[3] - r2[3]],
    ];
    for p in &mut planes {
        let len = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
        if len > 1e-6 {
            let inv = 1.0 / len;
            p[0] *= inv;
            p[1] *= inv;
            p[2] *= inv;
            p[3] *= inv;
        }
    }
    planes
}

#[inline]
fn transform_point(m: &[f32; 16], p: [f32; 3]) -> [f32; 3] {
    [
        m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12],
        m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13],
        m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14],
    ]
}

#[inline]
fn transform_clip(vp: &[f32; 16], p: [f32; 3]) -> [f32; 4] {
    [
        vp[0] * p[0] + vp[4] * p[1] + vp[8] * p[2] + vp[12],
        vp[1] * p[0] + vp[5] * p[1] + vp[9] * p[2] + vp[13],
        vp[2] * p[0] + vp[6] * p[1] + vp[10] * p[2] + vp[14],
        vp[3] * p[0] + vp[7] * p[1] + vp[11] * p[2] + vp[15],
    ]
}

#[inline]
fn max_axis_scale(m: &[f32; 16]) -> f32 {
    let sx = (m[0] * m[0] + m[1] * m[1] + m[2] * m[2]).sqrt();
    let sy = (m[4] * m[4] + m[5] * m[5] + m[6] * m[6]).sqrt();
    let sz = (m[8] * m[8] + m[9] * m[9] + m[10] * m[10]).sqrt();
    sx.max(sy).max(sz)
}

#[inline]
fn cofactor_3x3_col_major(m: &[f32; 16]) -> [f32; 9] {
    let c0 = [m[0], m[1], m[2]];
    let c1 = [m[4], m[5], m[6]];
    let c2 = [m[8], m[9], m[10]];
    let r0 = cross3(c1, c2);
    let r1 = cross3(c2, c0);
    let r2 = cross3(c0, c1);
    [r0[0], r0[1], r0[2], r1[0], r1[1], r1[2], r2[0], r2[1], r2[2]]
}

#[inline]
fn upper_3x3_det(m: &[f32; 16]) -> f32 {
    let c0 = [m[0], m[1], m[2]];
    let c1 = [m[4], m[5], m[6]];
    let c2 = [m[8], m[9], m[10]];
    dot3(c0, cross3(c1, c2))
}

#[inline]
fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn normalize3(v: [f32; 3]) -> [f32; 3] {
    normalize3_or(v, [0.0, 1.0, 0.0])
}

#[inline]
fn normalize3_or(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let len_sq = dot3(v, v);
    if len_sq > 1e-10 {
        let inv = len_sq.sqrt().recip();
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        fallback
    }
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn sanitize_sun_dir(dir: [f32; 3]) -> [f32; 3] {
    if dir.iter().all(|v| v.is_finite()) && dot3(dir, dir) > 1e-4 {
        normalize3(dir)
    } else {
        normalize3([0.48, 0.76, 0.44])
    }
}

#[inline]
fn sanitize_rgb(rgb: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let sum = rgb[0] + rgb[1] + rgb[2];
    if rgb.iter().all(|v| v.is_finite() && *v >= 0.0) && sum > 1e-4 {
        rgb
    } else {
        fallback
    }
}
