//! Pure-local GPUI Native World Engine Stage (`NativeWorldStage`).
//!
//! Drives `fabushi_harness::world_engine::NativeWorldSession` directly inside GPUI with zero
//! WebView, zero IPC, and zero Base64 serialization:
//! - Opens cached `.fbworld` archives from `WorldEngineStore` (`~/.fabushi/world_cache/`) in `<1ms`,
//!   or distills any local `.fapp` directory / archive / HTML bundle on the fly.
//! - Transfers native BGRA8 frames directly into `gpui::RenderImage` with zero memcpy and retires
//!   superseded GPU atlas textures cleanly via `crate::ui::enqueue_evicted_render_image`.
//! - Synthesizes sub-1ms 120Hz Asynchronous Depth-Warp (Spacewarp) intermediate frames on pointer
//!   orbit/pan/zoom and alternating tour ticks, settling cleanly to 0-FPS idle when paused/static.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use fabushi_harness::world_engine::distiller::ScenePerfProfile;
use fabushi_harness::world_engine::format::FbWorldArchive;
use fabushi_harness::world_engine::gpu_kernel::{NativeWorldSession, RenderedWorldFrame};
use fabushi_harness::world_engine::mmap_store::WorldEngineStore;
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::i18n::tr_str;

use super::state::ImmersiveFeedItem;
use super::workspace::ScenesWorkspace;

/// Default native software/kernel render target width before first layout measurement.
pub const NATIVE_STAGE_DEFAULT_WIDTH: u32 = 640;
/// Default native software/kernel render target height before first layout measurement.
pub const NATIVE_STAGE_DEFAULT_HEIGHT: u32 = 360;
/// Maximum internal width for interactive 6DoF core+Spacewarp rendering (keeps Spacewarp < 1ms).
pub const NATIVE_STAGE_MAX_WIDTH: u32 = 768;
/// Maximum internal height for interactive 6DoF core+Spacewarp rendering.
pub const NATIVE_STAGE_MAX_HEIGHT: u32 = 480;

/// Compact live telemetry snapshot from the latest native `.fbworld` frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NativeWorldFrameTelemetry {
    pub frame_id: u64,
    pub width: u32,
    pub height: u32,
    pub render_us: u64,
    pub is_spacewarped: bool,
    pub estimated_fps: f32,
    pub drs_scale: f32,
    pub visible_splats: usize,
    pub total_splats: usize,
    pub visible_meshlets: usize,
    pub total_meshlets: usize,
    pub boot_latency_ms: f32,
    pub auto_tour: bool,
}

