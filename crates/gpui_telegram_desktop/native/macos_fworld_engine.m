// Native macOS Metal 3 GPU-Driven `.fworld` v2 (`FBWLD002`) Rendering Engine.
// Compiled with ARC (-fobjc-arc) on macOS via `crates/gpui_telegram_desktop/build.rs`.
// Links Metal, IOSurface, CoreVideo (NEVER hard-links MetalFX; loads MetalFX.framework
// dynamically at runtime via dlopen + NSClassFromString + CFBridgingRelease).
//
// CRITICAL ARC INVARIANT:
// Zero Objective-C `@property` or method names start with `alloc`, `new`, `copy`, or
// `mutableCopy` anywhere in this file.

#include <math.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#ifdef __cplusplus
extern "C" {
#endif

// ============================================================================
// Locked FBWLD002 C-ABI Structs (bit-for-bit identical to fabushi_harness::fworld)
// ============================================================================

typedef struct FWorldMeshDescC {
    uint32_t first_index;
    uint32_t index_count;
    uint32_t vertex_offset;
    uint32_t vertex_count;
    float    bounds_center[3];
    float    bounds_radius;
    uint16_t material_id;
    uint16_t flags;
    float    lod_max_dist;
    uint32_t pad[2];
} FWorldMeshDescC;

typedef struct FWorldVertex24C {
    float    pos[3];
    int16_t  oct_normal[2];
    uint16_t uv_unorm16[2];
    uint8_t  color_rgba8[4];
} FWorldVertex24C;

typedef struct FWorldInstance64C {
    float    local_mat_3x4[12];
    float    bounds_radius;
    uint32_t mesh_id;
    uint16_t node_id;
    uint16_t material_id;
    uint8_t  color_rgba8[4];
} FWorldInstance64C;

typedef struct FWorldLightC {
    float pos[3];
    float radius;
    float color_rgb[3];
    float intensity;
} FWorldLightC;

typedef struct FWorldUploadDescC {
    uint64_t                 world_id;
    uint32_t                 world_flags;
    uint32_t                 num_nodes;
    const FWorldMeshDescC   *meshes;
    uint32_t                 mesh_count;
    const FWorldVertex24C   *vertices;
    uint32_t                 vertex_count;
    const uint32_t          *indices;
    uint32_t                 index_count;
    const FWorldInstance64C *instances;
    uint32_t                 instance_count;
    const FWorldLightC      *lights;
    uint32_t                 light_count;
} FWorldUploadDescC;

typedef struct FWorldFrameParamsC {
    uint32_t            width;
    uint32_t            height;
    float               time_secs;
    float               phase;
    float               view_col_major[16];
    float               proj_col_major[16];
    float               view_proj_col_major[16];
    float               inv_view_proj_col_major[16];
    float               camera_pos[3];
    float               fov_rad;
    float               sun_dir[3];
    float               fog_density;
    float               sky_zenith_rgb[3];
    float               cloud_altitude;
    float               sky_horizon_rgb[3];
    float               water_level;
    float               fog_rgb[3];
    float               exposure;
    float               water_rgb[3];
    float               render_scale;
    const float        *node_matrices;
    uint32_t            node_count;
    const FWorldLightC *active_lights;
    uint32_t            active_light_count;
    uint32_t            reset_temporal;
    uint32_t            force_shadow_update;
    uint32_t            sync_wait;
    uint32_t            reserved_pad;
} FWorldFrameParamsC;

typedef struct FWorldEngineStatsC {
    uint32_t metal_available;
    uint32_t metalfx_active;
    uint32_t unified_memory;
    uint32_t render_width;
    uint32_t render_height;
    uint32_t output_width;
    uint32_t output_height;
    uint32_t mesh_count;
    uint32_t instance_count;
    float    last_gpu_ms;
    uint64_t frames_rendered;
} FWorldEngineStatsC;

#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L
_Static_assert(sizeof(FWorldMeshDescC) == 48, "FWorldMeshDescC must be 48 bytes");
_Static_assert(sizeof(FWorldVertex24C) == 24, "FWorldVertex24C must be 24 bytes");
_Static_assert(sizeof(FWorldInstance64C) == 64, "FWorldInstance64C must be 64 bytes");
_Static_assert(sizeof(FWorldLightC) == 32, "FWorldLightC must be 32 bytes");
#endif

void   *fabushi_fworld_engine_create(void);
void    fabushi_fworld_engine_destroy(void *engine);
int32_t fabushi_fworld_engine_upload_world(void *engine, const FWorldUploadDescC *desc);
void   *fabushi_fworld_engine_render_frame(void *engine, const FWorldFrameParamsC *params);
void    fabushi_fworld_release_iosurface(void *iosurface_ptr);
int32_t fabushi_fworld_engine_get_stats(void *engine, FWorldEngineStatsC *out_stats);

#ifdef __cplusplus
}
#endif

#ifndef FABUSHI_FWORLD_C_ABI_ONLY

#import <CoreGraphics/CoreGraphics.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <IOSurface/IOSurface.h>
#import <Metal/Metal.h>
#import <dlfcn.h>
#import <objc/message.h>
#import <objc/runtime.h>
#import <stdatomic.h>

static const uint32_t kFWorldPoolCount = 3;
static const uint32_t kFWorldShadowSize = 1024;
static const uint32_t kFWorldMaxActiveLights = 16;

// ============================================================================
// GPU Uniform Structs (16-byte aligned, bit-for-bit matched to embedded MSL)
// ============================================================================

typedef struct FWorldCullUniformsGPU {
    float    planes[6][4];
    float    camera_pos[4];
    float    proj_scale_px;
    float    min_screen_px;
    uint32_t mesh_count;
    uint32_t instance_count;
    uint32_t node_count;
    uint32_t shadow_only;
    uint32_t use_shadow_flag;
    uint32_t pad0;
} FWorldCullUniformsGPU;

typedef struct FWorldFrameUniformsGPU {
    float        view_proj_jittered[16];
    float        view_proj_unjittered[16];
    float        prev_view_proj_unjittered[16];
    float        inv_view_proj_unjittered[16];
    float        shadow_view_proj[16];
    float        camera_pos[4];     // xyz = pos, w = fov_rad
    float        sun_dir[4];        // xyz = dir to sun, w = fog_density
    float        sky_zenith[4];     // xyz = linear rgb, w = cloud_altitude
    float        sky_horizon[4];    // xyz = linear rgb, w = water_level
    float        fog_color[4];      // xyz = linear rgb, w = exposure
    float        water_color[4];    // xyz = linear rgb, w = time_secs
    float        render_params[4];  // x = renderW, y = renderH, z = phase, w = invRenderScale
    uint32_t     flags_counts[4];   // x = world_flags, y = node_count, z = active_light_count, w = vertex_count
    FWorldLightC lights[16];
} FWorldFrameUniformsGPU;

typedef struct FWorldPostUniformsGPU {
    float    src_size[2];
    float    dst_size[2];
    float    exposure;
    float    bloom_strength;
    float    sharpen_amount;
    uint32_t use_lanczos;
} FWorldPostUniformsGPU;

// ============================================================================
// Embedded Metal 3 Shading Language (MSL) — Culling, Shadow, Sky, 24-Material PBR,
// Dual-Kawase Bloom, and ACES Tonemap + Lanczos Composite
// ============================================================================

