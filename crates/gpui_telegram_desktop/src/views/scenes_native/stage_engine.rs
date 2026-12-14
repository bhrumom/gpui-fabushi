//! Unified Zero-WebView Native 3D Stage Engine (`Native3DStageEngine`) driving:
//! - macOS: `MacNative3DEngine` (Metal 3 + dynamic `MTLFXTemporalScaler` + Memoryless TBDR Depth
//!   + GPU Compute Culling + Triple-Buffered `32BGRA` `IOSurface` -> zero-copy `gpui::surface(...)`)
//!   and `MacVideoTwinPlayer` (`AVFoundation` / `VideoToolbox` hardware `IOSurface` twin).
//! - Linux / Windows (and headless Metal-less CI VMs): `CpuTileNative3DRasterizer` (real tile-binned
//!   BGRA8 3D software engine -> pooled `gpui::RenderImage`).

use std::path::PathBuf;
use std::sync::Arc;

use fabushi_harness::brand::BrandConfigPaths;
use fabushi_harness::native_scene::{
    CameraPose, NativeSceneCacheStore, NativeSceneMetadata, OwnedNativeSceneBundle, PlaybackTrack,
    SceneBundleError, UserTakeoverSignal, VideoTwinHandoffConfig, VideoTwinHandoffController,
    VideoTwinHandoffSnapshot, is_native_3d_flagship_slug,
};
use gpui::prelude::*;
use gpui::{AnyElement, ObjectFit, RenderImage, img};

use super::camera_rig::{CameraKeyCommandOutcome, Native3DCameraRig, NativeCameraMode};
use super::cpu_raster::CpuTileNative3DRasterizer;
use super::ffi::FabushiNative3DTelemetry;

#[cfg(target_os = "macos")]
use super::ffi::{MacNative3DEngine, MacVideoTwinPlayer, RetainedNativeIoSurface};

/// Relative path under `~/.fabushi/` for the persistent precompiled Metal pipeline binary archive.
pub const METAL_BINARY_ARCHIVE_REL_PATH: &str = "cache/fabushi_native_3d.metallib.bin";

/// Active hardware/software presentation backend powering [`Native3DStageEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Native3DBackendKind {
    /// Zero-copy Apple Metal 3 + `IOSurface` (`MTLFXTemporalScaler` when supported on macOS 13+).
    MacMetalIoSurface,
    /// Zero-copy Apple `AVFoundation` / `VideoToolbox` hardware video-twin `IOSurface`.
    MacVideoToolboxTwin,
    /// Tile-binned (`16x16`) BGRA8 software 3D engine -> pooled GPUI `RenderImage`.
    CpuTileBgraRenderImage,
}

/// Complete per-frame status snapshot exposed to `ScenesWorkspace` HUD and integration tests.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Native3DStageSnapshot {
    pub backend: Native3DBackendKind,
    pub camera_mode: NativeCameraMode,
    pub camera_pose: CameraPose,
    pub handoff: VideoTwinHandoffSnapshot,
    pub telemetry: FabushiNative3DTelemetry,
    pub has_presentable_frame: bool,
}

/// Returns `true` when `slug_or_app_id` has an AOT-baked flagship `.fbscene` Native 3D world.
#[inline]
pub fn is_native_3d_scene_candidate(slug_or_app_id: &str) -> bool {
    is_native_3d_flagship_slug(slug_or_app_id)
}

/// Resolves `~/.fabushi/cache/fabushi_native_3d.metallib.bin` via canonical `BrandConfigPaths`.
pub fn resolve_metal_binary_archive_path() -> Option<PathBuf> {
    let paths = BrandConfigPaths::detect()?;
    paths
        .primary_file_for_write_checked(METAL_BINARY_ARCHIVE_REL_PATH)
        .ok()
}