/// Converts a native BGRA8 [`RenderedWorldFrame`] into a GPUI [`RenderImage`] with zero memcpy
/// and zero channel swapping (GPUI consumes BGRA8 directly).
pub fn rendered_world_frame_into_render_image(
    frame: RenderedWorldFrame,
) -> Option<Arc<RenderImage>> {
    if frame.width == 0 || frame.height == 0 {
        return None;
    }
    let expected = (frame.width as usize)
        .checked_mul(frame.height as usize)?
        .checked_mul(4)?;
    if frame.bgra.len() != expected {
        return None;
    }
    let rgba = image::RgbaImage::from_raw(frame.width, frame.height, frame.bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
}

/// Pure-local GPUI Native World Engine host owning the active [`NativeWorldSession`], persistent
/// [`WorldEngineStore`], zero-copy [`RenderImage`] output, and 6DoF Spacewarp interaction state.
pub struct NativeWorldStage {
    store: Option<Arc<WorldEngineStore>>,
    active_item_id: Option<String>,
    session: Option<NativeWorldSession>,
    perf_profile: Option<ScenePerfProfile>,
    boot_latency_ms: f32,
    current_image: Option<Arc<RenderImage>>,
    render_width: u32,
    render_height: u32,
    pointer_dragging: bool,
    drag_secondary: bool,
    last_pointer_pos: Option<(f32, f32)>,
    last_frame_at: Option<Instant>,
    frame_phase: u64,
    telemetry: Option<NativeWorldFrameTelemetry>,
    last_error: Option<String>,
    session_gen: u64,
    tick_loop_gen: Option<u64>,
}

impl Default for NativeWorldStage {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for NativeWorldStage {
    fn drop(&mut self) {
        if let Some(prev) = self.current_image.take() {
            crate::ui::enqueue_evicted_render_image(prev);
        }
    }
}

impl NativeWorldStage {
    /// Creates a new stage backed by the default `~/.fabushi/world_cache/` persistent store.
    pub fn new() -> Self {
        let store = WorldEngineStore::open_default().ok().map(Arc::new);
        Self::new_with_store(store)
    }

    /// Creates a new stage with an explicit [`WorldEngineStore`] (used in isolated tests).
    pub fn new_with_store(store: Option<Arc<WorldEngineStore>>) -> Self {
        Self {
            store,
            active_item_id: None,
            session: None,
            perf_profile: None,
            boot_latency_ms: 0.0,
            current_image: None,
            render_width: NATIVE_STAGE_DEFAULT_WIDTH,
            render_height: NATIVE_STAGE_DEFAULT_HEIGHT,
            pointer_dragging: false,
            drag_secondary: false,
            last_pointer_pos: None,
            last_frame_at: None,
            frame_phase: 0,
            telemetry: None,
            last_error: None,
            session_gen: 1,
            tick_loop_gen: None,
        }
    }

    pub fn store_arc(&self) -> Option<Arc<WorldEngineStore>> { self.store.clone() }
    pub fn session_gen(&self) -> u64 { self.session_gen }
    pub fn active_item_id(&self) -> Option<&str> { self.active_item_id.as_deref() }
    pub fn current_image(&self) -> Option<Arc<RenderImage>> { self.current_image.clone() }
    pub fn telemetry(&self) -> Option<NativeWorldFrameTelemetry> { self.telemetry }
    pub fn perf_profile(&self) -> Option<&ScenePerfProfile> { self.perf_profile.as_ref() }
    pub fn last_error(&self) -> Option<&str> { self.last_error.as_deref() }
    pub fn render_dimensions(&self) -> (u32, u32) { (self.render_width, self.render_height) }
    pub fn is_dragging(&self) -> bool { self.pointer_dragging }

    pub fn is_loaded_for(&self, item_id: &str) -> bool {
        self.session.is_some() && self.active_item_id.as_deref() == Some(item_id)
    }

    pub fn is_auto_tour(&self) -> bool {
        self.session.as_ref().is_some_and(NativeWorldSession::is_auto_tour)
    }

    pub fn bump_session_gen(&mut self) -> u64 {
        self.session_gen = self.session_gen.wrapping_add(1).max(1);
        self.tick_loop_gen = None;
        self.session_gen
    }

    pub fn mark_tick_loop_active(&mut self, generation: u64) -> bool {
        if self.tick_loop_gen == Some(generation) {
            return false;
        }
        self.tick_loop_gen = Some(generation);
        true
    }

    pub fn clear_tick_loop_if(&mut self, generation: u64) {
        if self.tick_loop_gen == Some(generation) {
            self.tick_loop_gen = None;
        }
    }

    /// Returns `true` only when the 120Hz tick loop should stay running; settles strictly to
    /// 0-FPS idle when paused, occluded, unloaded, or resting in static interactive mode.
    pub fn should_keep_ticking(&self, is_paused: bool, is_occluded: bool) -> bool {
        self.session.is_some()
            && !is_paused
            && !is_occluded
            && (self.is_auto_tour() || self.pointer_dragging)
    }

    /// Updates internal aspect-matched render resolution from GPUI stage bounds (clamped to
    /// `240..=768 x 160..=480` even dimensions so core + Spacewarp frames stay sub-millisecond).
    pub fn set_viewport_size(&mut self, width_px: f32, height_px: f32) -> bool {
        if !width_px.is_finite() || !height_px.is_finite() || width_px < 40.0 || height_px < 40.0 {
            return false;
        }
        let scale = (NATIVE_STAGE_MAX_WIDTH as f32 / width_px)
            .min(NATIVE_STAGE_MAX_HEIGHT as f32 / height_px)
            .min(1.0);
        let w = (((width_px * scale).round() as u32).clamp(240, NATIVE_STAGE_MAX_WIDTH) / 2) * 2;
        let h = (((height_px * scale).round() as u32).clamp(160, NATIVE_STAGE_MAX_HEIGHT) / 2) * 2;
        if w != self.render_width || h != self.render_height {
            self.render_width = w;
            self.render_height = h;
            true
        } else {
            false
        }
    }

    fn replace_current_image(&mut self, next: Option<Arc<RenderImage>>) {
        if let Some(prev) = std::mem::replace(&mut self.current_image, next) {
            crate::ui::enqueue_evicted_render_image(prev);
        }
    }

    /// Clears the active session, retires the GPU atlas texture, and stops any 120Hz loop.
    pub fn clear(&mut self) {
        self.bump_session_gen();
        self.active_item_id = None;
        self.session = None;
        self.perf_profile = None;
        self.boot_latency_ms = 0.0;
        self.pointer_dragging = false;
        self.drag_secondary = false;
        self.last_pointer_pos = None;
        self.last_frame_at = None;
        self.frame_phase = 0;
        self.telemetry = None;
        self.last_error = None;
        self.replace_current_image(None);
    }

    pub fn set_loading_error(&mut self, item_id: &str, err: String) {
        self.bump_session_gen();
        self.active_item_id = Some(item_id.to_string());
        self.session = None;
        self.telemetry = None;
        self.last_error = Some(err);
        self.replace_current_image(None);
    }

    fn install_session(
        &mut self,
        item_id: &str,
        session: NativeWorldSession,
        profile: Option<ScenePerfProfile>,
        boot_latency_ms: f32,
    ) -> NativeWorldFrameTelemetry {
        self.bump_session_gen();
        self.active_item_id = Some(item_id.to_string());
        self.session = Some(session);
        self.perf_profile = profile;
        self.boot_latency_ms = boot_latency_ms;
        self.pointer_dragging = false;
        self.drag_secondary = false;
        self.last_pointer_pos = None;
        self.last_frame_at = None;
        self.frame_phase = 0;
        self.last_error = None;
        self.step_frame(false).unwrap_or(NativeWorldFrameTelemetry {
            frame_id: 0,
            width: self.render_width,
            height: self.render_height,
            render_us: 0,
            is_spacewarped: false,
            estimated_fps: 0.0,
            drs_scale: 1.0,
            visible_splats: 0,
            total_splats: 0,
            visible_meshlets: 0,
            total_meshlets: 0,
            boot_latency_ms,
            auto_tour: true,
        })
    }

    /// Opens an already-distilled [`FbWorldArchive`] (e.g. from background distillation or cache).
    pub fn open_from_distilled_archive(
        &mut self,
        item_id: &str,
        archive: FbWorldArchive,
        profile: Option<ScenePerfProfile>,
        boot_latency_ms: f32,
    ) -> NativeWorldFrameTelemetry {
        let session = NativeWorldSession::new(archive);
        self.install_session(item_id, session, profile, boot_latency_ms)
    }

    /// Attempts an instant `<1ms` cached open from `WorldEngineStore` by `cache_key`.
    pub fn open_cached_world(
        &mut self,
        item_id: &str,
        cache_key: &str,
    ) -> Result<Option<NativeWorldFrameTelemetry>, String> {
        let Some(ref store) = self.store else {
            return Ok(None);
        };
        let safe_key = sanitize_world_cache_key(cache_key);
        let t0 = Instant::now();
        let Some(archive) = store
            .get_world(&safe_key)
            .map_err(|e| format!("world cache read failed: {e}"))?
        else {
            return Ok(None);
        };
        let profile = store.get_perf_profile(&safe_key).ok().flatten();
        let boot_ms = t0.elapsed().as_secs_f32() * 1000.0;
        Ok(Some(self.open_from_distilled_archive(
            item_id, archive, profile, boot_ms,
        )))
    }

    /// Distills or loads a local `.fapp` ZIP archive directly into a live 6DoF [`NativeWorldSession`].
    pub fn open_for_fapp_bytes(
        &mut self,
        item_id: &str,
        fapp_bytes: &[u8],
    ) -> Result<NativeWorldFrameTelemetry, String> {
        let t0 = Instant::now();
        let (session, profile) =
            NativeWorldSession::from_fapp_bytes(fapp_bytes, self.store.as_deref())
                .map_err(|e| format!("native world distill failed: {e}"))?;
        let boot_ms = t0.elapsed().as_secs_f32() * 1000.0;
        Ok(self.install_session(item_id, session, Some(profile), boot_ms))
    }

    /// Distills or loads an installed `.fapp` slot directory directly into a live 6DoF session.
    pub fn open_for_fapp_dir(
        &mut self,
        item_id: &str,
        app_dir: &Path,
    ) -> Result<NativeWorldFrameTelemetry, String> {
        let t0 = Instant::now();
        let (session, profile) =
            NativeWorldSession::from_fapp_dir(app_dir, self.store.as_deref())
                .map_err(|e| format!("native world dir distill failed: {e}"))?;
        let boot_ms = t0.elapsed().as_secs_f32() * 1000.0;
        Ok(self.install_session(item_id, session, Some(profile), boot_ms))
    }

    /// Distills raw scene HTML (e.g. a live `CodeScene` or RAM-streamed slide) into a cached
    /// `.fbworld` archive and opens it in `NativeWorldSession`.
    pub fn open_for_scene_html(
        &mut self,
        item_id: &str,
        app_id: &str,
        slug: &str,
        title: &str,
        html: &str,
    ) -> Result<NativeWorldFrameTelemetry, String> {
        let cache_key = if !app_id.trim().is_empty() {
            app_id.trim()
        } else {
            item_id.trim()
        };
        if let Ok(Some(hit)) = self.open_cached_world(item_id, cache_key) {
            return Ok(hit);
        }
        let t0 = Instant::now();
        let built = build_ephemeral_fapp_for_distill(cache_key, slug, title, html)?;
        let (session, profile) =
            NativeWorldSession::from_fapp_bytes(&built, self.store.as_deref())
                .map_err(|e| format!("native HTML distill failed: {e}"))?;
        let boot_ms = t0.elapsed().as_secs_f32() * 1000.0;
        Ok(self.install_session(item_id, session, Some(profile), boot_ms))
    }

    /// Renders the next core or Spacewarp frame directly into a zero-copy [`gpui::RenderImage`].
    pub fn step_frame(&mut self, prefer_spacewarp: bool) -> Option<NativeWorldFrameTelemetry> {
        let session = self.session.as_mut()?;
        let now = Instant::now();
        let dt_secs = self
            .last_frame_at
            .map(|prev| now.saturating_duration_since(prev).as_secs_f32().clamp(0.001, 0.05))
            .unwrap_or(1.0 / 60.0);
        self.last_frame_at = Some(now);
        self.frame_phase = self.frame_phase.wrapping_add(1);

        let frame = session.render_next_frame(
            self.render_width,
            self.render_height,
            dt_secs,
            prefer_spacewarp,
        );
        let stats = session.stats();
        let telemetry = NativeWorldFrameTelemetry {
            frame_id: frame.frame_id,
            width: frame.width,
            height: frame.height,
            render_us: frame.render_us,
            is_spacewarped: frame.is_spacewarped,
            estimated_fps: frame.estimated_fps,
            drs_scale: frame.drs_scale,
            visible_splats: frame.visible_splats,
            total_splats: stats.total_splats,
            visible_meshlets: frame.visible_meshlets,
            total_meshlets: stats.total_meshlets,
            boot_latency_ms: self.boot_latency_ms,
            auto_tour: stats.auto_tour,
        };
        if let Some(img) = rendered_world_frame_into_render_image(frame) {
            self.replace_current_image(Some(img));
        }
        self.telemetry = Some(telemetry);
        Some(telemetry)
    }

    /// Advances one 120Hz cadence tick: alternates Core + Spacewarp intermediate frames so camera
    /// motion reaches 120Hz fluidity while halving heavy core rasterization load.
    pub fn step_120hz_tick(&mut self) -> Option<NativeWorldFrameTelemetry> {
        let use_spacewarp = self.frame_phase % 2 == 1;
        self.step_frame(use_spacewarp)
    }

    pub fn handle_pointer_down(&mut self, x: f32, y: f32, secondary: bool) {
        self.pointer_dragging = true;
        self.drag_secondary = secondary;
        self.last_pointer_pos = Some((x, y));
        if let Some(ref mut session) = self.session {
            session.set_auto_tour(false);
        }
    }

    /// Processes pointer drag and immediately synthesizes a sub-1ms Spacewarp Depth-Warp frame.
    pub fn handle_pointer_move(&mut self, x: f32, y: f32) -> Option<NativeWorldFrameTelemetry> {
        if !self.pointer_dragging {
            return None;
        }
        let (dx, dy) = if let Some((px, py)) = self.last_pointer_pos {
            (x - px, y - py)
        } else {
            (0.0, 0.0)
        };
        self.last_pointer_pos = Some((x, y));
        if dx.abs() < 0.05 && dy.abs() < 0.05 {
            return None;
        }
        if let Some(ref mut session) = self.session {
            if self.drag_secondary {
                session.pan_drag(dx, dy);
            } else {
                session.orbit_drag(dx, dy);
            }
        }
        self.step_frame(true)
    }

    /// Ends pointer drag and renders a crisp core frame to fill any warp disocclusions.
    pub fn handle_pointer_up(&mut self) -> Option<NativeWorldFrameTelemetry> {
        if !self.pointer_dragging {
            return None;
        }
        self.pointer_dragging = false;
        self.drag_secondary = false;
        self.last_pointer_pos = None;
        self.step_frame(false)
    }

    pub fn handle_zoom_wheel(&mut self, delta_lines: f32) -> Option<NativeWorldFrameTelemetry> {
        if let Some(ref mut session) = self.session {
            session.set_auto_tour(false);
            session.zoom_wheel(delta_lines);
        }
        self.step_frame(true)
    }

    pub fn reset_camera(&mut self) -> Option<NativeWorldFrameTelemetry> {
        if let Some(ref mut session) = self.session {
            session.reset_camera();
            session.set_auto_tour(true);
        }
        self.step_frame(false)
    }

    pub fn set_auto_tour(&mut self, enabled: bool) {
        if let Some(ref mut session) = self.session {
            session.set_auto_tour(enabled);
        }
    }
}

/// Sanitizes arbitrary slide/app identifiers into safe `WorldEngineStore` keys (`[A-Za-z0-9._-]`,
/// no `..`, max 120 bytes) so `scene:`/`plugin:` prefixed IDs never fail `validate_cache_key`.
fn sanitize_world_cache_key(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(120));
    let mut prev_dot = false;
    for b in raw.trim().bytes() {
        let ch = if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.') {
            b as char
        } else {
            '-'
        };
        if ch == '.' && prev_dot {
            continue;
        }
        prev_dot = ch == '.';
        out.push(ch);
        if out.len() >= 120 {
            break;
        }
    }
    let cleaned = out.trim_matches('.').to_string();
    if cleaned.is_empty() {
        "world-default".to_string()
    } else {
        cleaned
    }
}

