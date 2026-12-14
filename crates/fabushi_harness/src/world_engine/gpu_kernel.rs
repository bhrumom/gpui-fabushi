//! Native local real-time 3DGS tile rasterizer, asynchronous 120Hz Spacewarp reprojector,
//! and interactive 6DoF [`NativeWorldSession`] handle for GPUI `native_world_stage.rs`.

use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::distiller::{DistillError, ScenePerfProfile, distill_fapp_bytes, distill_fapp_dir};
use super::format::{
    FbWorldArchive, GaussianSplatChunk, MeshletChunk, SceneSnapshotMeta, WorldHeader,
};
pub use super::math_kernel::{
    CameraPose, DrsPidController, EARLY_TRANSMITTANCE_CUTOFF, FrustumPlanes, MeshletCullResult,
    SPLAT_TILE_SIZE, SpatialRadianceCache, cull_meshlets,
};
use super::math_kernel::{
    ProjectedSplat, dot3, fill_atmospheric_backdrop, mat4_invert, mat4_mul, mat4_mul_vec4,
    normalize3, rasterize_splat_tiles, sample_camera_tour, sub3, transform_point_view,
};
use super::mmap_store::WorldEngineStore;

/// Rendered native world frame ready for zero-swap `gpui::RenderImage` upload.
#[derive(Debug, Clone)]
pub struct RenderedWorldFrame {
    pub frame_id: u64,
    pub width: u32,
    pub height: u32,
    /// Tightly packed `width * height * 4` pixels in native `BGRA8` order.
    pub bgra: Vec<u8>,
    /// Linear eye-space depth per pixel (`f32::INFINITY` for sky/background).
    pub depth: Vec<f32>,
    /// 2D screen-space pixel motion vectors `(dx, dy)` per pixel.
    pub motion_vectors: Vec<[f32; 2]>,
    pub render_us: u64,
    pub is_spacewarped: bool,
    pub visible_splats: usize,
    pub visible_meshlets: usize,
    pub culled_meshlets: usize,
    pub drs_scale: f32,
    pub estimated_fps: f32,
    pub camera_near: f32,
    pub camera_far: f32,
}

/// Live compact telemetry snapshot exposed by [`NativeWorldSession::stats`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeWorldStats {
    pub frame_id: u64,
    pub width: u32,
    pub height: u32,
    pub last_render_us: u64,
    pub last_was_spacewarped: bool,
    pub estimated_fps: f32,
    pub drs_scale: f32,
    pub visible_splats: usize,
    pub total_splats: usize,
    pub visible_meshlets: usize,
    pub total_meshlets: usize,
    pub auto_tour: bool,
    pub tour_time_secs: f32,
}

