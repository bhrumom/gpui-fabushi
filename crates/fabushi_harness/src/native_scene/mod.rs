//! Pre-Baked Zero-Copy Binary 3D Scene Bundle (`.fbscene` v1), Deterministic `O(1)` Spatial
//! Hash Light Grid, Persistent `~/.fabushi/cache/native_scenes/` Store, and Short-Video Hardware
//! Twin -> Live 120Hz Native 3D VSync-Atomic Pose Handoff (`fabushi_harness::native_scene`).

#![forbid(unsafe_code)]

pub mod bundle_codec;
pub mod bundle_format;
mod bundle_owned;
pub mod cache_store;
pub mod pose_handoff;
pub mod spatial_light_grid;
pub mod texture_baker;
pub mod tour_spline;
pub mod world_baker;
mod world_baker_variants;
pub mod world_primitives;

#[cfg(test)]
mod tests;

pub use bundle_codec::{
    FbsceneHeaderInfo, NativeSceneBakeOutput, OwnedNativeSceneBundle, ZeroCopySceneView,
    encode_fbscene_bundle, parse_fbscene_zero_copy,
};
pub use bundle_format::{
    AlignedSceneBytes, BakedTexelFormat, BakedTextureDescriptor, BakedTextureImage,
    BakedTextureKind, BakedTextureSection, FBSCENE_ALIGNMENT, FBSCENE_FLAG_HAS_GREAT_TURN,
    FBSCENE_FLAG_HAS_LIGHT_GRID, FBSCENE_FLAG_HAS_TEXTURES, FBSCENE_FLAG_TOUR_LOOPS,
    FBSCENE_FORMAT_VERSION, FBSCENE_HEADER_BYTES, FBSCENE_MAGIC, InstanceBatchRecord, LOD_MASK_ALL,
    LOD_MASK_FAR, LOD_MASK_MID, LOD_MASK_NEAR, MAX_FBSCENE_BUNDLE_BYTES, MaterialKind,
    NativeSceneMetadata, PackedVertex32, SceneAnchorBookmark, SceneBundleError, SceneSectionKind,
    SectionDirectoryEntry, SubmeshRange, align_up, decode_oct_normal, decode_uv_unorm16,
    encode_oct_normal, encode_uv_unorm16, f16_bits_to_f32, f32_to_f16_bits,
};
pub use cache_store::{
    DEFAULT_NATIVE_SCENE_DISK_MAX_BYTES, DEFAULT_NATIVE_SCENE_DISK_MAX_ENTRIES,
    DEFAULT_NATIVE_SCENE_RAM_MAX_BYTES, DEFAULT_NATIVE_SCENE_RAM_MAX_ENTRIES,
    NATIVE_SCENE_BAKER_EPOCH, NATIVE_SCENE_CACHE_REL_DIR, NativeSceneCacheLimits,
    NativeSceneCacheStore, sanitize_native_scene_cache_key,
};
pub use pose_handoff::{
    DEFAULT_RAPID_FLICK_WINDOW_MS, DEFAULT_SETTLE_THRESHOLD_MS, HandoffTriggerReason,
    PlaybackTrack, UserTakeoverSignal, VideoTwinHandoffConfig, VideoTwinHandoffController,
    VideoTwinHandoffSnapshot,
};
pub use spatial_light_grid::{PointLightSample, SpatialLightGrid};
pub use tour_spline::{
    CameraPose, CameraTourKeyframe, CameraTourSpline, PoseDelta, look_at_rh_quat, normalize_quat,
    quat_dot, quat_slerp_shortest,
};
pub use world_baker::{
    FLAGSHIP_NATIVE_3D_SLUGS, WORLD_SLICES_XXL_COUNTRIES, bake_flagship_native_scene,
    bake_native_scene_from_fapp_bytes, bake_native_scene_from_fapp_path, canonical_flagship_slug,
    is_native_3d_flagship_slug, world_slices_xxl_great_turn_phase, world_slices_xxl_train_arc_pos,
    world_slices_xxl_viaduct_track,
};