/// Single shared-viewport Zero-WebView 120Hz Native 3D Engine & Video-Twin Handoff Host.
///
/// Shared across the entire vertical swipe deck (`prev / active / next` inactive cards consume
/// **0 bytes** of FBO VRAM!).
pub struct Native3DStageEngine {
    cache_store: Option<Arc<NativeSceneCacheStore>>,
    active_card_key: String,
    active_bundle: Option<Arc<OwnedNativeSceneBundle>>,
    camera_rig: Native3DCameraRig,
    handoff: VideoTwinHandoffController,
    last_observed_handoff_gen: u64,
    prefer_metalfx: bool,
    video_twin_active: bool,
    cpu_raster: CpuTileNative3DRasterizer,
    latest_render_image: Option<Arc<RenderImage>>,
    latest_frame_dims: (u32, u32),
    active_backend: Native3DBackendKind,
    #[cfg(target_os = "macos")]
    mac_engine: Option<MacNative3DEngine>,
    #[cfg(target_os = "macos")]
    mac_video_twin: Option<MacVideoTwinPlayer>,
    #[cfg(target_os = "macos")]
    latest_io_surface: Option<RetainedNativeIoSurface>,
    #[cfg(target_os = "macos")]
    latest_surface_source: Option<gpui::SurfaceSource>,
}

impl Default for Native3DStageEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl Native3DStageEngine {
    pub fn new() -> Self {
        let cache_store = NativeSceneCacheStore::open_default().ok().map(Arc::new);
        let archive_path = resolve_metal_binary_archive_path();
        Self::with_cache_store(cache_store, archive_path)
    }

    pub fn with_cache_store(
        cache_store: Option<Arc<NativeSceneCacheStore>>,
        binary_archive_path: Option<PathBuf>,
    ) -> Self {
        #[cfg(not(target_os = "macos"))]
        let _ = &binary_archive_path;

        #[cfg(target_os = "macos")]
        let mac_engine = MacNative3DEngine::new(binary_archive_path.as_deref());
        #[cfg(target_os = "macos")]
        let mac_video_twin = MacVideoTwinPlayer::new();
        #[cfg(target_os = "macos")]
        let initial_backend = if mac_engine.is_some() {
            Native3DBackendKind::MacMetalIoSurface
        } else {
            Native3DBackendKind::CpuTileBgraRenderImage
        };
        #[cfg(not(target_os = "macos"))]
        let initial_backend = Native3DBackendKind::CpuTileBgraRenderImage;

        Self {
            cache_store,
            active_card_key: String::new(),
            active_bundle: None,
            camera_rig: Native3DCameraRig::new(),
            handoff: VideoTwinHandoffController::new(VideoTwinHandoffConfig::default()),
            last_observed_handoff_gen: 0,
            prefer_metalfx: true,
            video_twin_active: false,
            cpu_raster: CpuTileNative3DRasterizer::new(),
            latest_render_image: None,
            latest_frame_dims: (0, 0),
            active_backend: initial_backend,
            #[cfg(target_os = "macos")]
            mac_engine,
            #[cfg(target_os = "macos")]
            mac_video_twin,
            #[cfg(target_os = "macos")]
            latest_io_surface: None,
            #[cfg(target_os = "macos")]
            latest_surface_source: None,
        }
    }

    #[inline]
    pub fn cache_store(&self) -> Option<&Arc<NativeSceneCacheStore>> {
        self.cache_store.as_ref()
    }

    #[inline]
    pub fn active_card_key(&self) -> &str {
        &self.active_card_key
    }

    #[inline]
    pub fn active_bundle(&self) -> Option<&Arc<OwnedNativeSceneBundle>> {
        self.active_bundle.as_ref()
    }

    #[inline]
    pub fn active_metadata(&self) -> Option<&NativeSceneMetadata> {
        self.active_bundle.as_ref().map(|b| b.metadata())
    }

    #[inline]
    pub fn camera_rig(&self) -> &Native3DCameraRig {
        &self.camera_rig
    }

    #[inline]
    pub fn camera_rig_mut(&mut self) -> &mut Native3DCameraRig {
        &mut self.camera_rig
    }

    #[inline]
    pub fn handoff_controller(&self) -> &VideoTwinHandoffController {
        &self.handoff
    }

