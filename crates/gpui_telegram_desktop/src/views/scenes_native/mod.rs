//! Zero-WebView Native 3D Metal 3 / Dynamic MetalFX / Memoryless TBDR 120Hz Stage Engine
//! & Hardware `AVFoundation` / `VideoToolbox` Zero-Copy `32BGRA` `IOSurface` Twin Host.
//!
//! Eliminates `WKWebView` / `CEF` / JavaScript / WebGL2 overhead for `.fbscene` 3D worlds:
//! - **macOS**: Single shared viewport `FabushiNative3DEngine` (`native/macos_native_3d_engine.m`)
//!   with Triple-Buffered `32BGRA` `IOSurface` -> zero-copy `gpui::surface(...)`, Apple Silicon
//!   `MTLStorageModeMemoryless` Tile-SRAM depth, GPU Compute Gribb-Hartmann frustum culling + 3-tier
//!   distance material LOD, runtime-probed `MTLFXTemporalScaler` (`0.67x -> 1.0x`), persistent
//!   `MTLBinaryArchive`, and `FabushiVideoTwinPlayer` hardware VideoToolbox `IOSurface` twin.
//! - **Linux / Windows**: `CpuTileNative3DRasterizer` fast `16x16` tile-binned BGRA8 software 3D
//!   engine rendering real shaded frames directly into a pooled `gpui::RenderImage`.

pub mod camera_rig;
pub mod cpu_raster;
pub mod ffi;
pub mod stage_engine;

pub use camera_rig::{
    CameraKeyCommandOutcome, HeldMoveKeys, Native3DCameraRig, NativeCameraMode,
    extract_metal_frustum_planes, halton_sequence, invert_mat4_col_major,
};
pub use cpu_raster::CpuTileNative3DRasterizer;
pub use ffi::{
    FRAME_FLAG_CAMERA_CUT_RESET, FRAME_FLAG_ENABLE_BLOOM, FRAME_FLAG_ENABLE_CLOUDS,
    FRAME_FLAG_ENABLE_METALFX, FRAME_FLAG_ENABLE_SSR, FRAME_FLAG_MATRIX_ROW_MAJOR,
    FabushiNative3DTelemetry, FabushiNativeFrameUniforms, FabushiNativeInstance64,
    FabushiNativeMeshRange, FabushiNativePointLight, FabushiNativeSceneUploadDesc,
    FabushiNativeVertex32, MESH_FLAG_DOUBLE_SIDED, MESH_FLAG_GREAT_TURN, MESH_FLAG_WATER_SSR,
    build_mesh_ranges_for_bundle, extract_baked_texture_mip0,
};
pub use stage_engine::{
    METAL_BINARY_ARCHIVE_REL_PATH, Native3DBackendKind, Native3DStageEngine, Native3DStageSnapshot,
    is_native_3d_scene_candidate, resolve_metal_binary_archive_path,
};

#[cfg(target_os = "macos")]
pub use ffi::{MacNative3DEngine, MacVideoTwinFrame, MacVideoTwinPlayer, RetainedNativeIoSurface};