static const char kFWorldMetalShaderCString[] =
     "#include <metal_stdlib>\n"
     "using namespace metal;\n"
     "\n"
     "struct FWorldMeshDescMsl {\n"
     "    uint first_index;\n"
     "    uint index_count;\n"
     "    uint vertex_offset;\n"
     "    uint vertex_count;\n"
     "    packed_float3 bounds_center;\n"
     "    float bounds_radius;\n"
     "    ushort material_id;\n"
     "    ushort flags;\n"
     "    float lod_max_dist;\n"
     "    uint pad0;\n"
     "    uint pad1;\n"
     "};\n"
     "static_assert(sizeof(FWorldMeshDescMsl) == 48, \"FWorldMeshDescMsl size mismatch\");\n"
     "\n"
     "struct FWorldVertex24Msl {\n"
     "    packed_float3 pos;\n"
     "    short2 oct_normal;\n"
     "    ushort2 uv_unorm16;\n"
     "    uchar4 color_rgba8;\n"
     "};\n"
     "static_assert(sizeof(FWorldVertex24Msl) == 24, \"FWorldVertex24Msl size mismatch\");\n"
     "\n"
     "struct FWorldInstance64Msl {\n"
     "    float r00, r01, r02, tx;\n"
     "    float r10, r11, r12, ty;\n"
     "    float r20, r21, r22, tz;\n"
     "    float bounds_radius;\n"
     "    uint mesh_id;\n"
     "    ushort node_id;\n"
     "    ushort material_id;\n"
     "    uchar4 color_rgba8;\n"
     "};\n"
     "static_assert(sizeof(FWorldInstance64Msl) == 64, \"FWorldInstance64Msl size mismatch\");\n"
     "\n"
     "struct FWorldLightMsl {\n"
     "    packed_float3 pos;\n"
     "    float radius;\n"
     "    packed_float3 color_rgb;\n"
     "    float intensity;\n"
     "};\n"
     "static_assert(sizeof(FWorldLightMsl) == 32, \"FWorldLightMsl size mismatch\");\n"
     "\n"
     "struct IndirectDrawArgsMsl {\n"
     "    uint indexCount;\n"
     "    atomic_uint instanceCount;\n"
     "    uint indexStart;\n"
     "    int baseVertex;\n"
     "    uint baseInstance;\n"
     "};\n"
     "static_assert(sizeof(IndirectDrawArgsMsl) == 20, \"IndirectDrawArgsMsl size mismatch\");\n"
     "\n"
     "struct CullUniforms {\n"
     "    float4 planes[6];\n"
     "    float4 camera_pos;\n"
     "    float proj_scale_px;\n"
     "    float min_screen_px;\n"
     "    uint mesh_count;\n"
     "    uint instance_count;\n"
     "    uint node_count;\n"
     "    uint shadow_only;\n"
     "    uint use_shadow_flag;\n"
     "    uint pad0;\n"
     "};\n"
     "\n"
     "struct FrameUniforms {\n"
     "    float4x4 view_proj_jittered;\n"
     "    float4x4 view_proj_unjittered;\n"
     "    float4x4 prev_view_proj_unjittered;\n"
     "    float4x4 inv_view_proj_unjittered;\n"
     "    float4x4 shadow_view_proj;\n"
     "    float4 camera_pos;\n"
     "    float4 sun_dir;\n"
     "    float4 sky_zenith;\n"
     "    float4 sky_horizon;\n"
     "    float4 fog_color;\n"
     "    float4 water_color;\n"
     "    float4 render_params;\n"
     "    uint4  flags_counts;\n"
     "    FWorldLightMsl lights[16];\n"
     "};\n"
     "\n"
     "struct PostUniforms {\n"
     "    float2 src_size;\n"
     "    float2 dst_size;\n"
     "    float  exposure;\n"
     "    float  bloom_strength;\n"
     "    float  sharpen_amount;\n"
     "    uint   use_lanczos;\n"
     "};\n"
     "\n"
     "// ---- Helpers ----\n"
     "\n"
     "static inline float4x4 unpack_local_mat(const device FWorldInstance64Msl &inst) {\n"
     "    return float4x4(\n"
     "        float4(inst.r00, inst.r10, inst.r20, 0.0f),\n"
     "        float4(inst.r01, inst.r11, inst.r21, 0.0f),\n"
     "        float4(inst.r02, inst.r12, inst.r22, 0.0f),\n"
     "        float4(inst.tx,  inst.ty,  inst.tz,  1.0f)\n"
     "    );\n"
     "}\n"
     "\n"
     "static inline float3x3 cofactor3x3(float3x3 m) {\n"
     "    return float3x3(\n"
     "        cross(m[1], m[2]),\n"
     "        cross(m[2], m[0]),\n"
     "        cross(m[0], m[1])\n"
     "    );\n"
     "}\n"
     "\n"
     "static inline float3 decode_oct_normal(short2 enc) {\n"
     "    float2 e = clamp(float2(enc) / 32767.0f, float2(-1.0f), float2(1.0f));\n"
     "    float3 n = float3(e.x, e.y, 1.0f - abs(e.x) - abs(e.y));\n"
     "    float t = max(-n.z, 0.0f);\n"
     "    n.x += (n.x >= 0.0f) ? -t : t;\n"
     "    n.y += (n.y >= 0.0f) ? -t : t;\n"
     "    float lenSq = dot(n, n);\n"
     "    return (lenSq > 1e-8f) ? (n * rsqrt(lenSq)) : float3(0.0f, 1.0f, 0.0f);\n"
     "}\n"
     "\n"
     "static inline float3 srgb_to_linear(float3 c) {\n"
     "    return c * (c * (c * 0.305306011f + 0.682171111f) + 0.012522878f);\n"
     "}\n"
     "\n"
     "static inline float3 linear_to_srgb(float3 c) {\n"
     "    c = max(c, float3(0.0f));\n"
     "    float3 lo = 12.92f * c;\n"
     "    float3 hi = 1.055f * pow(c, float3(1.0f / 2.4f)) - 0.055f;\n"
     "    return select(hi, lo, c <= float3(0.0031308f));\n"
     "}\n"
     "\n"
     "static inline float hash31(float3 p) {\n"
     "    p = fract(p * 0.1031f);\n"
     "    p += dot(p, p.yzx + 33.33f);\n"
     "    return fract((p.x + p.y) * p.z);\n"
     "}\n"
     "\n"
     "static inline float noise3(float3 p) {\n"
     "    float3 i = floor(p);\n"
     "    float3 f = fract(p);\n"
     "    f = f * f * (3.0f - 2.0f * f);\n"
     "    float n000 = hash31(i + float3(0, 0, 0));\n"
     "    float n100 = hash31(i + float3(1, 0, 0));\n"
     "    float n010 = hash31(i + float3(0, 1, 0));\n"
     "    float n110 = hash31(i + float3(1, 1, 0));\n"
     "    float n001 = hash31(i + float3(0, 0, 1));\n"
     "    float n101 = hash31(i + float3(1, 0, 1));\n"
     "    float n011 = hash31(i + float3(0, 1, 1));\n"
     "    float n111 = hash31(i + float3(1, 1, 1));\n"
     "    float nx00 = mix(n000, n100, f.x);\n"
     "    float nx10 = mix(n010, n110, f.x);\n"
     "    float nx01 = mix(n001, n101, f.x);\n"
     "    float nx11 = mix(n011, n111, f.x);\n"
     "    float nxy0 = mix(nx00, nx10, f.y);\n"
     "    float nxy1 = mix(nx01, nx11, f.y);\n"
     "    return mix(nxy0, nxy1, f.z);\n"
     "}\n"
     "\n"
     "static inline float fbm3(float3 p) {\n"
     "    float v = 0.0f;\n"
     "    float a = 0.5f;\n"
     "    for (int i = 0; i < 3; ++i) {\n"
     "        v += a * noise3(p);\n"
     "        p = p * 2.03f + float3(17.1f, 31.7f, 11.3f);\n"
     "        a *= 0.5f;\n"
     "    }\n"
     "    return v;\n"
     "}\n"
     "\n"
     "static inline float3 eval_sky_color(float3 rd, constant FrameUniforms &u) {\n"
     "    float3 sunDir = normalize(u.sun_dir.xyz);\n"
     "    float up = saturate(rd.y * 0.5f + 0.5f);\n"
     "    float horizonPow = pow(1.0f - saturate(abs(rd.y)), 4.0f);\n"
     "    float3 zenith = u.sky_zenith.rgb;\n"
     "    float3 horizon = u.sky_horizon.rgb;\n"
     "    float3 col = mix(horizon, zenith, pow(saturate(rd.y), 0.55f));\n"
     "    if (rd.y < 0.0f) {\n"
     "        float3 abyss = mix(horizon * 0.82f, zenith * 0.42f, saturate(-rd.y * 1.4f));\n"
     "        col = mix(horizon, abyss, saturate(-rd.y * 2.5f));\n"
     "    }\n"
     "    col += horizon * (horizonPow * 0.22f);\n"
     "\n"
     "    // Mie forward scatter + warm golden sun halo + crisp disc\n"
     "    float sunCos = max(dot(rd, sunDir), 0.0f);\n"
     "    float mieGlow = pow(sunCos, 8.0f) * 0.28f + pow(sunCos, 64.0f) * 0.75f;\n"
     "    float sunDisc = smoothstep(0.9982f, 0.9994f, sunCos) * 4.5f;\n"
     "    float3 sunTint = float3(1.0f, 0.93f, 0.78f);\n"
     "    col += sunTint * (mieGlow + sunDisc) * mix(0.6f, 1.0f, up);\n"
     "    return col;\n"
     "}\n"
     "\n"
     "// ============================================================================\n"
     "// Compute Pass 0: Indirect Reset + GPU Frustum & Screen-Size Culling\n"
     "// ============================================================================\n"
     "\n"
     "kernel void fworld_reset_indirect(\n"
     "    const device FWorldMeshDescMsl *meshes [[buffer(0)]],\n"
     "    const device uint *bucketOffsets [[buffer(1)]],\n"
     "    device IndirectDrawArgsMsl *indirectArgs [[buffer(2)]],\n"
     "    constant uint &meshCount [[buffer(3)]],\n"
     "    uint gid [[thread_position_in_grid]]\n"
     ") {\n"
     "    if (gid >= meshCount) return;\n"
     "    FWorldMeshDescMsl m = meshes[gid];\n"
     "    indirectArgs[gid].indexCount = m.index_count;\n"
     "    atomic_store_explicit(&indirectArgs[gid].instanceCount, 0u, memory_order_relaxed);\n"
     "    indirectArgs[gid].indexStart = m.first_index;\n"
     "    indirectArgs[gid].baseVertex = (int)m.vertex_offset;\n"
     "    indirectArgs[gid].baseInstance = bucketOffsets[gid];\n"
     "}\n"
     "\n"
     "kernel void fworld_cull_instances(\n"
     "    const device FWorldInstance64Msl *instances [[buffer(0)]],\n"
     "    const device FWorldMeshDescMsl *meshes [[buffer(1)]],\n"
     "    const device float4x4 *nodeMatrices [[buffer(2)]],\n"
     "    const device uint *bucketOffsets [[buffer(3)]],\n"
     "    const device uint *bucketCounts [[buffer(4)]],\n"
     "    device IndirectDrawArgsMsl *indirectArgs [[buffer(5)]],\n"
     "    device uint *visibleInstances [[buffer(6)]],\n"
     "    constant CullUniforms &u [[buffer(7)]],\n"
     "    uint gid [[thread_position_in_grid]]\n"
     ") {\n"
     "    if (gid >= u.instance_count) return;\n"
     "    const device FWorldInstance64Msl &inst = instances[gid];\n"
     "    uint meshId = inst.mesh_id;\n"
     "    if (meshId >= u.mesh_count) return;\n"
     "\n"
     "    FWorldMeshDescMsl mesh = meshes[meshId];\n"
     "    if (mesh.index_count == 0u) return;\n"
     "\n"
     "    if (u.shadow_only != 0u && u.use_shadow_flag != 0u && (mesh.flags & 8u) == 0u) {\n"
     "        return;\n"
     "    }\n"
     "\n"
     "    uint nodeIdx = min((uint)inst.node_id, max(u.node_count, 1u) - 1u);\n"
     "    float4x4 nodeM = nodeMatrices[nodeIdx];\n"
     "    float4x4 localM = unpack_local_mat(inst);\n"
     "    float4x4 worldM = nodeM * localM;\n"
     "\n"
     "    float3 centerW = (worldM * float4(float3(mesh.bounds_center), 1.0f)).xyz;\n"
     "    float nodeScale = max(length(nodeM[0].xyz), max(length(nodeM[1].xyz), length(nodeM[2].xyz)));\n"
     "    float fullScale = max(length(worldM[0].xyz), max(length(worldM[1].xyz), length(worldM[2].xyz)));\n"
     "    float radiusW = max(max(mesh.bounds_radius * fullScale, inst.bounds_radius * nodeScale), 0.15f);\n"
     "\n"
     "    bool noCull = ((mesh.flags & 16u) != 0u);\n"
     "    if (!noCull) {\n"
     "        float testRadius = radiusW * 1.08f;\n"
     "        for (int p = 0; p < 6; ++p) {\n"
     "            float4 pl = u.planes[p];\n"
     "            if (dot(pl.xyz, centerW) + pl.w < -testRadius) {\n"
     "                return;\n"
     "            }\n"
     "        }\n"
     "        float dist = length(centerW - u.camera_pos.xyz);\n"
     "        if (mesh.lod_max_dist > 0.0f && dist > mesh.lod_max_dist + radiusW) {\n"
     "            return;\n"
     "        }\n"
     "        if (u.min_screen_px > 0.0f) {\n"
     "            float projPx = (radiusW * u.proj_scale_px) / max(dist, 0.25f);\n"
     "            if (projPx < u.min_screen_px) {\n"
     "                return;\n"
     "            }\n"
     "        }\n"
     "    }\n"
     "\n"
     "    uint slot = atomic_fetch_add_explicit(&indirectArgs[meshId].instanceCount, 1u, memory_order_relaxed);\n"
     "    uint cap = bucketCounts[meshId];\n"
     "    if (slot < cap) {\n"
     "        visibleInstances[bucketOffsets[meshId] + slot] = gid;\n"
     "    }\n"
     "}\n"
     "\n"
     "// ============================================================================\n"
     "// Pass 1: Directional Shadow Map Vertex Shader\n"
     "// ============================================================================\n"
     "\n"
     "vertex float4 fworld_shadow_vs(\n"
     "    uint vertexId [[vertex_id]],\n"
     "    uint instanceId [[instance_id]],\n"
     "    const device FWorldVertex24Msl *vertices [[buffer(0)]],\n"
     "    const device FWorldInstance64Msl *instances [[buffer(1)]],\n"
     "    const device uint *visibleInstances [[buffer(2)]],\n"
     "    const device float4x4 *nodeMatrices [[buffer(3)]],\n"
     "    constant FrameUniforms &u [[buffer(4)]]\n"
     ") {\n"
     "    uint instIdx = visibleInstances[instanceId];\n"
     "    const device FWorldInstance64Msl &inst = instances[instIdx];\n"
     "    uint safeVert = min(vertexId, max(u.flags_counts.w, 1u) - 1u);\n"
     "    float3 localPos = float3(vertices[safeVert].pos);\n"
     "\n"
     "    uint nodeIdx = min((uint)inst.node_id, max(u.flags_counts.y, 1u) - 1u);\n"
     "    float4x4 worldM = nodeMatrices[nodeIdx] * unpack_local_mat(inst);\n"
     "    float4 worldPos = worldM * float4(localPos, 1.0f);\n"
     "\n"
     "    if (inst.material_id == 5u) {\n"
     "        float t = u.water_color.w;\n"
     "        worldPos.x += sin(t * 1.9f + worldPos.x * 0.35f + worldPos.z * 0.27f) * 0.06f;\n"
     "    }\n"
     "    return u.shadow_view_proj * worldPos;\n"
     "}\n"
     "\n"
     "// ============================================================================\n"
     "// Pass 2a: Fullscreen Atmospheric Sky Dome + 8-Step Volumetric Cloud Deck\n"
     "// ============================================================================\n"
     "\n"
     "struct SkyVertOut {\n"
     "    float4 position [[position]];\n"
     "    float2 ndc;\n"
     "};\n"
     "\n"
     "struct MainFragOutMfx {\n"
     "    float4 color  [[color(0)]];\n"
     "    float2 motion [[color(1)]];\n"
     "};\n"
     "\n"
     "vertex SkyVertOut fworld_sky_vs(uint vid [[vertex_id]]) {\n"
     "    float2 pos[3] = {\n"
     "        float2(-1.0f, -1.0f),\n"
     "        float2( 3.0f, -1.0f),\n"
     "        float2(-1.0f,  3.0f)\n"
     "    };\n"
     "    SkyVertOut out;\n"
     "    out.position = float4(pos[vid], 0.99999f, 1.0f);\n"
     "    out.ndc = pos[vid];\n"
     "    return out;\n"
     "}\n"
     "\n"
     "static inline float4 eval_sky_and_clouds(float2 ndc, constant FrameUniforms &u, thread float3 &outRayDir) {\n"
     "    float4 pNear = u.inv_view_proj_unjittered * float4(ndc, 0.0f, 1.0f);\n"
     "    float4 pFar  = u.inv_view_proj_unjittered * float4(ndc, 1.0f, 1.0f);\n"
     "    float3 ro = u.camera_pos.xyz;\n"
     "    float wNear = (pNear.w >= 0.0f) ? max(pNear.w, 1e-6f) : min(pNear.w, -1e-6f);\n"
     "    float wFar  = (pFar.w  >= 0.0f) ? max(pFar.w,  1e-6f) : min(pFar.w,  -1e-6f);\n"
     "    float3 rd = normalize((pFar.xyz / wFar) - (pNear.xyz / wNear));\n"
     "    outRayDir = rd;\n"
     "\n"
     "    float3 col = eval_sky_color(rd, u);\n"
     "\n"
     "    // 8-step temporal volumetric cumulus cloud deck below floating slices (`flags & 1`)\n"
     "    if ((u.flags_counts.x & 1u) != 0u && abs(rd.y) > 0.015f) {\n"
     "        float cloudTop = u.sky_zenith.w;\n"
     "        float cloudScale = max(abs(cloudTop) * 0.14f, 35.0f);\n"
     "        float cloudBot = cloudTop - cloudScale * 1.4f;\n"
     "        float t0 = (cloudTop - ro.y) / rd.y;\n"
     "        float t1 = (cloudBot - ro.y) / rd.y;\n"
     "        float tMin = max(min(t0, t1), 8.0f);\n"
     "        float maxCloudT = max(cloudScale * 120.0f, 18000.0f);\n"
     "        float tMax = min(max(t0, t1), maxCloudT);\n"
     "        if (tMax > tMin + 1.0f) {\n"
     "            float dt = (tMax - tMin) / 8.0f;\n"
     "            float time = u.water_color.w;\n"
     "            float3 sunDir = normalize(u.sun_dir.xyz);\n"
     "            float sunCos = max(dot(rd, sunDir), 0.0f);\n"
     "            float phase = 0.65f + 0.45f * pow(sunCos, 4.0f);\n"
     "\n"
     "            float3 cloudAccum = float3(0.0f);\n"
     "            float trans = 1.0f;\n"
     "            float3 wind = float3(time * 2.4f, 0.0f, time * 1.1f);\n"
     "            for (int s = 0; s < 8; ++s) {\n"
     "                float t = tMin + (float(s) + 0.5f) * dt;\n"
     "                float3 wp = ro + rd * t;\n"
     "                float hNorm = saturate((wp.y - cloudBot) / max(cloudTop - cloudBot, 1.0f));\n"
     "                float hMask = smoothstep(0.0f, 0.25f, hNorm) * smoothstep(1.0f, 0.65f, hNorm);\n"
     "                float invF = 0.35f / cloudScale;\n"
     "                float n = fbm3((wp + wind) * float3(invF, invF * 2.4f, invF));\n"
     "                float dens = smoothstep(0.46f, 0.78f, n) * hMask;\n"
     "                if (dens > 0.004f) {\n"
     "                    float distFade = exp(-(t / maxCloudT) * 2.1f);\n"
     "                    float alpha = saturate(dens * 0.42f * distFade);\n"
     "                    float3 topLit = mix(u.sky_horizon.rgb * 1.15f, float3(1.08f, 1.04f, 0.98f), 0.72f) * phase;\n"
     "                    float3 botShade = mix(u.sky_zenith.rgb * 0.52f, u.sky_horizon.rgb * 0.72f, 0.5f);\n"
     "                    float3 sampleCol = mix(botShade, topLit, smoothstep(0.15f, 0.85f, hNorm));\n"
     "                    cloudAccum += trans * alpha * sampleCol;\n"
     "                    trans *= (1.0f - alpha);\n"
     "                    if (trans < 0.04f) break;\n"
     "                }\n"
     "            }\n"
     "            col = col * trans + cloudAccum;\n"
     "        }\n"
     "    }\n"
     "    return float4(col, 1.0f);\n"
     "}\n"
     "\n"
     "fragment float4 fworld_sky_fs_hdr(\n"
     "    SkyVertOut in [[stage_in]],\n"
     "    constant FrameUniforms &u [[buffer(0)]]\n"
     ") {\n"
     "    float3 rd;\n"
     "    return eval_sky_and_clouds(in.ndc, u, rd);\n"
     "}\n"
     "\n"
     "fragment MainFragOutMfx fworld_sky_fs_mfx(\n"
     "    SkyVertOut in [[stage_in]],\n"
     "    constant FrameUniforms &u [[buffer(0)]]\n"
     ") {\n"
     "    float3 rd;\n"
     "    float4 skyCol = eval_sky_and_clouds(in.ndc, u, rd);\n"
     "    float3 farPt = u.camera_pos.xyz + rd * 4000.0f;\n"
     "    float4 currC = u.view_proj_unjittered * float4(farPt, 1.0f);\n"
     "    float4 prevC = u.prev_view_proj_unjittered * float4(farPt, 1.0f);\n"
     "    float2 currUV = (currC.xy / max(abs(currC.w), 1e-5f)) * float2(0.5f, -0.5f) + 0.5f;\n"
     "    float2 prevUV = (prevC.xy / max(abs(prevC.w), 1e-5f)) * float2(0.5f, -0.5f) + 0.5f;\n"
     "    MainFragOutMfx out;\n"
     "    out.color = skyCol;\n"
     "    out.motion = (prevUV - currUV) * u.render_params.xy;\n"
     "    return out;\n"
     "}\n"
     "\n"
     "// ============================================================================\n"
     "// Pass 2b/2c: 24-Material Procedural Metal 3 PBR + Water + Shadows + Lights\n"
     "// ============================================================================\n"
     "\n"
     "struct MainVertOut {\n"
     "    float4 position     [[position]];\n"
     "    float3 worldPos;\n"
     "    float3 worldNormal;\n"
     "    float2 uv;\n"
     "    float4 colorLinear;\n"
     "    float4 shadowCoord;\n"
     "    float4 currClip;\n"
     "    float4 prevClip;\n"
     "    uint   materialId   [[flat]];\n"
     "    uint   meshFlags    [[flat]];\n"
     "};\n"
     "\n"
     "vertex MainVertOut fworld_main_vs(\n"
     "    uint vertexId [[vertex_id]],\n"
     "    uint instanceId [[instance_id]],\n"
     "    const device FWorldVertex24Msl *vertices [[buffer(0)]],\n"
     "    const device FWorldInstance64Msl *instances [[buffer(1)]],\n"
     "    const device uint *visibleInstances [[buffer(2)]],\n"
     "    const device float4x4 *nodeMatrices [[buffer(3)]],\n"
     "    const device float4x4 *prevNodeMatrices [[buffer(4)]],\n"
     "    const device FWorldMeshDescMsl *meshes [[buffer(5)]],\n"
     "    constant FrameUniforms &u [[buffer(6)]]\n"
     ") {\n"
     "    uint instIdx = visibleInstances[instanceId];\n"
     "    const device FWorldInstance64Msl &inst = instances[instIdx];\n"
     "    const device FWorldMeshDescMsl &mesh = meshes[inst.mesh_id];\n"
     "    uint safeVert = min(vertexId, max(u.flags_counts.w, 1u) - 1u);\n"
     "    const device FWorldVertex24Msl &v = vertices[safeVert];\n"
     "\n"
     "    uint nodeIdx = min((uint)inst.node_id, max(u.flags_counts.y, 1u) - 1u);\n"
     "    float4x4 localM = unpack_local_mat(inst);\n"
     "    float4x4 worldM = nodeMatrices[nodeIdx] * localM;\n"
     "    float4x4 prevWorldM = prevNodeMatrices[nodeIdx] * localM;\n"
     "\n"
     "    float3 localPos = float3(v.pos);\n"
     "    float4 worldPos = worldM * float4(localPos, 1.0f);\n"
     "    float4 prevWorldPos = prevWorldM * float4(localPos, 1.0f);\n"
     "\n"
     "    uint matId = (inst.material_id < 24u) ? (uint)inst.material_id : (uint)mesh.material_id;\n"
     "    float t = u.water_color.w;\n"
     "    if (matId == 5u) {\n"
     "        // Gentle wind sway for Leaf foliage\n"
     "        float sway = sin(t * 1.9f + worldPos.x * 0.35f + worldPos.z * 0.27f) * 0.065f;\n"
     "        float swayZ = cos(t * 1.5f + worldPos.z * 0.31f - worldPos.x * 0.21f) * 0.045f;\n"
     "        worldPos.x += sway;\n"
     "        worldPos.z += swayZ;\n"
     "    } else if (matId == 11u) {\n"
     "        // Subtle animated ocean/river wave height ripple\n"
     "        worldPos.y += sin(t * 1.6f + worldPos.x * 0.42f) * cos(t * 1.25f + worldPos.z * 0.38f) * 0.035f;\n"
     "    }\n"
     "\n"
     "    float3 localN = decode_oct_normal(v.oct_normal);\n"
     "    float3x3 m3 = float3x3(worldM[0].xyz, worldM[1].xyz, worldM[2].xyz);\n"
     "    float3x3 cof = cofactor3x3(m3);\n"
     "    float det = dot(m3[0], cof[0]);\n"
     "    float3 nw = cof * localN;\n"
     "    if (det < 0.0f) nw = -nw;\n"
     "    float lenSq = dot(nw, nw);\n"
     "    float3 worldN = (lenSq > 1e-12f) ? (nw * rsqrt(lenSq)) : float3(0.0f, 1.0f, 0.0f);\n"
     "\n"
     "    float4 vc = float4(v.color_rgba8) / 255.0f;\n"
     "    float4 ic = float4(inst.color_rgba8) / 255.0f;\n"
     "    float3 linColor = srgb_to_linear(vc.rgb) * srgb_to_linear(ic.rgb);\n"
     "    float alpha = vc.a * ic.a;\n"
     "\n"
     "    MainVertOut out;\n"
     "    out.position = u.view_proj_jittered * worldPos;\n"
     "    out.worldPos = worldPos.xyz;\n"
     "    out.worldNormal = worldN;\n"
     "    out.uv = float2(v.uv_unorm16) / 65535.0f;\n"
     "    out.colorLinear = float4(linColor, alpha);\n"
     "    out.shadowCoord = u.shadow_view_proj * worldPos;\n"
     "    out.currClip = u.view_proj_unjittered * worldPos;\n"
     "    out.prevClip = u.prev_view_proj_unjittered * prevWorldPos;\n"
     "    out.materialId = matId;\n"
     "    out.meshFlags = (uint)mesh.flags;\n"
     "    return out;\n"
     "}\n"
     "\n"
     "static inline float sample_shadow_pcf(\n"
     "    float4 shadowCoord,\n"
     "    depth2d<float> shadowMap,\n"
     "    sampler shadowSampler\n"
     ") {\n"
     "    float3 sc = shadowCoord.xyz / max(abs(shadowCoord.w), 1e-6f);\n"
     "    float2 uv = sc.xy * float2(0.5f, -0.5f) + 0.5f;\n"
     "    if (uv.x < 0.002f || uv.x > 0.998f || uv.y < 0.002f || uv.y > 0.998f || sc.z <= 0.0f || sc.z >= 1.0f) {\n"
     "        return 1.0f;\n"
     "    }\n"
     "    float texel = 1.0f / 1024.0f;\n"
     "    float bias = 0.0018f;\n"
     "    float depth = sc.z - bias;\n"
     "    float s = 0.0f;\n"
     "    s += shadowMap.sample_compare(shadowSampler, uv + float2(-0.75f, -0.35f) * texel, depth);\n"
     "    s += shadowMap.sample_compare(shadowSampler, uv + float2( 0.35f, -0.75f) * texel, depth);\n"
     "    s += shadowMap.sample_compare(shadowSampler, uv + float2( 0.75f,  0.35f) * texel, depth);\n"
     "    s += shadowMap.sample_compare(shadowSampler, uv + float2(-0.35f,  0.75f) * texel, depth);\n"
     "    return s * 0.25f;\n"
     "}\n"
     "\n"
     "static inline float ggx_d(float ndoth, float alpha2) {\n"
     "    float denom = ndoth * ndoth * (alpha2 - 1.0f) + 1.0f;\n"
     "    return alpha2 / max(3.14159265f * denom * denom, 1e-5f);\n"
     "}\n"
     "\n"
     "static inline float4 shade_fworld_fragment(\n"
     "    MainVertOut in,\n"
     "    bool frontFacing,\n"
     "    constant FrameUniforms &u,\n"
     "    depth2d<float> shadowMap,\n"
     "    sampler shadowSampler\n"
     ") {\n"
     "    float3 N = normalize(in.worldNormal);\n"
     "    if (!frontFacing) N = -N;\n"
     "\n"
     "    float3 wp = in.worldPos;\n"
     "    float3 toCam = u.camera_pos.xyz - wp;\n"
     "    float dist = length(toCam);\n"
     "    float3 V = toCam / max(dist, 1e-4f);\n"
     "    float3 L = normalize(u.sun_dir.xyz);\n"
     "    float t = u.water_color.w;\n"
     "\n"
     "    // Distance LOD fade for procedural micro-detail beyond 350m\n"
     "    float detailFade = 1.0f - smoothstep(240.0f, 360.0f, dist);\n"
     "\n"
     "    float3 albedo = in.colorLinear.rgb;\n"
     "    float alpha = in.colorLinear.a;\n"
     "    float roughness = 0.58f;\n"
     "    float metallic = 0.04f;\n"
     "    float3 emissive = float3(0.0f);\n"
     "    float subsurface = 0.0f;\n"
     "    float clearcoat = 0.0f;\n"
     "\n"
     "    uint mat = in.materialId;\n"
     "\n"
     "    if (mat == 0u || mat == 13u || mat == 14u || mat == 15u || mat == 16u) {\n"
     "        // 0 Base, 13 Tile, 14 Marble, 15 Brick, 16 Asphalt\n"
     "        if (mat == 13u) {\n"
     "            roughness = 0.32f;\n"
     "            clearcoat = 0.25f;\n"
     "            if (detailFade > 0.01f) {\n"
     "                float2 g = abs(fract(wp.xz * 1.4f) - 0.5f);\n"
     "                float grout = smoothstep(0.44f, 0.49f, max(g.x, g.y));\n"
     "                albedo *= mix(1.0f, 0.84f, grout * detailFade);\n"
     "            }\n"
     "        } else if (mat == 14u) {\n"
     "            roughness = 0.20f;\n"
     "            clearcoat = 0.45f;\n"
     "            if (detailFade > 0.01f) {\n"
     "                float vein = sin(wp.x * 1.6f + wp.z * 1.1f + noise3(wp * 0.9f) * 5.0f);\n"
     "                albedo *= mix(1.0f, 0.92f + 0.08f * vein, detailFade);\n"
     "            }\n"
     "        } else if (mat == 15u) {\n"
     "            roughness = 0.78f;\n"
     "            if (detailFade > 0.01f) {\n"
     "                float row = floor(wp.y * 4.5f);\n"
     "                float bx = fract((wp.x + wp.z) * 2.2f + row * 0.5f);\n"
     "                float by = fract(wp.y * 4.5f);\n"
     "                float mortar = step(0.92f, bx) + step(0.88f, by);\n"
     "                albedo *= mix(1.0f, 0.80f, saturate(mortar) * detailFade);\n"
     "            }\n"
     "        } else if (mat == 16u) {\n"
     "            roughness = 0.84f;\n"
     "            if (detailFade > 0.01f) {\n"
     "                float grain = noise3(wp * 4.5f);\n"
     "                albedo *= mix(1.0f, 0.88f + 0.22f * grain, detailFade);\n"
     "            }\n"
     "        } else {\n"
     "            roughness = 0.55f;\n"
     "            if (detailFade > 0.01f) {\n"
     "                float micro = noise3(wp * 1.2f);\n"
     "                albedo *= mix(1.0f, 0.94f + 0.12f * micro, detailFade);\n"
     "            }\n"
     "        }\n"
     "    } else if (mat == 1u || mat == 22u) {\n"
     "        // 1 Iron / 22 Train — metallic GGX + crisp rim sky reflection\n"
     "        metallic = (mat == 22u) ? 0.78f : 0.88f;\n"
     "        roughness = (mat == 22u) ? 0.22f : 0.30f;\n"
     "        clearcoat = (mat == 22u) ? 0.55f : 0.15f;\n"
     "    } else if (mat == 2u || mat == 3u) {\n"
     "        // 2 Cloth / 3 Wood — warm diffuse + grain/weave\n"
     "        roughness = (mat == 2u) ? 0.86f : 0.70f;\n"
     "        if (detailFade > 0.01f) {\n"
     "            float g = (mat == 3u)\n"
     "                ? sin((wp.x + wp.z) * 6.0f + noise3(wp * 2.0f) * 3.5f) * 0.5f + 0.5f\n"
     "                : noise3(wp * 7.0f);\n"
     "            albedo *= mix(1.0f, 0.88f + 0.20f * g, detailFade);\n"
     "        }\n"
     "    } else if (mat == 4u || mat == 19u) {\n"
     "        // 4 Lit / 19 Lava — vibrant HDR self-emission feeding Dual-Kawase Bloom\n"
     "        roughness = 0.35f;\n"
     "        if (mat == 19u) {\n"
     "            float crust = fbm3(wp * 0.45f + float3(t * 0.12f, 0.0f, t * 0.08f));\n"
     "            float magma = smoothstep(0.32f, 0.68f, crust);\n"
     "            float pulse = 0.88f + 0.18f * sin(t * 2.2f + wp.x * 0.4f);\n"
     "            float3 hot = float3(1.0f, 0.36f, 0.05f) * 3.8f * pulse;\n"
     "            emissive = mix(albedo * 0.6f, hot, magma);\n"
     "            albedo = mix(albedo * 0.35f, float3(1.0f, 0.55f, 0.12f), magma);\n"
     "        } else {\n"
     "            emissive = max(albedo, float3(0.45f, 0.38f, 0.24f)) * 2.8f;\n"
     "        }\n"
     "    } else if (mat == 5u) {\n"
     "        // 5 Leaf — backlit subsurface sun translucency + dappled variation\n"
     "        roughness = 0.66f;\n"
     "        subsurface = 0.45f;\n"
     "        if (detailFade > 0.01f) {\n"
     "            float canopy = noise3(wp * 0.9f);\n"
     "            albedo *= mix(1.0f, 0.82f + 0.34f * canopy, detailFade);\n"
     "        }\n"
     "    } else if (mat == 6u) {\n"
     "        // 6 Glass — crisp Fresnel clearcoat reflection of sky & sun\n"
     "        roughness = 0.06f;\n"
     "        metallic = 0.12f;\n"
     "        clearcoat = 1.0f;\n"
     "        float glassA = (alpha < 0.98f) ? alpha : 0.55f;\n"
     "        alpha = clamp(glassA, 0.25f, 0.88f);\n"
     "    } else if (mat == 7u || mat == 8u || mat == 10u || mat == 17u) {\n"
     "        // 7 Terrain / 8 Stone / 10 Sand / 17 Snow — stratified noise + micro-normal relief\n"
     "        roughness = (mat == 17u) ? 0.42f : (mat == 10u ? 0.78f : 0.74f);\n"
     "        if (detailFade > 0.01f) {\n"
     "            float nA = noise3(wp * 0.32f);\n"
     "            float nB = noise3(wp * 1.15f + float3(5.3f, 2.1f, 8.7f));\n"
     "            float strata = sin(wp.y * 1.45f + nA * 3.2f) * 0.5f + 0.5f;\n"
     "            float slope = 1.0f - saturate(abs(N.y));\n"
     "            if (mat == 8u) {\n"
     "                albedo *= mix(1.0f, 0.78f + 0.32f * strata + 0.12f * (nB - 0.5f), detailFade);\n"
     "            } else if (mat == 7u) {\n"
     "                albedo *= mix(1.0f, 0.84f + 0.26f * nA + 0.12f * strata * slope, detailFade);\n"
     "            } else if (mat == 10u) {\n"
     "                float ripple = sin(wp.x * 2.4f + wp.z * 1.2f + nA * 2.0f) * 0.5f + 0.5f;\n"
     "                albedo *= mix(1.0f, 0.90f + 0.16f * ripple, detailFade);\n"
     "            } else if (mat == 17u) {\n"
     "                float sparkle = smoothstep(0.84f, 0.97f, noise3(wp * 9.0f));\n"
     "                emissive += float3(0.55f, 0.65f, 0.80f) * sparkle * detailFade;\n"
     "            }\n"
     "            float3 bump = float3(nB - 0.5f, 0.0f, nA - 0.5f) * (0.16f * detailFade);\n"
     "            N = normalize(N + bump);\n"
     "        }\n"
     "    } else if (mat == 9u) {\n"
     "        // 9 Wet — glossy wet stone/surface\n"
     "        roughness = 0.14f;\n"
     "        clearcoat = 0.8f;\n"
     "    } else if (mat == 11u || mat == 12u) {\n"
     "        // 11 Water / 12 Foam — animated multi-octave wave normals, Beer-Lambert turquoise, Fresnel sky\n"
     "        if (mat == 12u) {\n"
     "            roughness = 0.55f;\n"
     "            albedo = mix(albedo, float3(0.95f, 0.98f, 1.0f), 0.6f);\n"
     "        } else {\n"
     "            roughness = 0.07f;\n"
     "            clearcoat = 0.95f;\n"
     "            float w1 = sin(wp.x * 0.65f + t * 1.7f) * cos(wp.z * 0.58f - t * 1.3f);\n"
     "            float w2 = sin((wp.x * 1.4f - wp.z * 1.1f) + t * 2.4f) * 0.5f;\n"
     "            float w3 = noise3(wp * 0.85f + float3(t * 0.6f, 0.0f, -t * 0.45f)) - 0.5f;\n"
     "            float3 waveN = normalize(float3((w1 + w2) * 0.09f + w3 * 0.08f, 1.0f, (w1 - w2) * 0.09f - w3 * 0.08f));\n"
     "            if (abs(N.y) > 0.45f) {\n"
     "                N = normalize(mix(N, waveN, 0.72f * detailFade + 0.25f));\n"
     "            }\n"
     "            float3 deepTint = max(u.water_color.rgb, float3(0.02f, 0.18f, 0.28f));\n"
     "            float3 meshWater = (dot(albedo, float3(1.0f)) > 0.03f) ? albedo : deepTint;\n"
     "            float3 shallowTint = mix(meshWater, float3(0.05f, 0.44f, 0.54f), 0.35f);\n"
     "            float ndotvW = saturate(dot(N, V));\n"
     "            albedo = mix(deepTint, shallowTint, pow(ndotvW, 0.65f));\n"
     "            emissive += mix(deepTint, shallowTint, 0.55f) * 0.24f;\n"
     "            float crest = smoothstep(0.52f, 0.82f, w1 * 0.5f + 0.5f + w3 * 0.4f);\n"
     "            albedo = mix(albedo, float3(0.92f, 0.97f, 1.0f), crest * 0.14f * detailFade);\n"
     "            float baseA = (alpha < 0.98f) ? alpha : mix(0.84f, 0.58f, ndotvW);\n"
     "            alpha = clamp(baseA, 0.28f, 0.92f);\n"
     "        }\n"
     "    } else if (mat == 18u) {\n"
     "        // 18 Town — architectural facade window grid with warm glowing rooms + reflective panes\n"
     "        roughness = 0.44f;\n"
     "        if (detailFade > 0.01f && abs(N.y) < 0.55f) {\n"
     "            float2 fuv = float2(wp.x + wp.z, wp.y);\n"
     "            float2 cell = floor(fuv * float2(0.85f, 0.75f));\n"
     "            float2 loc = fract(fuv * float2(0.85f, 0.75f));\n"
     "            float isWindow = step(0.18f, loc.x) * step(loc.x, 0.82f)\n"
     "                           * step(0.22f, loc.y) * step(loc.y, 0.78f);\n"
     "            float seed = hash31(float3(cell.x, cell.y, floor(wp.x * 0.1f + wp.z * 0.1f)));\n"
     "            float isLit = step(0.58f, seed);\n"
     "            float3 darkGlass = float3(0.05f, 0.09f, 0.16f);\n"
     "            float3 warmRoom = mix(float3(1.0f, 0.76f, 0.36f), float3(1.0f, 0.90f, 0.65f), fract(seed * 7.3f));\n"
     "            albedo = mix(albedo, darkGlass, isWindow * (1.0f - isLit) * detailFade);\n"
     "            roughness = mix(roughness, 0.10f, isWindow * detailFade);\n"
     "            emissive += warmRoom * (isWindow * isLit * 1.95f * detailFade);\n"
     "        }\n"
     "    } else if (mat == 20u) {\n"
     "        // 20 Mist — soft atmospheric translucent layer\n"
     "        roughness = 0.95f;\n"
     "        alpha = clamp(alpha * 0.45f, 0.08f, 0.55f);\n"
     "    } else if (mat == 21u) {\n"
     "        // 21 Whale — wet organic marine skin with subtle rim gloss\n"
     "        roughness = 0.24f;\n"
     "        clearcoat = 0.75f;\n"
     "        subsurface = 0.18f;\n"
     "    } else if (mat == 23u) {\n"
     "        // 23 SkyProp — bright aerial prop\n"
     "        roughness = 0.50f;\n"
     "        emissive = albedo * 0.12f;\n"
     "    }\n"
     "\n"
     "    // ---- Physically-Based Direct + Hemisphere + Shadow + Point Lights ----\n"
     "    float ndotl = max(dot(N, L), 0.0f);\n"
     "    float ndotv = max(dot(N, V), 0.001f);\n"
     "    float3 H = normalize(L + V);\n"
     "    float ndoth = max(dot(N, H), 0.0f);\n"
     "    float vdoth = max(dot(V, H), 0.0f);\n"
     "\n"
     "    float shadow = (mat == 23u || mat == 20u) ? 1.0f : sample_shadow_pcf(in.shadowCoord, shadowMap, shadowSampler);\n"
     "    shadow = mix(0.24f, 1.0f, shadow);\n"
     "\n"
     "    float3 F0 = mix(float3(0.04f), albedo, metallic);\n"
     "    float3 F = F0 + (1.0f - F0) * pow(1.0f - vdoth, 5.0f);\n"
     "    float a = max(roughness * roughness, 0.02f);\n"
     "    float a2 = a * a;\n"
     "    float D = ggx_d(ndoth, a2);\n"
     "    float k = (roughness + 1.0f) * (roughness + 1.0f) * 0.125f;\n"
     "    float G = (ndotv / (ndotv * (1.0f - k) + k)) * (ndotl / (ndotl * (1.0f - k) + k));\n"
     "    float3 spec = (D * G * F) / max(4.0f * ndotv * ndotl, 0.001f);\n"
     "    float3 kD = (1.0f - F) * (1.0f - metallic);\n"
     "\n"
     "    float3 sunRad = float3(1.18f, 1.12f, 1.02f) * 2.35f;\n"
     "    float3 direct = (kD * albedo / 3.14159265f + spec) * sunRad * ndotl * shadow;\n"
     "\n"
     "    // Backlit subsurface scattering for Leaf & Whale\n"
     "    if (subsurface > 0.0f) {\n"
     "        float backLight = pow(saturate(dot(V, -L)), 3.0f) * 0.65f + saturate(-dot(N, L)) * 0.25f;\n"
     "        direct += albedo * sunRad * (backLight * subsurface * mix(0.4f, 1.0f, shadow));\n"
     "    }\n"
     "\n"
     "    // Hemisphere Sky/Horizon/Ground IBL + Specular Sky Reflection\n"
     "    float hemi = N.y * 0.5f + 0.5f;\n"
     "    float3 skyAmb = mix(u.sky_horizon.rgb * 0.55f, u.sky_zenith.rgb * 0.85f, hemi);\n"
     "    float3 groundAmb = mix(u.fog_color.rgb * 0.32f, float3(0.14f, 0.13f, 0.12f), 0.5f);\n"
     "    float3 ambientDiff = mix(groundAmb, skyAmb, hemi) * albedo * (1.0f - metallic * 0.7f);\n"
     "\n"
     "    float3 R = reflect(-V, N);\n"
     "    float3 envSpec = eval_sky_color(R, u);\n"
     "    float fresnelView = pow(1.0f - ndotv, 5.0f);\n"
     "    float3 envF = F0 + (max(float3(1.0f - roughness), F0) - F0) * fresnelView;\n"
     "    float3 ambientSpec = envSpec * envF * mix(0.85f, 0.18f, roughness);\n"
     "    if (clearcoat > 0.0f) {\n"
     "        float ccF = 0.04f + 0.96f * fresnelView;\n"
     "        ambientSpec += envSpec * (ccF * clearcoat * 0.65f);\n"
     "        float ccD = ggx_d(ndoth, 0.008f);\n"
     "        direct += sunRad * (ccD * ccF * clearcoat * 0.08f * ndotl * shadow);\n"
     "    }\n"
     "\n"
     "    // Active nearest point lights (up to 16)\n"
     "    float3 ptAccum = float3(0.0f);\n"
     "    uint lightCount = min(u.flags_counts.z, 16u);\n"
     "    for (uint li = 0u; li < lightCount; ++li) {\n"
     "        FWorldLightMsl lt = u.lights[li];\n"
     "        float3 toL = float3(lt.pos) - wp;\n"
     "        float d2 = dot(toL, toL);\n"
     "        float r2 = max(lt.radius * lt.radius, 1.0f);\n"
     "        if (d2 < r2) {\n"
     "            float d = sqrt(max(d2, 1e-4f));\n"
     "            float3 lp = toL / d;\n"
     "            float nL = max(dot(N, lp), 0.0f);\n"
     "            float ratio = d / max(lt.radius, 0.01f);\n"
     "            float win = saturate(1.0f - ratio * ratio * ratio * ratio);\n"
     "            float atten = (win * win) / (d2 * 0.08f + 1.0f);\n"
     "            ptAccum += albedo * float3(lt.color_rgb) * (lt.intensity * atten * (0.25f + 0.75f * nL));\n"
     "        }\n"
     "    }\n"
     "\n"
     "    float3 color = direct + ambientDiff + ambientSpec + ptAccum + emissive;\n"
     "\n"
     "    // Height-aware exponential aerial perspective haze\n"
     "    float fogDens = max(u.sun_dir.w, 0.0f);\n"
     "    if (fogDens > 1e-6f && mat != 23u) {\n"
     "        float heightScale = exp(-max(wp.y - u.sky_horizon.w, 0.0f) * 0.0025f);\n"
     "        float fd = dist * fogDens * mix(0.75f, 1.10f, heightScale);\n"
     "        float fogFactor = 1.0f - exp(-(fd * fd));\n"
     "        float3 fogCol = mix(u.fog_color.rgb, eval_sky_color(-V, u), 0.35f);\n"
     "        color = mix(color, fogCol, saturate(fogFactor * 0.92f));\n"
     "    }\n"
     "\n"
     "    return float4(max(color, float3(0.0f)), alpha);\n"
     "}\n"
     "\n"
     "fragment float4 fworld_main_fs_hdr(\n"
     "    MainVertOut in [[stage_in]],\n"
     "    bool frontFacing [[front_facing]],\n"
     "    constant FrameUniforms &u [[buffer(0)]],\n"
     "    depth2d<float> shadowMap [[texture(0)]],\n"
     "    sampler shadowSampler [[sampler(0)]]\n"
     ") {\n"
     "    return shade_fworld_fragment(in, frontFacing, u, shadowMap, shadowSampler);\n"
     "}\n"
     "\n"
     "fragment MainFragOutMfx fworld_main_fs_mfx(\n"
     "    MainVertOut in [[stage_in]],\n"
     "    bool frontFacing [[front_facing]],\n"
     "    constant FrameUniforms &u [[buffer(0)]],\n"
     "    depth2d<float> shadowMap [[texture(0)]],\n"
     "    sampler shadowSampler [[sampler(0)]]\n"
     ") {\n"
     "    float4 col = shade_fworld_fragment(in, frontFacing, u, shadowMap, shadowSampler);\n"
     "    float2 currUV = (in.currClip.xy / max(abs(in.currClip.w), 1e-5f)) * float2(0.5f, -0.5f) + 0.5f;\n"
     "    float2 prevUV = (in.prevClip.xy / max(abs(in.prevClip.w), 1e-5f)) * float2(0.5f, -0.5f) + 0.5f;\n"
     "    MainFragOutMfx out;\n"
     "    out.color = col;\n"
     "    out.motion = (prevUV - currUV) * u.render_params.xy;\n"
     "    return out;\n"
     "}\n"
     "\n"
     "// ============================================================================\n"
     "// Pass 3: Half-Res Dual-Kawase Bloom Pyramid\n"
     "// ============================================================================\n"
     "\n"
     "struct FullscreenOut {\n"
     "    float4 position [[position]];\n"
     "    float2 uv;\n"
     "};\n"
     "\n"
     "vertex FullscreenOut fworld_fullscreen_vs(uint vid [[vertex_id]]) {\n"
     "    float2 pos[3] = {\n"
     "        float2(-1.0f, -1.0f),\n"
     "        float2( 3.0f, -1.0f),\n"
     "        float2(-1.0f,  3.0f)\n"
     "    };\n"
     "    FullscreenOut out;\n"
     "    out.position = float4(pos[vid], 0.0f, 1.0f);\n"
     "    out.uv = pos[vid] * float2(0.5f, -0.5f) + 0.5f;\n"
     "    return out;\n"
     "}\n"
     "\n"
     "fragment float4 fworld_bloom_prefilter_fs(\n"
     "    FullscreenOut in [[stage_in]],\n"
     "    texture2d<float> hdrTex [[texture(0)]],\n"
     "    sampler linSampler [[sampler(0)]],\n"
     "    constant PostUniforms &u [[buffer(0)]]\n"
     ") {\n"
     "    float2 hp = 0.5f / max(u.src_size, float2(1.0f));\n"
     "    float3 c = hdrTex.sample(linSampler, in.uv).rgb * 0.5f\n"
     "             + hdrTex.sample(linSampler, in.uv + float2(-hp.x, -hp.y)).rgb * 0.125f\n"
     "             + hdrTex.sample(linSampler, in.uv + float2( hp.x, -hp.y)).rgb * 0.125f\n"
     "             + hdrTex.sample(linSampler, in.uv + float2(-hp.x,  hp.y)).rgb * 0.125f\n"
     "             + hdrTex.sample(linSampler, in.uv + float2( hp.x,  hp.y)).rgb * 0.125f;\n"
     "    float lum = max(c.r, max(c.g, c.b));\n"
     "    float threshold = 1.08f;\n"
     "    float knee = 0.55f;\n"
     "    float soft = clamp(lum - threshold + knee, 0.0f, 2.0f * knee);\n"
     "    soft = (soft * soft) / max(4.0f * knee, 1e-4f);\n"
     "    float contrib = max(soft, lum - threshold) / max(lum, 1e-4f);\n"
     "    return float4(min(c * contrib, float3(8.0f)), 1.0f);\n"
     "}\n"
     "\n"
     "fragment float4 fworld_bloom_down_fs(\n"
     "    FullscreenOut in [[stage_in]],\n"
     "    texture2d<float> srcTex [[texture(0)]],\n"
     "    sampler linSampler [[sampler(0)]],\n"
     "    constant PostUniforms &u [[buffer(0)]]\n"
     ") {\n"
     "    float2 hp = 1.0f / max(u.src_size, float2(1.0f));\n"
     "    float3 sum = srcTex.sample(linSampler, in.uv).rgb * 4.0f;\n"
     "    sum += srcTex.sample(linSampler, in.uv - hp).rgb;\n"
     "    sum += srcTex.sample(linSampler, in.uv + hp).rgb;\n"
     "    sum += srcTex.sample(linSampler, in.uv + float2(hp.x, -hp.y)).rgb;\n"
     "    sum += srcTex.sample(linSampler, in.uv - float2(hp.x, -hp.y)).rgb;\n"
     "    return float4(sum * 0.125f, 1.0f);\n"
     "}\n"
     "\n"
     "fragment float4 fworld_bloom_up_fs(\n"
     "    FullscreenOut in [[stage_in]],\n"
     "    texture2d<float> srcTex [[texture(0)]],\n"
     "    sampler linSampler [[sampler(0)]],\n"
     "    constant PostUniforms &u [[buffer(0)]]\n"
     ") {\n"
     "    float2 hp = 1.0f / max(u.src_size, float2(1.0f));\n"
     "    float3 sum = srcTex.sample(linSampler, in.uv + float2(-hp.x * 2.0f, 0.0f)).rgb;\n"
     "    sum += srcTex.sample(linSampler, in.uv + float2(-hp.x, hp.y)).rgb * 2.0f;\n"
     "    sum += srcTex.sample(linSampler, in.uv + float2(0.0f, hp.y * 2.0f)).rgb;\n"
     "    sum += srcTex.sample(linSampler, in.uv + float2(hp.x, hp.y)).rgb * 2.0f;\n"
     "    sum += srcTex.sample(linSampler, in.uv + float2(hp.x * 2.0f, 0.0f)).rgb;\n"
     "    sum += srcTex.sample(linSampler, in.uv + float2(hp.x, -hp.y)).rgb * 2.0f;\n"
     "    sum += srcTex.sample(linSampler, in.uv + float2(0.0f, -hp.y * 2.0f)).rgb;\n"
     "    sum += srcTex.sample(linSampler, in.uv + float2(-hp.x, -hp.y)).rgb * 2.0f;\n"
     "    return float4(sum / 12.0f, 1.0f);\n"
     "}\n"
     "\n"
     "// ============================================================================\n"
     "// Pass 5: ACES Filmic Tonemapping + Crisp Lanczos Fallback -> BGRA8 IOSurface\n"
     "// ============================================================================\n"
     "\n"
     "static inline float3 aces_filmic(float3 x) {\n"
     "    const float a = 2.51f;\n"
     "    const float b = 0.03f;\n"
     "    const float c = 2.43f;\n"
     "    const float d = 0.59f;\n"
     "    const float e = 0.14f;\n"
     "    return saturate((x * (a * x + b)) / (x * (c * x + d) + e));\n"
     "}\n"
     "\n"
     "fragment float4 fworld_tonemap_fs(\n"
     "    FullscreenOut in [[stage_in]],\n"
     "    texture2d<float> hdrTex [[texture(0)]],\n"
     "    texture2d<float> bloomTex [[texture(1)]],\n"
     "    sampler linSampler [[sampler(0)]],\n"
     "    constant PostUniforms &u [[buffer(0)]]\n"
     ") {\n"
     "    float3 hdr = hdrTex.sample(linSampler, in.uv).rgb;\n"
     "    if (u.use_lanczos != 0u) {\n"
     "        // Crisp edge-preserving Lanczos-inspired 5-tap unsharp reconstruction fallback\n"
     "        float2 px = 1.0f / max(u.src_size, float2(1.0f));\n"
     "        float3 n = hdrTex.sample(linSampler, in.uv + float2(0.0f, -px.y)).rgb;\n"
     "        float3 s = hdrTex.sample(linSampler, in.uv + float2(0.0f,  px.y)).rgb;\n"
     "        float3 e = hdrTex.sample(linSampler, in.uv + float2( px.x, 0.0f)).rgb;\n"
     "        float3 w = hdrTex.sample(linSampler, in.uv + float2(-px.x, 0.0f)).rgb;\n"
     "        float3 minC = min(hdr, min(min(n, s), min(e, w)));\n"
     "        float3 maxC = max(hdr, max(max(n, s), max(e, w)));\n"
     "        float3 blur = (n + s + e + w) * 0.25f;\n"
     "        hdr = clamp(hdr + (hdr - blur) * u.sharpen_amount, minC * 0.92f, maxC * 1.08f);\n"
     "    }\n"
     "\n"
     "    float3 bloom = bloomTex.sample(linSampler, in.uv).rgb;\n"
     "    float3 combined = (hdr + bloom * u.bloom_strength) * u.exposure;\n"
     "\n"
     "    float3 mapped = aces_filmic(combined);\n"
     "    float2 centered = in.uv - 0.5f;\n"
     "    float vignette = 1.0f - dot(centered, centered) * 0.16f;\n"
     "    float3 srgb = linear_to_srgb(mapped * vignette);\n"
     "    return float4(srgb, 1.0f);\n"
     "}\n";

