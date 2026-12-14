//! Real, compilable Metal Shading Language (MSL) and WebGPU Shading Language (WGSL)
//! compute/render kernels for the Fabushi Native World Engine, plus deterministic
//! pipeline binary archive hashing (`MTLBinaryArchive` / `VkPipelineCache`).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::format::ShaderArchiveSection;

/// Shader compiler epoch salted into persistent binary pipeline cache keys.
pub const SHADER_CACHE_EPOCH: &str = "fbworld-shaders-v1";

/// GPU kernel catalog shipped with the Fabushi Native World Engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShaderKernelKind {
    MeshletCull,
    VisibilityBuffer,
    GaussianSplatTile,
    SpacewarpReproject,
    TemporalUpscaler,
}

/// Target GPU shading language backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShaderBackendKind {
    Metal,
    Wgsl,
}

impl ShaderBackendKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Metal => "metal",
            Self::Wgsl => "wgsl",
        }
    }
}

/// Metadata + verified source text for a single GPU kernel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderProgramDescriptor {
    pub kind: ShaderKernelKind,
    pub backend: ShaderBackendKind,
    pub entry_point: &'static str,
    pub source: &'static str,
    pub source_sha256: String,
}

/// Returns the canonical GPU compute entry point name for `kind`.
pub const fn shader_entry_point(kind: ShaderKernelKind) -> &'static str {
    match kind {
        ShaderKernelKind::MeshletCull => "fabushi_meshlet_cull",
        ShaderKernelKind::VisibilityBuffer => "fabushi_visbuf_raster",
        ShaderKernelKind::GaussianSplatTile => "fabushi_gsplat_tile_raster",
        ShaderKernelKind::SpacewarpReproject => "fabushi_spacewarp_reproject",
        ShaderKernelKind::TemporalUpscaler => "fabushi_temporal_upscale",
    }
}

/// Returns the shader source string for `(kind, backend)`.
pub const fn shader_source(kind: ShaderKernelKind, backend: ShaderBackendKind) -> &'static str {
    match (kind, backend) {
        (ShaderKernelKind::MeshletCull, ShaderBackendKind::Metal) => MESHLET_CULL_MSL,
        (ShaderKernelKind::VisibilityBuffer, ShaderBackendKind::Metal) => VISIBILITY_BUFFER_MSL,
        (ShaderKernelKind::GaussianSplatTile, ShaderBackendKind::Metal) => GAUSSIAN_SPLAT_TILE_MSL,
        (ShaderKernelKind::SpacewarpReproject, ShaderBackendKind::Metal) => SPACEWARP_REPROJECT_MSL,
        (ShaderKernelKind::TemporalUpscaler, ShaderBackendKind::Metal) => TEMPORAL_UPSCALER_MSL,
        (ShaderKernelKind::MeshletCull, ShaderBackendKind::Wgsl) => MESHLET_CULL_WGSL,
        (ShaderKernelKind::VisibilityBuffer, ShaderBackendKind::Wgsl) => VISIBILITY_BUFFER_WGSL,
        (ShaderKernelKind::GaussianSplatTile, ShaderBackendKind::Wgsl) => GAUSSIAN_SPLAT_TILE_WGSL,
        (ShaderKernelKind::SpacewarpReproject, ShaderBackendKind::Wgsl) => SPACEWARP_REPROJECT_WGSL,
        (ShaderKernelKind::TemporalUpscaler, ShaderBackendKind::Wgsl) => TEMPORAL_UPSCALER_WGSL,
    }
}

/// Computes the deterministic SHA-256 hex digest of a shader's source code.
pub fn shader_source_sha256(kind: ShaderKernelKind, backend: ShaderBackendKind) -> String {
    let mut hasher = Sha256::new();
    hasher.update(SHADER_CACHE_EPOCH.as_bytes());
    hasher.update(b":");
    hasher.update(backend.as_str().as_bytes());
    hasher.update(b":");
    hasher.update(shader_entry_point(kind).as_bytes());
    hasher.update(b":");
    hasher.update(shader_source(kind, backend).as_bytes());
    hex::encode(hasher.finalize())
}

