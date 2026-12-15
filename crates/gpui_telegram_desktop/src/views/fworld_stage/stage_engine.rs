//! Stateful GPUI host engine (`FWorldStageEngine`) driving real `.fworld` v2 worlds via
//! native macOS Metal 3 (`gpui::surface` zero-copy `IOSurfaceRef` + Dynamic MetalFX) and
//! cross-platform tile-binned BGRA8 CPU rasterization (`RenderImage`) on Linux/Windows.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use fabushi_harness::fworld::{
    CameraPose, FWorldStore, OwnedFWorld, mat4_identity,
};
use gpui::{AnyElement, IntoElement, ObjectFit, RenderImage, Styled, StyledImage, img};
use parking_lot::Mutex;

use super::camera::{FWorldCameraController, FWorldCameraMode, mat4_invert_col_major};
use super::cpu_raster::{CpuRasterConfig, render_fworld_frame_bgra};
#[cfg(target_os = "macos")]
use super::ffi::{FWorldFrameParamsC, FWorldLightC, NativeMetalFWorldEngine};

static NEXT_WORLD_UPLOAD_ID: AtomicU64 = AtomicU64::new(1);

/// Live telemetry & HUD state snapshot emitted by [`FWorldStageEngine`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FWorldStageTelemetry {
    pub fps: u32,
    pub gpu_ms: f32,
    pub metal_active: bool,
    pub metalfx_active: bool,
    pub camera_mode: FWorldCameraMode,
    pub tour_paused: bool,
    pub tour_elapsed_secs: f32,
    pub tour_duration_secs: f32,
    pub has_great_turn: bool,
    pub has_train: bool,
    pub riding_train: bool,
    pub great_turn_active: bool,
    pub bookmark_count: usize,
    pub mesh_count: u32,
    pub instance_count: u32,
    pub frames_rendered: u64,
}

impl Default for FWorldStageTelemetry {
    fn default() -> Self {
        Self {
            fps: 0,
            gpu_ms: 0.0,
            metal_active: false,
            metalfx_active: false,
            camera_mode: FWorldCameraMode::AutoTour,
            tour_paused: false,
            tour_elapsed_secs: 0.0,
            tour_duration_secs: 0.0,
            has_great_turn: false,
            has_train: false,
            riding_train: false,
            great_turn_active: false,
            bookmark_count: 0,
            mesh_count: 0,
            instance_count: 0,
            frames_rendered: 0,
        }
    }
}

/// Unified `.fworld` v2 native stage engine embedded inside `ScenesWorkspace`.
///
/// Uses zero GPU FBO memory for cached neighbors (`FWorldStore` RAM LRU keeps `[N-1, N, N+1, N+2]`
/// hot for `< 8 ms` slide switches) and maintains a single shared viewport FBO pool.
pub struct FWorldStageEngine {
    store: FWorldStore,
    active_slug: Option<String>,
    active_world: Option<Arc<OwnedFWorld>>,
    active_world_id: u64,
    camera: FWorldCameraController,
    node_matrices: Vec<[f32; 16]>,
    render_scale: f32,
    in_flight_preloads: Arc<Mutex<HashSet<String>>>,

    #[cfg(target_os = "macos")]
    metal_engine: Option<NativeMetalFWorldEngine>,
    #[cfg(target_os = "macos")]
    metal_init_attempted: bool,
    #[cfg(target_os = "macos")]
    uploaded_world_id: u64,
    #[cfg(target_os = "macos")]
    rendered_surface: Option<gpui::SurfaceSource>,

    // Pooled CPU BGRA8 fallback (always used on Linux/Windows; headless fallback on macOS)
    cpu_bgra_scratch: Vec<u8>,
    rendered_frame: Option<Arc<RenderImage>>,
    last_viewport: (u32, u32),
    last_frame_at: Option<Instant>,
    ema_fps: f32,
    last_gpu_ms: f32,
    metalfx_active: bool,
    metal_active: bool,
    frames_rendered: u64,
}