/// Off-thread helper that loads or distills a local `.fapp` directory, `.fapp` file, or HTML
/// fallback into a `(FbWorldArchive, Option<ScenePerfProfile>, f32 /* boot_ms */)` triple.
pub(super) fn distill_or_load_world_for_item_blocking(
    store: Option<Arc<WorldEngineStore>>,
    cache_key: String,
    slug: String,
    title: String,
    installed_dir: Option<std::path::PathBuf>,
    local_fapp_path: Option<std::path::PathBuf>,
    fallback_html: String,
) -> Result<(FbWorldArchive, Option<ScenePerfProfile>, f32), String> {
    let safe_key = sanitize_world_cache_key(&cache_key);
    let t0 = Instant::now();
    if let Some(ref st) = store {
        if let Ok(Some(archive)) = st.get_world(&safe_key) {
            let profile = st.get_perf_profile(&safe_key).ok().flatten();
            let boot_ms = t0.elapsed().as_secs_f32() * 1000.0;
            return Ok((archive, profile, boot_ms));
        }
    }

    let distilled = if let Some(dir) = installed_dir.filter(|p| p.is_dir()) {
        fabushi_harness::world_engine::distiller::distill_fapp_dir(&dir)
            .map_err(|e| format!("dir distill failed: {e}"))?
    } else if let Some(path) = local_fapp_path.filter(|p| p.is_file()) {
        let bytes = std::fs::read(&path)
            .map_err(|e| format!("failed reading {}: {e}", path.display()))?;
        fabushi_harness::world_engine::distiller::distill_fapp_bytes(&bytes)
            .map_err(|e| format!("file distill failed: {e}"))?
    } else {
        let bytes = build_ephemeral_fapp_for_distill(&safe_key, &slug, &title, &fallback_html)?;
        fabushi_harness::world_engine::distiller::distill_fapp_bytes(&bytes)
            .map_err(|e| format!("html distill failed: {e}"))?
    };

    if let Some(ref st) = store {
        let _ = st.put_world(&safe_key, &distilled.archive);
        let _ = st.put_perf_profile(&safe_key, &distilled.profile);
    }
    let boot_ms = t0.elapsed().as_secs_f32() * 1000.0;
    Ok((distilled.archive, Some(distilled.profile), boot_ms))
}