// ============================================================================
// Pure C Math Helpers (Frustum Planes, Halton Jitter, Shadow Ortho VP)
// ============================================================================

static float fworld_halton(uint32_t index, uint32_t base) {
    float f = 1.0f;
    float r = 0.0f;
    uint32_t i = index;
    while (i > 0) {
        f /= (float)base;
        r += f * (float)(i % base);
        i /= base;
    }
    return r;
}

static void fworld_extract_frustum_planes_metal(const float vp[16], float planes[6][4]) {
    // Column-major vp[col*4 + row] -> extract rows r0..r3
    float r0[4] = {vp[0], vp[4], vp[8],  vp[12]};
    float r1[4] = {vp[1], vp[5], vp[9],  vp[13]};
    float r2[4] = {vp[2], vp[6], vp[10], vp[14]};
    float r3[4] = {vp[3], vp[7], vp[11], vp[15]};

    for (int i = 0; i < 4; ++i) {
        planes[0][i] = r3[i] + r0[i]; // Left
        planes[1][i] = r3[i] - r0[i]; // Right
        planes[2][i] = r3[i] + r1[i]; // Bottom
        planes[3][i] = r3[i] - r1[i]; // Top
        planes[4][i] = r2[i];         // Near (Metal z >= 0)
        planes[5][i] = r3[i] - r2[i]; // Far  (Metal z <= w)
    }
    for (int p = 0; p < 6; ++p) {
        float len = sqrtf(planes[p][0] * planes[p][0]
                        + planes[p][1] * planes[p][1]
                        + planes[p][2] * planes[p][2]);
        if (len > 1e-6f) {
            float inv = 1.0f / len;
            planes[p][0] *= inv;
            planes[p][1] *= inv;
            planes[p][2] *= inv;
            planes[p][3] *= inv;
        }
    }
}