/// Asynchronous 120Hz Depth-Warp / Spacewarp reprojector.
///
/// Reprojects `prev_frame` captured at `prev_view_proj` onto `new_view_proj` in sub-millisecond
/// time using forward depth-tested reprojection for foreground pixels + backward sky/disocclusion
/// hole-filling guided by `prev_frame.motion_vectors`. Returns elapsed microseconds.
pub fn spacewarp_reproject(
    prev_frame: &RenderedWorldFrame,
    prev_view_proj: &[f32; 16],
    new_view_proj: &[f32; 16],
    out_bgra: &mut Vec<u8>,
) -> u64 {
    let started = Instant::now();
    let w = prev_frame.width as usize;
    let h = prev_frame.height as usize;
    let total_px = w.saturating_mul(h);
    out_bgra.resize(total_px * 4, 0);
    if total_px == 0 || prev_frame.bgra.len() < total_px * 4 {
        return started.elapsed().as_micros() as u64;
    }

    let same_pose = prev_view_proj
        .iter()
        .zip(new_view_proj.iter())
        .all(|(a, b)| (a - b).abs() < 1e-6);
    if same_pose {
        out_bgra.copy_from_slice(&prev_frame.bgra[..total_px * 4]);
        return started.elapsed().as_micros() as u64;
    }

    let Some(inv_prev) = mat4_invert(prev_view_proj) else {
        out_bgra.copy_from_slice(&prev_frame.bgra[..total_px * 4]);
        return started.elapsed().as_micros() as u64;
    };
    let prev_to_new = mat4_mul(new_view_proj, &inv_prev);

    let near = prev_frame.camera_near.max(0.01);
    let far = prev_frame.camera_far.max(near + 1.0);
    let a_ndc = (far + near) / (far - near);
    let b_ndc = (2.0 * far * near) / (far - near);
    let inv_w = 1.0 / (w as f32);
    let inv_h = 1.0 / (h as f32);

    let mut z_buf = vec![f32::INFINITY; total_px];
    let mut filled = vec![false; total_px];

    // Pass 1: Backward sky/background warp for smooth seamless backdrop.
    if let Some(inv_new) = mat4_invert(new_view_proj) {
        let new_to_prev = mat4_mul(prev_view_proj, &inv_new);
        for y in 0..h {
            let ndc_y = 1.0 - (y as f32 + 0.5) * inv_h * 2.0;
            for x in 0..w {
                let ndc_x = (x as f32 + 0.5) * inv_w * 2.0 - 1.0;
                let p = mat4_mul_vec4(&new_to_prev, [ndc_x, ndc_y, 0.9995, 1.0]);
                let (sx, sy) = if p[3].abs() > 1e-5 {
                    let u = ((p[0] / p[3]) * 0.5 + 0.5).clamp(0.0, 0.9999);
                    let v = (0.5 - (p[1] / p[3]) * 0.5).clamp(0.0, 0.9999);
                    ((u * w as f32) as usize, (v * h as f32) as usize)
                } else {
                    (x, y)
                };
                let src = (sy * w + sx) * 4;
                let dst = (y * w + x) * 4;
                out_bgra[dst..dst + 4].copy_from_slice(&prev_frame.bgra[src..src + 4]);
            }
        }
    } else {
        out_bgra.copy_from_slice(&prev_frame.bgra[..total_px * 4]);
    }

    // Pass 2: Forward depth-tested reprojection for foreground pixels.
    for sy in 0..h {
        let ndc_y = 1.0 - (sy as f32 + 0.5) * inv_h * 2.0;
        let row_off = sy * w;
        for sx in 0..w {
            let idx = row_off + sx;
            let z_eye = prev_frame.depth[idx];
            if !z_eye.is_finite() || z_eye <= near || z_eye >= far {
                continue;
            }
            let ndc_x = (sx as f32 + 0.5) * inv_w * 2.0 - 1.0;
            let ndc_z = (a_ndc - b_ndc / z_eye).clamp(-1.0, 1.0);
            let clip = mat4_mul_vec4(&prev_to_new, [ndc_x, ndc_y, ndc_z, 1.0]);
            if clip[3] <= 1e-4 {
                continue;
            }
            let inv_cw = 1.0 / clip[3];
            let ix = (((clip[0] * inv_cw) * 0.5 + 0.5) * (w as f32)).round() as i32;
            let iy = ((0.5 - (clip[1] * inv_cw) * 0.5) * (h as f32)).round() as i32;
            if ix < 0 || iy < 0 || ix >= w as i32 || iy >= h as i32 {
                continue;
            }
            let dst_idx = (iy as usize) * w + (ix as usize);
            if clip[3] < z_buf[dst_idx] {
                z_buf[dst_idx] = clip[3];
                filled[dst_idx] = true;
                let s4 = idx * 4;
                let d4 = dst_idx * 4;
                out_bgra[d4..d4 + 4].copy_from_slice(&prev_frame.bgra[s4..s4 + 4]);
            }
        }
    }

    // Pass 3: Micro-disocclusion hole fill guided by motion vectors.
    for y in 0..h {
        let row = y * w;
        for x in 1..w.saturating_sub(1) {
            let idx = row + x;
            if !filled[idx] && filled[idx - 1] && filled[idx + 1] {
                let l = (idx - 1) * 4;
                let r = (idx + 1) * 4;
                let d = idx * 4;
                for c in 0..3 {
                    out_bgra[d + c] =
                        ((u16::from(out_bgra[l + c]) + u16::from(out_bgra[r + c])) / 2) as u8;
                }
                out_bgra[d + 3] = 255;
            } else if !filled[idx] {
                let mv = prev_frame.motion_vectors[idx];
                if mv[0].abs() + mv[1].abs() > 0.25 {
                    let sx = (x as f32 - mv[0] * 0.5).clamp(0.0, (w - 1) as f32) as usize;
                    let sy = (y as f32 - mv[1] * 0.5).clamp(0.0, (h - 1) as f32) as usize;
                    let s4 = (sy * w + sx) * 4;
                    let d4 = idx * 4;
                    out_bgra[d4..d4 + 4].copy_from_slice(&prev_frame.bgra[s4..s4 + 4]);
                }
            }
        }
    }

    started.elapsed().as_micros() as u64
}