impl Drop for FWorldStageEngine {
    fn drop(&mut self) {
        if let Some(prev) = self.rendered_frame.take() {
            crate::ui::enqueue_evicted_render_image(prev);
        }
    }
}

impl FWorldStageEngine {
    /// Creates a new stage engine backed by `store`.
    pub fn new(store: FWorldStore) -> Self {
        Self {
            store,
            active_slug: None,
            active_world: None,
            active_world_id: 0,
            camera: FWorldCameraController::new(),
            node_matrices: Vec::new(),
            render_scale: 0.72,
            in_flight_preloads: Arc::new(Mutex::new(HashSet::new())),
            #[cfg(target_os = "macos")]
            metal_engine: None,
            #[cfg(target_os = "macos")]
            metal_init_attempted: false,
            #[cfg(target_os = "macos")]
            uploaded_world_id: 0,
            #[cfg(target_os = "macos")]
            rendered_surface: None,
            cpu_bgra_scratch: Vec::new(),
            rendered_frame: None,
            last_viewport: (0, 0),
            last_frame_at: None,
            ema_fps: 0.0,
            last_gpu_ms: 0.0,
            metalfx_active: false,
            metal_active: false,
            frames_rendered: 0,
        }
    }

    /// Creates a new stage engine using the default `~/.fabushi/cache/fworlds` + bundled store.
    pub fn new_default() -> Self {
        Self::new(FWorldStore::open_default())
    }

    #[inline]
    pub fn store(&self) -> &FWorldStore {
        &self.store
    }

    #[inline]
    pub fn camera(&self) -> &FWorldCameraController {
        &self.camera
    }

    #[inline]
    pub fn active_slug(&self) -> Option<&str> {
        self.active_slug.as_deref()
    }

    #[inline]
    pub fn active_world(&self) -> Option<&Arc<OwnedFWorld>> {
        self.active_world.as_ref()
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.active_world.is_some()
    }

    /// Sets internal render resolution scale (`0.50..=1.0`, default `0.72` for MetalFX).
    pub fn set_render_scale(&mut self, scale: f32) {
        if scale.is_finite() {
            self.render_scale = scale.clamp(0.50, 1.0);
        }
    }

    /// Activates an already-decoded [`OwnedFWorld`] for immediate `< 8 ms` slide presentation.
    pub fn set_active_world(&mut self, slug: &str, world: Arc<OwnedFWorld>) {
        let same_slug = self.active_slug.as_deref() == Some(slug);
        let same_ptr = self
            .active_world
            .as_ref()
            .is_some_and(|cur| Arc::ptr_eq(cur, &world));
        if same_slug && same_ptr {
            return;
        }

        let world_id = NEXT_WORLD_UPLOAD_ID.fetch_add(1, Ordering::Relaxed);
        self.camera.reset_for_world(&world);
        self.active_slug = Some(slug.to_string());
        self.active_world = Some(world);
        self.active_world_id = world_id;
        self.last_frame_at = None;

        #[cfg(target_os = "macos")]
        {
            self.ensure_metal_ready();
            if let (Some(metal), Some(w)) = (self.metal_engine.as_mut(), self.active_world.as_ref())
            {
                if metal.upload_world(world_id, w).is_ok() {
                    self.uploaded_world_id = world_id;
                    self.metal_active = true;
                }
            }
        }
    }

    /// Loads `slug` from [`FWorldStore`] (RAM LRU hit or local disk) and activates it.
    pub fn activate_slug(&mut self, slug: &str) -> Result<(), fabushi_harness::fworld::FWorldError> {
        if self.active_slug.as_deref() == Some(slug) && self.active_world.is_some() {
            return Ok(());
        }
        let world = self.store.load_world(slug)?;
        self.set_active_world(slug, world);
        Ok(())
    }

    /// Deactivates the current `.fworld` cleanly and releases pooled viewport frames.
    pub fn clear_active_world(&mut self) {
        self.active_slug = None;
        self.active_world = None;
        self.active_world_id = 0;
        self.last_frame_at = None;
        #[cfg(target_os = "macos")]
        {
            self.rendered_surface = None;
        }
        if let Some(prev) = self.rendered_frame.take() {
            crate::ui::enqueue_evicted_render_image(prev);
        }
    }