static void fworld_mat4_mul(const float a[16], const float b[16], float out[16]) {
    float res[16];
    for (int c = 0; c < 4; ++c) {
        for (int r = 0; r < 4; ++r) {
            res[c * 4 + r] = a[0 * 4 + r] * b[c * 4 + 0]
                           + a[1 * 4 + r] * b[c * 4 + 1]
                           + a[2 * 4 + r] * b[c * 4 + 2]
                           + a[3 * 4 + r] * b[c * 4 + 3];
        }
    }
    memcpy(out, res, sizeof(res));
}

static void fworld_build_shadow_vp(
    const float camera_pos[3],
    const float view_col[16],
    const float sun_dir_in[3],
    float out_vp[16]
) {
    // Camera forward in world space is -row2 of view matrix: -(view[2], view[6], view[10])
    float fwd[3] = {-view_col[2], -view_col[6], -view_col[10]};
    float fwdLen = sqrtf(fwd[0] * fwd[0] + fwd[1] * fwd[1] + fwd[2] * fwd[2]);
    if (fwdLen > 1e-5f) {
        fwd[0] /= fwdLen;
        fwd[1] /= fwdLen;
        fwd[2] /= fwdLen;
    } else {
        fwd[0] = 0.0f; fwd[1] = -0.3f; fwd[2] = -0.95f;
    }

    float sun[3] = {sun_dir_in[0], sun_dir_in[1], sun_dir_in[2]};
    float sunLen = sqrtf(sun[0] * sun[0] + sun[1] * sun[1] + sun[2] * sun[2]);
    if (sunLen > 1e-5f) {
        sun[0] /= sunLen; sun[1] /= sunLen; sun[2] /= sunLen;
    } else {
        sun[0] = 0.48f; sun[1] = 0.76f; sun[2] = 0.44f;
    }

    float focusDist = fabsf(camera_pos[1]) * 1.35f + 45.0f;
    if (focusDist < 45.0f) focusDist = 45.0f;
    if (focusDist > 4500.0f) focusDist = 4500.0f;

    float extent = focusDist * 1.15f;
    if (extent < 65.0f) extent = 65.0f;
    if (extent > 5200.0f) extent = 5200.0f;

    float focus[3] = {
        camera_pos[0] + fwd[0] * (focusDist * 0.65f),
        camera_pos[1] + fwd[1] * (focusDist * 0.65f),
        camera_pos[2] + fwd[2] * (focusDist * 0.65f)
    };

    // Light basis: zAxis points toward sun (RH look-at along -sun)
    float upHint[3] = {0.0f, 1.0f, 0.0f};
    if (fabsf(sun[1]) > 0.96f) {
        upHint[0] = 0.0f; upHint[1] = 0.0f; upHint[2] = 1.0f;
    }
    // xAxis = normalize(cross(upHint, sun))
    float rx[3] = {
        upHint[1] * sun[2] - upHint[2] * sun[1],
        upHint[2] * sun[0] - upHint[0] * sun[2],
        upHint[0] * sun[1] - upHint[1] * sun[0]
    };
    float rxLen = sqrtf(rx[0] * rx[0] + rx[1] * rx[1] + rx[2] * rx[2]);
    if (rxLen > 1e-5f) { rx[0] /= rxLen; rx[1] /= rxLen; rx[2] /= rxLen; }
    // yAxis = cross(sun, rx)
    float ry[3] = {
        sun[1] * rx[2] - sun[2] * rx[1],
        sun[2] * rx[0] - sun[0] * rx[2],
        sun[0] * rx[1] - sun[1] * rx[0]
    };

    // Texel-snap focus in light space to eliminate shadow crawl
    float texelWorld = (2.0f * extent) / (float)kFWorldShadowSize;
    float fx = focus[0] * rx[0] + focus[1] * rx[1] + focus[2] * rx[2];
    float fy = focus[0] * ry[0] + focus[1] * ry[1] + focus[2] * ry[2];
    float fz = focus[0] * sun[0] + focus[1] * sun[1] + focus[2] * sun[2];
    fx = floorf(fx / texelWorld + 0.5f) * texelWorld;
    fy = floorf(fy / texelWorld + 0.5f) * texelWorld;

    float snappedEye[3] = {
        rx[0] * fx + ry[0] * fy + sun[0] * (fz + extent * 1.8f),
        rx[1] * fx + ry[1] * fy + sun[1] * (fz + extent * 1.8f),
        rx[2] * fx + ry[2] * fy + sun[2] * (fz + extent * 1.8f)
    };

    float lightView[16] = {
        rx[0],  ry[0],  sun[0], 0.0f,
        rx[1],  ry[1],  sun[1], 0.0f,
        rx[2],  ry[2],  sun[2], 0.0f,
        -(rx[0] * snappedEye[0] + rx[1] * snappedEye[1] + rx[2] * snappedEye[2]),
        -(ry[0] * snappedEye[0] + ry[1] * snappedEye[1] + ry[2] * snappedEye[2]),
        -(sun[0] * snappedEye[0] + sun[1] * snappedEye[1] + sun[2] * snappedEye[2]),
        1.0f
    };

    float nearZ = 0.5f;
    float farZ = extent * 4.2f;
    float invSpan = 1.0f / (farZ - nearZ);
    // Metal RH orthographic projection mapping z in [-nearZ, -farZ] -> [0, 1]
    float ortho[16] = {
        1.0f / extent, 0.0f,          0.0f,            0.0f,
        0.0f,          1.0f / extent, 0.0f,            0.0f,
        0.0f,          0.0f,         -invSpan,         0.0f,
        0.0f,          0.0f,         -nearZ * invSpan, 1.0f
    };

    fworld_mat4_mul(ortho, lightView, out_vp);
}

// ============================================================================
// Dynamic MetalFX Loader (dlopen — ZERO compile-time MetalFX.framework link!)
// ============================================================================

static BOOL fworld_device_has_unified_memory(id<MTLDevice> device) {
    if (!device) {
        return NO;
    }
#if defined(__MAC_OS_X_VERSION_MAX_ALLOWED) && __MAC_OS_X_VERSION_MAX_ALLOWED >= 101500
    if (@available(macOS 10.15, *)) {
        return [device hasUnifiedMemory];
    }
#endif
    return NO;
}

static Class fworld_load_metalfx_descriptor_class(void) {
    static dispatch_once_t onceToken;
    static Class sDescClass = Nil;
    dispatch_once(&onceToken, ^{
        if (@available(macOS 13.0, *)) {
            void *handle = dlopen(
                "/System/Library/Frameworks/MetalFX.framework/MetalFX",
                RTLD_LAZY | RTLD_LOCAL
            );
            if (handle != NULL) {
                sDescClass = NSClassFromString(@"MTLFXTemporalScalerDescriptor");
            }
        }
    });
    return sDescClass;
}