/// Interactive 6DoF local world engine session driven directly by GPUI `native_world_stage.rs`.
pub struct NativeWorldSession {
    archive: FbWorldArchive,
    meshlets: Vec<MeshletChunk>,
    splats: Vec<GaussianSplatChunk>,
    radiance_cache: SpatialRadianceCache,
    drs: DrsPidController,
    camera: CameraPose,
    initial_camera: CameraPose,
    prev_frame: Option<RenderedWorldFrame>,
    prev_view_proj: [f32; 16],
    tour_time_secs: f32,
    auto_tour: bool,
    frame_counter: u64,
    spacewarp_streak: u32,
    dirty_core_render: bool,
    last_stats: NativeWorldStats,
}

impl NativeWorldSession {
    /// Creates an interactive native world session from a verified `.fbworld` archive.
    pub fn new(archive: FbWorldArchive) -> Self {
        let header = archive.header();
        let meshlets = archive.decode_meshlets();
        let splats = archive.decode_splats();
        let cells = archive.decode_radiance_cells();

        let span = (header.bounds_max[0] - header.bounds_min[0])
            .max(header.bounds_max[1] - header.bounds_min[1])
            .max(header.bounds_max[2] - header.bounds_min[2])
            .max(2.0);
        let radiance_cache =
            SpatialRadianceCache::from_cells(&cells, (span / 4.0).max(0.5), header.ambient_rgb);
        let drs = DrsPidController::new(header.target_fps.max(60), 0.55, 1.0);

        let initial_camera = header
            .camera_tour
            .first()
            .copied()
            .map(CameraPose::from_keyframe)
            .unwrap_or(CameraPose {
                position: [0.0, 3.5, 9.0],
                target: [0.0, 0.0, 0.0],
                up: [0.0, 1.0, 0.0],
                fov_deg: 48.0,
                near: 0.1,
                far: 240.0,
            });
        let init_vp = initial_camera.view_proj_matrix(16.0 / 9.0);
        let total_splats = splats.len();
        let total_meshlets = meshlets.len();

        Self {
            archive,
            meshlets,
            splats,
            radiance_cache,
            drs,
            camera: initial_camera,
            initial_camera,
            prev_frame: None,
            prev_view_proj: init_vp,
            tour_time_secs: 0.0,
            auto_tour: true,
            frame_counter: 0,
            spacewarp_streak: 0,
            dirty_core_render: true,
            last_stats: NativeWorldStats {
                total_splats,
                total_meshlets,
                drs_scale: 1.0,
                auto_tour: true,
                ..NativeWorldStats::default()
            },
        }
    }

    /// Instant `<1ms` cached open (or AOT distillation on miss) from `.fapp` ZIP bytes.
    pub fn from_fapp_bytes(
        fapp_zip_bytes: &[u8],
        store: Option<&WorldEngineStore>,
    ) -> Result<(Self, ScenePerfProfile), DistillError> {
        let key = hex::encode(
            ring::digest::digest(&ring::digest::SHA256, fapp_zip_bytes).as_ref(),
        );
        if let Some(st) = store {
            if let (Ok(Some(archive)), Ok(Some(profile))) =
                (st.get_world(&key), st.get_perf_profile(&key))
            {
                return Ok((Self::new(archive), profile));
            }
        }
        let distilled = distill_fapp_bytes(fapp_zip_bytes)?;
        if let Some(st) = store {
            let _ = st.put_world(&key, &distilled.archive);
            let _ = st.put_perf_profile(&key, &distilled.profile);
        }
        Ok((Self::new(distilled.archive), distilled.profile))
    }