/// Computes a persistent cache key for `MTLBinaryArchive` / `VkPipelineCache` storage.
pub fn shader_cache_key(
    kind: ShaderKernelKind,
    backend: ShaderBackendKind,
    device_id: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(shader_source_sha256(kind, backend).as_bytes());
    hasher.update(b":");
    hasher.update(device_id.trim().as_bytes());
    hex::encode(hasher.finalize())
}

/// Returns descriptors for all 5 native world engine GPU kernels on `backend`.
pub fn all_shader_descriptors(backend: ShaderBackendKind) -> Vec<ShaderProgramDescriptor> {
    const ALL: [ShaderKernelKind; 5] = [
        ShaderKernelKind::MeshletCull,
        ShaderKernelKind::VisibilityBuffer,
        ShaderKernelKind::GaussianSplatTile,
        ShaderKernelKind::SpacewarpReproject,
        ShaderKernelKind::TemporalUpscaler,
    ];
    ALL.into_iter()
        .map(|kind| ShaderProgramDescriptor {
            kind,
            backend,
            entry_point: shader_entry_point(kind),
            source: shader_source(kind, backend),
            source_sha256: shader_source_sha256(kind, backend),
        })
        .collect()
}

/// Builds a deterministic [`ShaderArchiveSection`] envelope keyed by all 5 kernel digests.
pub fn build_default_shader_archive_section(
    backend: ShaderBackendKind,
    target_arch: &str,
) -> ShaderArchiveSection {
    let descriptors = all_shader_descriptors(backend);
    let mut combined = Sha256::new();
    let mut manifest = Vec::with_capacity(256);
    manifest.extend_from_slice(b"FBSHD001");
    for d in &descriptors {
        combined.update(d.source_sha256.as_bytes());
        manifest.extend_from_slice(d.entry_point.as_bytes());
        manifest.push(b'=');
        manifest.extend_from_slice(&d.source_sha256.as_bytes()[..16]);
        manifest.push(b'\n');
    }
    ShaderArchiveSection {
        backend: backend.as_str().to_string(),
        target_arch: target_arch.to_string(),
        source_sha256: hex::encode(combined.finalize()),
        pipeline_binary: manifest,
    }
}

/// MSL 1: GPU-Driven Meshlet Frustum + Backface Cone Culling Compute Kernel.
pub const MESHLET_CULL_MSL: &str = r#"#include <metal_stdlib>
using namespace metal;

struct MeshletBounds {
    float4 sphere;          // xyz = center, w = radius
    float4 cone_apex_pad;   // xyz = cone apex
    char4  cone_axis_cut;   // xyz = snorm8 axis, w = snorm8 cutoff
    uint   vertex_offset;
    ushort vertex_count;
    ushort triangle_count;
    uint   material_id;
    ushort lod_level;
    ushort flags;
};

struct CullUniforms {
    float4 frustum_planes[6];
    float4 camera_pos;
    uint   meshlet_count;
};

kernel void fabushi_meshlet_cull(
    device const MeshletBounds* meshlets     [[buffer(0)]],
    constant CullUniforms&      uniforms     [[buffer(1)]],
    device atomic_uint*         visible_cnt  [[buffer(2)]],
    device uint*                visible_ids  [[buffer(3)]],
    uint gid [[thread_position_in_grid]])
{
    if (gid >= uniforms.meshlet_count) { return; }
    MeshletBounds m = meshlets[gid];
    for (uint p = 0; p < 6; ++p) {
        float dist = dot(uniforms.frustum_planes[p].xyz, m.sphere.xyz) + uniforms.frustum_planes[p].w;
        if (dist < -m.sphere.w) { return; }
    }
    float cutoff = float(m.cone_axis_cut.w) / 127.0f;
    if (cutoff < 0.99f) {
        float3 axis = float3(m.cone_axis_cut.xyz) / 127.0f;
        float3 view_dir = normalize(m.cone_apex_pad.xyz - uniforms.camera_pos.xyz);
        if (dot(view_dir, axis) >= cutoff) { return; }
    }
    uint slot = atomic_fetch_add_explicit(visible_cnt, 1u, memory_order_relaxed);
    visible_ids[slot] = gid;
}
"#;