static id fworld_make_metalfx_temporal_scaler(
    id<MTLDevice> device,
    uint32_t inputW,
    uint32_t inputH,
    uint32_t outputW,
    uint32_t outputH
) {
    if (!fworld_device_has_unified_memory(device)) {
        return nil;
    }
    if (@available(macOS 13.0, *)) {
        Class descCls = fworld_load_metalfx_descriptor_class();
        if (descCls == Nil) {
            return nil;
        }
        SEL supportsSel = NSSelectorFromString(@"supportsDevice:");
        if ([descCls respondsToSelector:supportsSel]) {
            BOOL (*supportsFn)(Class, SEL, id<MTLDevice>) =
                (BOOL (*)(Class, SEL, id<MTLDevice>))objc_msgSend;
            if (!supportsFn(descCls, supportsSel, device)) {
                return nil;
            }
        }

        id desc = [[descCls alloc] init];
        if (!desc) {
            return nil;
        }

        SEL setInW = NSSelectorFromString(@"setInputWidth:");
        SEL setInH = NSSelectorFromString(@"setInputHeight:");
        SEL setOutW = NSSelectorFromString(@"setOutputWidth:");
        SEL setOutH = NSSelectorFromString(@"setOutputHeight:");
        SEL setColorFmt = NSSelectorFromString(@"setColorTextureFormat:");
        SEL setDepthFmt = NSSelectorFromString(@"setDepthTextureFormat:");
        SEL setMotionFmt = NSSelectorFromString(@"setMotionTextureFormat:");
        SEL setOutFmt = NSSelectorFromString(@"setOutputTextureFormat:");
        SEL setAutoExp = NSSelectorFromString(@"setAutoExposureEnabled:");
        SEL setInputContentProps = NSSelectorFromString(@"setInputContentPropertiesEnabled:");
        SEL createScalerSel = NSSelectorFromString(@"newTemporalScalerWithDevice:");

        if (![desc respondsToSelector:setInW]
            || ![desc respondsToSelector:setInH]
            || ![desc respondsToSelector:setOutW]
            || ![desc respondsToSelector:setOutH]
            || ![desc respondsToSelector:setColorFmt]
            || ![desc respondsToSelector:setDepthFmt]
            || ![desc respondsToSelector:setMotionFmt]
            || ![desc respondsToSelector:setOutFmt]
            || ![desc respondsToSelector:createScalerSel]) {
            return nil;
        }

        void (*setUIntFn)(id, SEL, NSUInteger) = (void (*)(id, SEL, NSUInteger))objc_msgSend;
        void (*setFmtFn)(id, SEL, MTLPixelFormat) = (void (*)(id, SEL, MTLPixelFormat))objc_msgSend;
        void (*setBoolFn)(id, SEL, BOOL) = (void (*)(id, SEL, BOOL))objc_msgSend;

        setUIntFn(desc, setInW, (NSUInteger)inputW);
        setUIntFn(desc, setInH, (NSUInteger)inputH);
        setUIntFn(desc, setOutW, (NSUInteger)outputW);
        setUIntFn(desc, setOutH, (NSUInteger)outputH);
        setFmtFn(desc, setColorFmt, MTLPixelFormatRGBA16Float);
        setFmtFn(desc, setDepthFmt, MTLPixelFormatDepth32Float);
        setFmtFn(desc, setMotionFmt, MTLPixelFormatRG16Float);
        setFmtFn(desc, setOutFmt, MTLPixelFormatRGBA16Float);
        if ([desc respondsToSelector:setAutoExp]) {
            setBoolFn(desc, setAutoExp, NO);
        }
        if ([desc respondsToSelector:setInputContentProps]) {
            setBoolFn(desc, setInputContentProps, NO);
        }

        // CRITICAL ARC: `newTemporalScalerWithDevice:` returns a +1 retained object.
        // Receive as `void *` and transfer ownership cleanly via `CFBridgingRelease`.
        void *(*createFn)(id, SEL, id<MTLDevice>) = (void *(*)(id, SEL, id<MTLDevice>))objc_msgSend;
        void *rawScaler = createFn(desc, createScalerSel, device);
        return rawScaler ? CFBridgingRelease(rawScaler) : nil;
    }
    return nil;
}

// ============================================================================
// Core Objective-C Engine Host (`FabushiFWorldMetalEngine`)
// ZERO @property or method names starting with alloc/new/copy/mutableCopy!
// ============================================================================

@interface FabushiFWorldMetalEngine : NSObject {
    IOSurfaceRef _poolSurfaces[3];
    id<MTLTexture> _poolTextures[3];
    id<MTLBuffer> _nodeMatrixBuffers[3];
    uint32_t _lastNodeSlot;
    dispatch_semaphore_t _inFlightSem;
    _Atomic int32_t _lastCompletedSlot;
    _Atomic uint64_t _framesRendered;
    _Atomic uint32_t _lastGpuMicros;
    uint32_t _ringCursor;
    float _prevViewProjUnjittered[16];
    BOOL _hasPrevFrame;
    float _lastShadowCamera[3];
    float _lastShadowPhase;
    uint32_t _shadowFrameCounter;

    // CPU-side categorized mesh draw lists (indices into mesh buffer)
    uint32_t *_opaqueBackList;
    uint32_t  _opaqueBackCount;
    uint32_t *_opaqueDoubleList;
    uint32_t  _opaqueDoubleCount;
    uint32_t *_waterList;
    uint32_t  _waterCount;
    uint32_t *_transparentList;
    uint32_t  _transparentCount;
    uint32_t *_additiveList;
    uint32_t  _additiveCount;
    uint32_t *_shadowList;
    uint32_t  _shadowCount;
    BOOL      _anyShadowCastFlag;
}

@property (nonatomic, strong) id<MTLDevice> gpuDevice;
@property (nonatomic, strong) id<MTLCommandQueue> cmdQueue;
@property (nonatomic, strong) id<MTLLibrary> shaderLibrary;
@property (nonatomic, strong) id<MTLCommandBuffer> latestCommandBuffer;

// Compute pipelines
@property (nonatomic, strong) id<MTLComputePipelineState> resetIndirectPipe;
@property (nonatomic, strong) id<MTLComputePipelineState> cullInstancesPipe;

// Render pipelines (HDR-only and HDR+Motion MRT variants)
@property (nonatomic, strong) id<MTLRenderPipelineState> shadowPipe;
@property (nonatomic, strong) id<MTLRenderPipelineState> skyPipeHdr;
@property (nonatomic, strong) id<MTLRenderPipelineState> skyPipeMfx;
@property (nonatomic, strong) id<MTLRenderPipelineState> opaquePipeHdr;
@property (nonatomic, strong) id<MTLRenderPipelineState> opaquePipeMfx;
@property (nonatomic, strong) id<MTLRenderPipelineState> transparentPipeHdr;
@property (nonatomic, strong) id<MTLRenderPipelineState> transparentPipeMfx;
@property (nonatomic, strong) id<MTLRenderPipelineState> additivePipeHdr;
@property (nonatomic, strong) id<MTLRenderPipelineState> additivePipeMfx;
@property (nonatomic, strong) id<MTLRenderPipelineState> bloomPrefilterPipe;
@property (nonatomic, strong) id<MTLRenderPipelineState> bloomDownPipe;
@property (nonatomic, strong) id<MTLRenderPipelineState> bloomUpPipe;
@property (nonatomic, strong) id<MTLRenderPipelineState> tonemapPipe;

// Depth / Sampler states
@property (nonatomic, strong) id<MTLDepthStencilState> depthWriteLess;
@property (nonatomic, strong) id<MTLDepthStencilState> depthReadOnlyLess;
@property (nonatomic, strong) id<MTLDepthStencilState> depthDisabled;
@property (nonatomic, strong) id<MTLSamplerState> linearClampSampler;
@property (nonatomic, strong) id<MTLSamplerState> shadowPcfSampler;

// Render targets & MetalFX
@property (nonatomic, assign) uint32_t outputWidth;
@property (nonatomic, assign) uint32_t outputHeight;
@property (nonatomic, assign) uint32_t renderWidth;
@property (nonatomic, assign) uint32_t renderHeight;
@property (nonatomic, assign) BOOL metalfxActive;
@property (nonatomic, strong) id metalfxScaler;
@property (nonatomic, strong) id<MTLTexture> hdrColorTex;
@property (nonatomic, strong) id<MTLTexture> upscaledHdrTex;
@property (nonatomic, strong) id<MTLTexture> mainDepthTex;
@property (nonatomic, strong) id<MTLTexture> motionTex;
@property (nonatomic, strong) id<MTLTexture> shadowDepthTex;
@property (nonatomic, strong) id<MTLTexture> bloomHalfTex;
@property (nonatomic, strong) id<MTLTexture> bloomQuarterTex;
@property (nonatomic, strong) id<MTLTexture> bloomUpTex;

// Uploaded world GPU buffers
@property (nonatomic, assign) uint64_t uploadedWorldId;
@property (nonatomic, assign) uint32_t worldFlags;
@property (nonatomic, assign) uint32_t meshCount;
@property (nonatomic, assign) uint32_t vertexCount;
@property (nonatomic, assign) uint32_t indexCount;
@property (nonatomic, assign) uint32_t instanceCount;
@property (nonatomic, assign) uint32_t nodeCount;
@property (nonatomic, strong) id<MTLBuffer> meshBuffer;
@property (nonatomic, strong) id<MTLBuffer> vertexBuffer;
@property (nonatomic, strong) id<MTLBuffer> indexBuffer;
@property (nonatomic, strong) id<MTLBuffer> instanceBuffer;
@property (nonatomic, strong) id<MTLBuffer> bucketOffsetBuffer;
@property (nonatomic, strong) id<MTLBuffer> bucketCountBuffer;
@property (nonatomic, strong) id<MTLBuffer> indirectArgsBuffer;
@property (nonatomic, strong) id<MTLBuffer> shadowIndirectArgsBuffer;
@property (nonatomic, strong) id<MTLBuffer> visibleInstancesBuffer;
@property (nonatomic, strong) id<MTLBuffer> shadowVisibleInstancesBuffer;


- (BOOL)setupPipelines;
- (BOOL)ensureRenderTargetsForWidth:(uint32_t)width height:(uint32_t)height renderScale:(float)scale;
- (void)releasePoolSurfaces;
- (void)releaseMeshLists;
- (int32_t)uploadWorldData:(const FWorldUploadDescC *)desc;
- (IOSurfaceRef)renderViewportFrame:(const FWorldFrameParamsC *)params;
- (void)populateStats:(FWorldEngineStatsC *)outStats;

@end

@implementation FabushiFWorldMetalEngine

- (instancetype)init {
    self = [super init];
    if (!self) {
        return nil;
    }
    _gpuDevice = MTLCreateSystemDefaultDevice();
    if (!_gpuDevice) {
        return nil;
    }
    _cmdQueue = [_gpuDevice newCommandQueue];
    if (!_cmdQueue) {
        return nil;
    }
    _inFlightSem = dispatch_semaphore_create(kFWorldPoolCount);
    atomic_init(&_lastCompletedSlot, -1);
    atomic_init(&_framesRendered, 0);
    atomic_init(&_lastGpuMicros, 0);
    _ringCursor = 0;
    _hasPrevFrame = NO;
    _shadowFrameCounter = 0;

    if (![self setupPipelines]) {
        return nil;
    }
    return self;
}

- (void)dealloc {
    if (_latestCommandBuffer) {
        [_latestCommandBuffer waitUntilCompleted];
        _latestCommandBuffer = nil;
    }
    [self releasePoolSurfaces];
    [self releaseMeshLists];
}

- (void)releaseMeshLists {
    free(_opaqueBackList);   _opaqueBackList = NULL;   _opaqueBackCount = 0;
    free(_opaqueDoubleList); _opaqueDoubleList = NULL; _opaqueDoubleCount = 0;
    free(_waterList);        _waterList = NULL;        _waterCount = 0;
    free(_transparentList);  _transparentList = NULL;  _transparentCount = 0;
    free(_additiveList);     _additiveList = NULL;     _additiveCount = 0;
    free(_shadowList);       _shadowList = NULL;       _shadowCount = 0;
}

- (void)releasePoolSurfaces {
    for (uint32_t i = 0; i < kFWorldPoolCount; ++i) {
        _poolTextures[i] = nil;
        if (_poolSurfaces[i] != NULL) {
            CFRelease(_poolSurfaces[i]);
            _poolSurfaces[i] = NULL;
        }
    }
    atomic_store(&_lastCompletedSlot, -1);
}

- (NSURL *)resolveBinaryArchiveURL {
    NSString *home = NSHomeDirectory();
    if (home.length > 0) {
        NSString *dir = [home stringByAppendingPathComponent:@".fabushi/cache/metal"];
        [[NSFileManager defaultManager] createDirectoryAtPath:dir
                                  withIntermediateDirectories:YES
                                                   attributes:nil
                                                        error:nil];
        return [NSURL fileURLWithPath:[dir stringByAppendingPathComponent:@"fworld_v2_pipelines.mtlarc"]];
    }
    return [NSURL fileURLWithPath:[NSTemporaryDirectory() stringByAppendingPathComponent:@"fabushi_fworld_v2.mtlarc"]];
}

- (id<MTLRenderPipelineState>)buildRenderPipelineWithVertex:(NSString *)vsName
                                                   fragment:(NSString *)fsName
                                                colorFormat:(MTLPixelFormat)colorFmt
                                               motionFormat:(MTLPixelFormat)motionFmt
                                                depthFormat:(MTLPixelFormat)depthFmt
                                                  blendMode:(int32_t)blendMode
                                              binaryArchive:(id)archive {
    id<MTLFunction> vs = [_shaderLibrary newFunctionWithName:vsName];
    if (!vs) {
        return nil;
    }
    id<MTLFunction> fs = fsName ? [_shaderLibrary newFunctionWithName:fsName] : nil;
    if (fsName && !fs) {
        return nil;
    }

    MTLRenderPipelineDescriptor *desc = [[MTLRenderPipelineDescriptor alloc] init];
    desc.vertexFunction = vs;
    desc.fragmentFunction = fs;
    if (colorFmt != MTLPixelFormatInvalid) {
        desc.colorAttachments[0].pixelFormat = colorFmt;
        if (blendMode == 1) {
            // Standard alpha blending
            desc.colorAttachments[0].blendingEnabled = YES;
            desc.colorAttachments[0].sourceRGBBlendFactor = MTLBlendFactorSourceAlpha;
            desc.colorAttachments[0].destinationRGBBlendFactor = MTLBlendFactorOneMinusSourceAlpha;
            desc.colorAttachments[0].rgbBlendOperation = MTLBlendOperationAdd;
            desc.colorAttachments[0].sourceAlphaBlendFactor = MTLBlendFactorOne;
            desc.colorAttachments[0].destinationAlphaBlendFactor = MTLBlendFactorOneMinusSourceAlpha;
            desc.colorAttachments[0].alphaBlendOperation = MTLBlendOperationAdd;
        } else if (blendMode == 2) {
            // Additive blending
            desc.colorAttachments[0].blendingEnabled = YES;
            desc.colorAttachments[0].sourceRGBBlendFactor = MTLBlendFactorSourceAlpha;
            desc.colorAttachments[0].destinationRGBBlendFactor = MTLBlendFactorOne;
            desc.colorAttachments[0].rgbBlendOperation = MTLBlendOperationAdd;
            desc.colorAttachments[0].sourceAlphaBlendFactor = MTLBlendFactorOne;
            desc.colorAttachments[0].destinationAlphaBlendFactor = MTLBlendFactorOne;
            desc.colorAttachments[0].alphaBlendOperation = MTLBlendOperationAdd;
        }
    }
    if (motionFmt != MTLPixelFormatInvalid) {
        desc.colorAttachments[1].pixelFormat = motionFmt;
        desc.colorAttachments[1].blendingEnabled = NO;
    }
    desc.depthAttachmentPixelFormat = depthFmt;

#if defined(__MAC_OS_X_VERSION_MAX_ALLOWED) && __MAC_OS_X_VERSION_MAX_ALLOWED >= 110000
    if (@available(macOS 11.0, *)) {
        if (archive != nil) {
            id<MTLBinaryArchive> binArc = (id<MTLBinaryArchive>)archive;
            desc.binaryArchives = @[binArc];
            [binArc addRenderPipelineFunctionsWithDescriptor:desc error:nil];
        }
    }
#else
    (void)archive;
#endif

    NSError *err = nil;
    id<MTLRenderPipelineState> pso = [_gpuDevice newRenderPipelineStateWithDescriptor:desc error:&err];
    if (!pso && err) {
        NSLog(@"[FabushiFWorld] Pipeline %@/%@ error: %@", vsName, fsName, err);
    }
    return pso;
}