    /// Instant cached open (or AOT distillation on miss) from an installed `.fapp` directory.
    pub fn from_fapp_dir(
        app_dir: &Path,
        store: Option<&WorldEngineStore>,
    ) -> Result<(Self, ScenePerfProfile), DistillError> {
        let distilled = distill_fapp_dir(app_dir)?;
        let key = distilled.profile.source_sha256.clone();
        if let Some(st) = store {
            if let Ok(Some(cached)) = st.get_world(&key) {
                let profile = st
                    .get_perf_profile(&key)
                    .ok()
                    .flatten()
                    .unwrap_or(distilled.profile);
                return Ok((Self::new(cached), profile));
            }
            let _ = st.put_world(&key, &distilled.archive);
            let _ = st.put_perf_profile(&key, &distilled.profile);
        }
        Ok((Self::new(distilled.archive), distilled.profile))
    }

    #[inline]
    pub fn archive(&self) -> &FbWorldArchive {
        &self.archive
    }

    #[inline]
    pub fn header(&self) -> &WorldHeader {
        self.archive.header()
    }

    #[inline]
    pub fn camera(&self) -> CameraPose {
        self.camera
    }

    pub fn set_camera(&mut self, pose: CameraPose) {
        self.camera = pose;
        self.auto_tour = false;
    }

    pub fn set_auto_tour(&mut self, enabled: bool) {
        self.auto_tour = enabled;
        self.last_stats.auto_tour = enabled;
    }

    #[inline]
    pub fn is_auto_tour(&self) -> bool {
        self.auto_tour
    }

    pub fn orbit_drag(&mut self, delta_x_px: f32, delta_y_px: f32) {
        self.auto_tour = false;
        self.camera.orbit(-delta_x_px * 0.0065, delta_y_px * 0.0055);
        self.last_stats.auto_tour = false;
    }

    pub fn pan_drag(&mut self, delta_x_px: f32, delta_y_px: f32) {
        self.auto_tour = false;
        self.camera.pan(-delta_x_px * 0.015, delta_y_px * 0.015);
        self.last_stats.auto_tour = false;
    }

    pub fn zoom_wheel(&mut self, delta_lines: f32) {
        self.auto_tour = false;
        let factor = (1.0 - delta_lines * 0.08).clamp(0.65, 1.45);
        self.camera.zoom(factor);
        self.last_stats.auto_tour = false;
    }

    pub fn reset_camera(&mut self) {
        self.camera = self.initial_camera;
        self.tour_time_secs = 0.0;
        self.dirty_core_render = true;
    }

    /// Advances the smooth camera tour spline when `auto_tour` is enabled.
    pub fn advance_tour(&mut self, dt_secs: f32) {
        if !self.auto_tour {
            return;
        }
        let keys = &self.archive.header().camera_tour;
        if keys.is_empty() {
            self.camera.orbit(dt_secs * 0.25, 0.0);
            return;
        }
        let last_t = keys.last().map(|k| k.time_secs).unwrap_or(36.0).max(4.0);
        let duration = last_t + (last_t / keys.len().max(1) as f32);
        self.tour_time_secs = (self.tour_time_secs + dt_secs.max(0.0)) % duration;
        self.camera = sample_camera_tour(keys, self.tour_time_secs, duration);
    }

