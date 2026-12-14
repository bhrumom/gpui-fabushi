//! C-ABI FFI definitions and safe RAII wrappers for `native/macos_native_3d_engine.m`
//! (Native Metal 3 / dynamic MetalFX / Memoryless TBDR / GPU Compute Culling + AVFoundation
//! VideoToolbox `32BGRA` `IOSurface` decoder).

use fabushi_harness::native_scene::{
    BakedTextureKind, InstanceBatchRecord, OwnedNativeSceneBundle, PackedVertex32, PointLightSample,
    SubmeshRange,
};

#[cfg(target_os = "macos")]
use std::ffi::c_void;
#[cfg(target_os = "macos")]
use std::path::Path;
#[cfg(target_os = "macos")]
use std::ptr::NonNull;

/// Frame flag bit 0: reset temporal MetalFX, SSR, and volumetric cloud history (camera cut / first frame).
pub const FRAME_FLAG_CAMERA_CUT_RESET: u32 = 1 << 0;
/// Frame flag bit 1: enable runtime-probed `MTLFXTemporalScaler` hardware upscaling (`0.67x -> 1.0x`).
pub const FRAME_FLAG_ENABLE_METALFX: u32 = 1 << 1;
/// Frame flag bit 2: `InstanceBatchRecord.model_cols_3x4` stores row-major `3x4` `[r0, r1, r2]`.
pub const FRAME_FLAG_MATRIX_ROW_MAJOR: u32 = 1 << 2;
/// Frame flag bit 3: enable previous-frame reprojected water Screen-Space Reflections.
pub const FRAME_FLAG_ENABLE_SSR: u32 = 1 << 3;
/// Frame flag bit 4: enable quarter-res temporal reprojected 8-step volumetric cumulus cloud deck.
pub const FRAME_FLAG_ENABLE_CLOUDS: u32 = 1 << 4;
/// Frame flag bit 5: enable Dual-Kawase bloom pyramid + ACES filmic composite.
pub const FRAME_FLAG_ENABLE_BLOOM: u32 = 1 << 5;

/// Submesh flag bit 0: double-sided shading.
pub const MESH_FLAG_DOUBLE_SIDED: u32 = 1 << 0;
/// Submesh flag bit 1: water SSR surface.
pub const MESH_FLAG_WATER_SSR: u32 = 1 << 1;
/// Submesh flag bit 2: participates in `world-slices-xxl` Great-Turn world inversion.
pub const MESH_FLAG_GREAT_TURN: u32 = 1 << 2;

/// 32-byte packed GPU vertex matching `PackedVertex32` and MSL `MslPackedVertex32` bit-for-bit.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FabushiNativeVertex32 {
    pub pos: [f32; 3],
    pub oct_normal_snorm16: [i16; 2],
    pub uv_unorm16: [u16; 2],
    pub albedo_rgba8: [u8; 4],
    pub rough_metal_ao_mat: [u8; 4],
    pub pad: u32,
}

const _: () = assert!(std::mem::size_of::<FabushiNativeVertex32>() == 32);
const _: () = assert!(std::mem::size_of::<PackedVertex32>() == 32);

impl From<PackedVertex32> for FabushiNativeVertex32 {
    #[inline]
    fn from(v: PackedVertex32) -> Self {
        Self {
            pos: v.pos,
            oct_normal_snorm16: v.oct_normal_snorm16,
            uv_unorm16: v.uv_f16_or_unorm16,
            albedo_rgba8: v.albedo_rgba8,
            rough_metal_ao_mat: v.rough_metal_ao_mat,
            pad: v.pad,
        }
    }
}

/// 64-byte GPU instance record matching `InstanceBatchRecord` and MSL `MslInstance64` bit-for-bit.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FabushiNativeInstance64 {
    pub model_3x4: [f32; 12],
    pub color_rgba8: [u8; 4],
    pub uniform_scale: f32,
    pub bounding_radius: f32,
    pub mesh_id: u16,
    pub material_kind: u8,
    pub lod_mask: u8,
}

const _: () = assert!(std::mem::size_of::<FabushiNativeInstance64>() == 64);
const _: () = assert!(std::mem::size_of::<InstanceBatchRecord>() == 64);

impl From<InstanceBatchRecord> for FabushiNativeInstance64 {
    #[inline]
    fn from(inst: InstanceBatchRecord) -> Self {
        Self {
            model_3x4: inst.model_cols_3x4,
            color_rgba8: inst.color_rgba8,
            uniform_scale: inst.uniform_scale,
            bounding_radius: inst.bounding_radius,
            mesh_id: inst.mesh_id,
            material_kind: inst.material_kind,
            lod_mask: inst.lod_mask,
        }
    }
}