/// MSL 2: 64-bit Atomic Visibility Buffer Micro-Polygon Software Rasterizer.
pub const VISIBILITY_BUFFER_MSL: &str = r#"#include <metal_stdlib>
using namespace metal;

struct TriVertex {
    float4 clip_pos;
    uint   meshlet_id;
    uint   tri_id;
};

struct VisUniforms {
    uint width;
    uint height;
    uint tri_count;
};

kernel void fabushi_visbuf_raster(
    device const TriVertex* verts     [[buffer(0)]],
    constant VisUniforms&   uniforms  [[buffer(1)]],
    device atomic_ulong*    vis_buf   [[buffer(2)]],
    uint tid [[thread_position_in_grid]])
{
    if (tid >= uniforms.tri_count) { return; }
    TriVertex v0 = verts[tid * 3u + 0u];
    TriVertex v1 = verts[tid * 3u + 1u];
    TriVertex v2 = verts[tid * 3u + 2u];
    if (v0.clip_pos.w <= 0.0f || v1.clip_pos.w <= 0.0f || v2.clip_pos.w <= 0.0f) { return; }

    float3 p0 = v0.clip_pos.xyz / v0.clip_pos.w;
    float3 p1 = v1.clip_pos.xyz / v1.clip_pos.w;
    float3 p2 = v2.clip_pos.xyz / v2.clip_pos.w;
    float2 s0 = (p0.xy * float2(0.5f, -0.5f) + 0.5f) * float2(uniforms.width, uniforms.height);
    float2 s1 = (p1.xy * float2(0.5f, -0.5f) + 0.5f) * float2(uniforms.width, uniforms.height);
    float2 s2 = (p2.xy * float2(0.5f, -0.5f) + 0.5f) * float2(uniforms.width, uniforms.height);

    float area = (s1.x - s0.x) * (s2.y - s0.y) - (s1.y - s0.y) * (s2.x - s0.x);
    if (fabs(area) < 1e-4f) { return; }

    int min_x = clamp(int(floor(min(s0.x, min(s1.x, s2.x)))), 0, int(uniforms.width) - 1);
    int max_x = clamp(int(ceil(max(s0.x, max(s1.x, s2.x)))), 0, int(uniforms.width) - 1);
    int min_y = clamp(int(floor(min(s0.y, min(s1.y, s2.y)))), 0, int(uniforms.height) - 1);
    int max_y = clamp(int(ceil(max(s0.y, max(s1.y, s2.y)))), 0, int(uniforms.height) - 1);

    uint payload = ((v0.meshlet_id & 0x00ffffffu) << 8u) | (v0.tri_id & 0xffu);
    for (int y = min_y; y <= max_y; ++y) {
        for (int x = min_x; x <= max_x; ++x) {
            float2 p = float2(float(x) + 0.5f, float(y) + 0.5f);
            float w0 = ((s1.x - s0.x) * (p.y - s0.y) - (s1.y - s0.y) * (p.x - s0.x)) / area;
            float w1 = ((s2.x - s1.x) * (p.y - s1.y) - (s2.y - s1.y) * (p.x - s1.x)) / area;
            float w2 = 1.0f - w0 - w1;
            if (w0 >= 0.0f && w1 >= 0.0f && w2 >= 0.0f) {
                float rev_z = clamp(1.0f - (w0 * p0.z + w1 * p1.z + w2 * p2.z) * 0.5f - 0.5f, 0.0f, 1.0f);
                ulong packed = (ulong(rev_z * 4294967295.0f) << 32ul) | ulong(payload);
                atomic_max_explicit(&vis_buf[uint(y) * uniforms.width + uint(x)], packed, memory_order_relaxed);
            }
        }
    }
}
"#;