    /// Renders a full core frame (Meshlet frustum/cone cull + 16x16 tiled 3DGS + depth + motion).
    pub fn render_core_frame(&mut self, width: u32, height: u32) -> &RenderedWorldFrame {
        let started = Instant::now();
        let w = width.clamp(16, 2048);
        let h = height.clamp(16, 2048);
        let w_us = w as usize;
        let h_us = h as usize;
        let total_px = w_us * h_us;

        let aspect = (w as f32) / (h as f32);
        let view = self.camera.view_matrix();
        let proj = self.camera.proj_matrix(aspect);
        let vp = mat4_mul(&proj, &view);
        let frustum = FrustumPlanes::from_view_proj(&vp);
        let cull = cull_meshlets(&self.meshlets, &frustum, self.camera.position);

        let header = self.archive.header();
        let mut bgra = vec![0u8; total_px * 4];
        let mut depth = vec![f32::INFINITY; total_px];
        let mut motion_vectors = vec![[0.0f32; 2]; total_px];

        fill_atmospheric_backdrop(&mut bgra, w_us, h_us, header);

        let tiles_x = w_us.div_ceil(SPLAT_TILE_SIZE);
        let tiles_y = h_us.div_ceil(SPLAT_TILE_SIZE);
        let mut projected = Vec::with_capacity(self.splats.len());
        let focal_y = proj[5] * 0.5 * (h as f32);
        let focal_x = proj[0] * 0.5 * (w as f32);
        let sun = normalize3(header.sun_direction);

        for s in &self.splats {
            let p_cam = transform_point_view(&view, s.position);
            let z_eye = -p_cam[2];
            if z_eye <= self.camera.near || z_eye >= self.camera.far {
                continue;
            }
            let clip = mat4_mul_vec4(&vp, [s.position[0], s.position[1], s.position[2], 1.0]);
            if clip[3] <= 1e-4 {
                continue;
            }
            let inv_w = 1.0 / clip[3];
            let ndc_x = clip[0] * inv_w;
            let ndc_y = clip[1] * inv_w;
            if ndc_x.abs() > 1.35 || ndc_y.abs() > 1.35 {
                continue;
            }
            let sx = (ndc_x * 0.5 + 0.5) * (w as f32);
            let sy = (0.5 - ndc_y * 0.5) * (h as f32);

            let scale = s.decode_scale();
            let rad_x = ((scale[0].max(scale[2]) * focal_x) / z_eye).clamp(1.2, 48.0);
            let rad_y = ((scale[1] * focal_y) / z_eye).clamp(1.2, 48.0);
            let sigma_x2 = (rad_x * 0.42).powi(2).max(0.45);
            let sigma_y2 = (rad_y * 0.42).powi(2).max(0.45);
            let bound = rad_x.max(rad_y).min(48.0);

            let min_x = (sx - bound).floor().max(0.0) as usize;
            let max_x = ((sx + bound).ceil() as usize).min(w_us.saturating_sub(1));
            let min_y = (sy - bound).floor().max(0.0) as usize;
            let max_y = ((sy + bound).ceil() as usize).min(h_us.saturating_sub(1));
            if min_x > max_x || min_y > max_y {
                continue;
            }

            let view_dir = normalize3(sub3(self.camera.position, s.position));
            let base = s.decode_sh0_rgb();
            let indirect = self.radiance_cache.query(s.position);
            let sun_term = (dot3(view_dir, sun) * 0.25 + 0.85).clamp(0.6, 1.25);
            let sh1 = 0.22;
            let rgb = [
                (base[0] * sun_term
                    + (f32::from(s.sh1_dir[0]) / 127.0) * view_dir[0] * sh1
                    + (f32::from(s.sh1_dir[3]) / 127.0) * view_dir[1] * sh1
                    + indirect[0] * 0.22)
                    .clamp(0.0, 1.0),
                (base[1] * sun_term
                    + (f32::from(s.sh1_dir[1]) / 127.0) * view_dir[0] * sh1
                    + (f32::from(s.sh1_dir[4]) / 127.0) * view_dir[1] * sh1
                    + indirect[1] * 0.22)
                    .clamp(0.0, 1.0),
                (base[2] * sun_term
                    + (f32::from(s.sh1_dir[2]) / 127.0) * view_dir[0] * sh1
                    + (f32::from(s.sh1_dir[5]) / 127.0) * view_dir[1] * sh1
                    + indirect[2] * 0.22)
                    .clamp(0.0, 1.0),
            ];

            let prev_clip = mat4_mul_vec4(
                &self.prev_view_proj,
                [s.position[0], s.position[1], s.position[2], 1.0],
            );
            let motion = if prev_clip[3] > 1e-4 {
                let psx = ((prev_clip[0] / prev_clip[3]) * 0.5 + 0.5) * (w as f32);
                let psy = (0.5 - (prev_clip[1] / prev_clip[3]) * 0.5) * (h as f32);
                [(sx - psx).clamp(-64.0, 64.0), (sy - psy).clamp(-64.0, 64.0)]
            } else {
                [0.0, 0.0]
            };

            projected.push(ProjectedSplat {
                sx,
                sy,
                depth: z_eye,
                opacity: s.decode_opacity(),
                conic: [1.0 / sigma_x2, 0.0, 1.0 / sigma_y2],
                rgb,
                motion,
                tile_min_x: min_x / SPLAT_TILE_SIZE,
                tile_max_x: max_x / SPLAT_TILE_SIZE,
                tile_min_y: min_y / SPLAT_TILE_SIZE,
                tile_max_y: max_y / SPLAT_TILE_SIZE,
            });
        }

        projected.sort_by(|a, b| a.depth.total_cmp(&b.depth));

        let mut tile_bins: Vec<Vec<u32>> = vec![Vec::new(); tiles_x * tiles_y];
        for (idx, sp) in projected.iter().enumerate() {
            let idx_u32 = idx as u32;
            for ty in sp.tile_min_y..=sp.tile_max_y {
                let row = ty * tiles_x;
                for tx in sp.tile_min_x..=sp.tile_max_x {
                    tile_bins[row + tx].push(idx_u32);
                }
            }
        }

        rasterize_splat_tiles(
            &projected,
            &tile_bins,
            tiles_x,
            tiles_y,
            w_us,
            h_us,
            &mut bgra,
            &mut depth,
            &mut motion_vectors,
        );

        let render_us = started.elapsed().as_micros().max(1) as u64;
        let frame_ms = (render_us as f32) / 1000.0;
        let drs_scale = self.drs.update(frame_ms);
        let est_fps = (1000.0 / frame_ms.max(0.5)).min(240.0);

        self.frame_counter = self.frame_counter.saturating_add(1);
        self.prev_view_proj = vp;
        self.spacewarp_streak = 0;
        self.dirty_core_render = false;

        let frame = RenderedWorldFrame {
            frame_id: self.frame_counter,
            width: w,
            height: h,
            bgra,
            depth,
            motion_vectors,
            render_us,
            is_spacewarped: false,
            visible_splats: projected.len(),
            visible_meshlets: cull.visible_indices.len(),
            culled_meshlets: cull.frustum_culled + cull.cone_culled,
            drs_scale,
            estimated_fps: est_fps,
            camera_near: self.camera.near,
            camera_far: self.camera.far,
        };

        self.last_stats = NativeWorldStats {
            frame_id: frame.frame_id,
            width: w,
            height: h,
            last_render_us: render_us,
            last_was_spacewarped: false,
            estimated_fps: est_fps,
            drs_scale,
            visible_splats: frame.visible_splats,
            total_splats: self.splats.len(),
            visible_meshlets: frame.visible_meshlets,
            total_meshlets: self.meshlets.len(),
            auto_tour: self.auto_tour,
            tour_time_secs: self.tour_time_secs,
        };

        self.prev_frame = Some(frame);
        self.prev_frame.as_ref().expect("just stored core frame")
    }