/// 32-byte GPU submesh indirect-draw descriptor matching MSL `MslMeshRange`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FabushiNativeMeshRange {
    pub index_offset: u32,
    pub index_count: u32,
    pub base_vertex: i32,
    pub instance_out_base: u32,
    pub instance_capacity: u32,
    pub default_material_kind: u32,
    pub flags: u32,
    pub reserved: u32,
}

const _: () = assert!(std::mem::size_of::<FabushiNativeMeshRange>() == 32);

impl FabushiNativeMeshRange {
    pub fn from_submesh(
        sub: &SubmeshRange,
        instance_capacity: u32,
        has_great_turn: bool,
    ) -> Self {
        let mut flags = MESH_FLAG_DOUBLE_SIDED;
        if sub.material_kind as u8 == 4 {
            flags |= MESH_FLAG_WATER_SSR;
        }
        if has_great_turn && sub.material_kind as u8 != 9 {
            flags |= MESH_FLAG_GREAT_TURN;
        }
        Self {
            index_offset: sub.first_index,
            index_count: sub.index_count,
            // `SceneMeshBuilder::push_submesh` already adds `vertex_offset` into global `indices`.
            base_vertex: 0,
            instance_out_base: 0,
            instance_capacity: instance_capacity.max(1),
            default_material_kind: u32::from(sub.material_kind as u8),
            flags,
            reserved: 0,
        }
    }
}

/// 32-byte point light uniform matching `PointLightSample` and MSL `MslPointLight`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FabushiNativePointLight {
    pub pos_radius: [f32; 4],
    pub color_intensity: [f32; 4],
}

const _: () = assert!(std::mem::size_of::<FabushiNativePointLight>() == 32);
const _: () = assert!(std::mem::size_of::<PointLightSample>() == 32);

impl From<PointLightSample> for FabushiNativePointLight {
    #[inline]
    fn from(light: PointLightSample) -> Self {
        Self {
            pos_radius: [light.pos[0], light.pos[1], light.pos[2], light.radius],
            color_intensity: [
                light.color_rgb[0],
                light.color_rgb[1],
                light.color_rgb[2],
                light.intensity,
            ],
        }
    }
}

/// 592-byte 16-byte-aligned per-frame uniform block matching C `FabushiNativeFrameUniforms`
/// and Metal `MslFrameUniforms` bit-for-bit.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FabushiNativeFrameUniforms {
    pub view_proj: [f32; 16],
    pub unjittered_view_proj: [f32; 16],
    pub prev_view_proj: [f32; 16],
    pub inv_view_proj: [f32; 16],
    pub frustum_planes: [[f32; 4]; 6],
    pub camera_pos_time: [f32; 4],
    pub sun_dir_elev: [f32; 4],
    pub sun_color_turn: [f32; 4],
    pub fog_sky_params: [f32; 4],
    pub lod_jitter_params: [f32; 4],
    pub resolution_params: [f32; 4],
    pub point_lights: [FabushiNativePointLight; 4],
    pub counts_flags: [u32; 4],
}

const _: () = assert!(std::mem::size_of::<FabushiNativeFrameUniforms>() == 592);

/// Borrowed zero-copy scene upload descriptor pointing directly into 64-byte-aligned `.fbscene`
/// sections inside [`OwnedNativeSceneBundle`].
#[repr(C)]
pub struct FabushiNativeSceneUploadDesc {
    pub vertices: *const FabushiNativeVertex32,
    pub vertex_count: u32,
    pub vertices_page_aligned_nocopy: u32,
    pub indices: *const u32,
    pub index_count: u32,
    pub indices_page_aligned_nocopy: u32,
    pub instances: *const FabushiNativeInstance64,
    pub instance_count: u32,
    pub instances_page_aligned_nocopy: u32,
    pub meshes: *const FabushiNativeMeshRange,
    pub mesh_count: u32,
    pub seed_tex_rgba8: *const u8,
    pub seed_tex_width: u32,
    pub seed_tex_height: u32,
    pub cumulus_tex_rgba8: *const u8,
    pub cumulus_tex_width: u32,
    pub cumulus_tex_height: u32,
}

/// Real-time GPU / CPU native 3D telemetry snapshot.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FabushiNative3DTelemetry {
    pub output_width: u32,
    pub output_height: u32,
    pub internal_width: u32,
    pub internal_height: u32,
    pub visible_instances: u32,
    pub lod0_instances: u32,
    pub lod1_instances: u32,
    pub lod2_instances: u32,
    pub metalfx_active: u32,
    pub memoryless_depth_active: u32,
    pub binary_archive_hit: u32,
    pub zero_copy_uma_buffers: u32,
    pub last_cpu_encode_ms: f32,
    pub last_gpu_frame_ms: f32,
    pub rendered_frames: u64,
}