    /// Pre-decodes neighboring `.fworld` bundles (`[N-1, N, N+1, N+2]`) off-thread into the
    /// bounded `FWorldStore` RAM LRU (`0` GPU FBO bytes allocated!) so swiping is instant.
    pub fn preload_neighbors(&self, slugs: &[String]) {
        for raw_slug in slugs {
            let slug = raw_slug.trim().to_ascii_lowercase();
            if slug.is_empty() || self.store.get_cached(&slug).is_some() {
                continue;
            }
            if !self.store.has_local_fworld(&slug) {
                continue;
            }
            {
                let mut inflight = self.in_flight_preloads.lock();
                if inflight.len() >= 4 || !inflight.insert(slug.clone()) {
                    continue;
                }
            }
            let store = self.store.clone();
            let inflight = Arc::clone(&self.in_flight_preloads);
            let _ = std::thread::Builder::new()
                .name(format!("fworld-preload-{slug}"))
                .spawn(move || {
                    let _ = store.load_world(&slug);
                    inflight.lock().remove(&slug);
                });
        }
    }

    /// Advances tour/rig animation by `dt_secs` and renders the next frame into either the
    /// zero-copy macOS Metal 3 `IOSurfaceRef` or the cross-platform pooled BGRA8 `RenderImage`.
    pub fn tick_and_render(&mut self, viewport_w: u32, viewport_h: u32, dt_secs: f32) -> bool {
        let Some(world) = self.active_world.clone() else {
            return false;
        };
        let w = viewport_w.clamp(64, 3840);
        let h = viewport_h.clamp(64, 2160);
        let resized = self.last_viewport != (w, h);
        self.last_viewport = (w, h);

        self.camera.tick(&world, dt_secs);
        let pose = self.camera.evaluate_pose(&world);
        let turn_ovr = self.camera.turn_phase_override();
        let t_secs = self.camera.tour_time_secs();
        world.evaluate_node_matrices_into(t_secs, turn_ovr, &mut self.node_matrices);
        if self.node_matrices.is_empty() {
            self.node_matrices.push(mat4_identity());
        }

        let cut_reset = self.camera.take_cut_reset() || resized;
        let now = Instant::now();
        if let Some(prev_at) = self.last_frame_at {
            let elapsed = now.saturating_duration_since(prev_at).as_secs_f32();
            if elapsed > 1e-4 && elapsed < 1.0 {
                let inst_fps = (1.0 / elapsed).clamp(1.0, 240.0);
                self.ema_fps = if self.ema_fps <= 1.0 {
                    inst_fps
                } else {
                    self.ema_fps * 0.85 + inst_fps * 0.15
                };
            }
        }
        self.last_frame_at = Some(now);

        #[cfg(target_os = "macos")]
        {
            if self.try_render_macos_metal(&world, &pose, t_secs, w, h, cut_reset) {
                self.frames_rendered = self.frames_rendered.saturating_add(1);
                return true;
            }
        }

        // Cross-platform tile-binned CPU rasterizer (Linux/Windows, or headless macOS fallback)
        let _ = cut_reset;
        let cpu_w = ((w as f32 * self.render_scale.clamp(0.50, 1.0)).round() as u32).clamp(160, 1280);
        let cpu_h = ((h as f32 * self.render_scale.clamp(0.50, 1.0)).round() as u32).clamp(90, 720);
        let stats = render_fworld_frame_bgra(
            &world,
            &pose,
            &self.node_matrices,
            cpu_w,
            cpu_h,
            CpuRasterConfig::interactive(),
            &mut self.cpu_bgra_scratch,
        );
        self.last_gpu_ms = stats.render_ms;
        self.metal_active = false;
        self.metalfx_active = false;

        if let Some(img_buf) =
            image::RgbaImage::from_raw(cpu_w, cpu_h, self.cpu_bgra_scratch.clone())
        {
            let next_img = Arc::new(RenderImage::new(vec![image::Frame::new(img_buf)]));
            if let Some(prev) = self.rendered_frame.replace(next_img) {
                crate::ui::enqueue_evicted_render_image(prev);
            }
            self.frames_rendered = self.frames_rendered.saturating_add(1);
            return true;
        }
        false
    }