/// MSL 3: Tile-Based `threadgroup` Shared-Memory 3D Gaussian Splatting Kernel.
pub const GAUSSIAN_SPLAT_TILE_MSL: &str = r#"#include <metal_stdlib>
using namespace metal;

struct ProjectedSplat {
    float2 screen_xy;
    float  depth;
    float  opacity;
    float3 conic;      // inverse 2D covariance (a, b, c)
    float  radius_px;
    float4 color_rgba;
};

struct TileRange {
    uint start;
    uint count;
};

struct SplatUniforms {
    uint   width;
    uint   height;
    uint   tiles_x;
    float4 bg_color;
};

kernel void fabushi_gsplat_tile_raster(
    device const ProjectedSplat* splats      [[buffer(0)]],
    device const uint*           tile_ids    [[buffer(1)]],
    device const TileRange*      tile_ranges [[buffer(2)]],
    constant SplatUniforms&      uniforms    [[buffer(3)]],
    texture2d<half, access::write> out_color [[texture(0)]],
    texture2d<float, access::write> out_depth [[texture(1)]],
    uint2 gid  [[thread_position_in_grid]],
    uint2 lid  [[thread_position_in_threadgroup]],
    uint2 tgid [[threadgroup_position_in_grid]])
{
    threadgroup ProjectedSplat shared_batch[256];
    uint tile_idx = tgid.y * uniforms.tiles_x + tgid.x;
    TileRange range = tile_ranges[tile_idx];
    uint local_linear = lid.y * 16u + lid.x;
    bool in_bounds = (gid.x < uniforms.width) && (gid.y < uniforms.height);
    float2 pix = float2(float(gid.x) + 0.5f, float(gid.y) + 0.5f);

    float3 accum = float3(0.0f);
    float transmittance = 1.0f;
    float hit_depth = 1e9f;

    for (uint batch = 0u; batch < range.count; batch += 256u) {
        uint load_idx = batch + local_linear;
        if (load_idx < range.count) {
            shared_batch[local_linear] = splats[tile_ids[range.start + load_idx]];
        }
        threadgroup_barrier(mem_flags::mem_threadgroup);

        uint batch_len = min(256u, range.count - batch);
        if (in_bounds && transmittance >= 0.004f) {
            for (uint i = 0u; i < batch_len; ++i) {
                ProjectedSplat sp = shared_batch[i];
                float2 d = pix - sp.screen_xy;
                float power = -0.5f * (sp.conic.x * d.x * d.x + 2.0f * sp.conic.y * d.x * d.y + sp.conic.z * d.y * d.y);
                if (power > 0.0f || power < -9.0f) { continue; }
                float alpha = min(0.99f, sp.opacity * exp(power));
                if (alpha < (1.0f / 255.0f)) { continue; }
                if (hit_depth > 1e8f && alpha > 0.15f) { hit_depth = sp.depth; }
                accum += sp.color_rgba.rgb * (alpha * transmittance);
                transmittance *= (1.0f - alpha);
                if (transmittance < 0.004f) { break; }
            }
        }
        threadgroup_barrier(mem_flags::mem_threadgroup);
    }

    if (in_bounds) {
        float3 final_rgb = accum + uniforms.bg_color.rgb * transmittance;
        out_color.write(half4(half3(final_rgb), half(1.0h)), gid);
        out_depth.write(hit_depth, gid);
    }
}
"#;

/// MSL 4: Asynchronous 120Hz Depth-Warp / Spacewarp Reprojection Kernel.
pub const SPACEWARP_REPROJECT_MSL: &str = r#"#include <metal_stdlib>
using namespace metal;

struct SpacewarpUniforms {
    float4x4 new_to_prev_vp;
    uint     width;
    uint     height;
    float    near_plane;
    float    far_plane;
};