fn build_ephemeral_fapp_for_distill(
    app_id: &str,
    slug: &str,
    title: &str,
    html: &str,
) -> Result<Vec<u8>, String> {
    let clean_slug = fabushi_harness::scenes::sanitize_scene_slug(if slug.trim().is_empty() {
        title
    } else {
        slug
    });
    let safe_slug = if clean_slug.len() < 3 {
        format!("world-{clean_slug}")
    } else {
        clean_slug
    };
    let clean_app_id = if app_id.trim().contains('.') {
        app_id.trim().to_string()
    } else {
        format!("local.fabushi.{safe_slug}")
    };
    let html_src = if html.trim().is_empty() {
        super::state::STARTER_THREE_SCENE_TEMPLATE
    } else {
        html
    };
    let input = fabushi_harness::apps::InteractivePackageInput {
        app_id: clean_app_id,
        slug: safe_slug,
        name: if title.trim().is_empty() {
            "Fabushi Native World".to_string()
        } else {
            title.trim().to_string()
        },
        version: "1.0.0".to_string(),
        description: "Local Native World Engine AOT Distill".to_string(),
        category: "entertainment".to_string(),
        author_name: "Fabushi".to_string(),
        author_url: None,
        creator_bot_user_id: None,
        icon_emoji: Some("⚡".to_string()),
        license: Some("MIT".to_string()),
        trust_tier: fabushi_harness::apps::AppTrustTier::Community,
        source_track: fabushi_harness::apps::AppSourceTrack::BotCoCreated,
        tags: vec!["3D".to_string(), "NativeWorld".to_string()],
        html_content: html_src.to_string(),
        cover_png: None,
        extra_files: BTreeMap::new(),
        asset_kind_override: Some(fabushi_harness::apps::InteractiveAssetKind::Scene3d),
        interactive_override: None,
        source_attribution: None,
        allow_hosts: Vec::new(),
        normalize_threejs_vendor: false,
        signing: None,
    };
    let built = fabushi_harness::apps::build_interactive_fapp_package(&input)
        .map_err(|e| format!("failed to stage ephemeral fapp for distill: {e}"))?;
    Ok(built.fapp_bytes)
}