- (BOOL)setupPipelines {
    MTLCompileOptions *opts = [[MTLCompileOptions alloc] init];
    opts.fastMathEnabled = YES;
    NSError *libErr = nil;
    NSString *shaderSrc = [NSString stringWithUTF8String:kFWorldMetalShaderCString];
    _shaderLibrary = [_gpuDevice newLibraryWithSource:shaderSrc options:opts error:&libErr];
    if (!_shaderLibrary) {
        NSLog(@"[FabushiFWorld] MSL compile error: %@", libErr);
        return NO;
    }

    id binaryArchiveObj = nil;
    NSURL *archiveURL = [self resolveBinaryArchiveURL];
#if defined(__MAC_OS_X_VERSION_MAX_ALLOWED) && __MAC_OS_X_VERSION_MAX_ALLOWED >= 110000
    if (@available(macOS 11.0, *)) {
        MTLBinaryArchiveDescriptor *arcDesc = [[MTLBinaryArchiveDescriptor alloc] init];
        if ([[NSFileManager defaultManager] fileExistsAtPath:archiveURL.path]) {
            arcDesc.url = archiveURL;
        }
        id<MTLBinaryArchive> arc = [_gpuDevice newBinaryArchiveWithDescriptor:arcDesc error:nil];
        if (!arc && arcDesc.url != nil) {
            arcDesc.url = nil;
            arc = [_gpuDevice newBinaryArchiveWithDescriptor:arcDesc error:nil];
        }
        binaryArchiveObj = arc;
    }
#endif

    // Compute pipelines
    id<MTLFunction> resetFn = [_shaderLibrary newFunctionWithName:@"fworld_reset_indirect"];
    id<MTLFunction> cullFn = [_shaderLibrary newFunctionWithName:@"fworld_cull_instances"];
    if (!resetFn || !cullFn) {
        return NO;
    }
    NSError *compErr = nil;
    _resetIndirectPipe = [_gpuDevice newComputePipelineStateWithFunction:resetFn error:&compErr];
    _cullInstancesPipe = [_gpuDevice newComputePipelineStateWithFunction:cullFn error:&compErr];
    if (!_resetIndirectPipe || !_cullInstancesPipe) {
        return NO;
    }

    // Shadow & Main pipelines (HDR + MetalFX MRT variants)
    _shadowPipe = [self buildRenderPipelineWithVertex:@"fworld_shadow_vs"
                                             fragment:nil
                                          colorFormat:MTLPixelFormatInvalid
                                         motionFormat:MTLPixelFormatInvalid
                                          depthFormat:MTLPixelFormatDepth32Float
                                            blendMode:0
                                        binaryArchive:binaryArchiveObj];

    _skyPipeHdr = [self buildRenderPipelineWithVertex:@"fworld_sky_vs"
                                             fragment:@"fworld_sky_fs_hdr"
                                          colorFormat:MTLPixelFormatRGBA16Float
                                         motionFormat:MTLPixelFormatInvalid
                                          depthFormat:MTLPixelFormatDepth32Float
                                            blendMode:0
                                        binaryArchive:binaryArchiveObj];

    _skyPipeMfx = [self buildRenderPipelineWithVertex:@"fworld_sky_vs"
                                             fragment:@"fworld_sky_fs_mfx"
                                          colorFormat:MTLPixelFormatRGBA16Float
                                         motionFormat:MTLPixelFormatRG16Float
                                          depthFormat:MTLPixelFormatDepth32Float
                                            blendMode:0
                                        binaryArchive:binaryArchiveObj];

    _opaquePipeHdr = [self buildRenderPipelineWithVertex:@"fworld_main_vs"
                                                fragment:@"fworld_main_fs_hdr"
                                             colorFormat:MTLPixelFormatRGBA16Float
                                            motionFormat:MTLPixelFormatInvalid
                                             depthFormat:MTLPixelFormatDepth32Float
                                               blendMode:0
                                           binaryArchive:binaryArchiveObj];

    _opaquePipeMfx = [self buildRenderPipelineWithVertex:@"fworld_main_vs"
                                                fragment:@"fworld_main_fs_mfx"
                                             colorFormat:MTLPixelFormatRGBA16Float
                                            motionFormat:MTLPixelFormatRG16Float
                                             depthFormat:MTLPixelFormatDepth32Float
                                               blendMode:0
                                           binaryArchive:binaryArchiveObj];

    _transparentPipeHdr = [self buildRenderPipelineWithVertex:@"fworld_main_vs"
                                                     fragment:@"fworld_main_fs_hdr"
                                                  colorFormat:MTLPixelFormatRGBA16Float
                                                 motionFormat:MTLPixelFormatInvalid
                                                  depthFormat:MTLPixelFormatDepth32Float
                                                    blendMode:1
                                                binaryArchive:binaryArchiveObj];

    _transparentPipeMfx = [self buildRenderPipelineWithVertex:@"fworld_main_vs"
                                                     fragment:@"fworld_main_fs_mfx"
                                                  colorFormat:MTLPixelFormatRGBA16Float
                                                 motionFormat:MTLPixelFormatRG16Float
                                                  depthFormat:MTLPixelFormatDepth32Float
                                                    blendMode:1
                                                binaryArchive:binaryArchiveObj];

    _additivePipeHdr = [self buildRenderPipelineWithVertex:@"fworld_main_vs"
                                                  fragment:@"fworld_main_fs_hdr"
                                               colorFormat:MTLPixelFormatRGBA16Float
                                              motionFormat:MTLPixelFormatInvalid
                                               depthFormat:MTLPixelFormatDepth32Float
                                                 blendMode:2
                                             binaryArchive:binaryArchiveObj];

    _additivePipeMfx = [self buildRenderPipelineWithVertex:@"fworld_main_vs"
                                                  fragment:@"fworld_main_fs_mfx"
                                               colorFormat:MTLPixelFormatRGBA16Float
                                              motionFormat:MTLPixelFormatRG16Float
                                               depthFormat:MTLPixelFormatDepth32Float
                                                 blendMode:2
                                             binaryArchive:binaryArchiveObj];

    // Bloom + Tonemap pipelines
    _bloomPrefilterPipe = [self buildRenderPipelineWithVertex:@"fworld_fullscreen_vs"
                                                     fragment:@"fworld_bloom_prefilter_fs"
                                                  colorFormat:MTLPixelFormatRGBA16Float
                                                 motionFormat:MTLPixelFormatInvalid
                                                  depthFormat:MTLPixelFormatInvalid
                                                    blendMode:0
                                                binaryArchive:binaryArchiveObj];

    _bloomDownPipe = [self buildRenderPipelineWithVertex:@"fworld_fullscreen_vs"
                                                fragment:@"fworld_bloom_down_fs"
                                             colorFormat:MTLPixelFormatRGBA16Float
                                            motionFormat:MTLPixelFormatInvalid
                                             depthFormat:MTLPixelFormatInvalid
                                               blendMode:0
                                           binaryArchive:binaryArchiveObj];

    _bloomUpPipe = [self buildRenderPipelineWithVertex:@"fworld_fullscreen_vs"
                                              fragment:@"fworld_bloom_up_fs"
                                           colorFormat:MTLPixelFormatRGBA16Float
                                          motionFormat:MTLPixelFormatInvalid
                                           depthFormat:MTLPixelFormatInvalid
                                             blendMode:0
                                         binaryArchive:binaryArchiveObj];

    _tonemapPipe = [self buildRenderPipelineWithVertex:@"fworld_fullscreen_vs"
                                              fragment:@"fworld_tonemap_fs"
                                           colorFormat:MTLPixelFormatBGRA8Unorm
                                          motionFormat:MTLPixelFormatInvalid
                                           depthFormat:MTLPixelFormatInvalid
                                             blendMode:0
                                         binaryArchive:binaryArchiveObj];

#if defined(__MAC_OS_X_VERSION_MAX_ALLOWED) && __MAC_OS_X_VERSION_MAX_ALLOWED >= 110000
    if (@available(macOS 11.0, *)) {
        if (binaryArchiveObj != nil) {
            id<MTLBinaryArchive> arc = (id<MTLBinaryArchive>)binaryArchiveObj;
            [arc serializeToURL:archiveURL error:nil];
        }
    }
#endif

    if (!_shadowPipe || !_skyPipeHdr || !_opaquePipeHdr || !_transparentPipeHdr
        || !_additivePipeHdr || !_bloomPrefilterPipe || !_bloomDownPipe
        || !_bloomUpPipe || !_tonemapPipe) {
        return NO;
    }

    // Depth stencil states
    MTLDepthStencilDescriptor *dsWrite = [[MTLDepthStencilDescriptor alloc] init];
    dsWrite.depthCompareFunction = MTLCompareFunctionLessEqual;
    dsWrite.depthWriteEnabled = YES;
    _depthWriteLess = [_gpuDevice newDepthStencilStateWithDescriptor:dsWrite];

    MTLDepthStencilDescriptor *dsRead = [[MTLDepthStencilDescriptor alloc] init];
    dsRead.depthCompareFunction = MTLCompareFunctionLessEqual;
    dsRead.depthWriteEnabled = NO;
    _depthReadOnlyLess = [_gpuDevice newDepthStencilStateWithDescriptor:dsRead];

    MTLDepthStencilDescriptor *dsOff = [[MTLDepthStencilDescriptor alloc] init];
    dsOff.depthCompareFunction = MTLCompareFunctionAlways;
    dsOff.depthWriteEnabled = NO;
    _depthDisabled = [_gpuDevice newDepthStencilStateWithDescriptor:dsOff];

    // Samplers
    MTLSamplerDescriptor *linDesc = [[MTLSamplerDescriptor alloc] init];
    linDesc.minFilter = MTLSamplerMinMagFilterLinear;
    linDesc.magFilter = MTLSamplerMinMagFilterLinear;
    linDesc.sAddressMode = MTLSamplerAddressModeClampToEdge;
    linDesc.tAddressMode = MTLSamplerAddressModeClampToEdge;
    _linearClampSampler = [_gpuDevice newSamplerStateWithDescriptor:linDesc];

    MTLSamplerDescriptor *pcfDesc = [[MTLSamplerDescriptor alloc] init];
    pcfDesc.minFilter = MTLSamplerMinMagFilterLinear;
    pcfDesc.magFilter = MTLSamplerMinMagFilterLinear;
    pcfDesc.sAddressMode = MTLSamplerAddressModeClampToEdge;
    pcfDesc.tAddressMode = MTLSamplerAddressModeClampToEdge;
    pcfDesc.compareFunction = MTLCompareFunctionLessEqual;
    _shadowPcfSampler = [_gpuDevice newSamplerStateWithDescriptor:pcfDesc];

    // Persistent 1024x1024 shadow map
    MTLTextureDescriptor *shadowTd =
        [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatDepth32Float
                                                           width:kFWorldShadowSize
                                                          height:kFWorldShadowSize
                                                       mipmapped:NO];
    shadowTd.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
    shadowTd.storageMode = MTLStorageModePrivate;
    _shadowDepthTex = [_gpuDevice newTextureWithDescriptor:shadowTd];

    return (_shadowDepthTex != nil);
}

- (BOOL)ensureRenderTargetsForWidth:(uint32_t)width height:(uint32_t)height renderScale:(float)scale {
    if (width < 64) width = 64;
    if (height < 64) height = 64;
    if (width > 4096) width = 4096;
    if (height > 4096) height = 4096;

    float clampedScale = scale;
    if (clampedScale < 0.50f) clampedScale = 0.50f;
    if (clampedScale > 1.00f) clampedScale = 1.00f;

    uint32_t wantRenderW = (uint32_t)fmaxf(64.0f, roundf((float)width * clampedScale));
    uint32_t wantRenderH = (uint32_t)fmaxf(64.0f, roundf((float)height * clampedScale));
    wantRenderW = (wantRenderW + 1u) & ~1u;
    wantRenderH = (wantRenderH + 1u) & ~1u;

    if (_outputWidth == width
        && _outputHeight == height
        && _renderWidth == wantRenderW
        && _renderHeight == wantRenderH
        && _poolTextures[0] != nil
        && _hdrColorTex != nil) {
        return YES;
    }

    if (_latestCommandBuffer) {
        [_latestCommandBuffer waitUntilCompleted];
        _latestCommandBuffer = nil;
    }

    [self releasePoolSurfaces];

    // Create triple-buffered 256B-row-aligned BGRA8 IOSurfaces
    uint32_t bytesPerRow = ((width * 4u) + 255u) & ~255u;
    uint32_t allocSize = bytesPerRow * height;
    NSDictionary *surfProps = @{
        (NSString *)kIOSurfaceWidth: @(width),
        (NSString *)kIOSurfaceHeight: @(height),
        (NSString *)kIOSurfaceBytesPerElement: @(4),
        (NSString *)kIOSurfaceBytesPerRow: @(bytesPerRow),
        (NSString *)kIOSurfaceAllocSize: @(allocSize),
        (NSString *)kIOSurfacePixelFormat: @(kCVPixelFormatType_32BGRA),
    };

    MTLTextureDescriptor *outTd =
        [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
                                                           width:width
                                                          height:height
                                                       mipmapped:NO];
    outTd.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
    outTd.storageMode = MTLStorageModeShared;

    for (uint32_t i = 0; i < kFWorldPoolCount; ++i) {
        IOSurfaceRef surf = IOSurfaceCreate((__bridge CFDictionaryRef)surfProps);
        if (surf == NULL) {
            [self releasePoolSurfaces];
            return NO;
        }
        IOSurfaceSetValue(surf, CFSTR("IOSurfaceColorSpace"), kCGColorSpaceSRGB);
        id<MTLTexture> tex = [_gpuDevice newTextureWithDescriptor:outTd iosurface:surf plane:0];
        if (!tex) {
            CFRelease(surf);
            [self releasePoolSurfaces];
            return NO;
        }
        _poolSurfaces[i] = surf;
        _poolTextures[i] = tex;
    }

    // Attempt dynamic MetalFX temporal scaler when upscaling on Apple Silicon (macOS 13+)
    _metalfxScaler = nil;
    _metalfxActive = NO;
    if (wantRenderW < width || wantRenderH < height) {
        id scaler = fworld_make_metalfx_temporal_scaler(
            _gpuDevice, wantRenderW, wantRenderH, width, height
        );
        if (scaler != nil && _skyPipeMfx != nil && _opaquePipeMfx != nil) {
            _metalfxScaler = scaler;
            _metalfxActive = YES;
        }
    }

    MTLTextureDescriptor *hdrTd =
        [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float
                                                           width:wantRenderW
                                                          height:wantRenderH
                                                       mipmapped:NO];
    hdrTd.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
    hdrTd.storageMode = MTLStorageModePrivate;
    _hdrColorTex = [_gpuDevice newTextureWithDescriptor:hdrTd];

    // Depth buffer: Memoryless on Apple Silicon TBDR when MetalFX is NOT sampling depth;
    // Private GPU VRAM when MetalFX TemporalScaler reads depthTexture.
    MTLTextureDescriptor *depthTd =
        [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatDepth32Float
                                                           width:wantRenderW
                                                          height:wantRenderH
                                                       mipmapped:NO];
    if (_metalfxActive) {
        depthTd.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
        depthTd.storageMode = MTLStorageModePrivate;
    } else {
        depthTd.usage = MTLTextureUsageRenderTarget;
        depthTd.storageMode = MTLStorageModePrivate;
#if defined(__MAC_OS_X_VERSION_MAX_ALLOWED) && __MAC_OS_X_VERSION_MAX_ALLOWED >= 110000
        if (@available(macOS 11.0, *)) {
            if (fworld_device_has_unified_memory(_gpuDevice)) {
                depthTd.storageMode = MTLStorageModeMemoryless;
            }
        }
#endif
    }
    _mainDepthTex = [_gpuDevice newTextureWithDescriptor:depthTd];

    if (_metalfxActive) {
        MTLTextureDescriptor *motTd =
            [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRG16Float
                                                               width:wantRenderW
                                                              height:wantRenderH
                                                           mipmapped:NO];
        motTd.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
        motTd.storageMode = MTLStorageModePrivate;
        _motionTex = [_gpuDevice newTextureWithDescriptor:motTd];

        MTLTextureDescriptor *upHdrTd =
            [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float
                                                               width:width
                                                              height:height
                                                           mipmapped:NO];
        upHdrTd.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite;
        upHdrTd.storageMode = MTLStorageModePrivate;
        _upscaledHdrTex = [_gpuDevice newTextureWithDescriptor:upHdrTd];
    } else {
        _motionTex = nil;
        _upscaledHdrTex = nil;
    }

    // Half-res & Quarter-res Dual-Kawase Bloom pyramid
    uint32_t halfW = wantRenderW > 2 ? wantRenderW / 2 : 1;
    uint32_t halfH = wantRenderH > 2 ? wantRenderH / 2 : 1;
    uint32_t qtrW = halfW > 2 ? halfW / 2 : 1;
    uint32_t qtrH = halfH > 2 ? halfH / 2 : 1;

    MTLTextureDescriptor *bHalfTd =
        [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float
                                                           width:halfW
                                                          height:halfH
                                                       mipmapped:NO];
    bHalfTd.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
    bHalfTd.storageMode = MTLStorageModePrivate;
    _bloomHalfTex = [_gpuDevice newTextureWithDescriptor:bHalfTd];
    _bloomUpTex = [_gpuDevice newTextureWithDescriptor:bHalfTd];

    MTLTextureDescriptor *bQtrTd =
        [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float
                                                           width:qtrW
                                                          height:qtrH
                                                       mipmapped:NO];
    bQtrTd.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
    bQtrTd.storageMode = MTLStorageModePrivate;
    _bloomQuarterTex = [_gpuDevice newTextureWithDescriptor:bQtrTd];

    _outputWidth = width;
    _outputHeight = height;
    _renderWidth = wantRenderW;
    _renderHeight = wantRenderH;
    _hasPrevFrame = NO;
    return (_hdrColorTex != nil && _mainDepthTex != nil && _bloomHalfTex != nil);
}