/// Builds the normalized [`FabushiNativeMeshRange`] table and per-mesh instance capacities for `bundle`.
pub fn build_mesh_ranges_for_bundle(bundle: &OwnedNativeSceneBundle) -> Vec<FabushiNativeMeshRange> {
    let meta = bundle.metadata();
    let submeshes = &meta.submeshes;
    if submeshes.is_empty() {
        return Vec::new();
    }
    let mut per_mesh_counts = vec![0u32; submeshes.len()];
    let inst_count = bundle.instance_count();
    for idx in 0..inst_count {
        if let Some(inst) = bundle.read_instance(idx) {
            if let Some(slot) = per_mesh_counts.get_mut(usize::from(inst.mesh_id)) {
                *slot = slot.saturating_add(1);
            }
        }
    }
    submeshes
        .iter()
        .enumerate()
        .map(|(i, sub)| {
            let cap = per_mesh_counts.get(i).copied().unwrap_or(0).max(1);
            FabushiNativeMeshRange::from_submesh(sub, cap, meta.has_great_turn)
        })
        .collect()
}

/// Extracts borrowed `(rgba8_slice, width, height)` for a pre-baked texture role from `bundle`.
pub fn extract_baked_texture_mip0(
    bundle: &OwnedNativeSceneBundle,
    kind: BakedTextureKind,
) -> Option<(&[u8], u32, u32)> {
    for (idx, desc) in bundle.texture_descriptors().iter().enumerate() {
        if desc.kind == kind {
            let bytes = bundle.texture_mip_bytes(idx, 0)?;
            let w = u32::from(desc.width);
            let h = u32::from(desc.height);
            let expected = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
            if w > 0 && h > 0 && bytes.len() == expected {
                return Some((bytes, w, h));
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn fabushi_native_3d_create(cache_path_utf8: *const u8, cache_path_len: usize) -> *mut c_void;
    fn fabushi_native_3d_destroy(engine_ptr: *mut c_void);
    fn fabushi_native_3d_set_prefer_metalfx(engine_ptr: *mut c_void, enable: bool);
    fn fabushi_native_3d_load_scene(
        engine_ptr: *mut c_void,
        desc: *const FabushiNativeSceneUploadDesc,
    ) -> bool;
    fn fabushi_native_3d_render_frame(
        engine_ptr: *mut c_void,
        uniforms: *const FabushiNativeFrameUniforms,
        output_width: u32,
        output_height: u32,
    ) -> *mut c_void;
    fn fabushi_native_3d_get_telemetry(
        engine_ptr: *mut c_void,
        out_telemetry: *mut FabushiNative3DTelemetry,
    );
    fn fabushi_native_3d_readback_bgra(
        engine_ptr: *mut c_void,
        dst_buf: *mut u8,
        byte_capacity: usize,
    ) -> bool;
    fn fabushi_native_3d_device_supports_metalfx() -> bool;

    fn fabushi_iosurface_release(iosurface_ptr: *mut c_void);
    fn fabushi_iosurface_get_width(iosurface_ptr: *const c_void) -> u32;
    fn fabushi_iosurface_get_height(iosurface_ptr: *const c_void) -> u32;

    fn fabushi_video_twin_create() -> *mut c_void;
    fn fabushi_video_twin_destroy(player_ptr: *mut c_void);
    fn fabushi_video_twin_open(
        player_ptr: *mut c_void,
        url_utf8: *const u8,
        url_len: usize,
    ) -> bool;
    fn fabushi_video_twin_play(player_ptr: *mut c_void);
    fn fabushi_video_twin_pause(player_ptr: *mut c_void);
    fn fabushi_video_twin_seek(player_ptr: *mut c_void, seconds: f64);
    fn fabushi_video_twin_copy_frame(
        player_ptr: *mut c_void,
        out_time_secs: *mut f64,
        out_width: *mut u32,
        out_height: *mut u32,
    ) -> *mut c_void;
}

/// RAII `+1` retained macOS `IOSurfaceRef` (`kCVPixelFormatType_32BGRA`) ready to wrap into a
/// zero-copy [`gpui::SurfaceSource`] without copying a single pixel byte.
#[cfg(target_os = "macos")]
#[derive(Debug)]
pub struct RetainedNativeIoSurface {
    ptr: NonNull<c_void>,
    width: u32,
    height: u32,
}

#[cfg(target_os = "macos")]
unsafe impl Send for RetainedNativeIoSurface {}
#[cfg(target_os = "macos")]
unsafe impl Sync for RetainedNativeIoSurface {}

#[cfg(target_os = "macos")]
impl RetainedNativeIoSurface {
    /// Adopts ownership of a `+1` retained `IOSurfaceRef` returned by C FFI.
    ///
    /// # Safety
    /// `raw` must be null or a valid `+1` `CFRetain`ed `IOSurfaceRef`.
    pub unsafe fn from_retained_raw(raw: *mut c_void) -> Option<Self> {
        let ptr = NonNull::new(raw)?;
        let (width, height) = unsafe {
            (
                fabushi_iosurface_get_width(ptr.as_ptr()),
                fabushi_iosurface_get_height(ptr.as_ptr()),
            )
        };
        if width == 0 || height == 0 {
            unsafe {
                fabushi_iosurface_release(ptr.as_ptr());
            }
            return None;
        }
        Some(Self { ptr, width, height })
    }

    #[inline]
    pub fn as_ptr(&self) -> *mut c_void {
        self.ptr.as_ptr()
    }

    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Wraps this `32BGRA` `IOSurfaceRef` directly into GPUI's Metal-backed [`gpui::SurfaceSource`]
    /// with zero CPU copies.
    pub fn to_gpui_surface_source(&self) -> Option<gpui::SurfaceSource> {
        unsafe { gpui::SurfaceSource::from_iosurface_ptr(self.ptr.as_ptr()) }
    }
}

#[cfg(target_os = "macos")]
impl Drop for RetainedNativeIoSurface {
    fn drop(&mut self) {
        unsafe {
            fabushi_iosurface_release(self.ptr.as_ptr());
        }
    }
}

/// Safe RAII handle to the macOS Native Metal 3 / MetalFX / Memoryless TBDR 3D Engine.
#[cfg(target_os = "macos")]
pub struct MacNative3DEngine {
    ptr: NonNull<c_void>,
}

#[cfg(target_os = "macos")]
unsafe impl Send for MacNative3DEngine {}

#[cfg(target_os = "macos")]
impl MacNative3DEngine {
    pub fn new(binary_archive_cache_path: Option<&Path>) -> Option<Self> {
        let path_str = binary_archive_cache_path.and_then(|p| p.to_str());
        let (p_ptr, p_len) = match path_str {
            Some(s) if !s.is_empty() => (s.as_ptr(), s.len()),
            _ => (std::ptr::null(), 0),
        };
        let raw = unsafe { fabushi_native_3d_create(p_ptr, p_len) };
        let ptr = NonNull::new(raw)?;
        Some(Self { ptr })
    }

    pub fn device_supports_metalfx() -> bool {
        unsafe { fabushi_native_3d_device_supports_metalfx() }
    }

    pub fn set_prefer_metalfx(&mut self, enable: bool) {
        unsafe {
            fabushi_native_3d_set_prefer_metalfx(self.ptr.as_ptr(), enable);
        }
    }

    /// Uploads zero-copy `.fbscene` 64B-aligned vertex, index, instance, mesh-range, and baked
    /// texture slices from `bundle` into shared Apple Silicon UMA `MTLBuffer`s / `MTLTexture`s.
    pub fn load_bundle(&mut self, bundle: &OwnedNativeSceneBundle) -> bool {
        let mesh_ranges = build_mesh_ranges_for_bundle(bundle);
        let vert_bytes = bundle.vertices_raw_bytes();
        let idx_bytes = bundle.indices_raw_bytes();
        let inst_bytes = bundle.instances_raw_bytes();

        let (seed_ptr, seed_w, seed_h) =
            match extract_baked_texture_mip0(bundle, BakedTextureKind::SeedNoise2D) {
                Some((b, w, h)) => (b.as_ptr(), w, h),
                None => (std::ptr::null(), 0, 0),
            };
        let (cum_ptr, cum_w, cum_h) =
            match extract_baked_texture_mip0(bundle, BakedTextureKind::CumulusVolume3DAtlas) {
                Some((b, w, h)) => (b.as_ptr(), w, h),
                None => (std::ptr::null(), 0, 0),
            };

        let desc = FabushiNativeSceneUploadDesc {
            vertices: vert_bytes.as_ptr().cast::<FabushiNativeVertex32>(),
            vertex_count: bundle.vertex_count() as u32,
            vertices_page_aligned_nocopy: 0,
            indices: idx_bytes.as_ptr().cast::<u32>(),
            index_count: bundle.index_count() as u32,
            indices_page_aligned_nocopy: 0,
            instances: inst_bytes.as_ptr().cast::<FabushiNativeInstance64>(),
            instance_count: bundle.instance_count() as u32,
            instances_page_aligned_nocopy: 0,
            meshes: mesh_ranges.as_ptr(),
            mesh_count: mesh_ranges.len() as u32,
            seed_tex_rgba8: seed_ptr,
            seed_tex_width: seed_w,
            seed_tex_height: seed_h,
            cumulus_tex_rgba8: cum_ptr,
            cumulus_tex_width: cum_w,
            cumulus_tex_height: cum_h,
        };
        unsafe { fabushi_native_3d_load_scene(self.ptr.as_ptr(), &desc) }
    }

    pub fn render_frame(
        &mut self,
        uniforms: &FabushiNativeFrameUniforms,
        output_width: u32,
        output_height: u32,
    ) -> Option<RetainedNativeIoSurface> {
        let raw_surf = unsafe {
            fabushi_native_3d_render_frame(
                self.ptr.as_ptr(),
                uniforms,
                output_width,
                output_height,
            )
        };
        unsafe { RetainedNativeIoSurface::from_retained_raw(raw_surf) }
    }

    pub fn telemetry(&self) -> FabushiNative3DTelemetry {
        let mut out = FabushiNative3DTelemetry::default();
        unsafe {
            fabushi_native_3d_get_telemetry(self.ptr.as_ptr(), &mut out);
        }
        out
    }

    pub fn readback_bgra(&self, width: u32, height: u32) -> Option<Vec<u8>> {
        let byte_len = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if byte_len == 0 {
            return None;
        }
        let mut buf = vec![0u8; byte_len];
        let ok = unsafe {
            fabushi_native_3d_readback_bgra(self.ptr.as_ptr(), buf.as_mut_ptr(), buf.len())
        };
        if ok { Some(buf) } else { None }
    }
}

#[cfg(target_os = "macos")]
impl Drop for MacNative3DEngine {
    fn drop(&mut self) {
        unsafe {
            fabushi_native_3d_destroy(self.ptr.as_ptr());
        }
    }
}

/// Decoded hardware video-twin frame + presentation timestamp from `AVPlayerItemVideoOutput`.
#[cfg(target_os = "macos")]
pub struct MacVideoTwinFrame {
    pub surface: Option<RetainedNativeIoSurface>,
    pub timestamp_secs: f32,
    pub width: u32,
    pub height: u32,
}

/// Safe RAII wrapper around `FabushiVideoTwinPlayer` (`AVFoundation` / `VideoToolbox` -> `IOSurface`).
#[cfg(target_os = "macos")]
pub struct MacVideoTwinPlayer {
    ptr: NonNull<c_void>,
}

#[cfg(target_os = "macos")]
unsafe impl Send for MacVideoTwinPlayer {}

#[cfg(target_os = "macos")]
impl MacVideoTwinPlayer {
    pub fn new() -> Option<Self> {
        let raw = unsafe { fabushi_video_twin_create() };
        NonNull::new(raw).map(|ptr| Self { ptr })
    }

    pub fn open_url_or_path(&mut self, url_or_path: &str) -> bool {
        let trimmed = url_or_path.trim();
        if trimmed.is_empty() {
            return false;
        }
        unsafe { fabushi_video_twin_open(self.ptr.as_ptr(), trimmed.as_ptr(), trimmed.len()) }
    }

    pub fn play(&mut self) {
        unsafe {
            fabushi_video_twin_play(self.ptr.as_ptr());
        }
    }

    pub fn pause(&mut self) {
        unsafe {
            fabushi_video_twin_pause(self.ptr.as_ptr());
        }
    }

    pub fn seek_seconds(&mut self, seconds: f64) {
        unsafe {
            fabushi_video_twin_seek(self.ptr.as_ptr(), seconds);
        }
    }

    pub fn poll_frame(&mut self) -> MacVideoTwinFrame {
        let mut t_secs = 0.0f64;
        let mut width = 0u32;
        let mut height = 0u32;
        let raw_surf = unsafe {
            fabushi_video_twin_copy_frame(
                self.ptr.as_ptr(),
                &mut t_secs,
                &mut width,
                &mut height,
            )
        };
        let surface = unsafe { RetainedNativeIoSurface::from_retained_raw(raw_surf) };
        let clean_t = if t_secs.is_finite() && t_secs >= 0.0 {
            t_secs as f32
        } else {
            0.0
        };
        MacVideoTwinFrame {
            surface,
            timestamp_secs: clean_t,
            width,
            height,
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for MacVideoTwinPlayer {
    fn drop(&mut self) {
        unsafe {
            fabushi_video_twin_destroy(self.ptr.as_ptr());
        }
    }
}
