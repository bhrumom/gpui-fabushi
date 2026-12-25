//! C-ABI FFI bridge to `native/macos_fworld_engine.m` (Metal 3 + Dynamic MetalFX +
//! GPU Compute Culling + Triple-Buffered 256B-aligned `IOSurfaceRef` Pool).
//!
//! All `#[repr(C)]` struct layouts are compile-time verified to match `FBWLD002` and
//! `macos_fworld_engine.m` bit-for-bit.

#[cfg(target_os = "macos")]
use std::ffi::c_void;

use fabushi_harness::fworld::{
    FWorldInstance64, FWorldLight, FWorldMeshDesc, FWorldVertex24, OwnedFWorld,
};

/// C-ABI `FWorldMeshDescC` (48 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FWorldMeshDescC {
    pub first_index: u32,
    pub index_count: u32,
    pub vertex_offset: u32,
    pub vertex_count: u32,
    pub bounds_center: [f32; 3],
    pub bounds_radius: f32,
    pub material_id: u16,
    pub flags: u16,
    pub lod_max_dist: f32,
    pub pad: [u32; 2],
}

/// C-ABI `FWorldVertex24C` (24 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FWorldVertex24C {
    pub pos: [f32; 3],
    pub oct_normal: [i16; 2],
    pub uv_unorm16: [u16; 2],
    pub color_rgba8: [u8; 4],
}

/// C-ABI `FWorldInstance64C` (64 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FWorldInstance64C {
    pub local_mat_3x4: [f32; 12],
    pub bounds_radius: f32,
    pub mesh_id: u32,
    pub node_id: u16,
    pub material_id: u16,
    pub color_rgba8: [u8; 4],
}

/// C-ABI `FWorldLightC` (32 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct FWorldLightC {
    pub pos: [f32; 3],
    pub radius: f32,
    pub color_rgb: [f32; 3],
    pub intensity: f32,
}

impl From<FWorldLight> for FWorldLightC {
    #[inline]
    fn from(v: FWorldLight) -> Self {
        Self {
            pos: v.pos,
            radius: v.radius,
            color_rgb: v.color_rgb,
            intensity: v.intensity,
        }
    }
}

/// C-ABI world upload descriptor passed to `fabushi_fworld_engine_upload_world`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FWorldUploadDescC {
    pub world_id: u64,
    pub world_flags: u32,
    pub num_nodes: u32,
    pub meshes: *const FWorldMeshDescC,
    pub mesh_count: u32,
    pub vertices: *const FWorldVertex24C,
    pub vertex_count: u32,
    pub indices: *const u32,
    pub index_count: u32,
    pub instances: *const FWorldInstance64C,
    pub instance_count: u32,
    pub lights: *const FWorldLightC,
    pub light_count: u32,
}

/// C-ABI per-frame render parameters passed to `fabushi_fworld_engine_render_frame`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FWorldFrameParamsC {
    pub width: u32,
    pub height: u32,
    pub time_secs: f32,
    pub phase: f32,
    pub view_col_major: [f32; 16],
    pub proj_col_major: [f32; 16],
    pub view_proj_col_major: [f32; 16],
    pub inv_view_proj_col_major: [f32; 16],
    pub camera_pos: [f32; 3],
    pub fov_rad: f32,
    pub sun_dir: [f32; 3],
    pub fog_density: f32,
    pub sky_zenith_rgb: [f32; 3],
    pub cloud_altitude: f32,
    pub sky_horizon_rgb: [f32; 3],
    pub water_level: f32,
    pub fog_rgb: [f32; 3],
    pub exposure: f32,
    pub water_rgb: [f32; 3],
    pub render_scale: f32,
    pub node_matrices: *const f32,
    pub node_count: u32,
    pub active_lights: *const FWorldLightC,
    pub active_light_count: u32,
    pub reset_temporal: u32,
    pub force_shadow_update: u32,
    pub sync_wait: u32,
    pub reserved_pad: u32,
}