/// Renders the zero-WebView Native Local World Engine 6DoF stage directly inside GPUI.
pub(super) fn render_native_world_stage(
    ws: &ScenesWorkspace,
    item: &ImmersiveFeedItem,
    cx: &mut Context<ScenesWorkspace>,
) -> AnyElement {
    let lang = &ws.language_id;
    let current_img = ws.native_world_stage.current_image();
    let telemetry = ws.native_world_stage.telemetry();
    let err_msg = ws.native_world_stage.last_error().map(str::to_string);
    let entity = cx.entity().clone();

    let hud_line = if let Some(t) = telemetry {
        let mode_tag = if t.is_spacewarped {
            "Spacewarp 120Hz"
        } else {
            "Core 3DGS+Meshlet"
        };
        format!(
            "⚡ {} · {:.0} FPS · {:.2}ms · {} · {} splats · Boot {:.1}ms",
            tr_str(lang, "原生世界引擎", "Native World"),
            t.estimated_fps.max(1.0),
            t.render_us as f32 / 1000.0,
            mode_tag,
            t.visible_splats,
            t.boot_latency_ms
        )
    } else {
        tr_str(
            lang,
            "⚡ 正在本地蒸馏 .fbworld 3DGS 资产...",
            "⚡ Distilling local .fbworld 3DGS scene...",
        )
        .to_string()
    };

    div()
        .id("scenes-native-world-stage")
        .size_full()
        .relative()
        .bg(rgb(0x04060D))
        .overflow_hidden()
        .cursor_grab()
        .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, _, cx| {
            this.handle_native_world_pointer_down(f32::from(ev.position.x), f32::from(ev.position.y), false, cx);
        }))
        .on_mouse_down(MouseButton::Right, cx.listener(|this, ev: &MouseDownEvent, _, cx| {
            this.handle_native_world_pointer_down(f32::from(ev.position.x), f32::from(ev.position.y), true, cx);
        }))
        .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
            this.handle_native_world_pointer_move(f32::from(ev.position.x), f32::from(ev.position.y), cx);
        }))
        .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.handle_native_world_pointer_up(cx)))
        .on_mouse_up(MouseButton::Right, cx.listener(|this, _, _, cx| this.handle_native_world_pointer_up(cx)))
        .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, cx| this.handle_native_world_pointer_up(cx)))
        .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
            if this.is_stage_occluded() {
                return;
            }
            let delta_lines = match ev.delta {
                ScrollDelta::Pixels(p) => -f32::from(p.y) / 36.0,
                ScrollDelta::Lines(l) => -l.y,
            };
            if this.state.interaction_mode == fabushi_harness::scenes::SceneInteractionMode::Explore
                || this.native_world_stage.is_dragging()
            {
                this.handle_native_world_zoom(delta_lines, cx);
                cx.stop_propagation();
            } else {
                let dy = match ev.delta {
                    ScrollDelta::Pixels(p) => -f32::from(p.y),
                    ScrollDelta::Lines(l) => -l.y * 42.0,
                };
                if this.handle_stage_wheel_swipe(dy, cx) {
                    cx.stop_propagation();
                }
            }
        }))
        .when_some(current_img, |el, img_arc| {
            el.child(
                img(ImageSource::Render(img_arc))
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(ObjectFit::Cover),
            )
        })
        .when(ws.native_world_stage.current_image().is_none(), |el| {
            el.child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(10.0))
                    .child(div().text_size(px(30.0)).child(item.icon_emoji().to_string()))
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xF8FAFC))
                            .child(item.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(if err_msg.is_some() {
                                rgb(0xFCA5A5)
                            } else {
                                rgb(0x5EEAD4)
                            })
                            .child(err_msg.clone().unwrap_or_else(|| hud_line.clone())),
                    ),
            )
        })
        .child(
            // Bounds observer (zero AppKit calls, updates native render aspect cleanly)
            canvas(
                |bounds, _, _| bounds,
                move |bounds, _, _, cx| {
                    let w = f32::from(bounds.size.width);
                    let h = f32::from(bounds.size.height);
                    entity.update(cx, |this, _| {
                        this.latest_stage_height_px = h;
                        this.native_world_stage.set_viewport_size(w, h);
                    });
                },
            )
            .absolute()
            .inset_0(),
        )
        .child(
            // Sleek translucent top-left Native World Engine telemetry HUD
            div()
                .absolute()
                .top(px(12.0))
                .left(px(12.0))
                .px(px(11.0))
                .py(px(5.0))
                .rounded(px(999.0))
                .bg(rgba(0x050814CC))
                .border_1()
                .border_color(rgba(0x25F4EE55))
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .w(px(7.0))
                        .h(px(7.0))
                        .rounded_full()
                        .bg(rgb(0x25F4EE)),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xCCFBF1))
                        .child(hud_line),
                )
                .child(
                    div()
                        .id("scenes-native-hud-back-webgl-btn")
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(999.0))
                        .bg(rgba(0xFFFFFF14))
                        .hover(|s| s.bg(rgba(0xFFFFFF26)))
                        .cursor_pointer()
                        .text_size(px(10.0))
                        .text_color(rgb(0xE2E8F0))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_native_engine_mode(cx);
                        }))
                        .child(tr_str(lang, "切回 WebGL2", "WebGL2")),
                ),
        )
        .into_any_element()
}