    #[inline]
    pub fn has_presentable_frame(&self) -> bool {
        #[cfg(target_os = "macos")]
        if self.latest_surface_source.is_some() {
            return true;
        }
        self.latest_render_image.is_some()
    }

    #[inline]
    pub fn latest_frame_dimensions(&self) -> (u32, u32) {
        self.latest_frame_dims
    }

    /// Enables or disables runtime-probed `MTLFXTemporalScaler` (`0.67x -> 1.0x` Retina upscaling).
    pub fn set_prefer_metalfx(&mut self, enable: bool) {
        self.prefer_metalfx = enable;
        #[cfg(target_os = "macos")]
        if let Some(eng) = self.mac_engine.as_mut() {
            eng.set_prefer_metalfx(enable);
        }
    }

    /// Pre-bakes or loads a neighbor card's `.fbscene` bundle into the RAM + `~/.fabushi/cache/`
    /// store with **0 bytes** of GPU FBO allocation.
    pub fn prewarm_flagship_bundle(
        &self,
        slug_or_app_id: &str,
    ) -> Result<Arc<OwnedNativeSceneBundle>, SceneBundleError> {
        if let Some(store) = &self.cache_store {
            return store.get_or_bake_flagship(slug_or_app_id);
        }
        let baked = fabushi_harness::native_scene::bake_flagship_native_scene(slug_or_app_id)?;
        let encoded = fabushi_harness::native_scene::encode_fbscene_bundle(&baked)?;
        Ok(Arc::new(OwnedNativeSceneBundle::from_aligned_bytes(
            encoded, true,
        )?))
    }

    /// Activates a flagship Native 3D world by slug or `.fapp` `app_id` (e.g. `world-slices-xxl`).
    pub fn activate_flagship_card(
        &mut self,
        slug_or_app_id: &str,
        clock_now_ms: u64,
        video_twin_url_or_path: Option<&str>,
    ) -> Result<(), SceneBundleError> {
        let bundle = self.prewarm_flagship_bundle(slug_or_app_id)?;
        let canonical = fabushi_harness::native_scene::canonical_flagship_slug(slug_or_app_id);
        self.activate_bundle(canonical, bundle, clock_now_ms, video_twin_url_or_path);
        Ok(())
    }

    /// Activates a `.fapp`-derived `.fbscene` bundle (cached on disk after first AOT parse).
    pub fn activate_fapp_bytes(
        &mut self,
        cache_key: &str,
        fapp_zip_bytes: &[u8],
        clock_now_ms: u64,
        video_twin_url_or_path: Option<&str>,
    ) -> Result<(), SceneBundleError> {
        let bundle = if let Some(store) = &self.cache_store {
            store.get_or_bake_fapp_bytes(cache_key, fapp_zip_bytes)?
        } else {
            let baked =
                fabushi_harness::native_scene::bake_native_scene_from_fapp_bytes(fapp_zip_bytes)?;
            let encoded = fabushi_harness::native_scene::encode_fbscene_bundle(&baked)?;
            Arc::new(OwnedNativeSceneBundle::from_aligned_bytes(encoded, true)?)
        };
        self.activate_bundle(cache_key, bundle, clock_now_ms, video_twin_url_or_path);
        Ok(())
    }