    /// Synthesizes a 120Hz intermediate frame via sub-millisecond Depth-Warp Spacewarp.
    pub fn render_spacewarp_frame(&mut self, width: u32, height: u32) -> RenderedWorldFrame {
        let w = width.clamp(16, 2048);
        let h = height.clamp(16, 2048);
        let can_warp = self
            .prev_frame
            .as_ref()
            .is_some_and(|prev| prev.width == w && prev.height == h);
        if !can_warp {
            return self.render_core_frame(w, h).clone();
        }

        let new_vp = self.camera.view_proj_matrix((w as f32) / (h as f32));
        let prev = self.prev_frame.as_ref().expect("checked above");
        let mut warped_bgra = Vec::with_capacity((w as usize) * (h as usize) * 4);
        let warp_us =
            spacewarp_reproject(prev, &self.prev_view_proj, &new_vp, &mut warped_bgra).max(1);
        let est_fps = (1_000_000.0 / (warp_us as f32)).min(240.0);

        self.frame_counter = self.frame_counter.saturating_add(1);
        self.spacewarp_streak = self.spacewarp_streak.saturating_add(1);

        let frame = RenderedWorldFrame {
            frame_id: self.frame_counter,
            width: w,
            height: h,
            bgra: warped_bgra,
            depth: prev.depth.clone(),
            motion_vectors: prev.motion_vectors.clone(),
            render_us: warp_us,
            is_spacewarped: true,
            visible_splats: prev.visible_splats,
            visible_meshlets: prev.visible_meshlets,
            culled_meshlets: prev.culled_meshlets,
            drs_scale: self.drs.current_scale(),
            estimated_fps: est_fps,
            camera_near: self.camera.near,
            camera_far: self.camera.far,
        };

        self.last_stats.frame_id = frame.frame_id;
        self.last_stats.last_render_us = warp_us;
        self.last_stats.last_was_spacewarped = true;
        self.last_stats.estimated_fps = est_fps;
        self.last_stats.tour_time_secs = self.tour_time_secs;
        frame
    }