- (int32_t)uploadWorldData:(const FWorldUploadDescC *)desc {
    if (!desc || desc->mesh_count == 0 || desc->vertex_count == 0
        || desc->index_count == 0 || desc->instance_count == 0
        || !desc->meshes || !desc->vertices || !desc->indices || !desc->instances) {
        return -1;
    }

    if (_latestCommandBuffer) {
        [_latestCommandBuffer waitUntilCompleted];
        _latestCommandBuffer = nil;
    }

    [self releaseMeshLists];

    uint32_t meshCount = desc->mesh_count;
    uint32_t instCount = desc->instance_count;
    uint32_t nodeCount = desc->num_nodes > 0 ? desc->num_nodes : 1u;

    MTLResourceOptions sharedOpts = MTLResourceStorageModeShared;
    _meshBuffer = [_gpuDevice newBufferWithBytes:desc->meshes
                                          length:(NSUInteger)meshCount * sizeof(FWorldMeshDescC)
                                         options:sharedOpts];
    _vertexBuffer = [_gpuDevice newBufferWithBytes:desc->vertices
                                            length:(NSUInteger)desc->vertex_count * sizeof(FWorldVertex24C)
                                           options:sharedOpts];
    _indexBuffer = [_gpuDevice newBufferWithBytes:desc->indices
                                           length:(NSUInteger)desc->index_count * sizeof(uint32_t)
                                          options:sharedOpts];
    _instanceBuffer = [_gpuDevice newBufferWithBytes:desc->instances
                                              length:(NSUInteger)instCount * sizeof(FWorldInstance64C)
                                             options:sharedOpts];

    if (!_meshBuffer || !_vertexBuffer || !_indexBuffer || !_instanceBuffer) {
        return -2;
    }

    // Count instances per mesh & detect mirrored negative-det instances so they never back-face cull
    uint32_t *counts = (uint32_t *)calloc(meshCount, sizeof(uint32_t));
    uint32_t *offsets = (uint32_t *)calloc(meshCount, sizeof(uint32_t));
    uint8_t  *hasNegDet = (uint8_t *)calloc(meshCount, sizeof(uint8_t));
    if (!counts || !offsets || !hasNegDet) {
        free(counts); free(offsets); free(hasNegDet);
        return -3;
    }

    for (uint32_t i = 0; i < instCount; ++i) {
        const FWorldInstance64C *inst = &desc->instances[i];
        if (inst->mesh_id < meshCount) {
            counts[inst->mesh_id] += 1u;
            const float *m = inst->local_mat_3x4;
            float det = m[0] * (m[5] * m[10] - m[6] * m[9])
                      - m[1] * (m[4] * m[10] - m[6] * m[8])
                      + m[2] * (m[4] * m[9]  - m[5] * m[8]);
            if (det < 0.0f) {
                hasNegDet[inst->mesh_id] = 1;
            }
        }
    }

    uint32_t running = 0;
    for (uint32_t m = 0; m < meshCount; ++m) {
        offsets[m] = running;
        running += counts[m];
    }

    _bucketOffsetBuffer = [_gpuDevice newBufferWithBytes:offsets
                                                  length:(NSUInteger)meshCount * sizeof(uint32_t)
                                                 options:sharedOpts];
    _bucketCountBuffer = [_gpuDevice newBufferWithBytes:counts
                                                 length:(NSUInteger)meshCount * sizeof(uint32_t)
                                                options:sharedOpts];

    NSUInteger indirectBytes = (NSUInteger)meshCount * sizeof(MTLDrawIndexedPrimitivesIndirectArguments);
    NSUInteger visBytes = (NSUInteger)(running > 0 ? running : 1u) * sizeof(uint32_t);
    _indirectArgsBuffer = [_gpuDevice newBufferWithLength:indirectBytes options:MTLResourceStorageModePrivate];
    _shadowIndirectArgsBuffer = [_gpuDevice newBufferWithLength:indirectBytes options:MTLResourceStorageModePrivate];
    _visibleInstancesBuffer = [_gpuDevice newBufferWithLength:visBytes options:MTLResourceStorageModePrivate];
    _shadowVisibleInstancesBuffer = [_gpuDevice newBufferWithLength:visBytes options:MTLResourceStorageModePrivate];

    NSUInteger nodeBytes = (NSUInteger)nodeCount * 16u * sizeof(float);
    for (uint32_t s = 0; s < kFWorldPoolCount; ++s) {
        _nodeMatrixBuffers[s] = [_gpuDevice newBufferWithLength:nodeBytes options:sharedOpts];
        if (!_nodeMatrixBuffers[s]) {
            free(counts); free(offsets); free(hasNegDet);
            return -4;
        }
        float *mat = (float *)_nodeMatrixBuffers[s].contents;
        for (uint32_t n = 0; n < nodeCount; ++n) {
            float *m = mat + n * 16u;
            memset(m, 0, 16 * sizeof(float));
            m[0] = m[5] = m[10] = m[15] = 1.0f;
        }
    }
    _lastNodeSlot = 0;

    // Categorize non-empty meshes by pipeline state
    _opaqueBackList   = (uint32_t *)malloc(meshCount * sizeof(uint32_t));
    _opaqueDoubleList = (uint32_t *)malloc(meshCount * sizeof(uint32_t));
    _waterList        = (uint32_t *)malloc(meshCount * sizeof(uint32_t));
    _transparentList  = (uint32_t *)malloc(meshCount * sizeof(uint32_t));
    _additiveList     = (uint32_t *)malloc(meshCount * sizeof(uint32_t));
    _shadowList       = (uint32_t *)malloc(meshCount * sizeof(uint32_t));

    BOOL anyCastFlag = NO;
    for (uint32_t m = 0; m < meshCount; ++m) {
        if (counts[m] > 0 && (desc->meshes[m].flags & 8u) != 0u) {
            anyCastFlag = YES;
            break;
        }
    }
    _anyShadowCastFlag = anyCastFlag;

    for (uint32_t m = 0; m < meshCount; ++m) {
        if (counts[m] == 0 || desc->meshes[m].index_count == 0) {
            continue;
        }
        const FWorldMeshDescC *md = &desc->meshes[m];
        uint16_t flags = md->flags;
        uint16_t mat = md->material_id;

        if ((flags & 4u) != 0u) {
            _additiveList[_additiveCount++] = m;
        } else if (mat == 11u) {
            _waterList[_waterCount++] = m;
        } else if ((flags & 2u) != 0u || mat == 6u || mat == 20u) {
            _transparentList[_transparentCount++] = m;
        } else if ((flags & 1u) != 0u || hasNegDet[m] != 0) {
            _opaqueDoubleList[_opaqueDoubleCount++] = m;
        } else {
            _opaqueBackList[_opaqueBackCount++] = m;
        }

        BOOL casts = anyCastFlag ? ((flags & 8u) != 0u) : ((flags & (2u | 4u)) == 0u && mat != 11u && mat != 20u && mat != 23u);
        if (casts) {
            _shadowList[_shadowCount++] = m;
        }
    }

    free(counts);
    free(offsets);
    free(hasNegDet);

    _uploadedWorldId = desc->world_id;
    _worldFlags = desc->world_flags;
    _meshCount = meshCount;
    _vertexCount = desc->vertex_count;
    _indexCount = desc->index_count;
    _instanceCount = instCount;
    _nodeCount = nodeCount;
    _hasPrevFrame = NO;
    _shadowFrameCounter = 0;
    atomic_store(&_lastCompletedSlot, -1);
    return 0;
}

- (void)encodeDrawList:(const uint32_t *)list
                 count:(uint32_t)count
               encoder:(id<MTLRenderCommandEncoder>)enc
        indirectBuffer:(id<MTLBuffer>)indirectBuf {
    for (uint32_t i = 0; i < count; ++i) {
        uint32_t meshId = list[i];
        NSUInteger offset = (NSUInteger)meshId * sizeof(MTLDrawIndexedPrimitivesIndirectArguments);
        [enc drawIndexedPrimitives:MTLPrimitiveTypeTriangle
                         indexType:MTLIndexTypeUInt32
                       indexBuffer:_indexBuffer
                 indexBufferOffset:0
                    indirectBuffer:indirectBuf
              indirectBufferOffset:offset];
    }
}