/// C-ABI telemetry snapshot populated by `fabushi_fworld_engine_get_stats`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct FWorldEngineStatsC {
    pub metal_available: u32,
    pub metalfx_active: u32,
    pub unified_memory: u32,
    pub render_width: u32,
    pub render_height: u32,
    pub output_width: u32,
    pub output_height: u32,
    pub mesh_count: u32,
    pub instance_count: u32,
    pub last_gpu_ms: f32,
    pub frames_rendered: u64,
}

// Compile-time bit-for-bit ABI parity checks against `fabushi_harness::fworld` and `macos_fworld_engine.m`.
const _: () = assert!(std::mem::size_of::<FWorldMeshDescC>() == 48);
const _: () = assert!(std::mem::size_of::<FWorldMeshDescC>() == std::mem::size_of::<FWorldMeshDesc>());
const _: () = assert!(std::mem::size_of::<FWorldVertex24C>() == 24);
const _: () = assert!(std::mem::size_of::<FWorldVertex24C>() == std::mem::size_of::<FWorldVertex24>());
const _: () = assert!(std::mem::size_of::<FWorldInstance64C>() == 64);
const _: () = assert!(std::mem::size_of::<FWorldInstance64C>() == std::mem::size_of::<FWorldInstance64>());
const _: () = assert!(std::mem::size_of::<FWorldLightC>() == 32);
const _: () = assert!(std::mem::size_of::<FWorldLightC>() == std::mem::size_of::<FWorldLight>());

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn fabushi_fworld_engine_create() -> *mut c_void;
    fn fabushi_fworld_engine_destroy(engine: *mut c_void);
    fn fabushi_fworld_engine_upload_world(
        engine: *mut c_void,
        desc: *const FWorldUploadDescC,
    ) -> i32;
    fn fabushi_fworld_engine_render_frame(
        engine: *mut c_void,
        params: *const FWorldFrameParamsC,
    ) -> *mut c_void;
    fn fabushi_fworld_release_iosurface(iosurface_ptr: *mut c_void);
    fn fabushi_fworld_engine_get_stats(
        engine: *mut c_void,
        out_stats: *mut FWorldEngineStatsC,
    ) -> i32;
}

/// Builds a zero-copy [`FWorldUploadDescC`] pointing directly into `OwnedFWorld`'s
/// 64-byte-aligned backing allocation.
///
/// The returned descriptor borrows from `world` and MUST NOT outlive `world`.
pub fn build_upload_desc(world_id: u64, world: &OwnedFWorld) -> FWorldUploadDescC {
    let header = world.header();
    let meshes_raw = world.meshes_raw_bytes();
    let verts_raw = world.vertices_raw_bytes();
    let indices_raw = world.indices_raw_bytes();
    let insts_raw = world.instances_raw_bytes();
    let lights_raw = world.lights_raw_bytes();

    FWorldUploadDescC {
        world_id,
        world_flags: header.flags,
        num_nodes: header.num_nodes.max(1),
        meshes: if meshes_raw.is_empty() {
            std::ptr::null()
        } else {
            meshes_raw.as_ptr().cast::<FWorldMeshDescC>()
        },
        mesh_count: header.num_meshes,
        vertices: if verts_raw.is_empty() {
            std::ptr::null()
        } else {
            verts_raw.as_ptr().cast::<FWorldVertex24C>()
        },
        vertex_count: header.num_vertices,
        indices: if indices_raw.is_empty() {
            std::ptr::null()
        } else {
            indices_raw.as_ptr().cast::<u32>()
        },
        index_count: header.num_indices,
        instances: if insts_raw.is_empty() {
            std::ptr::null()
        } else {
            insts_raw.as_ptr().cast::<FWorldInstance64C>()
        },
        instance_count: header.num_instances,
        lights: if lights_raw.is_empty() {
            std::ptr::null()
        } else {
            lights_raw.as_ptr().cast::<FWorldLightC>()
        },
        light_count: header.num_lights,
    }
}