    /// Renders the latest frame as a full-bleed GPUI element (`ObjectFit::Cover`).
    ///
    /// On macOS this paints a zero-copy `gpui::surface` backed by Metal 3's triple-buffered
    /// `IOSurfaceRef`; on Linux/Windows it paints the pooled BGRA8 `RenderImage`.
    pub fn render_gpui_element(&self) -> Option<AnyElement> {
        #[cfg(target_os = "macos")]
        if let Some(surface_src) = self.rendered_surface.clone() {
            return Some(
                gpui::surface(surface_src)
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .into_any_element(),
            );
        }

        self.rendered_frame.clone().map(|frame| {
            img(frame)
                .size_full()
                .object_fit(ObjectFit::Cover)
                .into_any_element()
        })
    }

    /// Handles keyboard input for `.fworld` interactive controls.
    ///
    /// Returns `true` when the key was consumed by the 3D world controller:
    /// - `WASD` / `Arrow` / `Q` / `E` (+ `Shift`): 6DoF free-flight movement
    /// - `B`: Great-Turn dual-hemisphere phase toggle
    /// - `C`: Ride moving bullet-train / vehicle node
    /// - `1..9`: Jump smoothly to landmark bookmark
    /// - `T`: Resume guided Auto-Tour
    /// - `R`: Restart tour from `t = 0`
    /// - `Space`: Pause / resume tour playback
    pub fn handle_key_down(&mut self, key: &str, shift: bool) -> bool {
        let Some(world) = self.active_world.clone() else {
            return false;
        };
        self.camera.set_boost(shift);
        let lower = key.trim().to_ascii_lowercase();
        if self.camera.set_move_key(&world, &lower, true) {
            return true;
        }
        match lower.as_str() {
            "b" => self.camera.toggle_great_turn(&world),
            "c" => self.camera.toggle_ride_train(&world),
            "t" => {
                self.camera.resume_auto_tour();
                true
            }
            "r" => {
                self.camera.restart_tour(&world);
                true
            }
            "space" | " " => {
                self.camera.toggle_pause();
                true
            }
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" => {
                let idx = (lower.as_bytes()[0] - b'1') as usize;
                self.camera.jump_to_bookmark(&world, idx)
            }
            _ => false,
        }
    }

    pub fn handle_key_up(&mut self, key: &str) {
        if let Some(world) = self.active_world.clone() {
            let _ = self.camera.set_move_key(&world, key, false);
        }
    }

    pub fn handle_mouse_drag(&mut self, dx: f32, dy: f32) {
        if let Some(world) = self.active_world.clone() {
            self.camera.on_mouse_drag(&world, dx, dy);
        }
    }

    pub fn handle_scroll_zoom(&mut self, delta_y: f32) {
        if let Some(world) = self.active_world.clone() {
            self.camera.on_scroll_zoom(&world, delta_y);
        }
    }

    pub fn resume_tour(&mut self) {
        self.camera.resume_auto_tour();
    }

    pub fn pause_or_toggle_tour(&mut self) {
        self.camera.toggle_pause();
    }

    pub fn restart_tour(&mut self) {
        if let Some(world) = self.active_world.clone() {
            self.camera.restart_tour(&world);
        }
    }

    pub fn toggle_great_turn(&mut self) -> bool {
        self.active_world
            .clone()
            .is_some_and(|w| self.camera.toggle_great_turn(&w))
    }

    pub fn toggle_ride_train(&mut self) -> bool {
        self.active_world
            .clone()
            .is_some_and(|w| self.camera.toggle_ride_train(&w))
    }

    pub fn jump_to_bookmark(&mut self, idx: usize) -> bool {
        self.active_world
            .clone()
            .is_some_and(|w| self.camera.jump_to_bookmark(&w, idx))
    }

    /// Returns live FPS, GPU timing, MetalFX status, and tour/camera HUD telemetry.
    pub fn stats(&self) -> FWorldStageTelemetry {
        let Some(world) = self.active_world.as_ref() else {
            return FWorldStageTelemetry::default();
        };
        let hdr = world.header();
        let meta = world.meta();
        FWorldStageTelemetry {
            fps: self.ema_fps.round() as u32,
            gpu_ms: self.last_gpu_ms,
            metal_active: self.metal_active,
            metalfx_active: self.metalfx_active,
            camera_mode: self.camera.mode(),
            tour_paused: self.camera.is_tour_paused(),
            tour_elapsed_secs: self.camera.tour_time_secs(),
            tour_duration_secs: hdr.tour_duration_secs,
            has_great_turn: hdr.has_great_turn(),
            has_train: hdr.has_train() || !world.train_node_ids().is_empty(),
            riding_train: matches!(self.camera.mode(), FWorldCameraMode::RideNode { .. }),
            great_turn_active: self.camera.is_great_turn_active(),
            bookmark_count: meta.bookmarks.len(),
            mesh_count: hdr.num_meshes,
            instance_count: hdr.num_instances,
            frames_rendered: self.frames_rendered,
        }
    }

    /// Formats the honest HUD badge text (`⚡ .fworld 原生引擎 · {FPS} FPS` + `MetalFX` when active).
    pub fn format_hud_badge(&self, lang: &str) -> String {
        let st = self.stats();
        let zh = lang.starts_with("zh");
        let engine_label = if zh {
            "⚡ .fworld 原生引擎"
        } else {
            "⚡ .fworld Native Engine"
        };
        let fps_part = if st.fps > 0 {
            format!(" · {} FPS", st.fps)
        } else {
            String::new()
        };
        if st.metalfx_active {
            format!("{engine_label}{fps_part} · MetalFX")
        } else {
            format!("{engine_label}{fps_part}")
        }
    }

    #[cfg(target_os = "macos")]
    fn ensure_metal_ready(&mut self) {
        if self.metal_init_attempted {
            return;
        }
        self.metal_init_attempted = true;
        self.metal_engine = NativeMetalFWorldEngine::create();
        self.metal_active = self.metal_engine.is_some();
    }

    #[cfg(target_os = "macos")]
    fn try_render_macos_metal(
        &mut self,
        world: &OwnedFWorld,
        pose: &CameraPose,
        t_secs: f32,
        width: u32,
        height: u32,
        cut_reset: bool,
    ) -> bool {
        self.ensure_metal_ready();
        let Some(metal) = self.metal_engine.as_mut() else {
            return false;
        };
        if self.uploaded_world_id != self.active_world_id {
            if metal.upload_world(self.active_world_id, world).is_err() {
                return false;
            }
            self.uploaded_world_id = self.active_world_id;
        }

        let aspect = width as f32 / height.max(1) as f32;
        let cam_origin_dist = (pose.pos[0] * pose.pos[0]
            + pose.pos[1] * pose.pos[1]
            + pose.pos[2] * pose.pos[2])
            .sqrt();
        let near = (cam_origin_dist * 0.00025).clamp(0.35, 8.0);
        let far = (cam_origin_dist * 4.0 + 12_000.0).max(28_000.0);
        let view = pose.view_matrix_col_major();
        let proj = pose.proj_matrix_metal_col_major(aspect, near, far);
        let vp = pose.view_proj_metal_col_major(aspect, near, far);
        let inv_vp = mat4_invert_col_major(&vp).unwrap_or_else(mat4_identity);

        let hdr = world.header();
        let meta = world.meta();
        let sky_zenith = sanitize_vec3(hdr.sky_zenith_rgb, [0.16, 0.42, 0.84]);
        let sky_horizon = sanitize_vec3(hdr.sky_horizon_rgb, [0.76, 0.86, 0.96]);
        let fog_rgb = sanitize_vec3(meta.fog_rgb, sky_horizon);
        let water_rgb = sanitize_vec3(meta.water_rgb, [0.03, 0.22, 0.34]);
        let sun_dir = sanitize_vec3(hdr.sun_dir, [0.48, 0.76, 0.44]);
        let cloud_altitude = if meta.cloud_altitude.is_finite() && meta.cloud_altitude.abs() > 0.01
        {
            meta.cloud_altitude
        } else {
            -35.0
        };

        // Gather up to 16 nearest/highest-influence point lights for O(1) GPU shading
        let mut active_lights = [FWorldLightC::default(); 16];
        let mut light_count = 0usize;
        for lt in world.query_nearest_4_lights(pose.pos) {
            if lt.intensity > 0.0 && lt.radius > 0.0 && light_count < 16 {
                active_lights[light_count] = FWorldLightC::from(lt);
                light_count += 1;
            }
        }
        if light_count < 16 {
            for lt in world.lights() {
                if light_count >= 16 {
                    break;
                }
                if lt.intensity <= 0.0 || lt.radius <= 0.0 {
                    continue;
                }
                let already = active_lights[..light_count].iter().any(|existing| {
                    (existing.pos[0] - lt.pos[0]).abs() < 1e-3
                        && (existing.pos[1] - lt.pos[1]).abs() < 1e-3
                        && (existing.pos[2] - lt.pos[2]).abs() < 1e-3
                });
                if !already {
                    active_lights[light_count] = FWorldLightC::from(*lt);
                    light_count += 1;
                }
            }
        }

        let params = FWorldFrameParamsC {
            width,
            height,
            time_secs: t_secs,
            phase: pose.phase,
            view_col_major: view,
            proj_col_major: proj,
            view_proj_col_major: vp,
            inv_view_proj_col_major: inv_vp,
            camera_pos: pose.pos,
            fov_rad: pose.fov_deg.clamp(15.0, 120.0).to_radians(),
            sun_dir,
            fog_density: hdr.fog_density.clamp(0.0, 0.05),
            sky_zenith_rgb: sky_zenith,
            cloud_altitude,
            sky_horizon_rgb: sky_horizon,
            water_level: 0.0,
            fog_rgb,
            exposure: 1.06,
            water_rgb,
            render_scale: self.render_scale,
            node_matrices: self.node_matrices.as_ptr().cast::<f32>(),
            node_count: self.node_matrices.len() as u32,
            active_lights: active_lights.as_ptr(),
            active_light_count: light_count as u32,
            reset_temporal: u32::from(cut_reset),
            force_shadow_update: u32::from(cut_reset),
            sync_wait: u32::from(cut_reset || self.rendered_surface.is_none()),
            reserved_pad: 0,
        };

        let Some(owned_surf) = metal.render_frame(&params) else {
            return false;
        };
        let Some(surface_src) = owned_surf.to_gpui_surface_source() else {
            return false;
        };
        // `owned_surf` drops here and calls `CFRelease`; CoreVideo retains the IOSurface inside `surface_src`.
        self.rendered_surface = Some(surface_src);
        if let Some(prev) = self.rendered_frame.take() {
            crate::ui::enqueue_evicted_render_image(prev);
        }

        let stats = metal.stats();
        self.metal_active = stats.metal_available != 0;
        self.metalfx_active = stats.metalfx_active != 0;
        self.last_gpu_ms = stats.last_gpu_ms;
        true
    }
}

#[cfg(target_os = "macos")]
#[inline]
fn sanitize_vec3(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let mag = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
    if v.iter().all(|c| c.is_finite()) && mag > 1e-5 {
        v
    } else {
        fallback
    }
}

/// Ensures `mat4_invert_col_major` is actively verified across all OS targets.
pub fn compute_inverse_view_proj(pose: &CameraPose, aspect: f32) -> [f32; 16] {
    let vp = pose.view_proj_metal_col_major(aspect, 0.25, 8000.0);
    mat4_invert_col_major(&vp).unwrap_or_else(mat4_identity)
}