- (IOSurfaceRef)renderViewportFrame:(const FWorldFrameParamsC *)params {
    if (!params || !_meshBuffer || _meshCount == 0) {
        return NULL;
    }

    @autoreleasepool {
        float reqScale = params->render_scale > 0.0f ? params->render_scale : 0.72f;
        if (![self ensureRenderTargetsForWidth:params->width height:params->height renderScale:reqScale]) {
            return NULL;
        }

        // Wait for next triple-buffered IOSurface slot to become free
        dispatch_time_t timeout = dispatch_time(DISPATCH_TIME_NOW, (int64_t)(250 * NSEC_PER_MSEC));
        if (dispatch_semaphore_wait(_inFlightSem, timeout) != 0) {
            int32_t ready = atomic_load(&_lastCompletedSlot);
            if (ready >= 0 && ready < (int32_t)kFWorldPoolCount && _poolSurfaces[ready] != NULL) {
                return (IOSurfaceRef)CFRetain(_poolSurfaces[ready]);
            }
            return NULL;
        }

        uint32_t slot = _ringCursor % kFWorldPoolCount;
        _ringCursor += 1u;
        id<MTLTexture> targetOutTex = _poolTextures[slot];
        if (!targetOutTex) {
            dispatch_semaphore_signal(_inFlightSem);
            return NULL;
        }

        BOOL resetTemporal = (params->reset_temporal != 0) || !_hasPrevFrame;
        uint64_t frameNum = atomic_load(&_framesRendered);

        // Triple-buffered dynamic node matrices (zero CPU/GPU race + exact motion vectors)
        id<MTLBuffer> currNodeBuf = _nodeMatrixBuffers[slot];
        id<MTLBuffer> prevNodeBuf = resetTemporal ? currNodeBuf : _nodeMatrixBuffers[_lastNodeSlot];
        uint32_t copyNodes = params->node_count < _nodeCount ? params->node_count : _nodeCount;
        if (params->node_matrices != NULL && copyNodes > 0) {
            memcpy(currNodeBuf.contents, params->node_matrices, (NSUInteger)copyNodes * 16u * sizeof(float));
        }
        if (resetTemporal) {
            memcpy(_prevViewProjUnjittered, params->view_proj_col_major, 16 * sizeof(float));
        }
        _lastNodeSlot = slot;

        // Sub-pixel Halton (2,3) jitter for MetalFX temporal anti-aliasing
        float jitterPxX = 0.0f;
        float jitterPxY = 0.0f;
        float projJittered[16];
        memcpy(projJittered, params->proj_col_major, 16 * sizeof(float));
        if (_metalfxActive) {
            uint32_t phaseIdx = (uint32_t)(frameNum % 16u) + 1u;
            jitterPxX = fworld_halton(phaseIdx, 2) - 0.5f;
            jitterPxY = fworld_halton(phaseIdx, 3) - 0.5f;
            // Column-major projection: column 2 rows 0 & 1 shift NDC proportionally to clip w
            projJittered[8] += (jitterPxX * 2.0f) / (float)_renderWidth;
            projJittered[9] -= (jitterPxY * 2.0f) / (float)_renderHeight;
        }

        float vpJittered[16];
        fworld_mat4_mul(projJittered, params->view_col_major, vpJittered);

        // Decide whether directional shadow map updates this frame (every 2nd frame or camera/phase change)
        float dx = params->camera_pos[0] - _lastShadowCamera[0];
        float dy = params->camera_pos[1] - _lastShadowCamera[1];
        float dz = params->camera_pos[2] - _lastShadowCamera[2];
        float camMovedSq = dx * dx + dy * dy + dz * dz;
        BOOL updateShadow = (params->force_shadow_update != 0)
            || resetTemporal
            || ((_shadowFrameCounter & 1u) == 0u)
            || (camMovedSq > 4.0f)
            || (fabsf(params->phase - _lastShadowPhase) > 0.002f);
        _shadowFrameCounter += 1u;

        float shadowVP[16];
        fworld_build_shadow_vp(params->camera_pos, params->view_col_major, params->sun_dir, shadowVP);
        if (updateShadow) {
            memcpy(_lastShadowCamera, params->camera_pos, 3 * sizeof(float));
            _lastShadowPhase = params->phase;
        }

        // Populate GPU frame uniforms
        FWorldFrameUniformsGPU frameU;
        memset(&frameU, 0, sizeof(frameU));
        memcpy(frameU.view_proj_jittered, vpJittered, 16 * sizeof(float));
        memcpy(frameU.view_proj_unjittered, params->view_proj_col_major, 16 * sizeof(float));
        memcpy(frameU.prev_view_proj_unjittered, _prevViewProjUnjittered, 16 * sizeof(float));
        memcpy(frameU.inv_view_proj_unjittered, params->inv_view_proj_col_major, 16 * sizeof(float));
        memcpy(frameU.shadow_view_proj, shadowVP, 16 * sizeof(float));
        frameU.camera_pos[0] = params->camera_pos[0];
        frameU.camera_pos[1] = params->camera_pos[1];
        frameU.camera_pos[2] = params->camera_pos[2];
        frameU.camera_pos[3] = params->fov_rad > 0.05f ? params->fov_rad : 1.0472f;
        frameU.sun_dir[0] = params->sun_dir[0];
        frameU.sun_dir[1] = params->sun_dir[1];
        frameU.sun_dir[2] = params->sun_dir[2];
        frameU.sun_dir[3] = params->fog_density;
        frameU.sky_zenith[0] = params->sky_zenith_rgb[0];
        frameU.sky_zenith[1] = params->sky_zenith_rgb[1];
        frameU.sky_zenith[2] = params->sky_zenith_rgb[2];
        frameU.sky_zenith[3] = params->cloud_altitude;
        frameU.sky_horizon[0] = params->sky_horizon_rgb[0];
        frameU.sky_horizon[1] = params->sky_horizon_rgb[1];
        frameU.sky_horizon[2] = params->sky_horizon_rgb[2];
        frameU.sky_horizon[3] = params->water_level;
        frameU.fog_color[0] = params->fog_rgb[0];
        frameU.fog_color[1] = params->fog_rgb[1];
        frameU.fog_color[2] = params->fog_rgb[2];
        frameU.fog_color[3] = params->exposure > 0.05f ? params->exposure : 1.05f;
        frameU.water_color[0] = params->water_rgb[0];
        frameU.water_color[1] = params->water_rgb[1];
        frameU.water_color[2] = params->water_rgb[2];
        frameU.water_color[3] = params->time_secs;
        frameU.render_params[0] = (float)_renderWidth;
        frameU.render_params[1] = (float)_renderHeight;
        frameU.render_params[2] = params->phase;
        frameU.render_params[3] = (float)_outputWidth / (float)_renderWidth;
        uint32_t lightCnt = params->active_light_count;
        if (lightCnt > kFWorldMaxActiveLights) lightCnt = kFWorldMaxActiveLights;
        frameU.flags_counts[0] = _worldFlags;
        frameU.flags_counts[1] = _nodeCount;
        frameU.flags_counts[2] = (params->active_lights != NULL) ? lightCnt : 0u;
        frameU.flags_counts[3] = _vertexCount;
        if (params->active_lights != NULL && lightCnt > 0) {
            memcpy(frameU.lights, params->active_lights, (NSUInteger)lightCnt * sizeof(FWorldLightC));
        }

        // Camera & Shadow culling uniforms
        FWorldCullUniformsGPU camCullU;
        memset(&camCullU, 0, sizeof(camCullU));
        fworld_extract_frustum_planes_metal(params->view_proj_col_major, camCullU.planes);
        camCullU.camera_pos[0] = params->camera_pos[0];
        camCullU.camera_pos[1] = params->camera_pos[1];
        camCullU.camera_pos[2] = params->camera_pos[2];
        float halfTan = tanf(frameU.camera_pos[3] * 0.5f);
        camCullU.proj_scale_px = ((float)_renderHeight * 0.5f) / fmaxf(halfTan, 0.1f);
        camCullU.min_screen_px = 0.65f;
        camCullU.mesh_count = _meshCount;
        camCullU.instance_count = _instanceCount;
        camCullU.node_count = _nodeCount;
        camCullU.shadow_only = 0;
        camCullU.use_shadow_flag = 0;

        id<MTLCommandBuffer> cmdBuf = [_cmdQueue commandBuffer];
        if (!cmdBuf) {
            dispatch_semaphore_signal(_inFlightSem);
            return NULL;
        }

        // ---- Pass 0: Compute Frustum & Screen-Size Culling ----
        id<MTLComputeCommandEncoder> comp = [cmdBuf computeCommandEncoder];
        uint32_t meshCntLocal = _meshCount;
        NSUInteger tgReset = MIN((NSUInteger)_resetIndirectPipe.maxTotalThreadsPerThreadgroup, (NSUInteger)128);
        NSUInteger tgCull = MIN((NSUInteger)_cullInstancesPipe.maxTotalThreadsPerThreadgroup, (NSUInteger)256);
        if (tgReset == 0) tgReset = 64;
        if (tgCull == 0) tgCull = 64;

        NSUInteger groupsReset = ((NSUInteger)_meshCount + tgReset - 1u) / tgReset;
        NSUInteger groupsCull = ((NSUInteger)_instanceCount + tgCull - 1u) / tgCull;

        [comp setComputePipelineState:_resetIndirectPipe];
        [comp setBuffer:_meshBuffer offset:0 atIndex:0];
        [comp setBuffer:_bucketOffsetBuffer offset:0 atIndex:1];
        [comp setBuffer:_indirectArgsBuffer offset:0 atIndex:2];
        [comp setBytes:&meshCntLocal length:sizeof(uint32_t) atIndex:3];
        [comp dispatchThreadgroups:MTLSizeMake(groupsReset, 1, 1)
             threadsPerThreadgroup:MTLSizeMake(tgReset, 1, 1)];

        [comp setComputePipelineState:_cullInstancesPipe];
        [comp setBuffer:_instanceBuffer offset:0 atIndex:0];
        [comp setBuffer:_meshBuffer offset:0 atIndex:1];
        [comp setBuffer:currNodeBuf offset:0 atIndex:2];
        [comp setBuffer:_bucketOffsetBuffer offset:0 atIndex:3];
        [comp setBuffer:_bucketCountBuffer offset:0 atIndex:4];
        [comp setBuffer:_indirectArgsBuffer offset:0 atIndex:5];
        [comp setBuffer:_visibleInstancesBuffer offset:0 atIndex:6];
        [comp setBytes:&camCullU length:sizeof(camCullU) atIndex:7];
        [comp dispatchThreadgroups:MTLSizeMake(groupsCull, 1, 1)
             threadsPerThreadgroup:MTLSizeMake(tgCull, 1, 1)];

        if (updateShadow && _shadowCount > 0) {
            FWorldCullUniformsGPU shCullU = camCullU;
            fworld_extract_frustum_planes_metal(shadowVP, shCullU.planes);
            shCullU.min_screen_px = 0.0f;
            shCullU.shadow_only = 1;
            shCullU.use_shadow_flag = _anyShadowCastFlag ? 1u : 0u;

            [comp setComputePipelineState:_resetIndirectPipe];
            [comp setBuffer:_meshBuffer offset:0 atIndex:0];
            [comp setBuffer:_bucketOffsetBuffer offset:0 atIndex:1];
            [comp setBuffer:_shadowIndirectArgsBuffer offset:0 atIndex:2];
            [comp setBytes:&meshCntLocal length:sizeof(uint32_t) atIndex:3];
            [comp dispatchThreadgroups:MTLSizeMake(groupsReset, 1, 1)
                 threadsPerThreadgroup:MTLSizeMake(tgReset, 1, 1)];

            [comp setComputePipelineState:_cullInstancesPipe];
            [comp setBuffer:_instanceBuffer offset:0 atIndex:0];
            [comp setBuffer:_meshBuffer offset:0 atIndex:1];
            [comp setBuffer:currNodeBuf offset:0 atIndex:2];
            [comp setBuffer:_bucketOffsetBuffer offset:0 atIndex:3];
            [comp setBuffer:_bucketCountBuffer offset:0 atIndex:4];
            [comp setBuffer:_shadowIndirectArgsBuffer offset:0 atIndex:5];
            [comp setBuffer:_shadowVisibleInstancesBuffer offset:0 atIndex:6];
            [comp setBytes:&shCullU length:sizeof(shCullU) atIndex:7];
            [comp dispatchThreadgroups:MTLSizeMake(groupsCull, 1, 1)
                 threadsPerThreadgroup:MTLSizeMake(tgCull, 1, 1)];
        }
        [comp endEncoding];

        // ---- Pass 1: 1024x1024 Directional Shadow Map (always clears depth to 1.0 on updateShadow) ----
        if (updateShadow) {
            MTLRenderPassDescriptor *shPass = [MTLRenderPassDescriptor renderPassDescriptor];
            shPass.depthAttachment.texture = _shadowDepthTex;
            shPass.depthAttachment.loadAction = MTLLoadActionClear;
            shPass.depthAttachment.storeAction = MTLStoreActionStore;
            shPass.depthAttachment.clearDepth = 1.0;

            id<MTLRenderCommandEncoder> shEnc = [cmdBuf renderCommandEncoderWithDescriptor:shPass];
            if (_shadowCount > 0) {
                [shEnc setViewport:(MTLViewport){0, 0, kFWorldShadowSize, kFWorldShadowSize, 0.0, 1.0}];
                [shEnc setRenderPipelineState:_shadowPipe];
                [shEnc setDepthStencilState:_depthWriteLess];
                [shEnc setCullMode:MTLCullModeNone];
                [shEnc setDepthBias:2.0f slopeScale:2.5f clamp:0.01f];
                [shEnc setVertexBuffer:_vertexBuffer offset:0 atIndex:0];
                [shEnc setVertexBuffer:_instanceBuffer offset:0 atIndex:1];
                [shEnc setVertexBuffer:_shadowVisibleInstancesBuffer offset:0 atIndex:2];
                [shEnc setVertexBuffer:currNodeBuf offset:0 atIndex:3];
                [shEnc setVertexBytes:&frameU length:sizeof(frameU) atIndex:4];
                [self encodeDrawList:_shadowList count:_shadowCount encoder:shEnc indirectBuffer:_shadowIndirectArgsBuffer];
            }
            [shEnc endEncoding];
        }

        // ---- Pass 2: Main HDR Forward Pass (Sky + Clouds + 24-Material PBR) ----
        MTLRenderPassDescriptor *mainPass = [MTLRenderPassDescriptor renderPassDescriptor];
        mainPass.colorAttachments[0].texture = _hdrColorTex;
        mainPass.colorAttachments[0].loadAction = MTLLoadActionDontCare;
        mainPass.colorAttachments[0].storeAction = MTLStoreActionStore;
        mainPass.depthAttachment.texture = _mainDepthTex;
        mainPass.depthAttachment.loadAction = MTLLoadActionClear;
        mainPass.depthAttachment.clearDepth = 1.0;
        mainPass.depthAttachment.storeAction = _metalfxActive ? MTLStoreActionStore : MTLStoreActionDontCare;
        if (_metalfxActive && _motionTex != nil) {
            mainPass.colorAttachments[1].texture = _motionTex;
            mainPass.colorAttachments[1].loadAction = MTLLoadActionClear;
            mainPass.colorAttachments[1].clearColor = MTLClearColorMake(0.0, 0.0, 0.0, 0.0);
            mainPass.colorAttachments[1].storeAction = MTLStoreActionStore;
        }

        id<MTLRenderCommandEncoder> mainEnc = [cmdBuf renderCommandEncoderWithDescriptor:mainPass];
        [mainEnc setViewport:(MTLViewport){0, 0, (double)_renderWidth, (double)_renderHeight, 0.0, 1.0}];

        // 2a. Fullscreen Sky Dome + 8-step Volumetric Cloud Deck
        [mainEnc setRenderPipelineState:(_metalfxActive ? _skyPipeMfx : _skyPipeHdr)];
        [mainEnc setDepthStencilState:_depthDisabled];
        [mainEnc setCullMode:MTLCullModeNone];
        [mainEnc setFragmentBytes:&frameU length:sizeof(frameU) atIndex:0];
        [mainEnc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];

        // Bind shared geometry buffers once for all 24-material geometry draw calls
        [mainEnc setVertexBuffer:_vertexBuffer offset:0 atIndex:0];
        [mainEnc setVertexBuffer:_instanceBuffer offset:0 atIndex:1];
        [mainEnc setVertexBuffer:_visibleInstancesBuffer offset:0 atIndex:2];
        [mainEnc setVertexBuffer:currNodeBuf offset:0 atIndex:3];
        [mainEnc setVertexBuffer:prevNodeBuf offset:0 atIndex:4];
        [mainEnc setVertexBuffer:_meshBuffer offset:0 atIndex:5];
        [mainEnc setVertexBytes:&frameU length:sizeof(frameU) atIndex:6];
        [mainEnc setFragmentBytes:&frameU length:sizeof(frameU) atIndex:0];
        [mainEnc setFragmentTexture:_shadowDepthTex atIndex:0];
        [mainEnc setFragmentSamplerState:_shadowPcfSampler atIndex:0];

        // 2b. Opaque Single-Sided (Back-Face Culled)
        if (_opaqueBackCount > 0) {
            [mainEnc setRenderPipelineState:(_metalfxActive ? _opaquePipeMfx : _opaquePipeHdr)];
            [mainEnc setDepthStencilState:_depthWriteLess];
            [mainEnc setFrontFacingWinding:MTLWindingCounterClockwise];
            [mainEnc setCullMode:MTLCullModeBack];
            [self encodeDrawList:_opaqueBackList count:_opaqueBackCount encoder:mainEnc indirectBuffer:_indirectArgsBuffer];
        }

        // 2c. Opaque Double-Sided (Leaves, Mirrored Instances, Flags bit0)
        if (_opaqueDoubleCount > 0) {
            [mainEnc setRenderPipelineState:(_metalfxActive ? _opaquePipeMfx : _opaquePipeHdr)];
            [mainEnc setDepthStencilState:_depthWriteLess];
            [mainEnc setCullMode:MTLCullModeNone];
            [self encodeDrawList:_opaqueDoubleList count:_opaqueDoubleCount encoder:mainEnc indirectBuffer:_indirectArgsBuffer];
        }

        // 2d. Water Surface & Translucent Ocean Aquarium (Depth read-only + Alpha Blend over opaque geometry)
        if (_waterCount > 0) {
            [mainEnc setRenderPipelineState:(_metalfxActive ? _transparentPipeMfx : _transparentPipeHdr)];
            [mainEnc setDepthStencilState:_depthReadOnlyLess];
            [mainEnc setCullMode:MTLCullModeNone];
            [self encodeDrawList:_waterList count:_waterCount encoder:mainEnc indirectBuffer:_indirectArgsBuffer];
        }

        // 2e. Glass & Transparent Alpha-Blended
        if (_transparentCount > 0) {
            [mainEnc setRenderPipelineState:(_metalfxActive ? _transparentPipeMfx : _transparentPipeHdr)];
            [mainEnc setDepthStencilState:_depthReadOnlyLess];
            [mainEnc setCullMode:MTLCullModeNone];
            [self encodeDrawList:_transparentList count:_transparentCount encoder:mainEnc indirectBuffer:_indirectArgsBuffer];
        }

        // 2f. Additive Glows
        if (_additiveCount > 0) {
            [mainEnc setRenderPipelineState:(_metalfxActive ? _additivePipeMfx : _additivePipeHdr)];
            [mainEnc setDepthStencilState:_depthReadOnlyLess];
            [mainEnc setCullMode:MTLCullModeNone];
            [self encodeDrawList:_additiveList count:_additiveCount encoder:mainEnc indirectBuffer:_indirectArgsBuffer];
        }
        [mainEnc endEncoding];

        // ---- Pass 3: Half-Res Dual-Kawase Bloom Pyramid ----
        FWorldPostUniformsGPU postU;
        memset(&postU, 0, sizeof(postU));
        postU.src_size[0] = (float)_renderWidth;
        postU.src_size[1] = (float)_renderHeight;
        postU.dst_size[0] = (float)_bloomHalfTex.width;
        postU.dst_size[1] = (float)_bloomHalfTex.height;

        {
            MTLRenderPassDescriptor *bp = [MTLRenderPassDescriptor renderPassDescriptor];
            bp.colorAttachments[0].texture = _bloomHalfTex;
            bp.colorAttachments[0].loadAction = MTLLoadActionDontCare;
            bp.colorAttachments[0].storeAction = MTLStoreActionStore;
            id<MTLRenderCommandEncoder> enc = [cmdBuf renderCommandEncoderWithDescriptor:bp];
            [enc setRenderPipelineState:_bloomPrefilterPipe];
            [enc setFragmentTexture:_hdrColorTex atIndex:0];
            [enc setFragmentSamplerState:_linearClampSampler atIndex:0];
            [enc setFragmentBytes:&postU length:sizeof(postU) atIndex:0];
            [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
            [enc endEncoding];
        }
        {
            postU.src_size[0] = (float)_bloomHalfTex.width;
            postU.src_size[1] = (float)_bloomHalfTex.height;
            MTLRenderPassDescriptor *bp = [MTLRenderPassDescriptor renderPassDescriptor];
            bp.colorAttachments[0].texture = _bloomQuarterTex;
            bp.colorAttachments[0].loadAction = MTLLoadActionDontCare;
            bp.colorAttachments[0].storeAction = MTLStoreActionStore;
            id<MTLRenderCommandEncoder> enc = [cmdBuf renderCommandEncoderWithDescriptor:bp];
            [enc setRenderPipelineState:_bloomDownPipe];
            [enc setFragmentTexture:_bloomHalfTex atIndex:0];
            [enc setFragmentSamplerState:_linearClampSampler atIndex:0];
            [enc setFragmentBytes:&postU length:sizeof(postU) atIndex:0];
            [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
            [enc endEncoding];
        }
        {
            postU.src_size[0] = (float)_bloomQuarterTex.width;
            postU.src_size[1] = (float)_bloomQuarterTex.height;
            MTLRenderPassDescriptor *bp = [MTLRenderPassDescriptor renderPassDescriptor];
            bp.colorAttachments[0].texture = _bloomUpTex;
            bp.colorAttachments[0].loadAction = MTLLoadActionDontCare;
            bp.colorAttachments[0].storeAction = MTLStoreActionStore;
            id<MTLRenderCommandEncoder> enc = [cmdBuf renderCommandEncoderWithDescriptor:bp];
            [enc setRenderPipelineState:_bloomUpPipe];
            [enc setFragmentTexture:_bloomQuarterTex atIndex:0];
            [enc setFragmentSamplerState:_linearClampSampler atIndex:0];
            [enc setFragmentBytes:&postU length:sizeof(postU) atIndex:0];
            [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
            [enc endEncoding];
        }

        // ---- Pass 4: Dynamic MetalFX Temporal Upscaler (0.72x -> 1.0x) ----
        id<MTLTexture> finalHdrTex = _hdrColorTex;
        BOOL usedMetalFX = NO;
        if (_metalfxActive && _metalfxScaler != nil && _upscaledHdrTex != nil && _motionTex != nil) {
            id scaler = _metalfxScaler;
            SEL setColor = NSSelectorFromString(@"setColorTexture:");
            SEL setDepth = NSSelectorFromString(@"setDepthTexture:");
            SEL setMotion = NSSelectorFromString(@"setMotionTexture:");
            SEL setOut = NSSelectorFromString(@"setOutputTexture:");
            SEL setJitX = NSSelectorFromString(@"setJitterOffsetX:");
            SEL setJitY = NSSelectorFromString(@"setJitterOffsetY:");
            SEL setMotScaleX = NSSelectorFromString(@"setMotionVectorScaleX:");
            SEL setMotScaleY = NSSelectorFromString(@"setMotionVectorScaleY:");
            SEL setDepthRev = NSSelectorFromString(@"setDepthReversed:");
            SEL setReset = NSSelectorFromString(@"setReset:");
            SEL encodeSel = NSSelectorFromString(@"encodeToCommandBuffer:");

            if ([scaler respondsToSelector:setColor] && [scaler respondsToSelector:encodeSel]) {
                void (*setTexFn)(id, SEL, id<MTLTexture>) = (void (*)(id, SEL, id<MTLTexture>))objc_msgSend;
                void (*setFloatFn)(id, SEL, float) = (void (*)(id, SEL, float))objc_msgSend;
                void (*setBoolFn)(id, SEL, BOOL) = (void (*)(id, SEL, BOOL))objc_msgSend;
                void (*encodeFn)(id, SEL, id<MTLCommandBuffer>) =
                    (void (*)(id, SEL, id<MTLCommandBuffer>))objc_msgSend;

                setTexFn(scaler, setColor, _hdrColorTex);
                if ([scaler respondsToSelector:setDepth]) setTexFn(scaler, setDepth, _mainDepthTex);
                if ([scaler respondsToSelector:setMotion]) setTexFn(scaler, setMotion, _motionTex);
                if ([scaler respondsToSelector:setOut]) setTexFn(scaler, setOut, _upscaledHdrTex);
                if ([scaler respondsToSelector:setJitX]) setFloatFn(scaler, setJitX, jitterPxX);
                if ([scaler respondsToSelector:setJitY]) setFloatFn(scaler, setJitY, jitterPxY);
                if ([scaler respondsToSelector:setMotScaleX]) setFloatFn(scaler, setMotScaleX, 1.0f);
                if ([scaler respondsToSelector:setMotScaleY]) setFloatFn(scaler, setMotScaleY, 1.0f);
                if ([scaler respondsToSelector:setDepthRev]) setBoolFn(scaler, setDepthRev, NO);
                if ([scaler respondsToSelector:setReset]) setBoolFn(scaler, setReset, resetTemporal);
                encodeFn(scaler, encodeSel, cmdBuf);
                finalHdrTex = _upscaledHdrTex;
                usedMetalFX = YES;
            }
        }

        // ---- Pass 5: ACES Filmic Tonemap + Bloom Composite -> BGRA8 IOSurface ----
        postU.src_size[0] = (float)finalHdrTex.width;
        postU.src_size[1] = (float)finalHdrTex.height;
        postU.dst_size[0] = (float)_outputWidth;
        postU.dst_size[1] = (float)_outputHeight;
        postU.exposure = frameU.fog_color[3];
        postU.bloom_strength = 0.26f;
        postU.sharpen_amount = 0.35f;
        postU.use_lanczos = (!usedMetalFX && (_renderWidth < _outputWidth)) ? 1u : 0u;

        MTLRenderPassDescriptor *tonePass = [MTLRenderPassDescriptor renderPassDescriptor];
        tonePass.colorAttachments[0].texture = targetOutTex;
        tonePass.colorAttachments[0].loadAction = MTLLoadActionDontCare;
        tonePass.colorAttachments[0].storeAction = MTLStoreActionStore;

        id<MTLRenderCommandEncoder> toneEnc = [cmdBuf renderCommandEncoderWithDescriptor:tonePass];
        [toneEnc setViewport:(MTLViewport){0, 0, (double)_outputWidth, (double)_outputHeight, 0.0, 1.0}];
        [toneEnc setRenderPipelineState:_tonemapPipe];
        [toneEnc setFragmentTexture:finalHdrTex atIndex:0];
        [toneEnc setFragmentTexture:_bloomUpTex atIndex:1];
        [toneEnc setFragmentSamplerState:_linearClampSampler atIndex:0];
        [toneEnc setFragmentBytes:&postU length:sizeof(postU) atIndex:0];
        [toneEnc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
        [toneEnc endEncoding];

        // Save unjittered VP for next frame's temporal motion vectors
        memcpy(_prevViewProjUnjittered, params->view_proj_col_major, 16 * sizeof(float));
        _hasPrevFrame = YES;

        dispatch_semaphore_t sem = _inFlightSem;
        __weak FabushiFWorldMetalEngine *weakSelf = self;
        uint32_t completedSlot = slot;
        [cmdBuf addCompletedHandler:^(id<MTLCommandBuffer> completedBuf) {
            FabushiFWorldMetalEngine *strongSelf = weakSelf;
            if (strongSelf != nil) {
#if defined(__MAC_OS_X_VERSION_MAX_ALLOWED) && __MAC_OS_X_VERSION_MAX_ALLOWED >= 101500
                if (@available(macOS 10.15, *)) {
                    CFTimeInterval gpuStart = completedBuf.GPUStartTime;
                    CFTimeInterval gpuEnd = completedBuf.GPUEndTime;
                    if (gpuEnd > gpuStart && gpuStart > 0.0) {
                        uint32_t us = (uint32_t)((gpuEnd - gpuStart) * 1000000.0);
                        atomic_store(&strongSelf->_lastGpuMicros, us);
                    }
                }
#endif
                atomic_store(&strongSelf->_lastCompletedSlot, (int32_t)completedSlot);
                atomic_fetch_add(&strongSelf->_framesRendered, 1u);
            }
            dispatch_semaphore_signal(sem);
        }];

        _latestCommandBuffer = cmdBuf;
        [cmdBuf commit];

        int32_t readySlot = atomic_load(&_lastCompletedSlot);
        if (params->sync_wait != 0 || readySlot < 0 || resetTemporal) {
            [cmdBuf waitUntilCompleted];
            readySlot = (int32_t)slot;
            atomic_store(&_lastCompletedSlot, readySlot);
        }

        if (readySlot >= 0 && readySlot < (int32_t)kFWorldPoolCount && _poolSurfaces[readySlot] != NULL) {
            return (IOSurfaceRef)CFRetain(_poolSurfaces[readySlot]);
        }
        return NULL;
    }
}

- (void)populateStats:(FWorldEngineStatsC *)outStats {
    if (!outStats) {
        return;
    }
    memset(outStats, 0, sizeof(*outStats));
    outStats->metal_available = (_gpuDevice != nil) ? 1u : 0u;
    outStats->metalfx_active = _metalfxActive ? 1u : 0u;
    outStats->unified_memory = fworld_device_has_unified_memory(_gpuDevice) ? 1u : 0u;
    outStats->render_width = _renderWidth;
    outStats->render_height = _renderHeight;
    outStats->output_width = _outputWidth;
    outStats->output_height = _outputHeight;
    outStats->mesh_count = _meshCount;
    outStats->instance_count = _instanceCount;
    outStats->last_gpu_ms = (float)atomic_load(&_lastGpuMicros) / 1000.0f;
    outStats->frames_rendered = atomic_load(&_framesRendered);
}

@end

// ============================================================================
// C-ABI Exported FFI Entry Points
// ============================================================================

void *fabushi_fworld_engine_create(void) {
    @autoreleasepool {
        FabushiFWorldMetalEngine *engine = [[FabushiFWorldMetalEngine alloc] init];
        if (!engine) {
            return NULL;
        }
        return (void *)CFBridgingRetain(engine);
    }
}

void fabushi_fworld_engine_destroy(void *engine) {
    if (!engine) {
        return;
    }
    @autoreleasepool {
        FabushiFWorldMetalEngine *obj = (FabushiFWorldMetalEngine *)CFBridgingRelease(engine);
        (void)obj;
    }
}

int32_t fabushi_fworld_engine_upload_world(void *engine, const FWorldUploadDescC *desc) {
    if (!engine || !desc) {
        return -1;
    }
    @autoreleasepool {
        FabushiFWorldMetalEngine *obj = (__bridge FabushiFWorldMetalEngine *)engine;
        return [obj uploadWorldData:desc];
    }
}

void *fabushi_fworld_engine_render_frame(void *engine, const FWorldFrameParamsC *params) {
    if (!engine || !params) {
        return NULL;
    }
    @autoreleasepool {
        FabushiFWorldMetalEngine *obj = (__bridge FabushiFWorldMetalEngine *)engine;
        IOSurfaceRef surf = [obj renderViewportFrame:params];
        return (void *)surf;
    }
}

void fabushi_fworld_release_iosurface(void *iosurface_ptr) {
    if (iosurface_ptr != NULL) {
        CFRelease((CFTypeRef)iosurface_ptr);
    }
}

int32_t fabushi_fworld_engine_get_stats(void *engine, FWorldEngineStatsC *out_stats) {
    if (!engine || !out_stats) {
        return -1;
    }
    @autoreleasepool {
        FabushiFWorldMetalEngine *obj = (__bridge FabushiFWorldMetalEngine *)engine;
        [obj populateStats:out_stats];
        return 0;
    }
}

#endif // !FABUSHI_FWORLD_C_ABI_ONLY