kernel void fabushi_spacewarp_reproject(
    texture2d<half, access::sample>  prev_color  [[texture(0)]],
    texture2d<float, access::read>   prev_depth  [[texture(1)]],
    texture2d<float, access::read>   motion_vec  [[texture(2)]],
    texture2d<half, access::write>   out_color   [[texture(3)]],
    constant SpacewarpUniforms&      u           [[buffer(0)]],
    uint2 gid [[thread_position_in_grid]])
{
    if (gid.x >= u.width || gid.y >= u.height) { return; }
    constexpr sampler lin_clamp(coord::normalized, address::clamp_to_edge, filter::linear);

    float depth = prev_depth.read(gid).x;
    float2 uv = (float2(gid) + 0.5f) / float2(float(u.width), float(u.height));
    float ndc_z = 0.9999f;
    if (depth < u.far_plane && depth > u.near_plane) {
        ndc_z = ((u.far_plane + u.near_plane) - (2.0f * u.far_plane * u.near_plane) / depth)
              / (u.far_plane - u.near_plane);
    }
    float4 ndc = float4(uv.x * 2.0f - 1.0f, 1.0f - uv.y * 2.0f, ndc_z, 1.0f);
    float4 prev_clip = u.new_to_prev_vp * ndc;
    float2 mv = motion_vec.read(gid).xy / float2(float(u.width), float(u.height));
    float2 src_uv = uv;
    if (fabs(prev_clip.w) > 1e-5f) {
        float2 pndc = prev_clip.xy / prev_clip.w;
        src_uv = float2(pndc.x * 0.5f + 0.5f, 0.5f - pndc.y * 0.5f) - mv * 0.25f;
    }
    half4 color = prev_color.sample(lin_clamp, clamp(src_uv, float2(0.0f), float2(1.0f)));
    out_color.write(color, gid);
}
"#;

/// MSL 5: Temporal Super-Resolution Upscaler (0.5x -> 1.0x/2.0x) with Variance Clipping.
pub const TEMPORAL_UPSCALER_MSL: &str = r#"#include <metal_stdlib>
using namespace metal;

struct UpscaleUniforms {
    uint  out_width;
    uint  out_height;
    float blend_alpha;
    float variance_gamma;
};

kernel void fabushi_temporal_upscale(
    texture2d<half, access::sample> low_res     [[texture(0)]],
    texture2d<half, access::sample> history_hi  [[texture(1)]],
    texture2d<float, access::sample> motion_vec [[texture(2)]],
    texture2d<half, access::write>  out_hi      [[texture(3)]],
    constant UpscaleUniforms&       u           [[buffer(0)]],
    uint2 gid [[thread_position_in_grid]])
{
    if (gid.x >= u.out_width || gid.y >= u.out_height) { return; }
    constexpr sampler lin_clamp(coord::normalized, address::clamp_to_edge, filter::linear);
    float2 inv_out = 1.0f / float2(float(u.out_width), float(u.out_height));
    float2 uv = (float2(gid) + 0.5f) * inv_out;

    float3 m1 = float3(0.0f);
    float3 m2 = float3(0.0f);
    float3 center = float3(low_res.sample(lin_clamp, uv).rgb);
    for (int dy = -1; dy <= 1; ++dy) {
        for (int dx = -1; dx <= 1; ++dx) {
            float3 s = float3(low_res.sample(lin_clamp, uv + float2(float(dx), float(dy)) * inv_out * 2.0f).rgb);
            m1 += s;
            m2 += s * s;
        }
    }
    float3 mean = m1 / 9.0f;
    float3 sigma = sqrt(max(m2 / 9.0f - mean * mean, float3(0.0f)));
    float3 cmin = mean - u.variance_gamma * sigma;
    float3 cmax = mean + u.variance_gamma * sigma;

    float2 mv = motion_vec.sample(lin_clamp, uv).xy * inv_out;
    float3 hist = clamp(float3(history_hi.sample(lin_clamp, clamp(uv - mv, float2(0.0f), float2(1.0f))).rgb), cmin, cmax);
    float3 resolved = mix(hist, center, clamp(u.blend_alpha, 0.05f, 0.5f));
    out_hi.write(half4(half3(resolved), half(1.0h)), gid);
}
"#;