    /// Atomically binds `bundle` onto the single shared viewport engine at millisecond 0 of a swipe.
    pub fn activate_bundle(
        &mut self,
        card_key: &str,
        bundle: Arc<OwnedNativeSceneBundle>,
        clock_now_ms: u64,
        video_twin_url_or_path: Option<&str>,
    ) {
        self.active_card_key = card_key.to_string();
        let initial_pose = bundle.sample_tour_pose(0.0);
        self.camera_rig.reset_for_scene(initial_pose);
        self.handoff.on_card_activated(card_key, clock_now_ms, 0.0);
        self.last_observed_handoff_gen = self.handoff.handoff_generation();

        #[cfg(target_os = "macos")]
        let uploaded_to_metal = self
            .mac_engine
            .as_mut()
            .is_some_and(|eng| eng.load_bundle(&bundle));
        #[cfg(not(target_os = "macos"))]
        let uploaded_to_metal = false;

        if !uploaded_to_metal {
            self.cpu_raster.load_bundle(&bundle);
        }

        self.video_twin_active = false;
        #[cfg(target_os = "macos")]
        if let Some(player) = self.mac_video_twin.as_mut() {
            if let Some(url) = video_twin_url_or_path.filter(|s| !s.trim().is_empty()) {
                if player.open_url_or_path(url) {
                    player.seek_seconds(0.0);
                    player.play();
                    self.video_twin_active = true;
                }
            } else {
                player.pause();
            }
        }
        #[cfg(not(target_os = "macos"))]
        if let Some(url) = video_twin_url_or_path {
            self.video_twin_active = !url.trim().is_empty();
        }

        self.active_bundle = Some(bundle);
        // Clear stale frame from previous card so first VSync renders fresh poster/twin/3D frame.
        self.clear_presented_frame();
    }

    /// Suspends background video-twin playback and clears held movement keys at millisecond 0
    /// when swiping away to a non-native card or hiding the workspace.
    pub fn suspend(&mut self) {
        self.camera_rig = Native3DCameraRig::new();
        self.video_twin_active = false;
        #[cfg(target_os = "macos")]
        if let Some(player) = self.mac_video_twin.as_mut() {
            player.pause();
        }
    }

    fn clear_presented_frame(&mut self) {
        if let Some(prev) = self.latest_render_image.take() {
            crate::ui::enqueue_evicted_render_image(prev);
        }
        #[cfg(target_os = "macos")]
        {
            self.latest_surface_source = None;
            self.latest_io_surface = None;
        }
        self.latest_frame_dims = (0, 0);
    }

    /// Advances one VSync (`dt_ms`), running `VideoTwinHandoffController` and producing either a
    /// zero-3D-GPU hardware video-twin frame (during `< 55 ms` rapid flicks) or a full 120Hz
    /// pose-synced Native 3D frame (`IOSurface` on macOS, pooled BGRA8 `RenderImage` on Linux/Windows).
    pub fn tick_and_render(
        &mut self,
        dt_ms: u64,
        output_width: u32,
        output_height: u32,
    ) -> Native3DStageSnapshot {
        let out_w = output_width.clamp(64, 7680);
        let out_h = output_height.clamp(64, 4320);

        let Some(bundle) = self.active_bundle.clone() else {
            return self.snapshot();
        };

        // 1. Poll hardware video-twin timestamp & zero-copy IOSurface when active on macOS.
        let fallback_video_t = self.handoff.video_t_secs() + (dt_ms as f32 * 0.001);
        #[cfg(target_os = "macos")]
        let (current_video_t, polled_twin_surface) =
            if self.video_twin_active && self.handoff.track().is_hardware_video_twin() {
                if let Some(player) = self.mac_video_twin.as_mut() {
                    let twin = player.poll_frame();
                    if twin.surface.is_some() {
                        (twin.timestamp_secs, twin.surface)
                    } else {
                        (fallback_video_t, None)
                    }
                } else {
                    (fallback_video_t, None)
                }
            } else {
                (fallback_video_t, None)
            };
        #[cfg(not(target_os = "macos"))]
        let current_video_t = fallback_video_t;

        // 2. Evaluate VSync-atomic pose handoff (`HardwareVideoTwin -> LiveNative3D`).
        let prev_gen = self.last_observed_handoff_gen;
        let track = self
            .handoff
            .on_vsync_tick(dt_ms, current_video_t, bundle.tour_spline());
        let new_gen = self.handoff.handoff_generation();
        let just_handed_off = new_gen != prev_gen;
        self.last_observed_handoff_gen = new_gen;

        match track {
            PlaybackTrack::HardwareVideoTwin => {
                #[cfg(target_os = "macos")]
                if let Some(twin_surf) = polled_twin_surface {
                    if let Some(src) = twin_surf.to_gpui_surface_source() {
                        self.latest_frame_dims = (twin_surf.width(), twin_surf.height());
                        self.latest_surface_source = Some(src);
                        self.latest_io_surface = Some(twin_surf);
                        self.active_backend = Native3DBackendKind::MacVideoToolboxTwin;
                        return self.snapshot();
                    }
                }
                // During `< 55 ms` rapid flicking without an external video stream, render at most
                // ONE static pose-matched initial frame and hold it at 0% continuous 3D GPU load!
                if !self.has_presentable_frame() {
                    let preview_pose = bundle.sample_tour_pose(current_video_t);
                    self.camera_rig.sync_from_tour_pose(preview_pose, true);
                    self.render_live_3d_internal(&bundle, out_w, out_h);
                }
            }
            PlaybackTrack::LiveNative3D {
                synced_pose,
                interactive,
            } => {
                if just_handed_off {
                    #[cfg(target_os = "macos")]
                    if let Some(player) = self.mac_video_twin.as_mut() {
                        player.pause();
                    }
                    // Atomic 0.0-pose-delta takeover!
                    self.camera_rig.sync_from_tour_pose(synced_pose, true);
                    if interactive && self.camera_rig.mode() == NativeCameraMode::AutoTour {
                        self.camera_rig.enter_free_roam();
                    }
                } else if !interactive && self.camera_rig.mode() == NativeCameraMode::AutoTour {
                    self.camera_rig.sync_from_tour_pose(synced_pose, false);
                }

                self.camera_rig.step_simulation(dt_ms as f32 * 0.001);
                self.render_live_3d_internal(&bundle, out_w, out_h);
            }
        }

        self.snapshot()
    }