    /// Adaptive 120Hz frame driver: interleaves core 3DGS renders with `<1ms` Spacewarp frames.
    pub fn render_next_frame(
        &mut self,
        width: u32,
        height: u32,
        dt_secs: f32,
        prefer_spacewarp: bool,
    ) -> RenderedWorldFrame {
        self.advance_tour(dt_secs);
        let w = width.clamp(16, 2048);
        let h = height.clamp(16, 2048);
        let has_matching_prev = self
            .prev_frame
            .as_ref()
            .is_some_and(|p| p.width == w && p.height == h);
        if prefer_spacewarp
            && has_matching_prev
            && !self.dirty_core_render
            && self.spacewarp_streak < 2
        {
            self.render_spacewarp_frame(w, h)
        } else {
            self.render_core_frame(w, h).clone()
        }
    }

    /// Captures deterministic copy-on-write state snapshot metadata (`<2ms` resume anchor).
    pub fn snapshot_meta(&self) -> SceneSnapshotMeta {
        let mut h = Sha256::new();
        h.update(self.archive.content_sha256_hex().as_bytes());
        for c in self.camera.position {
            h.update(c.to_le_bytes());
        }
        for c in self.camera.target {
            h.update(c.to_le_bytes());
        }
        h.update(self.tour_time_secs.to_le_bytes());
        let digest = hex::encode(h.finalize());
        SceneSnapshotMeta {
            snapshot_id: format!("cow-{}", &digest[..12]),
            created_at_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
            camera_position: self.camera.position,
            camera_target: self.camera.target,
            camera_fov_deg: self.camera.fov_deg,
            tour_time_secs: self.tour_time_secs,
            state_digest_sha256: digest,
            cow_parent_digest: Some(self.archive.content_sha256_hex()),
        }
    }

    /// Restores camera & tour timeline instantaneously from a [`SceneSnapshotMeta`].
    pub fn restore_snapshot(&mut self, meta: &SceneSnapshotMeta) {
        self.camera.position = meta.camera_position;
        self.camera.target = meta.camera_target;
        self.camera.fov_deg = meta.camera_fov_deg.clamp(20.0, 110.0);
        self.tour_time_secs = meta.tour_time_secs.max(0.0);
        self.dirty_core_render = true;
    }

    #[inline]
    pub fn stats(&self) -> NativeWorldStats {
        self.last_stats.clone()
    }
}