/// WGSL 1: GPU-Driven Meshlet Frustum + Backface Cone Culling Compute Kernel.
pub const MESHLET_CULL_WGSL: &str = r#"struct MeshletBounds {
    sphere: vec4<f32>,
    cone_apex_pad: vec4<f32>,
    cone_packed: u32,
    vertex_offset: u32,
    counts: u32,
    material_id: u32,
};

struct CullUniforms {
    frustum_planes: array<vec4<f32>, 6>,
    camera_pos: vec4<f32>,
    meshlet_count: u32,
};

@group(0) @binding(0) var<storage, read> meshlets: array<MeshletBounds>;
@group(0) @binding(1) var<uniform> uniforms: CullUniforms;
@group(0) @binding(2) var<storage, read_write> visible_cnt: atomic<u32>;
@group(0) @binding(3) var<storage, read_write> visible_ids: array<u32>;

@compute @workgroup_size(64, 1, 1)
fn fabushi_meshlet_cull(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    if (idx >= uniforms.meshlet_count) { return; }
    let m = meshlets[idx];
    for (var p: u32 = 0u; p < 6u; p = p + 1u) {
        let plane = uniforms.frustum_planes[p];
        if (dot(plane.xyz, m.sphere.xyz) + plane.w < -m.sphere.w) { return; }
    }
    let ax = f32(extractBits(i32(m.cone_packed), 0u, 8u)) / 127.0;
    let ay = f32(extractBits(i32(m.cone_packed), 8u, 8u)) / 127.0;
    let az = f32(extractBits(i32(m.cone_packed), 16u, 8u)) / 127.0;
    let cutoff = f32(extractBits(i32(m.cone_packed), 24u, 8u)) / 127.0;
    if (cutoff < 0.99) {
        let view_dir = normalize(m.cone_apex_pad.xyz - uniforms.camera_pos.xyz);
        if (dot(view_dir, vec3<f32>(ax, ay, az)) >= cutoff) { return; }
    }
    let slot = atomicAdd(&visible_cnt, 1u);
    visible_ids[slot] = idx;
}
"#;

/// WGSL 2: Visibility Buffer Atomic Depth-ID Micro-Polygon Rasterizer.
pub const VISIBILITY_BUFFER_WGSL: &str = r#"struct TriVertex {
    clip_pos: vec4<f32>,
    meshlet_id: u32,
    tri_id: u32,
};

struct VisUniforms {
    width: u32,
    height: u32,
    tri_count: u32,
};

@group(0) @binding(0) var<storage, read> verts: array<TriVertex>;
@group(0) @binding(1) var<uniform> u: VisUniforms;
@group(0) @binding(2) var<storage, read_write> vis_depth_hi: array<atomic<u32>>;
@group(0) @binding(3) var<storage, read_write> vis_payload_lo: array<u32>;

@compute @workgroup_size(64, 1, 1)
fn fabushi_visbuf_raster(@builtin(global_invocation_id) gid: vec3<u32>) {
    let tid = gid.x;
    if (tid >= u.tri_count) { return; }
    let v0 = verts[tid * 3u + 0u];
    let v1 = verts[tid * 3u + 1u];
    let v2 = verts[tid * 3u + 2u];
    if (v0.clip_pos.w <= 0.0 || v1.clip_pos.w <= 0.0 || v2.clip_pos.w <= 0.0) { return; }
    let p0 = v0.clip_pos.xyz / v0.clip_pos.w;
    let p1 = v1.clip_pos.xyz / v1.clip_pos.w;
    let p2 = v2.clip_pos.xyz / v2.clip_pos.w;
    let center_px = ((p0.xy + p1.xy + p2.xy) / 3.0 * vec2<f32>(0.5, -0.5) + 0.5) * vec2<f32>(f32(u.width), f32(u.height));
    let px = clamp(u32(center_px.x), 0u, u.width - 1u);
    let py = clamp(u32(center_px.y), 0u, u.height - 1u);
    let rev_z = u32(clamp(1.0 - (p0.z + p1.z + p2.z) / 6.0 - 0.5, 0.0, 1.0) * 4294967295.0);
    let idx = py * u.width + px;
    let prev = atomicMax(&vis_depth_hi[idx], rev_z);
    if (rev_z >= prev) {
        vis_payload_lo[idx] = ((v0.meshlet_id & 0x00ffffffu) << 8u) | (v0.tri_id & 0xffu);
    }
}
"#;