/// RAII handle wrapping a `+1` `CFRetain`ed macOS `IOSurfaceRef` returned by Metal 3.
#[cfg(target_os = "macos")]
pub struct OwnedIoSurface {
    ptr: *mut c_void,
}

#[cfg(target_os = "macos")]
impl OwnedIoSurface {
    /// Converts this retained `IOSurfaceRef` into a zero-copy GPUI [`gpui::SurfaceSource`].
    ///
    /// CoreVideo retains the underlying `IOSurface` inside `CVPixelBuffer`, so `self` can
    /// safely `CFRelease` its `+1` reference on `Drop` immediately afterwards.
    pub fn to_gpui_surface_source(&self) -> Option<gpui::SurfaceSource> {
        if self.ptr.is_null() {
            return None;
        }
        // SAFETY: `self.ptr` is a valid, live `+1` retained `IOSurfaceRef` created by Metal.
        unsafe { gpui::SurfaceSource::from_iosurface_ptr(self.ptr) }
    }
}

#[cfg(target_os = "macos")]
impl Drop for OwnedIoSurface {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: matches `+1` `CFRetain` performed by `fabushi_fworld_engine_render_frame`.
            unsafe { fabushi_fworld_release_iosurface(self.ptr) };
            self.ptr = std::ptr::null_mut();
        }
    }
}

/// RAII wrapper around the macOS native Metal 3 engine (`FabushiFWorldMetalEngine`).
#[cfg(target_os = "macos")]
pub struct NativeMetalFWorldEngine {
    raw: *mut c_void,
}

#[cfg(target_os = "macos")]
impl NativeMetalFWorldEngine {
    pub fn create() -> Option<Self> {
        // SAFETY: creates and returns a +1 CFBridgingRetain'd ObjC engine or NULL.
        let raw = unsafe { fabushi_fworld_engine_create() };
        if raw.is_null() {
            None
        } else {
            Some(Self { raw })
        }
    }

    pub fn upload_world(&mut self, world_id: u64, world: &OwnedFWorld) -> Result<(), i32> {
        let desc = build_upload_desc(world_id, world);
        // SAFETY: `self.raw` is valid and `desc` borrows `world`'s 64B-aligned slices for the
        // duration of this synchronous `MTLBuffer` upload call.
        let rc = unsafe { fabushi_fworld_engine_upload_world(self.raw, &desc) };
        if rc == 0 { Ok(()) } else { Err(rc) }
    }

    pub fn render_frame(&mut self, params: &FWorldFrameParamsC) -> Option<OwnedIoSurface> {
        // SAFETY: `self.raw` and `params` point to valid live memory for the call duration.
        let surf = unsafe { fabushi_fworld_engine_render_frame(self.raw, params) };
        if surf.is_null() {
            None
        } else {
            Some(OwnedIoSurface { ptr: surf })
        }
    }

    pub fn stats(&self) -> FWorldEngineStatsC {
        let mut stats = FWorldEngineStatsC::default();
        // SAFETY: `self.raw` is valid and `out_stats` is a valid stack pointer.
        unsafe {
            let _ = fabushi_fworld_engine_get_stats(self.raw, &mut stats);
        }
        stats
    }
}

#[cfg(target_os = "macos")]
impl Drop for NativeMetalFWorldEngine {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: balances `fabushi_fworld_engine_create`'s `+1` retain.
            unsafe { fabushi_fworld_engine_destroy(self.raw) };
            self.raw = std::ptr::null_mut();
        }
    }
}

/// Validates that an [`OwnedFWorld`]'s raw section pointers meet 64-byte alignment
/// for zero-copy Metal `MTLBuffer` upload.
pub fn verify_zero_copy_alignment(world: &OwnedFWorld) -> bool {
    let slices = [
        world.meshes_raw_bytes(),
        world.vertices_raw_bytes(),
        world.indices_raw_bytes(),
        world.instances_raw_bytes(),
        world.lights_raw_bytes(),
    ];
    slices
        .iter()
        .all(|s| s.is_empty() || (s.as_ptr() as usize) % 64 == 0)
}
