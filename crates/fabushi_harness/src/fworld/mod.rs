#![forbid(unsafe_code)]
//! Canonical `.fworld` v2 (`FBWLD002`) binary world runtime loader, rig animator,
//! camera spline evaluator, `O(1)` spatial light grid, and bounded local/cloud cache.
//!
//! All data layouts match the locked `FBWLD002` little-endian 64-byte-aligned binary ABI
//! shared across the offline Three.js scene-graph compiler (`scripts/compile_fworld.mjs`),
//! native Metal 3 GPU-driven renderer (`macos_fworld_engine.m`), and cross-platform CPU
//! tile rasterizer.

pub mod camera_spline;
pub mod codec;
pub mod encoder;
pub mod format;
pub mod light_grid;
pub mod pod;
pub mod rig;
pub mod store;

#[cfg(test)]
mod tests;

pub use camera_spline::{
    CameraPose, mat4_from_row_major_3x4, mat4_from_trs_col_major, mat4_identity,
    mat4_mul_col_major, quat_normalize, quat_rotate_vec3, quat_slerp, sample_camera_pose,
};
pub use codec::{FWorldBuildInput, OwnedFWorld, encode_fworld_raw, encode_fworld_zstd};
pub use format::{
    AlignedWorldBytes, FBWORLD_ALIGNMENT, FBWORLD_DIR_BYTES, FBWORLD_DIR_ENTRY_COUNT,
    FBWORLD_FLAG_HAS_CLOUDS, FBWORLD_FLAG_HAS_GREAT_TURN, FBWORLD_FLAG_HAS_TRAIN,
    FBWORLD_FLAG_HAS_WATER, FBWORLD_HEADER_BYTES, FBWORLD_MAGIC, FBWORLD_MAX_COMPRESSED_BYTES,
    FBWORLD_MAX_DECOMPRESSED_BYTES, FBWORLD_VERSION, FWorldBookmark, FWorldCameraKey, FWorldError,
    FWorldHeader, FWorldInstance64, FWorldLight, FWorldManifest, FWorldManifestEntry,
    FWorldMaterialId, FWorldMeshDesc, FWorldMetaJson, FWorldNodeKeyframe, FWorldNodeTrackHeader,
    FWorldSectionEntry, FWorldVertex24, MATERIAL_COUNT, MESH_FLAG_ADDITIVE, MESH_FLAG_CAST_SHADOW,
    MESH_FLAG_DOUBLE_SIDED, MESH_FLAG_NO_CULL, MESH_FLAG_TRANSPARENT, NODE_TRACK_FLAG_GREAT_TURN,
    NODE_TRACK_FLAG_LOOP, NODE_TRACK_FLAG_TRAIN, SECTION_CAMERA_KEYS, SECTION_INDICES,
    SECTION_INSTANCES, SECTION_LIGHTS, SECTION_MESHES, SECTION_META_JSON, SECTION_NODE_TRACKS,
    SECTION_VERTICES, align_up_64, decode_oct_normal, encode_oct_normal, srgb_u8_to_linear,
};
pub use light_grid::{DEFAULT_LIGHT_GRID_CELL_SIZE, SpatialLightGrid};
pub use store::{
    BUILTIN_FWORLD_MANIFEST_JSON, DEFAULT_MAX_CACHED_RAM_BYTES, DEFAULT_MAX_CACHED_WORLDS,
    FWorldCacheStats, FWorldStore, builtin_fworld_manifest, default_market_worlds_search_dirs,
    validate_fworld_slug,
};