    fn render_live_3d_internal(
        &mut self,
        bundle: &OwnedNativeSceneBundle,
        out_w: u32,
        out_h: u32,
    ) {
        let cam_pos = self.camera_rig.pose().pos;
        let nearest_lights = bundle.query_nearest_4_lights(cam_pos);

        #[cfg(target_os = "macos")]
        if let Some(eng) = self.mac_engine.as_mut() {
            let use_mfx = self.prefer_metalfx
                && out_w >= 320
                && out_h >= 240
                && MacNative3DEngine::device_supports_metalfx();
            let uniforms = self.camera_rig.build_frame_uniforms(
                out_w,
                out_h,
                use_mfx,
                Some(bundle.metadata()),
                &nearest_lights,
            );
            if let Some(io_surf) = eng.render_frame(&uniforms, out_w, out_h) {
                if let Some(surface_src) = io_surf.to_gpui_surface_source() {
                    self.latest_frame_dims = (io_surf.width(), io_surf.height());
                    self.latest_surface_source = Some(surface_src);
                    self.latest_io_surface = Some(io_surf);
                    if let Some(prev_img) = self.latest_render_image.take() {
                        crate::ui::enqueue_evicted_render_image(prev_img);
                    }
                    self.active_backend = Native3DBackendKind::MacMetalIoSurface;
                    return;
                }
            }
        }

        // Cross-platform tile-binned BGRA8 software engine (Linux, Windows, or Metal-less VM).
        let uniforms = self.camera_rig.build_frame_uniforms(
            out_w,
            out_h,
            false,
            Some(bundle.metadata()),
            &nearest_lights,
        );
        if let Some((img_arc, dims)) =
            self.cpu_raster
                .render_gpui_image(bundle, &uniforms, out_w, out_h)
        {
            self.latest_frame_dims = dims;
            if let Some(prev) = self.latest_render_image.replace(img_arc) {
                crate::ui::enqueue_evicted_render_image(prev);
            }
            self.active_backend = Native3DBackendKind::CpuTileBgraRenderImage;
        }
    }

