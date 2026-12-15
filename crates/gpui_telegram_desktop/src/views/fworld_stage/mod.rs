//! True Native `.fworld` v2 (`FBWLD002`) 3D Stage Engine for Fabushi Desktop.
//!
//! - **macOS**: GPU-driven Metal 3 engine (`native/macos_fworld_engine.m`) with GPU compute
//!   frustum & screen-size culling, 1024x1024 hardware PCF shadows, 24-material procedural PBR,
//!   atmospheric sky + 8-step volumetric clouds, half-res Dual-Kawase bloom, dynamic
//!   `MTLFXTemporalScaler` (`0.72x -> 1.0x`), and triple-buffered zero-copy `IOSurfaceRef`
//!   composited directly via `gpui::surface`.
//! - **Linux / Windows**: Parallel tile-binned software rasterizer (`cpu_raster.rs`) rendering
//!   the exact same extracted `.fworld` geometry into pooled BGRA8 `RenderImage` frames (with
//!   PNG snapshot verification support).

pub mod camera;
pub mod cpu_raster;
pub mod ffi;
pub mod stage_engine;

pub use camera::{FWorldCameraController, FWorldCameraMode, FWorldMoveKeys, mat4_invert_col_major};
pub use cpu_raster::{
    CpuRasterConfig, CpuRasterStats, render_fworld_frame_bgra, render_fworld_frame_rgba,
    render_fworld_snapshot_png, render_fworld_snapshot_png_with_pose,
};
pub use ffi::{
    FWorldEngineStatsC, FWorldFrameParamsC, FWorldInstance64C, FWorldLightC, FWorldMeshDescC,
    FWorldUploadDescC, FWorldVertex24C, build_upload_desc, verify_zero_copy_alignment,
};
pub use stage_engine::{FWorldStageEngine, FWorldStageTelemetry, compute_inverse_view_proj};
