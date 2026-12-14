//! Pure-local Fabushi Native 3D World Engine & AOT `.fbworld` Distiller.
//!
//! 100% local, zero cloud, zero video fallback:
//! - [`format`]: `.fbworld` v1 zero-copy 64-byte aligned binary archive (`FBWLD001`).
//! - [`mmap_store`]: persistent zero-copy LRU cache for `.fbworld` worlds, AOT perf profiles,
//!   and GPU shader binary archives under `~/.fabushi/world_cache/`.
//! - [`distiller`]: offline CPU `.fapp` workload profiler + `.fbworld` AOT compiler.
//! - [`gpu_kernel`]: meshlet frustum/cone culler, 16x16 tiled 3DGS rasterizer, 120Hz
//!   Depth-Warp Spacewarp reprojector, spatial hash radiance cache, PID DRS, and
//!   [`NativeWorldSession`] for zero-WebView GPUI rendering.
//! - [`metal_shaders`]: compilable Metal (MSL) and WebGPU (WGSL) compute/render kernels.

pub mod distiller;
mod distiller_synth;
pub mod format;
mod format_codec;
pub mod gpu_kernel;
mod math_kernel;
pub mod metal_shaders;
pub mod mmap_store;

#[cfg(test)]
mod tests;

pub use distiller::{
    DistillError, DistillResult, GovernorProfile, RawGaussianInput, RawTriangleMesh,
    RecommendedGovernorTier, ScenePerfProfile, distill_fapp_bytes, distill_fapp_dir,
    distill_mesh_and_splats, profile_scene_html,
};
pub use format::{
    AlignedWorldBytes, CameraKeyframe, FBWORLD_ALIGNMENT, FBWORLD_MAGIC, FBWORLD_VERSION,
    FEATURE_GAUSSIAN_SPLATS, FEATURE_MESHLETS, FEATURE_RADIANCE_GRID, FEATURE_SHADER_ARCHIVE,
    FEATURE_SNAPSHOT_COW, FEATURE_SPACEWARP_READY, FbWorldArchive, GAUSSIAN_SPLAT_BYTES,
    GaussianSplatChunk, MESHLET_CHUNK_BYTES, MeshletChunk, RADIANCE_CELL_BYTES, RadianceCell,
    SceneSnapshotMeta, ShaderArchiveSection, WorldFormatError, WorldHeader, f16_to_f32, f32_to_f16,
    hash_voxel_coord, pack_quat_smallest3, unpack_quat_smallest3,
};
pub use gpu_kernel::{
    CameraPose, DrsPidController, EARLY_TRANSMITTANCE_CUTOFF, FrustumPlanes, MeshletCullResult,
    NativeWorldSession, NativeWorldStats, RenderedWorldFrame, SPLAT_TILE_SIZE,
    SpatialRadianceCache, cull_meshlets, spacewarp_reproject,
};
pub use metal_shaders::{
    GAUSSIAN_SPLAT_TILE_MSL, GAUSSIAN_SPLAT_TILE_WGSL, MESHLET_CULL_MSL, MESHLET_CULL_WGSL,
    SHADER_CACHE_EPOCH, SPACEWARP_REPROJECT_MSL, SPACEWARP_REPROJECT_WGSL, ShaderBackendKind,
    ShaderKernelKind, ShaderProgramDescriptor, TEMPORAL_UPSCALER_MSL, TEMPORAL_UPSCALER_WGSL,
    VISIBILITY_BUFFER_MSL, VISIBILITY_BUFFER_WGSL, all_shader_descriptors,
    build_default_shader_archive_section, shader_cache_key, shader_entry_point, shader_source,
    shader_source_sha256,
};
pub use mmap_store::{
    DEFAULT_WORLD_DISK_CAP_BYTES, DEFAULT_WORLD_RAM_CAP_BYTES, WORLD_CACHE_REL_DIR,
    WorldCacheTelemetry, WorldEngineStore, WorldStoreConfig, WorldStoreError, validate_cache_key,
};