/// WGSL 3: Tile-Based `workgroup` Shared-Memory 3D Gaussian Splatting Kernel.
pub const GAUSSIAN_SPLAT_TILE_WGSL: &str = r#"struct ProjectedSplat {
    screen_xy: vec2<f32>,
    depth: f32,
    opacity: f32,
    conic: vec3<f32>,
    radius_px: f32,
    color_rgba: vec4<f32>,
};

struct TileRange {
    start: u32,
    count: u32,
};

struct SplatUniforms {
    width: u32,
    height: u32,
    tiles_x: u32,
    bg_color: vec4<f32>,
};

@group(0) @binding(0) var<storage, read> splats: array<ProjectedSplat>;
@group(0) @binding(1) var<storage, read> tile_ids: array<u32>;
@group(0) @binding(2) var<storage, read> tile_ranges: array<TileRange>;
@group(0) @binding(3) var<uniform> u: SplatUniforms;
@group(0) @binding(4) var out_color: texture_storage_2d<rgba8unorm, write>;

var<workgroup> shared_batch: array<ProjectedSplat, 256>;

@compute @workgroup_size(16, 16, 1)
fn fabushi_gsplat_tile_raster(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
    @builtin(workgroup_id) wgid: vec3<u32>,
) {
    let tile_idx = wgid.y * u.tiles_x + wgid.x;
    let range = tile_ranges[tile_idx];
    let local_idx = lid.y * 16u + lid.x;
    let in_bounds = gid.x < u.width && gid.y < u.height;
    let pix = vec2<f32>(f32(gid.x) + 0.5, f32(gid.y) + 0.5);

    var accum = vec3<f32>(0.0);
    var transmittance = 1.0;

    var batch: u32 = 0u;
    loop {
        if (batch >= range.count) { break; }
        let load_idx = batch + local_idx;
        if (load_idx < range.count) {
            shared_batch[local_idx] = splats[tile_ids[range.start + load_idx]];
        }
        workgroupBarrier();

        let batch_len = min(256u, range.count - batch);
        if (in_bounds && transmittance >= 0.004) {
            for (var i: u32 = 0u; i < batch_len; i = i + 1u) {
                let sp = shared_batch[i];
                let d = pix - sp.screen_xy;
                let power = -0.5 * (sp.conic.x * d.x * d.x + 2.0 * sp.conic.y * d.x * d.y + sp.conic.z * d.y * d.y);
                if (power > 0.0 || power < -9.0) { continue; }
                let alpha = min(0.99, sp.opacity * exp(power));
                if (alpha < (1.0 / 255.0)) { continue; }
                accum = accum + sp.color_rgba.rgb * (alpha * transmittance);
                transmittance = transmittance * (1.0 - alpha);
                if (transmittance < 0.004) { break; }
            }
        }
        workgroupBarrier();
        batch = batch + 256u;
    }

    if (in_bounds) {
        let final_rgb = accum + u.bg_color.rgb * transmittance;
        textureStore(out_color, vec2<i32>(gid.xy), vec4<f32>(final_rgb, 1.0));
    }
}
"#;

/// WGSL 4: Asynchronous 120Hz Depth-Warp / Spacewarp Reprojection Kernel.
pub const SPACEWARP_REPROJECT_WGSL: &str = r#"struct SpacewarpUniforms {
    new_to_prev_vp: mat4x4<f32>,
    width: u32,
    height: u32,
    near_plane: f32,
    far_plane: f32,
};