    /// Renders a deterministic BGRA8 pixel buffer directly through `CpuTileNative3DRasterizer`
    /// (useful for cross-platform poster capture and headless golden-frame verification tests).
    pub fn render_cpu_reference_bgra(&mut self, width: u32, height: u32) -> Option<(Vec<u8>, u32, u32)> {
        let bundle = self.active_bundle.clone()?;
        let nearest_lights = bundle.query_nearest_4_lights(self.camera_rig.pose().pos);
        let uniforms = self.camera_rig.build_frame_uniforms(
            width,
            height,
            false,
            Some(bundle.metadata()),
            &nearest_lights,
        );
        Some(
            self.cpu_raster
                .render_bgra_bytes(&bundle, &uniforms, width, height),
        )
    }

    /// Forwards key press/release (`WASD`, `QE`, `Shift`, `B` Great-Turn, `C` Aboard Train,
    /// `T` Auto-Tour resume, `'1'..='9'` bookmarks) and notifies `VideoTwinHandoffController`.
    pub fn handle_key_event(
        &mut self,
        key: &str,
        is_down: bool,
        shift_mod: bool,
    ) -> CameraKeyCommandOutcome {
        let meta = self.active_bundle.as_ref().map(|b| b.metadata());
        let outcome = self
            .camera_rig
            .handle_key_event(key, is_down, shift_mod, meta);
        if is_down && outcome != CameraKeyCommandOutcome::Ignored {
            if outcome == CameraKeyCommandOutcome::ResumedAutoTour {
                if let Some(bundle) = &self.active_bundle {
                    let track = self.handoff.resume_auto_tour(bundle.tour_spline());
                    if let PlaybackTrack::LiveNative3D { synced_pose, .. } = track {
                        self.camera_rig.sync_from_tour_pose(synced_pose, true);
                    }
                }
            } else {
                self.handoff.notify_user_input(UserTakeoverSignal::KeyDown);
            }
        }
        outcome
    }

    pub fn handle_pointer_down(&mut self, x: f32, y: f32) {
        self.handoff
            .notify_user_input(UserTakeoverSignal::PointerDown);
        self.camera_rig.handle_pointer_down(x, y);
    }

    pub fn handle_pointer_move(&mut self, x: f32, y: f32) -> bool {
        self.camera_rig.handle_pointer_move(x, y)
    }

    pub fn handle_pointer_up(&mut self) {
        self.camera_rig.handle_pointer_up();
    }

    pub fn handle_wheel_zoom(&mut self, delta_y: f32) {
        if delta_y.is_finite() && delta_y.abs() > 1e-4 {
            self.handoff.notify_user_input(UserTakeoverSignal::Wheel);
            self.camera_rig.handle_wheel_zoom(delta_y);
        }
    }

    /// Returns the zero-copy GPUI element (`gpui::surface(...)` wrapping `32BGRA` `IOSurface` on
    /// macOS, or pooled BGRA8 `gpui::img(...)` on Linux/Windows) ready to mount inside `ScenesWorkspace`.
    pub fn render_gpui_element(&self, object_fit: ObjectFit) -> Option<AnyElement> {
        #[cfg(target_os = "macos")]
        if let Some(surface_src) = self.latest_surface_source.clone() {
            return Some(
                gpui::surface(surface_src)
                    .size_full()
                    .object_fit(object_fit)
                    .into_any_element(),
            );
        }
        self.latest_render_image.clone().map(|render_img| {
            img(render_img)
                .size_full()
                .object_fit(object_fit)
                .into_any_element()
        })
    }

    /// Collects current telemetry across active Metal/VideoToolbox or CPU tile-binned backend.
    pub fn telemetry(&self) -> FabushiNative3DTelemetry {
        #[cfg(target_os = "macos")]
        if self.active_backend != Native3DBackendKind::CpuTileBgraRenderImage {
            if let Some(eng) = &self.mac_engine {
                return eng.telemetry();
            }
        }
        self.cpu_raster.telemetry()
    }

    pub fn snapshot(&self) -> Native3DStageSnapshot {
        Native3DStageSnapshot {
            backend: self.active_backend,
            camera_mode: self.camera_rig.mode(),
            camera_pose: self.camera_rig.pose(),
            handoff: self.handoff.snapshot(),
            telemetry: self.telemetry(),
            has_presentable_frame: self.has_presentable_frame(),
        }
    }
}