@group(0) @binding(0) var prev_color: texture_2d<f32>;
@group(0) @binding(1) var prev_depth: texture_2d<f32>;
@group(0) @binding(2) var motion_vec: texture_2d<f32>;
@group(0) @binding(3) var lin_sampler: sampler;
@group(0) @binding(4) var out_color: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(5) var<uniform> u: SpacewarpUniforms;

@compute @workgroup_size(16, 16, 1)
fn fabushi_spacewarp_reproject(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= u.width || gid.y >= u.height) { return; }
    let coord = vec2<i32>(gid.xy);
    let depth = textureLoad(prev_depth, coord, 0).x;
    let uv = (vec2<f32>(gid.xy) + 0.5) / vec2<f32>(f32(u.width), f32(u.height));
    var ndc_z: f32 = 0.9999;
    if (depth < u.far_plane && depth > u.near_plane) {
        ndc_z = ((u.far_plane + u.near_plane) - (2.0 * u.far_plane * u.near_plane) / depth)
              / (u.far_plane - u.near_plane);
    }
    let prev_clip = u.new_to_prev_vp * vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, ndc_z, 1.0);
    let mv = textureLoad(motion_vec, coord, 0).xy / vec2<f32>(f32(u.width), f32(u.height));
    var src_uv = uv;
    if (abs(prev_clip.w) > 1e-5) {
        let pndc = prev_clip.xy / prev_clip.w;
        src_uv = vec2<f32>(pndc.x * 0.5 + 0.5, 0.5 - pndc.y * 0.5) - mv * 0.25;
    }
    let color = textureSampleLevel(prev_color, lin_sampler, clamp(src_uv, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0);
    textureStore(out_color, coord, color);
}
"#;

/// WGSL 5: Temporal Super-Resolution Upscaler (0.5x -> 1.0x/2.0x) with Variance Clipping.
pub const TEMPORAL_UPSCALER_WGSL: &str = r#"struct UpscaleUniforms {
    out_width: u32,
    out_height: u32,
    blend_alpha: f32,
    variance_gamma: f32,
};

@group(0) @binding(0) var low_res: texture_2d<f32>;
@group(0) @binding(1) var history_hi: texture_2d<f32>;
@group(0) @binding(2) var motion_vec: texture_2d<f32>;
@group(0) @binding(3) var lin_sampler: sampler;
@group(0) @binding(4) var out_hi: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(5) var<uniform> u: UpscaleUniforms;

@compute @workgroup_size(16, 16, 1)
fn fabushi_temporal_upscale(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= u.out_width || gid.y >= u.out_height) { return; }
    let inv_out = vec2<f32>(1.0) / vec2<f32>(f32(u.out_width), f32(u.out_height));
    let uv = (vec2<f32>(gid.xy) + 0.5) * inv_out;
    let center = textureSampleLevel(low_res, lin_sampler, uv, 0.0).rgb;

    var m1 = vec3<f32>(0.0);
    var m2 = vec3<f32>(0.0);
    for (var dy: i32 = -1; dy <= 1; dy = dy + 1) {
        for (var dx: i32 = -1; dx <= 1; dx = dx + 1) {
            let s = textureSampleLevel(low_res, lin_sampler, uv + vec2<f32>(f32(dx), f32(dy)) * inv_out * 2.0, 0.0).rgb;
            m1 = m1 + s;
            m2 = m2 + s * s;
        }
    }
    let mean = m1 / 9.0;
    let sigma = sqrt(max(m2 / 9.0 - mean * mean, vec3<f32>(0.0)));
    let mv = textureSampleLevel(motion_vec, lin_sampler, uv, 0.0).xy * inv_out;
    let raw_hist = textureSampleLevel(history_hi, lin_sampler, clamp(uv - mv, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb;
    let hist = clamp(raw_hist, mean - u.variance_gamma * sigma, mean + u.variance_gamma * sigma);
    let resolved = mix(hist, center, clamp(u.blend_alpha, 0.05, 0.5));
    textureStore(out_hi, vec2<i32>(gid.xy), vec4<f32>(resolved, 1.0));
}
"#;
