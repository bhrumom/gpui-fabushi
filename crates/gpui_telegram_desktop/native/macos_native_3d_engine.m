// Zero-WebView Native macOS Metal 3 / Dynamic MetalFX / Memoryless TBDR 120Hz 3D Engine
// & Hardware AVFoundation/VideoToolbox Zero-Copy `32BGRA` IOSurface Twin Player.
//
// Compiled with ARC (-fobjc-arc) on macOS via build.rs and linked against
// Metal, IOSurface, CoreVideo, CoreMedia, AVFoundation, QuartzCore, AppKit, and Foundation.
// NOTE: MetalFX is intentionally NOT hard-linked at compile time so builds succeed on every
// macOS SDK; instead we dynamically `dlopen` MetalFX.framework and probe
// `MTLFXTemporalScalerDescriptor` via Objective-C runtime selectors on Apple Silicon macOS 13+.

#import <AVFoundation/AVFoundation.h>
#import <Cocoa/Cocoa.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <IOSurface/IOSurface.h>
#import <Metal/Metal.h>
#import <QuartzCore/QuartzCore.h>
#import <objc/message.h>
#import <objc/runtime.h>

#include <dlfcn.h>
#include <mach/mach_time.h>
#include <math.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

// ============================================================================
// Shared C-ABI Structures (Bit-for-Bit Identical Across C, Rust, and Metal MSL)
// ============================================================================

typedef struct {
    float pos[3];                   // 0..12
    int16_t oct_normal_snorm16[2];  // 12..16
    uint16_t uv_unorm16[2];         // 16..20
    uint8_t albedo_rgba8[4];        // 20..24
    uint8_t rough_metal_ao_mat[4];  // 24..28
    uint32_t pad;                   // 28..32
} FabushiNativeVertex32;

_Static_assert(sizeof(FabushiNativeVertex32) == 32, "FabushiNativeVertex32 must be 32 bytes");

typedef struct {
    float model_3x4[12];     // 0..48 (4x float3 columns [X, Y, Z, T] or 3x float4 rows)
    uint8_t color_rgba8[4];  // 48..52
    float uniform_scale;     // 52..56
    float bounding_radius;   // 56..60
    uint16_t mesh_id;        // 60..62
    uint8_t material_kind;   // 62..63
    uint8_t lod_mask;        // 63..64
} FabushiNativeInstance64;

_Static_assert(sizeof(FabushiNativeInstance64) == 64, "FabushiNativeInstance64 must be 64 bytes");

typedef struct {
    uint32_t index_offset;
    uint32_t index_count;
    int32_t base_vertex;
    uint32_t instance_out_base;
    uint32_t instance_capacity;
    uint32_t default_material_kind;
    uint32_t flags;
    uint32_t reserved;
} FabushiNativeMeshRange;

_Static_assert(sizeof(FabushiNativeMeshRange) == 32, "FabushiNativeMeshRange must be 32 bytes");

typedef struct {
    float pos_radius[4];       // xyz = world position, w = attenuation radius
    float color_intensity[4];  // rgb = linear light color, w = intensity
} FabushiNativePointLight;

_Static_assert(sizeof(FabushiNativePointLight) == 32, "FabushiNativePointLight must be 32 bytes");

typedef struct {
    float view_proj[16];             // 0..64
    float unjittered_view_proj[16];  // 64..128
    float prev_view_proj[16];        // 128..192
    float inv_view_proj[16];         // 192..256
    float frustum_planes[6][4];      // 256..352
    float camera_pos_time[4];        // 352..368
    float sun_dir_elev[4];           // 368..384
    float sun_color_turn[4];         // 384..400
    float fog_sky_params[4];         // 400..416
    float lod_jitter_params[4];      // 416..432
    float resolution_params[4];      // 432..448
    FabushiNativePointLight point_lights[4];  // 448..576
    uint32_t counts_flags[4];        // 576..592
} FabushiNativeFrameUniforms;

_Static_assert(sizeof(FabushiNativeFrameUniforms) == 592, "FabushiNativeFrameUniforms must be 592 bytes");

typedef struct {
    const FabushiNativeVertex32 *vertices;
    uint32_t vertex_count;
    uint32_t vertices_page_aligned_nocopy;
    const uint32_t *indices;
    uint32_t index_count;
    uint32_t indices_page_aligned_nocopy;
    const FabushiNativeInstance64 *instances;
    uint32_t instance_count;
    uint32_t instances_page_aligned_nocopy;
    const FabushiNativeMeshRange *meshes;
    uint32_t mesh_count;
    const uint8_t *seed_tex_rgba8;
    uint32_t seed_tex_width;
    uint32_t seed_tex_height;
    const uint8_t *cumulus_tex_rgba8;
    uint32_t cumulus_tex_width;
    uint32_t cumulus_tex_height;
} FabushiNativeSceneUploadDesc;

typedef struct {
    uint32_t output_width;
    uint32_t output_height;
    uint32_t internal_width;
    uint32_t internal_height;
    uint32_t visible_instances;
    uint32_t lod0_instances;
    uint32_t lod1_instances;
    uint32_t lod2_instances;
    uint32_t metalfx_active;
    uint32_t memoryless_depth_active;
    uint32_t binary_archive_hit;
    uint32_t zero_copy_uma_buffers;
    float last_cpu_encode_ms;
    float last_gpu_frame_ms;
    uint64_t rendered_frames;
} FabushiNative3DTelemetry;

typedef struct {
    uint32_t indexCount;
    uint32_t instanceCount;
    uint32_t indexStart;
    int32_t baseVertex;
    uint32_t baseInstance;
} FabushiDrawIndexedIndirectArgs;

_Static_assert(sizeof(FabushiDrawIndexedIndirectArgs) == 20, "Indirect args must match Metal layout");

typedef struct {
    float col0[4];
    float col1[4];
    float col2[4];
    float col3[4];
    float tint_scale[4];
    uint32_t mat_lod_mesh_flags[4];
} FabushiGpuVisibleInstance;

_Static_assert(sizeof(FabushiGpuVisibleInstance) == 96, "FabushiGpuVisibleInstance must be 96 bytes");

enum {
    kFabushiTripleBufferSlots = 3,
    kFabushiFrameFlagCameraCutReset = (1u << 0),
    kFabushiFrameFlagEnableMetalFX = (1u << 1),
    kFabushiFrameFlagMatrixRowMajor = (1u << 2),
    kFabushiFrameFlagEnableSsr = (1u << 3),
    kFabushiFrameFlagEnableClouds = (1u << 4),
    kFabushiFrameFlagEnableBloom = (1u << 5),
};

// ============================================================================
// Embedded Metal Shading Language (MSL) Source
// ============================================================================
// Compiled once on engine startup and persisted to `~/.fabushi/cache/fabushi_native_3d.metallib.bin`
// via `MTLBinaryArchive` for sub-millisecond warm startup across app launches.

static NSString *const kFabushiNative3DMslSource = @
"#include <metal_stdlib>\n"
"using namespace metal;\n"
"\n"
"struct MslPackedVertex32 {\n"
"    packed_float3 pos;\n"
"    short2 oct_normal;\n"
"    ushort2 uv_unorm;\n"
"    uchar4 albedo_rgba;\n"
"    uchar4 rough_metal_ao_mat;\n"
"    uint pad;\n"
"};\n"
"static_assert(sizeof(MslPackedVertex32) == 32, \"MslPackedVertex32 must be 32 bytes\");\n"
"\n"
"struct MslInstance64 {\n"
"    float model_3x4[12];\n"
"    uchar4 color_rgba8;\n"
"    float uniform_scale;\n"
"    float bounding_radius;\n"
"    ushort mesh_id;\n"
"    uchar material_kind;\n"
"    uchar lod_mask;\n"
"};\n"
"static_assert(sizeof(MslInstance64) == 64, \"MslInstance64 must be 64 bytes\");\n"
"\n"
"struct MslMeshRange {\n"
"    uint index_offset;\n"
"    uint index_count;\n"
"    int base_vertex;\n"
"    uint instance_out_base;\n"
"    uint instance_capacity;\n"
"    uint default_material_kind;\n"
"    uint flags;\n"
"    uint reserved;\n"
"};\n"
"static_assert(sizeof(MslMeshRange) == 32, \"MslMeshRange must be 32 bytes\");\n"
"\n"
"struct MslPointLight {\n"
"    float4 pos_radius;\n"
"    float4 color_intensity;\n"
"};\n"
"static_assert(sizeof(MslPointLight) == 32, \"MslPointLight must be 32 bytes\");\n"
"\n"
"struct MslFrameUniforms {\n"
"    float4x4 view_proj;\n"
"    float4x4 unjittered_view_proj;\n"
"    float4x4 prev_view_proj;\n"
"    float4x4 inv_view_proj;\n"
"    float4 frustum_planes[6];\n"
"    float4 camera_pos_time;\n"
"    float4 sun_dir_elev;\n"
"    float4 sun_color_turn;\n"
"    float4 fog_sky_params;\n"
"    float4 lod_jitter_params;\n"
"    float4 resolution_params;\n"
"    MslPointLight point_lights[4];\n"
"    uint4 counts_flags;\n"
"};\n"
"static_assert(sizeof(MslFrameUniforms) == 592, \"MslFrameUniforms must be 592 bytes\");\n"
"\n"
"struct MslDrawIndexedIndirectArgs {\n"
"    uint indexCount;\n"
"    atomic_uint instanceCount;\n"
"    uint indexStart;\n"
"    int baseVertex;\n"
"    uint baseInstance;\n"
"};\n"
"\n"
"struct MslVisibleInstance {\n"
"    float4 col0;\n"
"    float4 col1;\n"
"    float4 col2;\n"
"    float4 col3;\n"
"    float4 tint_scale;\n"
"    uint4 mat_lod_mesh_flags;\n"
"};\n"
"static_assert(sizeof(MslVisibleInstance) == 96, \"MslVisibleInstance must be 96 bytes\");\n"
"\n"
"static inline float3 oct_decode_snorm16(short2 e) {\n"
"    float2 f = clamp(float2(e) / 32767.0f, -1.0f, 1.0f);\n"
"    float3 n = float3(f.x, f.y, 1.0f - abs(f.x) - abs(f.y));\n"
"    float t = saturate(-n.z);\n"
"    n.x += (n.x >= 0.0f) ? -t : t;\n"
"    n.y += (n.y >= 0.0f) ? -t : t;\n"
"    return normalize(n);\n"
"}\n"
"\n"
"static inline float3 srgb_to_linear_fast(float3 c) {\n"
"    return pow(max(c, float3(0.0f)), float3(2.2f));\n"
"}\n"
"\n"
"static inline float4x4 unpack_instance_matrix(MslInstance64 inst, uint flags, float turn_phase, uint mesh_flags) {\n"
"    float4 c0, c1, c2, c3;\n"
"    if ((flags & 4u) != 0u) {\n"
"        // Row-major 3x4 [r0.xyzw, r1.xyzw, r2.xyzw]\n"
"        c0 = float4(inst.model_3x4[0], inst.model_3x4[4], inst.model_3x4[8],  0.0f);\n"
"        c1 = float4(inst.model_3x4[1], inst.model_3x4[5], inst.model_3x4[9],  0.0f);\n"
"        c2 = float4(inst.model_3x4[2], inst.model_3x4[6], inst.model_3x4[10], 0.0f);\n"
"        c3 = float4(inst.model_3x4[3], inst.model_3x4[7], inst.model_3x4[11], 1.0f);\n"
"    } else {\n"
"        // Column-major 4x3 [col0.xyz, col1.xyz, col2.xyz, trans.xyz]\n"
"        c0 = float4(inst.model_3x4[0], inst.model_3x4[1], inst.model_3x4[2],  0.0f);\n"
"        c1 = float4(inst.model_3x4[3], inst.model_3x4[4], inst.model_3x4[5],  0.0f);\n"
"        c2 = float4(inst.model_3x4[6], inst.model_3x4[7], inst.model_3x4[8],  0.0f);\n"
"        c3 = float4(inst.model_3x4[9], inst.model_3x4[10], inst.model_3x4[11], 1.0f);\n"
"    }\n"
"    float4x4 m = float4x4(c0, c1, c2, c3);\n"
"    // Optional Great-Turn wedge inversion around local pivot when mesh flag bit 2 is set\n"
"    if ((mesh_flags & 4u) != 0u && abs(turn_phase) > 1e-4f) {\n"
"        float ang = turn_phase * 3.14159265f;\n"
"        float ca = cos(ang);\n"
"        float sa = sin(ang);\n"
"        float4x4 rx = float4x4(\n"
"            float4(1.0f, 0.0f, 0.0f, 0.0f),\n"
"            float4(0.0f,   ca,   sa, 0.0f),\n"
"            float4(0.0f,  -sa,   ca, 0.0f),\n"
"            float4(0.0f, 0.0f, 0.0f, 1.0f)\n"
"        );\n"
"        m = m * rx;\n"
"    }\n"
"    return m;\n"
"}\n"
"\n"
"// ----------------------------------------------------------------------------\n"
"// 1. GPU Compute Culling & 3-Tier Distance Material LOD Kernels\n"
"// ----------------------------------------------------------------------------\n"
"kernel void fabushi_reset_indirect_args(\n"
"    device MslDrawIndexedIndirectArgs *indirectArgs [[buffer(0)]],\n"
"    constant MslMeshRange *meshRanges [[buffer(1)]],\n"
"    device atomic_uint *cullCounters [[buffer(2)]],\n"
"    constant uint &meshCount [[buffer(3)]],\n"
"    uint gid [[thread_position_in_grid]]\n"
") {\n"
"    if (gid < 4u) {\n"
"        atomic_store_explicit(&cullCounters[gid], 0u, memory_order_relaxed);\n"
"    }\n"
"    if (gid < meshCount) {\n"
"        MslMeshRange mr = meshRanges[gid];\n"
"        indirectArgs[gid].indexCount = mr.index_count;\n"
"        atomic_store_explicit(&indirectArgs[gid].instanceCount, 0u, memory_order_relaxed);\n"
"        indirectArgs[gid].indexStart = mr.index_offset;\n"
"        indirectArgs[gid].baseVertex = mr.base_vertex;\n"
"        indirectArgs[gid].baseInstance = mr.instance_out_base;\n"
"    }\n"
"}\n"
"\n"
"kernel void fabushi_compute_cull_instances(\n"
"    constant MslInstance64 *instances [[buffer(0)]],\n"
"    constant MslMeshRange *meshRanges [[buffer(1)]],\n"
"    constant MslFrameUniforms &uniforms [[buffer(2)]],\n"
"    device MslDrawIndexedIndirectArgs *indirectArgs [[buffer(3)]],\n"
"    device MslVisibleInstance *visibleInstances [[buffer(4)]],\n"
"    device atomic_uint *cullCounters [[buffer(5)]],\n"
"    uint gid [[thread_position_in_grid]]\n"
") {\n"
"    uint totalInstances = uniforms.counts_flags.x;\n"
"    uint meshCount = uniforms.counts_flags.y;\n"
"    uint flags = uniforms.counts_flags.w;\n"
"    if (gid >= totalInstances) {\n"
"        return;\n"
"    }\n"
"    MslInstance64 inst = instances[gid];\n"
"    uint meshId = uint(inst.mesh_id);\n"
"    if (meshId >= meshCount) {\n"
"        return;\n"
"    }\n"
"    MslMeshRange mr = meshRanges[meshId];\n"
"    if (mr.instance_capacity == 0u || mr.index_count == 0u) {\n"
"        return;\n"
"    }\n"
"    float4x4 model = unpack_instance_matrix(inst, flags, uniforms.sun_color_turn.w, mr.flags);\n"
"    float3 center = model[3].xyz;\n"
"    float sx = length(model[0].xyz);\n"
"    float sy = length(model[1].xyz);\n"
"    float sz = length(model[2].xyz);\n"
"    float maxScale = max(sx, max(sy, sz));\n"
"    float rawRadius = (inst.uniform_scale > 0.0f) ? inst.bounding_radius : (inst.bounding_radius * max(maxScale, 0.001f));\n"
"    float radius = max(rawRadius, 0.25f);\n"
"\n"
"    // Gribb-Hartmann 6-plane frustum culling\n"
"    for (uint p = 0u; p < 6u; ++p) {\n"
"        float4 pl = uniforms.frustum_planes[p];\n"
"        if (dot(pl.xyz, center) + pl.w < -radius) {\n"
"            return;\n"
"        }\n"
"    }\n"
"\n"
"    // 3-Tier Distance Material LOD selection\n"
"    float dist = max(0.0f, length(center - uniforms.camera_pos_time.xyz) - radius * 0.35f);\n"
"    uint lodTier = (dist < uniforms.lod_jitter_params.x) ? 0u :\n"
"                   ((dist < uniforms.lod_jitter_params.y) ? 1u : 2u);\n"
"    uint lodMask = (inst.lod_mask == 0u) ? 7u : uint(inst.lod_mask);\n"
"    if ((lodMask & (1u << lodTier)) == 0u) {\n"
"        return;\n"
"    }\n"
"\n"
"    uint slot = atomic_fetch_add_explicit(&indirectArgs[meshId].instanceCount, 1u, memory_order_relaxed);\n"
"    if (slot >= mr.instance_capacity) {\n"
"        atomic_store_explicit(&indirectArgs[meshId].instanceCount, mr.instance_capacity, memory_order_relaxed);\n"
"        return;\n"
"    }\n"
"\n"
"    atomic_fetch_add_explicit(&cullCounters[0], 1u, memory_order_relaxed);\n"
"    atomic_fetch_add_explicit(&cullCounters[1u + min(lodTier, 2u)], 1u, memory_order_relaxed);\n"
"\n"
"    uint matKind = uint(inst.material_kind);\n"
"    float3 tint = srgb_to_linear_fast(float3(inst.color_rgba8.rgb) / 255.0f);\n"
"    if (inst.color_rgba8.a == 0u && dot(tint, tint) < 1e-5f) {\n"
"        tint = float3(1.0f);\n"
"    }\n"
"\n"
"    MslVisibleInstance outInst;\n"
"    outInst.col0 = model[0];\n"
"    outInst.col1 = model[1];\n"
"    outInst.col2 = model[2];\n"
"    outInst.col3 = model[3];\n"
"    outInst.tint_scale = float4(tint, (inst.uniform_scale > 0.0f) ? inst.uniform_scale : 1.0f);\n"
"    outInst.mat_lod_mesh_flags = uint4(matKind, lodTier, meshId, mr.flags);\n"
"    visibleInstances[mr.instance_out_base + slot] = outInst;\n"
"}\n"
"\n"
"// ----------------------------------------------------------------------------\n"
"// Fullscreen Quad Vertex Helper\n"
"// ----------------------------------------------------------------------------\n"
"struct FullscreenOut {\n"
"    float4 position [[position]];\n"
"    float2 uv;\n"
"};\n"
"\n"
"vertex FullscreenOut fabushi_fullscreen_vertex(uint vid [[vertex_id]]) {\n"
"    FullscreenOut out;\n"
"    float2 pos = float2((vid == 1u) ? 3.0f : -1.0f, (vid == 2u) ? 3.0f : -1.0f);\n"
"    out.position = float4(pos, 0.0f, 1.0f);\n"
"    out.uv = float2(pos.x * 0.5f + 0.5f, 0.5f - pos.y * 0.5f);\n"
"    return out;\n"
"}\n"
"\n"
"static inline float3 evaluate_sky_atmosphere(float3 rayDir, float3 sunDir) {\n"
"    float y = clamp(rayDir.y, -0.25f, 1.0f);\n"
"    float sunElev = clamp(sunDir.y, -0.2f, 1.0f);\n"
"    float dayFactor = smoothstep(-0.08f, 0.35f, sunElev);\n"
"    float3 zenithDay = float3(0.085f, 0.24f, 0.62f);\n"
"    float3 horizonDay = float3(0.46f, 0.68f, 0.92f);\n"
"    float3 zenithDusk = float3(0.025f, 0.045f, 0.14f);\n"
"    float3 horizonDusk = float3(0.58f, 0.26f, 0.16f);\n"
"    float3 zenith = mix(zenithDusk, zenithDay, dayFactor);\n"
"    float3 horizon = mix(horizonDusk, horizonDay, dayFactor);\n"
"    float t = pow(saturate(1.0f - max(y, 0.0f)), 2.35f);\n"
"    float3 sky = mix(zenith, horizon, t);\n"
"    if (y < 0.0f) {\n"
"        sky = mix(sky, float3(0.03f, 0.06f, 0.11f), saturate(-y * 3.5f));\n"
"    }\n"
"    float mu = max(dot(rayDir, sunDir), 0.0f);\n"
"    sky += float3(1.0f, 0.68f, 0.38f) * pow(mu, 10.0f) * 0.28f;\n"
"    sky += float3(1.4f, 1.18f, 0.92f) * smoothstep(0.9985f, 0.99975f, mu) * 6.5f;\n"
"    return sky;\n"
"}\n"
"\n"
"static inline float sample_cumulus_atlas(\n"
"    texture2d<float, access::sample> cumulusAtlas,\n"
"    sampler linWrap,\n"
"    float3 p\n"
") {\n"
"    // 16 volume slices tiled 4x4 inside a 2D atlas\n"
"    float3 uvw = fract(p);\n"
"    float zSlice = uvw.z * 15.0f;\n"
"    float z0 = floor(zSlice);\n"
"    float z1 = min(z0 + 1.0f, 15.0f);\n"
"    float fz = zSlice - z0;\n"
"    float2 tile0 = float2(fmod(z0, 4.0f), floor(z0 * 0.25f));\n"
"    float2 tile1 = float2(fmod(z1, 4.0f), floor(z1 * 0.25f));\n"
"    float2 uv0 = (tile0 + clamp(uvw.xy, 0.015f, 0.985f)) * 0.25f;\n"
"    float2 uv1 = (tile1 + clamp(uvw.xy, 0.015f, 0.985f)) * 0.25f;\n"
"    float s0 = cumulusAtlas.sample(linWrap, uv0).r;\n"
"    float s1 = cumulusAtlas.sample(linWrap, uv1).r;\n"
"    return mix(s0, s1, fz);\n"
"}\n"
"\n"
"// ----------------------------------------------------------------------------\n"
"// 2. Quarter-Res Temporal Reprojected 8-Step Volumetric Cloud Deck Pass\n"
"// ----------------------------------------------------------------------------\n"
"fragment float4 fabushi_quarter_cloud_fragment(\n"
"    FullscreenOut in [[stage_in]],\n"
"    constant MslFrameUniforms &uniforms [[buffer(0)]],\n"
"    texture2d<float, access::sample> seedNoiseTex [[texture(0)]],\n"
"    texture2d<float, access::sample> cumulusAtlasTex [[texture(1)]],\n"
"    texture2d<float, access::sample> prevCloudTex [[texture(2)]]\n"
") {\n"
"    constexpr sampler linWrap(coord::normalized, address::repeat, filter::linear, mip_filter::linear);\n"
"    constexpr sampler linClamp(coord::normalized, address::clamp_to_edge, filter::linear);\n"
"\n"
"    if ((uniforms.counts_flags.w & 16u) == 0u) {\n"
"        return float4(0.0f, 0.0f, 0.0f, 0.0f);\n"
"    }\n"
"    float2 ndc = float2(in.uv.x * 2.0f - 1.0f, 1.0f - in.uv.y * 2.0f);\n"
"    float4 farWorldH = uniforms.inv_view_proj * float4(ndc, 1.0f, 1.0f);\n"
"    float3 farWorld = farWorldH.xyz / max(abs(farWorldH.w), 1e-6f);\n"
"    float3 camPos = uniforms.camera_pos_time.xyz;\n"
"    float3 rayDir = normalize(farWorld - camPos);\n"
"\n"
"    if (rayDir.y <= 0.025f) {\n"
"        return float4(0.0f);\n"
"    }\n"
"\n"
"    float cloudBase = max(uniforms.fog_sky_params.z, camPos.y + 140.0f);\n"
"    float cloudThickness = 240.0f;\n"
"    float tStart = max(0.0f, (cloudBase - camPos.y) / max(rayDir.y, 0.05f));\n"
"    float tEnd = max(tStart + 40.0f, (cloudBase + cloudThickness - camPos.y) / max(rayDir.y, 0.05f));\n"
"    tEnd = min(tEnd, tStart + 1800.0f);\n"
"\n"
"    float jitter = fract(seedNoiseTex.sample(linWrap, in.uv * 11.0f).r +\n"
"                         float(uniforms.counts_flags.z & 15u) * 0.6180339f);\n"
"    float dt = (tEnd - tStart) / 8.0f;\n"
"    float3 sunDir = normalize(uniforms.sun_dir_elev.xyz);\n"
"    float timeWind = uniforms.camera_pos_time.w * 0.0045f;\n"
"\n"
"    float transmittance = 1.0f;\n"
"    float3 scattered = float3(0.0f);\n"
"    for (int j = 0; j < 8; ++j) {\n"
"        float t = tStart + (float(j) + jitter) * dt;\n"
"        float3 wp = camPos + rayDir * t;\n"
"        float hFrac = saturate((wp.y - cloudBase) / cloudThickness);\n"
"        float heightProfile = smoothstep(0.0f, 0.22f, hFrac) * smoothstep(1.0f, 0.58f, hFrac);\n"
"        float3 sampleP = wp * 0.00075f + float3(timeWind, 0.0f, timeWind * 0.6f);\n"
"        float baseMass = sample_cumulus_atlas(cumulusAtlasTex, linWrap, sampleP);\n"
"        float detail = seedNoiseTex.sample(linWrap, sampleP.xz * 3.7f).g;\n"
"        float density = saturate((baseMass * 0.78f + detail * 0.32f - 0.44f) * 2.35f) * heightProfile;\n"
"        if (density > 0.004f) {\n"
"            float lightMass = sample_cumulus_atlas(cumulusAtlasTex, linWrap, sampleP + sunDir * 0.08f);\n"
"            float sunTrans = exp(-max(lightMass - 0.32f, 0.0f) * 3.6f);\n"
"            float phase = 0.45f + 0.55f * pow(max(dot(rayDir, sunDir), 0.0f), 4.0f);\n"
"            float3 cloudLit = mix(float3(0.32f, 0.40f, 0.54f),\n"
"                                  uniforms.sun_color_turn.rgb * 1.15f,\n"
"                                  saturate(sunTrans * phase));\n"
"            float stepAlpha = 1.0f - exp(-density * 0.62f);\n"
"            scattered += transmittance * cloudLit * stepAlpha;\n"
"            transmittance *= (1.0f - stepAlpha);\n"
"            if (transmittance < 0.03f) {\n"
"                break;\n"
"            }\n"
"        }\n"
"    }\n"
"    float horizonFade = smoothstep(0.025f, 0.18f, rayDir.y);\n"
"    float alpha = saturate((1.0f - transmittance) * horizonFade);\n"
"    float4 currentCloud = float4(scattered * horizonFade, alpha);\n"
"\n"
"    // Temporal reprojection using distant sky point along rayDir\n"
"    if ((uniforms.counts_flags.w & 1u) == 0u) {\n"
"        float3 anchor = camPos + rayDir * 2400.0f;\n"
"        float4 prevClip = uniforms.prev_view_proj * float4(anchor, 1.0f);\n"
"        if (prevClip.w > 1e-4f) {\n"
"            float2 prevNdc = prevClip.xy / prevClip.w;\n"
"            float2 prevUv = float2(prevNdc.x * 0.5f + 0.5f, 0.5f - prevNdc.y * 0.5f);\n"
"            if (all(prevUv >= float2(0.002f)) && all(prevUv <= float2(0.998f))) {\n"
"                float4 history = prevCloudTex.sample(linClamp, prevUv);\n"
"                currentCloud = mix(currentCloud, history, 0.82f);\n"
"            }\n"
"        }\n"
"    }\n"
"    return currentCloud;\n"
"}\n"
"\n"
"// ----------------------------------------------------------------------------\n"
"// 3. Sky + Cloud Background Pass & Multi-LOD World Forward HDR + Motion Pass\n"
"// ----------------------------------------------------------------------------\n"
"struct HdrMotionOut {\n"
"    float4 hdrColor [[color(0)]];\n"
"    float2 motionVec [[color(1)]];\n"
"};\n"
"\n"
"fragment HdrMotionOut fabushi_sky_background_fragment(\n"
"    FullscreenOut in [[stage_in]],\n"
"    constant MslFrameUniforms &uniforms [[buffer(0)]],\n"
"    texture2d<float, access::sample> cloudQuarterTex [[texture(0)]]\n"
") {\n"
"    constexpr sampler linClamp(coord::normalized, address::clamp_to_edge, filter::linear);\n"
"    float2 ndc = float2(in.uv.x * 2.0f - 1.0f, 1.0f - in.uv.y * 2.0f);\n"
"    float4 farWorldH = uniforms.inv_view_proj * float4(ndc, 1.0f, 1.0f);\n"
"    float3 farWorld = farWorldH.xyz / max(abs(farWorldH.w), 1e-6f);\n"
"    float3 camPos = uniforms.camera_pos_time.xyz;\n"
"    float3 rayDir = normalize(farWorld - camPos);\n"
"    float3 sunDir = normalize(uniforms.sun_dir_elev.xyz);\n"
"\n"
"    float3 sky = evaluate_sky_atmosphere(rayDir, sunDir);\n"
"    float4 clouds = cloudQuarterTex.sample(linClamp, in.uv);\n"
"    sky = sky * (1.0f - clouds.a) + clouds.rgb;\n"
"\n"
"    float2 motion = float2(0.0f);\n"
"    float3 skyAnchor = camPos + rayDir * 4000.0f;\n"
"    float4 currClip = uniforms.unjittered_view_proj * float4(skyAnchor, 1.0f);\n"
"    float4 prevClip = uniforms.prev_view_proj * float4(skyAnchor, 1.0f);\n"
"    if (currClip.w > 1e-4f && prevClip.w > 1e-4f) {\n"
"        float2 currUv = float2((currClip.x / currClip.w) * 0.5f + 0.5f, 0.5f - (currClip.y / currClip.w) * 0.5f);\n"
"        float2 prevUv = float2((prevClip.x / prevClip.w) * 0.5f + 0.5f, 0.5f - (prevClip.y / prevClip.w) * 0.5f);\n"
"        motion = prevUv - currUv;\n"
"    }\n"
"    HdrMotionOut out;\n"
"    out.hdrColor = float4(max(sky, float3(0.0f)), 1.0f);\n"
"    out.motionVec = motion;\n"
"    return out;\n"
"}\n"
"\n"
"struct WorldVaryings {\n"
"    float4 position [[position]];\n"
"    float3 worldPos;\n"
"    float3 worldNormal;\n"
"    float2 uv;\n"
"    float3 baseAlbedo;\n"
"    float4 pbrParams;\n"
"    float4 currClipUnjittered;\n"
"    float4 prevClipUnjittered;\n"
"    uint materialKind [[flat]];\n"
"    uint lodTier [[flat]];\n"
"};\n"
"\n"
"vertex WorldVaryings fabushi_world_vertex(\n"
"    uint vid [[vertex_id]],\n"
"    uint iid [[instance_id]],\n"
"    constant MslPackedVertex32 *vertices [[buffer(0)]],\n"
"    constant MslVisibleInstance *visibleInstances [[buffer(1)]],\n"
"    constant MslFrameUniforms &uniforms [[buffer(2)]]\n"
") {\n"
"    MslPackedVertex32 v = vertices[vid];\n"
"    MslVisibleInstance inst = visibleInstances[iid];\n"
"    float4x4 model = float4x4(inst.col0, inst.col1, inst.col2, inst.col3);\n"
"\n"
"    float3 localPos = float3(v.pos);\n"
"    float4 wp = model * float4(localPos, 1.0f);\n"
"    float3 localN = oct_decode_snorm16(v.oct_normal);\n"
"    float3x3 rotScale = float3x3(model[0].xyz, model[1].xyz, model[2].xyz);\n"
"    float3 wn = normalize(rotScale * localN + float3(1e-6f));\n"
"\n"
"    float3 vtxLinear = srgb_to_linear_fast(float3(v.albedo_rgba.rgb) / 255.0f);\n"
"    float3 pbr = float3(v.rough_metal_ao_mat.xyz) / 255.0f;\n"
"    uint vtxMat = uint(v.rough_metal_ao_mat.w);\n"
"    uint instMat = inst.mat_lod_mesh_flags.x;\n"
"\n"
"    WorldVaryings out;\n"
"    out.position = uniforms.view_proj * wp;\n"
"    out.worldPos = wp.xyz;\n"
"    out.worldNormal = wn;\n"
"    out.uv = float2(v.uv_unorm) / 65535.0f;\n"
"    out.baseAlbedo = vtxLinear * inst.tint_scale.rgb;\n"
"    out.pbrParams = float4(pbr, 1.0f);\n"
"    out.currClipUnjittered = uniforms.unjittered_view_proj * wp;\n"
"    out.prevClipUnjittered = uniforms.prev_view_proj * wp;\n"
"    out.materialKind = (instMat != 0u) ? instMat : vtxMat;\n"
"    out.lodTier = inst.mat_lod_mesh_flags.y;\n"
"    return out;\n"
"}\n"
"\n"
"static inline float3 apply_relief_normal(\n"
"    float3 N,\n"
"    float3 worldPos,\n"
"    float heightSample,\n"
"    float strength\n"
") {\n"
"    float3 dpdx = dfdx(worldPos);\n"
"    float3 dpdy = dfdy(worldPos);\n"
"    float dhdx = dfdx(heightSample);\n"
"    float dhdy = dfdy(heightSample);\n"
"    float3 r1 = cross(dpdy, N);\n"
"    float3 r2 = cross(N, dpdx);\n"
"    float det = dot(dpdx, r1);\n"
"    float signDet = (det >= 0.0f) ? 1.0f : -1.0f;\n"
"    float3 surfGrad = signDet * (dhdx * r1 + dhdy * r2);\n"
"    return normalize(abs(det) * N - strength * surfGrad + float3(1e-6f));\n"
"}\n"
"\n"
"fragment HdrMotionOut fabushi_world_fragment(\n"
"    WorldVaryings in [[stage_in]],\n"
"    bool isFrontFace [[front_facing]],\n"
"    constant MslFrameUniforms &uniforms [[buffer(0)]],\n"
"    texture2d<float, access::sample> seedNoiseTex [[texture(0)]],\n"
"    texture2d<float, access::sample> prevFrameHdrMipTex [[texture(1)]]\n"
") {\n"
"    constexpr sampler linWrap(coord::normalized, address::repeat, filter::linear, mip_filter::linear);\n"
"    constexpr sampler linClampMip(coord::normalized, address::clamp_to_edge, filter::linear, mip_filter::linear);\n"
"\n"
"    float3 camPos = uniforms.camera_pos_time.xyz;\n"
"    float timeSecs = uniforms.camera_pos_time.w;\n"
"    float3 eyeVec = camPos - in.worldPos;\n"
"    float dist = length(eyeVec);\n"
"    float3 V = eyeVec / max(dist, 1e-4f);\n"
"    float3 N = normalize(in.worldNormal) * (isFrontFace ? 1.0f : -1.0f);\n"
"    float3 sunDir = normalize(uniforms.sun_dir_elev.xyz);\n"
"    float3 sunIrradiance = uniforms.sun_color_turn.rgb;\n"
"\n"
"    float3 albedo = in.baseAlbedo;\n"
"    float roughness = clamp(in.pbrParams.x, 0.04f, 0.98f);\n"
"    float metallic = saturate(in.pbrParams.y);\n"
"    float ao = mix(1.0f, saturate(in.pbrParams.z), 0.85f);\n"
"    if (in.pbrParams.z < 0.01f) {\n"
"        ao = 1.0f;\n"
"    }\n"
"    float3 emissive = float3(0.0f);\n"
"    uint mat = in.materialKind;\n"
"    uint lod = in.lodTier;\n"
"\n"
"    // 3-Tier Distance Material LOD Shading (MaterialKind: 0=Terrain, 1=RockCliff, 2=Architecture,\n"
"    // 3=Foliage, 4=Water, 5=ViaductSteel, 6=BulletTrainBody, 7=BulletTrainGlass, 8=WhaleSkin,\n"
"    // 9=CloudVolume, 10=EmissiveLamp, 11=SnowIce)\n"
"    if (mat == 4u) {\n"
"        // Water surface + Gerstner micro-ripples + Previous-Frame Reprojected SSR\n"
"        float2 wuv1 = in.worldPos.xz * 0.045f + float2(timeSecs * 0.032f, -timeSecs * 0.021f);\n"
"        float2 wuv2 = in.worldPos.xz * 0.11f + float2(-timeSecs * 0.019f, timeSecs * 0.041f);\n"
"        float3 n1 = seedNoiseTex.sample(linWrap, wuv1).rgb * 2.0f - 1.0f;\n"
"        float3 n2 = (lod == 0u) ? (seedNoiseTex.sample(linWrap, wuv2).rgb * 2.0f - 1.0f) : float3(0.0f);\n"
"        float waveFade = 1.0f - smoothstep(80.0f, 450.0f, dist);\n"
"        N = normalize(N + float3(n1.x + n2.x * 0.5f, 0.0f, n1.y + n2.y * 0.5f) * (0.16f * waveFade));\n"
"        roughness = 0.06f;\n"
"        metallic = 0.02f;\n"
"        albedo = mix(float3(0.012f, 0.055f, 0.095f), albedo, 0.35f);\n"
"\n"
"        float3 R = reflect(-V, N);\n"
"        float3 reflColor = evaluate_sky_atmosphere(R, sunDir);\n"
"        if ((uniforms.counts_flags.w & 8u) != 0u && (uniforms.counts_flags.w & 1u) == 0u && lod <= 1u) {\n"
"            // Reproject reflection hit point using previous frame HDR mip pyramid (0 mid-pass flushes!)\n"
"            float3 hitGuess = in.worldPos + R * clamp(dist * 0.45f, 12.0f, 180.0f);\n"
"            float4 prevReflClip = uniforms.prev_view_proj * float4(hitGuess, 1.0f);\n"
"            if (prevReflClip.w > 1e-3f) {\n"
"                float2 rNdc = prevReflClip.xy / prevReflClip.w;\n"
"                float2 rUv = float2(rNdc.x * 0.5f + 0.5f, 0.5f - rNdc.y * 0.5f);\n"
"                float2 edge = smoothstep(float2(0.01f), float2(0.12f), rUv) *\n"
"                              (1.0f - smoothstep(float2(0.88f), float2(0.99f), rUv));\n"
"                float ssrWeight = edge.x * edge.y * (1.0f - smoothstep(140.0f, 360.0f, dist));\n"
"                if (ssrWeight > 0.01f) {\n"
"                    float3 sampledSsr = prevFrameHdrMipTex.sample(linClampMip, rUv, level(0.75f)).rgb;\n"
"                    reflColor = mix(reflColor, sampledSsr, ssrWeight * 0.82f);\n"
"                }\n"
"            }\n"
"        }\n"
"        float fresnel = 0.025f + 0.975f * pow(1.0f - saturate(dot(N, V)), 5.0f);\n"
"        emissive += reflColor * fresnel;\n"
"    } else if (lod == 0u) {\n"
"        // LOD 0 (< 120m): Full procedural detail + screen-space micro-relief normal bump\n"
"        float4 noiseSample = seedNoiseTex.sample(linWrap, in.worldPos.xz * 0.08f + in.uv * 4.0f);\n"
"        if (mat == 0u || mat == 1u || mat == 3u || mat == 11u) {\n"
"            // Terrain / RockCliff / Foliage / SnowIce micro-relief\n"
"            albedo *= mix(0.82f, 1.18f, noiseSample.r);\n"
"            if (mat == 11u) {\n"
"                roughness = 0.22f;\n"
"            }\n"
"            N = apply_relief_normal(N, in.worldPos, noiseSample.g, (mat == 1u) ? 0.32f : 0.16f);\n"
"        } else if (mat == 2u) {\n"
"            // Architecture procedural facade mullions & warm lit interior windows\n"
"            float2 grid = fract(in.worldPos.xy * float2(0.32f, 0.28f) + in.worldPos.zy * 0.17f);\n"
"            float windowMask = step(0.22f, grid.x) * step(grid.x, 0.78f) *\n"
"                               step(0.24f, grid.y) * step(grid.y, 0.80f);\n"
"            float roomLit = step(0.58f, fract(noiseSample.b * 7.13f + floor(in.worldPos.y * 0.28f) * 0.37f));\n"
"            float duskBoost = 1.0f - smoothstep(-0.05f, 0.35f, sunDir.y);\n"
"            emissive += float3(1.35f, 0.92f, 0.52f) * (windowMask * roomLit * (0.22f + 1.45f * duskBoost));\n"
"            roughness = mix(roughness, 0.24f, windowMask);\n"
"        } else if (mat == 5u || mat == 6u) {\n"
"            // ViaductSteel / BulletTrainBody aerodynamic metallic clearcoat\n"
"            roughness = (mat == 6u) ? 0.14f : 0.28f;\n"
"            metallic = max(metallic, 0.55f);\n"
"        } else if (mat == 7u) {\n"
"            // BulletTrainGlass glowing interior cabin strip + sky reflection\n"
"            roughness = 0.08f;\n"
"            metallic = 0.25f;\n"
"            emissive += float3(1.25f, 1.08f, 0.84f) * 0.95f;\n"
"        } else if (mat == 8u) {\n"
"            // Central Ocean Whale wet skin sheen\n"
"            roughness = 0.18f;\n"
"            albedo *= mix(0.90f, 1.10f, noiseSample.g);\n"
"        } else if (mat == 10u) {\n"
"            // Street / Viaduct EmissiveLamp emitter\n"
"            emissive += max(albedo, float3(1.0f, 0.82f, 0.52f)) * 4.2f;\n"
"        }\n"
"    } else if (lod == 1u) {\n"
"        // LOD 1 (120..350m): Skip dfdx/dfdy relief derivatives; keep medium procedural variation\n"
"        float n = seedNoiseTex.sample(linWrap, in.worldPos.xz * 0.035f).r;\n"
"        albedo *= mix(0.88f, 1.12f, n);\n"
"        if (mat == 10u) {\n"
"            emissive += max(albedo, float3(1.0f, 0.82f, 0.52f)) * 3.2f;\n"
"        } else if (mat == 7u) {\n"
"            emissive += float3(1.15f, 0.98f, 0.76f) * 0.65f;\n"
"        }\n"
"    }\n"
"    // LOD 2 (>= 350m): Zero extra procedural fetches; clean macro lighting + aerial haze\n"
"\n"
"    // Direct Sun GGX + Lambert PBR\n"
"    float NdotL = saturate(dot(N, sunDir));\n"
"    float NdotV = max(dot(N, V), 1e-4f);\n"
"    float3 H = normalize(sunDir + V);\n"
"    float NdotH = saturate(dot(N, H));\n"
"    float alpha2 = max(roughness * roughness * roughness * roughness, 0.002f);\n"
"    float denom = (NdotH * NdotH * (alpha2 - 1.0f) + 1.0f);\n"
"    float D = alpha2 / max(3.14159265f * denom * denom, 1e-4f);\n"
"    float3 F0 = mix(float3(0.04f), albedo, metallic);\n"
"    float3 F = F0 + (1.0f - F0) * pow(1.0f - saturate(dot(H, V)), 5.0f);\n"
"    float k = (roughness + 1.0f) * (roughness + 1.0f) * 0.125f;\n"
"    float G = (NdotV / (NdotV * (1.0f - k) + k)) * (NdotL / (NdotL * (1.0f - k) + k));\n"
"    float3 spec = (D * G * F) / max(4.0f * NdotV * max(NdotL, 1e-4f), 1e-4f);\n"
"    float3 kd = (1.0f - F) * (1.0f - metallic);\n"
"    float3 lit = (kd * albedo / 3.14159265f + spec) * sunIrradiance * NdotL;\n"
"\n"
"    // 4-Nearest Spatial Hash Point Lights (O(1) pre-queried per frame)\n"
"    if (lod <= 1u) {\n"
"        for (uint li = 0u; li < 4u; ++li) {\n"
"            float4 pr = uniforms.point_lights[li].pos_radius;\n"
"            if (pr.w <= 0.01f) {\n"
"                continue;\n"
"            }\n"
"            float3 toLight = pr.xyz - in.worldPos;\n"
"            float d2 = dot(toLight, toLight);\n"
"            float r2 = pr.w * pr.w;\n"
"            if (d2 < r2) {\n"
"                float invD = rsqrt(max(d2, 0.04f));\n"
"                float3 L = toLight * invD;\n"
"                float win = saturate(1.0f - (d2 / r2));\n"
"                float atten = (win * win) / (1.0f + 0.12f * d2);\n"
"                float nl = saturate(dot(N, L));\n"
"                float3 lc = uniforms.point_lights[li].color_intensity.rgb *\n"
"                            uniforms.point_lights[li].color_intensity.w;\n"
"                lit += (albedo * 0.45f + F0 * 0.55f) * lc * (nl * atten);\n"
"            }\n"
"        }\n"
"    }\n"
"\n"
"    // Hemisphere Sky/Ground Ambient GI + Rim Bounce\n"
"    float hemi = N.y * 0.5f + 0.5f;\n"
"    float3 skyAmb = evaluate_sky_atmosphere(float3(0.0f, 0.65f, 0.75f), sunDir) * 0.36f;\n"
"    float3 gndAmb = float3(0.08f, 0.07f, 0.06f);\n"
"    lit += albedo * mix(gndAmb, skyAmb, hemi) * ao * (1.0f - metallic * 0.65f);\n"
"    lit += emissive;\n"
"\n"
"    // Exponential Aerial Perspective Fog matched to horizon sky\n"
"    float fogDensity = max(uniforms.fog_sky_params.x, 0.00015f);\n"
"    float fogFactor = 1.0f - exp(-dist * fogDensity);\n"
"    float3 horizonColor = evaluate_sky_atmosphere(normalize(float3(-V.x, max(-V.y * 0.25f, 0.02f), -V.z)), sunDir);\n"
"    lit = mix(lit, horizonColor, saturate(fogFactor * 0.92f));\n"
"\n"
"    // Accurate 2D UV Motion Vectors for MetalFX Temporal Scaler\n"
"    float2 motion = float2(0.0f);\n"
"    if (in.currClipUnjittered.w > 1e-4f && in.prevClipUnjittered.w > 1e-4f) {\n"
"        float2 currNdc = in.currClipUnjittered.xy / in.currClipUnjittered.w;\n"
"        float2 prevNdc = in.prevClipUnjittered.xy / in.prevClipUnjittered.w;\n"
"        float2 currUv = float2(currNdc.x * 0.5f + 0.5f, 0.5f - currNdc.y * 0.5f);\n"
"        float2 prevUv = float2(prevNdc.x * 0.5f + 0.5f, 0.5f - prevNdc.y * 0.5f);\n"
"        motion = prevUv - currUv;\n"
"    }\n"
"\n"
"    HdrMotionOut out;\n"
"    out.hdrColor = float4(clamp(lit, float3(0.0f), float3(64.0f)), 1.0f);\n"
"    out.motionVec = motion;\n"
"    return out;\n"
"}\n"
"\n"
"// ----------------------------------------------------------------------------\n"
"// 4. Dual-Kawase Bloom + History Downsample + ACES Filmic Tonemap / Lanczos\n"
"// ----------------------------------------------------------------------------\n"
"struct PostParams {\n"
"    float4 texel_threshold_intensity; // xy = 1/srcSize, z = bloomThreshold, w = bloomIntensity\n"
"};\n"
"\n"
"fragment float4 fabushi_copy_downsample_fragment(\n"
"    FullscreenOut in [[stage_in]],\n"
"    texture2d<float, access::sample> srcTex [[texture(0)]]\n"
") {\n"
"    constexpr sampler linClamp(coord::normalized, address::clamp_to_edge, filter::linear);\n"
"    return float4(srcTex.sample(linClamp, in.uv).rgb, 1.0f);\n"
"}\n"
"\n"
"fragment float4 fabushi_kawase_downsample_fragment(\n"
"    FullscreenOut in [[stage_in]],\n"
"    constant PostParams &params [[buffer(0)]],\n"
"    texture2d<float, access::sample> srcTex [[texture(0)]]\n"
") {\n"
"    constexpr sampler linClamp(coord::normalized, address::clamp_to_edge, filter::linear);\n"
"    float2 hp = params.texel_threshold_intensity.xy * 0.5f;\n"
"    float3 sum = srcTex.sample(linClamp, in.uv).rgb * 4.0f;\n"
"    sum += srcTex.sample(linClamp, in.uv - hp).rgb;\n"
"    sum += srcTex.sample(linClamp, in.uv + hp).rgb;\n"
"    sum += srcTex.sample(linClamp, in.uv + float2(hp.x, -hp.y)).rgb;\n"
"    sum += srcTex.sample(linClamp, in.uv + float2(-hp.x, hp.y)).rgb;\n"
"    float3 avg = sum * 0.125f;\n"
"    float thresh = params.texel_threshold_intensity.z;\n"
"    if (thresh > 0.0f) {\n"
"        float lum = dot(avg, float3(0.2126f, 0.7152f, 0.0722f));\n"
"        float soft = saturate((lum - thresh + 0.25f) * 2.0f);\n"
"        float contrib = max(lum - thresh, 0.0f) + soft * soft * 0.12f;\n"
"        avg *= contrib / max(lum, 1e-4f);\n"
"    }\n"
"    return float4(max(avg, float3(0.0f)), 1.0f);\n"
"}\n"
"\n"
"fragment float4 fabushi_kawase_upsample_fragment(\n"
"    FullscreenOut in [[stage_in]],\n"
"    constant PostParams &params [[buffer(0)]],\n"
"    texture2d<float, access::sample> srcTex [[texture(0)]]\n"
") {\n"
"    constexpr sampler linClamp(coord::normalized, address::clamp_to_edge, filter::linear);\n"
"    float2 hp = params.texel_threshold_intensity.xy * 0.5f;\n"
"    float3 sum = float3(0.0f);\n"
"    sum += srcTex.sample(linClamp, in.uv + float2(-hp.x * 2.0f, 0.0f)).rgb;\n"
"    sum += srcTex.sample(linClamp, in.uv + float2(-hp.x, hp.y)).rgb * 2.0f;\n"
"    sum += srcTex.sample(linClamp, in.uv + float2(0.0f, hp.y * 2.0f)).rgb;\n"
"    sum += srcTex.sample(linClamp, in.uv + float2(hp.x, hp.y)).rgb * 2.0f;\n"
"    sum += srcTex.sample(linClamp, in.uv + float2(hp.x * 2.0f, 0.0f)).rgb;\n"
"    sum += srcTex.sample(linClamp, in.uv + float2(hp.x, -hp.y)).rgb * 2.0f;\n"
"    sum += srcTex.sample(linClamp, in.uv + float2(0.0f, -hp.y * 2.0f)).rgb;\n"
"    sum += srcTex.sample(linClamp, in.uv + float2(-hp.x, -hp.y)).rgb * 2.0f;\n"
"    return float4(sum / 12.0f, 1.0f);\n"
"}\n"
"\n"
"static inline float3 aces_filmic_tonemap(float3 x) {\n"
"    const float a = 2.51f;\n"
"    const float b = 0.03f;\n"
"    const float c = 2.43f;\n"
"    const float d = 0.59f;\n"
"    const float e = 0.14f;\n"
"    return saturate((x * (a * x + b)) / (x * (c * x + d) + e));\n"
"}\n"
"\n"
"fragment float4 fabushi_tonemap_present_fragment(\n"
"    FullscreenOut in [[stage_in]],\n"
"    constant PostParams &params [[buffer(0)]],\n"
"    texture2d<float, access::sample> hdrTex [[texture(0)]],\n"
"    texture2d<float, access::sample> bloomTex [[texture(1)]]\n"
") {\n"
"    constexpr sampler linClamp(coord::normalized, address::clamp_to_edge, filter::linear);\n"
"    float2 texel = params.texel_threshold_intensity.xy;\n"
"    float3 center = hdrTex.sample(linClamp, in.uv).rgb;\n"
"    // Contrast-Adaptive Crisp Sharpen (RCAS-lite) when upscaling from sub-native RT\n"
"    if (params.texel_threshold_intensity.z > 0.5f) {\n"
"        float3 n = hdrTex.sample(linClamp, in.uv + float2(0.0f, -texel.y)).rgb;\n"
"        float3 s = hdrTex.sample(linClamp, in.uv + float2(0.0f,  texel.y)).rgb;\n"
"        float3 w = hdrTex.sample(linClamp, in.uv + float2(-texel.x, 0.0f)).rgb;\n"
"        float3 e = hdrTex.sample(linClamp, in.uv + float2( texel.x, 0.0f)).rgb;\n"
"        float3 avg4 = (n + s + w + e) * 0.25f;\n"
"        center = max(center + (center - avg4) * 0.28f, float3(0.0f));\n"
"    }\n"
"    float3 bloom = bloomTex.sample(linClamp, in.uv).rgb * params.texel_threshold_intensity.w;\n"
"    float3 hdr = center + bloom;\n"
"    float3 mapped = aces_filmic_tonemap(hdr);\n"
"    float2 vig = in.uv * (1.0f - in.uv.yx);\n"
"    mapped *= mix(0.88f, 1.0f, saturate(pow(vig.x * vig.y * 15.0f, 0.18f)));\n"
"    float3 srgb = pow(max(mapped, float3(0.0f)), float3(1.0f / 2.2f));\n"
"    return float4(srgb, 1.0f);\n"
"}\n";

// ============================================================================
// Runtime-Probed MetalFX Loader (Zero Compile-Time MetalFX SDK Dependency)
// ============================================================================

static Class fabushi_probe_metalfx_descriptor_class(void) {
    static Class sDescClass = Nil;
    static dispatch_once_t sOnceToken;
    dispatch_once(&sOnceToken, ^{
        dlopen("/System/Library/Frameworks/MetalFX.framework/MetalFX", RTLD_LAZY | RTLD_LOCAL);
        sDescClass = NSClassFromString(@"MTLFXTemporalScalerDescriptor");
    });
    return sDescClass;
}

static BOOL fabushi_metalfx_supports_device(id<MTLDevice> device) {
    if (!device) {
        return NO;
    }
    Class descClass = fabushi_probe_metalfx_descriptor_class();
    if (descClass == Nil) {
        return NO;
    }
    SEL supSel = NSSelectorFromString(@"supportsDevice:");
    if (![(id)descClass respondsToSelector:supSel]) {
        return NO;
    }
    BOOL (*fn)(id, SEL, id<MTLDevice>) =
        (BOOL (*)(id, SEL, id<MTLDevice>))[(id)descClass methodForSelector:supSel];
    return (fn != NULL) ? fn((id)descClass, supSel, device) : NO;
}

static inline void fabushi_objc_set_uint(id obj, const char *selName, NSUInteger val) {
    SEL sel = sel_registerName(selName);
    if ([obj respondsToSelector:sel]) {
        void (*fn)(id, SEL, NSUInteger) = (void (*)(id, SEL, NSUInteger))[obj methodForSelector:sel];
        if (fn != NULL) {
            fn(obj, sel, val);
        }
    }
}

static inline void fabushi_objc_set_float(id obj, const char *selName, float val) {
    SEL sel = sel_registerName(selName);
    if ([obj respondsToSelector:sel]) {
        void (*fn)(id, SEL, float) = (void (*)(id, SEL, float))[obj methodForSelector:sel];
        if (fn != NULL) {
            fn(obj, sel, val);
        }
    }
}

static inline void fabushi_objc_set_bool(id obj, const char *selName, BOOL val) {
    SEL sel = sel_registerName(selName);
    if ([obj respondsToSelector:sel]) {
        void (*fn)(id, SEL, BOOL) = (void (*)(id, SEL, BOOL))[obj methodForSelector:sel];
        if (fn != NULL) {
            fn(obj, sel, val);
        }
    }
}

static inline void fabushi_objc_set_id(id obj, const char *selName, id val) {
    SEL sel = sel_registerName(selName);
    if ([obj respondsToSelector:sel]) {
        void (*fn)(id, SEL, id) = (void (*)(id, SEL, id))[obj methodForSelector:sel];
        if (fn != NULL) {
            fn(obj, sel, val);
        }
    }
}

static inline NSUInteger fabushi_objc_get_uint(id obj, const char *selName, NSUInteger fallback) {
    SEL sel = sel_registerName(selName);
    if ([obj respondsToSelector:sel]) {
        NSUInteger (*fn)(id, SEL) = (NSUInteger (*)(id, SEL))[obj methodForSelector:sel];
        if (fn != NULL) {
            return fn(obj, sel);
        }
    }
    return fallback;
}

static id fabushi_create_metalfx_temporal_scaler(
    id<MTLDevice> device,
    uint32_t inputWidth,
    uint32_t inputHeight,
    uint32_t outputWidth,
    uint32_t outputHeight
) {
    if (!fabushi_metalfx_supports_device(device)) {
        return nil;
    }
    Class descClass = fabushi_probe_metalfx_descriptor_class();
    if (descClass == Nil) {
        return nil;
    }
    id desc = [[descClass alloc] init];
    if (!desc) {
        return nil;
    }
    fabushi_objc_set_uint(desc, "setColorTextureFormat:", (NSUInteger)MTLPixelFormatRGBA16Float);
    fabushi_objc_set_uint(desc, "setDepthTextureFormat:", (NSUInteger)MTLPixelFormatDepth32Float);
    fabushi_objc_set_uint(desc, "setMotionTextureFormat:", (NSUInteger)MTLPixelFormatRG16Float);
    fabushi_objc_set_uint(desc, "setOutputTextureFormat:", (NSUInteger)MTLPixelFormatRGBA16Float);
    fabushi_objc_set_uint(desc, "setInputWidth:", (NSUInteger)inputWidth);
    fabushi_objc_set_uint(desc, "setInputHeight:", (NSUInteger)inputHeight);
    fabushi_objc_set_uint(desc, "setOutputWidth:", (NSUInteger)outputWidth);
    fabushi_objc_set_uint(desc, "setOutputHeight:", (NSUInteger)outputHeight);
    fabushi_objc_set_bool(desc, "setAutoExposureEnabled:", NO);

    SEL newSel = sel_registerName("newTemporalScalerWithDevice:");
    if (![desc respondsToSelector:newSel]) {
        return nil;
    }
    // `newTemporalScalerWithDevice:` returns a +1 retained ObjC object; receive as `void *`
    // and bridge via `CFBridgingRelease` so ARC takes exact ownership without leaking +1!
    void *(*newFn)(id, SEL, id<MTLDevice>) =
        (void *(*)(id, SEL, id<MTLDevice>))[desc methodForSelector:newSel];
    if (newFn == NULL) {
        return nil;
    }
    void *rawScaler = newFn(desc, newSel, device);
    return (rawScaler != NULL) ? CFBridgingRelease(rawScaler) : nil;
}

// ============================================================================
// Procedural Fallback Textures & Zero-Copy Page-Aligned UMA Buffer Helper
// ============================================================================

static uint32_t fabushi_hash_u32(uint32_t x) {
    x ^= x >> 16;
    x *= 0x7feb352du;
    x ^= x >> 15;
    x *= 0x846ca68bu;
    x ^= x >> 16;
    return x;
}

static float fabushi_tileable_noise2d(int x, int y, int period, uint32_t seed) {
    int x0 = ((x % period) + period) % period;
    int y0 = ((y % period) + period) % period;
    uint32_t h = fabushi_hash_u32((uint32_t)x0 * 374761393u + (uint32_t)y0 * 668265263u + seed);
    return (float)(h & 0xFFFFu) / 65535.0f;
}

static float fabushi_smooth_value2d(float u, float v, int period, uint32_t seed) {
    float gx = u * (float)period;
    float gy = v * (float)period;
    int ix = (int)floorf(gx);
    int iy = (int)floorf(gy);
    float fx = gx - (float)ix;
    float fy = gy - (float)iy;
    fx = fx * fx * (3.0f - 2.0f * fx);
    fy = fy * fy * (3.0f - 2.0f * fy);
    float n00 = fabushi_tileable_noise2d(ix, iy, period, seed);
    float n10 = fabushi_tileable_noise2d(ix + 1, iy, period, seed);
    float n01 = fabushi_tileable_noise2d(ix, iy + 1, period, seed);
    float n11 = fabushi_tileable_noise2d(ix + 1, iy + 1, period, seed);
    float nx0 = n00 + (n10 - n00) * fx;
    float nx1 = n01 + (n11 - n01) * fx;
    return nx0 + (nx1 - nx0) * fy;
}

static id<MTLTexture> fabushi_create_rgba8_texture(
    id<MTLDevice> device,
    id<MTLCommandQueue> queue,
    const uint8_t *rgba8,
    uint32_t width,
    uint32_t height,
    BOOL mipmapped
) {
    if (!device || !rgba8 || width == 0 || height == 0) {
        return nil;
    }
    MTLTextureDescriptor *desc =
        [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
                                                           width:width
                                                          height:height
                                                       mipmapped:mipmapped];
    desc.usage = MTLTextureUsageShaderRead;
    id<MTLTexture> tex = [device newTextureWithDescriptor:desc];
    if (!tex) {
        return nil;
    }
    [tex replaceRegion:MTLRegionMake2D(0, 0, width, height)
           mipmapLevel:0
             withBytes:rgba8
           bytesPerRow:(NSUInteger)width * 4u];
    if (mipmapped && queue && tex.mipmapLevelCount > 1) {
        id<MTLCommandBuffer> cmd = [queue commandBuffer];
        id<MTLBlitCommandEncoder> blit = [cmd blitCommandEncoder];
        [blit generateMipmapsForTexture:tex];
        [blit endEncoding];
        [cmd commit];
    }
    return tex;
}

static id<MTLTexture> fabushi_build_default_seed_texture(id<MTLDevice> device, id<MTLCommandQueue> queue) {
    const uint32_t w = 128;
    const uint32_t h = 128;
    uint8_t *buf = (uint8_t *)malloc((size_t)w * (size_t)h * 4u);
    if (!buf) {
        return nil;
    }
    for (uint32_t y = 0; y < h; ++y) {
        float v = (float)y / (float)h;
        for (uint32_t x = 0; x < w; ++x) {
            float u = (float)x / (float)w;
            float fbmA = fabushi_smooth_value2d(u, v, 8, 101u) * 0.55f +
                         fabushi_smooth_value2d(u, v, 16, 203u) * 0.30f +
                         fabushi_smooth_value2d(u, v, 32, 307u) * 0.15f;
            float fbmB = fabushi_smooth_value2d(u, v, 12, 409u) * 0.60f +
                         fabushi_smooth_value2d(u, v, 24, 503u) * 0.40f;
            float cell = fabushi_tileable_noise2d((int)x, (int)y, (int)w, 607u);
            size_t idx = ((size_t)y * (size_t)w + (size_t)x) * 4u;
            buf[idx + 0] = (uint8_t)fminf(255.0f, fmaxf(0.0f, fbmA * 255.0f));
            buf[idx + 1] = (uint8_t)fminf(255.0f, fmaxf(0.0f, fbmB * 255.0f));
            buf[idx + 2] = (uint8_t)fminf(255.0f, fmaxf(0.0f, cell * 255.0f));
            buf[idx + 3] = 255u;
        }
    }
    id<MTLTexture> tex = fabushi_create_rgba8_texture(device, queue, buf, w, h, YES);
    free(buf);
    return tex;
}

static id<MTLTexture> fabushi_build_default_cumulus_atlas(id<MTLDevice> device, id<MTLCommandQueue> queue) {
    const uint32_t w = 256;
    const uint32_t h = 256;
    uint8_t *buf = (uint8_t *)malloc((size_t)w * (size_t)h * 4u);
    if (!buf) {
        return nil;
    }
    for (uint32_t slice = 0; slice < 16; ++slice) {
        uint32_t tx = (slice % 4u) * 64u;
        uint32_t ty = (slice / 4u) * 64u;
        float wz = (float)slice / 16.0f;
        float zWave = sinf(wz * 6.2831853f) * 0.15f;
        for (uint32_t ly = 0; ly < 64u; ++ly) {
            float v = (float)ly / 64.0f;
            for (uint32_t lx = 0; lx < 64u; ++lx) {
                float u = (float)lx / 64.0f;
                float m = fabushi_smooth_value2d(u + zWave, v - zWave, 4, 911u) * 0.55f +
                          fabushi_smooth_value2d(u - zWave * 0.5f, v + zWave, 8, 977u) * 0.30f +
                          fabushi_smooth_value2d(u, v, 16, 1031u + slice * 17u) * 0.15f;
                uint8_t q = (uint8_t)fminf(255.0f, fmaxf(0.0f, m * 255.0f));
                size_t idx = ((size_t)(ty + ly) * (size_t)w + (size_t)(tx + lx)) * 4u;
                buf[idx + 0] = q;
                buf[idx + 1] = q;
                buf[idx + 2] = q;
                buf[idx + 3] = 255u;
            }
        }
    }
    id<MTLTexture> tex = fabushi_create_rgba8_texture(device, queue, buf, w, h, NO);
    free(buf);
    return tex;
}

static inline size_t fabushi_align_up(size_t val, size_t alignment) {
    return (val + alignment - 1u) & ~(alignment - 1u);
}

static id<MTLBuffer> fabushi_make_uma_buffer(
    id<MTLDevice> device,
    const void *bytes,
    size_t byteLen,
    BOOL callerGuaranteedPageAlignedNoCopy,
    uint32_t *outZeroCopyCounter
) {
    if (!device || !bytes || byteLen == 0) {
        return nil;
    }
    size_t pageSize = (size_t)getpagesize();
    if (pageSize == 0) {
        pageSize = 16384u;
    }
    size_t alignedLen = fabushi_align_up(byteLen, pageSize);
    if (callerGuaranteedPageAlignedNoCopy &&
        (((uintptr_t)bytes % pageSize) == 0u) &&
        ((byteLen % pageSize) == 0u)) {
        id<MTLBuffer> directBuf =
            [device newBufferWithBytesNoCopy:(void *)bytes
                                      length:byteLen
                                     options:MTLResourceStorageModeShared
                                 deallocator:nil];
        if (directBuf) {
            if (outZeroCopyCounter) {
                *outZeroCopyCounter += 1u;
            }
            return directBuf;
        }
    }
    void *pageBlock = NULL;
    if (posix_memalign(&pageBlock, pageSize, alignedLen) == 0 && pageBlock != NULL) {
        memcpy(pageBlock, bytes, byteLen);
        if (alignedLen > byteLen) {
            memset((uint8_t *)pageBlock + byteLen, 0, alignedLen - byteLen);
        }
        id<MTLBuffer> umaBuf =
            [device newBufferWithBytesNoCopy:pageBlock
                                      length:alignedLen
                                     options:MTLResourceStorageModeShared
                                 deallocator:^(void *pointer, NSUInteger length) {
                                     (void)length;
                                     free(pointer);
                                 }];
        if (umaBuf) {
            if (outZeroCopyCounter) {
                *outZeroCopyCounter += 1u;
            }
            return umaBuf;
        }
        free(pageBlock);
    }
    return [device newBufferWithBytes:bytes length:byteLen options:MTLResourceStorageModeShared];
}

// ============================================================================
// FabushiNative3DEngine Objective-C Implementation
// ============================================================================

@interface FabushiNative3DEngine : NSObject {
    IOSurfaceRef _ioSurfaces[kFabushiTripleBufferSlots];
    id<MTLTexture> _outputTextures[kFabushiTripleBufferSlots];
    id<MTLBuffer> _uniformBuffers[kFabushiTripleBufferSlots];
    id<MTLTexture> _cloudQuarterTextures[2];
    dispatch_semaphore_t _inFlightSemaphore;
    mach_timebase_info_data_t _timebase;
}

@property (nonatomic, strong) id<MTLDevice> device;
@property (nonatomic, strong) id<MTLCommandQueue> commandQueue;
@property (nonatomic, strong) id<MTLLibrary> shaderLibrary;
@property (nonatomic, strong) id<MTLComputePipelineState> resetIndirectPipeline;
@property (nonatomic, strong) id<MTLComputePipelineState> cullInstancesPipeline;
@property (nonatomic, strong) id<MTLRenderPipelineState> quarterCloudPipeline;
@property (nonatomic, strong) id<MTLRenderPipelineState> skyBackgroundNoMotionPipeline;
@property (nonatomic, strong) id<MTLRenderPipelineState> skyBackgroundMotionPipeline;
@property (nonatomic, strong) id<MTLRenderPipelineState> worldNoMotionPipeline;
@property (nonatomic, strong) id<MTLRenderPipelineState> worldMotionPipeline;
@property (nonatomic, strong) id<MTLRenderPipelineState> hdrDownsamplePipeline;
@property (nonatomic, strong) id<MTLRenderPipelineState> kawaseDownPipeline;
@property (nonatomic, strong) id<MTLRenderPipelineState> kawaseUpPipeline;
@property (nonatomic, strong) id<MTLRenderPipelineState> tonemapPresentPipeline;
@property (nonatomic, strong) id<MTLDepthStencilState> skyDepthState;
@property (nonatomic, strong) id<MTLDepthStencilState> worldDepthState;

// Dynamic MetalFX temporal scaler instance (macOS 13+ Apple Silicon)
@property (nonatomic, strong) id metalfxScaler;

// Shared Single-Viewport TBDR Render Targets
@property (nonatomic, strong) id<MTLTexture> memorylessDepthTexture;
@property (nonatomic, strong) id<MTLTexture> metalfxDepthTexture;
@property (nonatomic, strong) id<MTLTexture> motionTexture;
@property (nonatomic, strong) id<MTLTexture> sceneHdrTexture;
@property (nonatomic, strong) id<MTLTexture> metalfxOutputHdrTexture;
@property (nonatomic, strong) id<MTLTexture> prevFrameHdrMipTexture;
@property (nonatomic, strong) id<MTLTexture> bloomHalfATexture;
@property (nonatomic, strong) id<MTLTexture> bloomHalfBTexture;
@property (nonatomic, strong) id<MTLTexture> bloomQuarterTexture;
@property (nonatomic, strong) id<MTLTexture> bloomEighthTexture;

// Scene Geometry & Textures
@property (nonatomic, strong) id<MTLTexture> defaultSeedTexture;
@property (nonatomic, strong) id<MTLTexture> defaultCumulusTexture;
@property (nonatomic, strong) id<MTLTexture> activeSeedTexture;
@property (nonatomic, strong) id<MTLTexture> activeCumulusTexture;
@property (nonatomic, strong) id<MTLBuffer> vertexBuffer;
@property (nonatomic, strong) id<MTLBuffer> indexBuffer;
@property (nonatomic, strong) id<MTLBuffer> instanceBuffer;
@property (nonatomic, strong) id<MTLBuffer> meshRangeBuffer;
@property (nonatomic, strong) id<MTLBuffer> indirectArgsBuffer;
@property (nonatomic, strong) id<MTLBuffer> visibleInstancesBuffer;
@property (nonatomic, strong) id<MTLBuffer> cullCountersBuffer;
@property (nonatomic, strong) id<MTLCommandBuffer> lastSubmittedCommandBuffer;

@property (nonatomic, assign) uint32_t vertexCount;
@property (nonatomic, assign) uint32_t indexCount;
@property (nonatomic, assign) uint32_t instanceCount;
@property (nonatomic, assign) uint32_t meshCount;
@property (nonatomic, assign) uint32_t totalVisibleCapacity;

@property (nonatomic, assign) uint32_t outputWidth;
@property (nonatomic, assign) uint32_t outputHeight;
@property (nonatomic, assign) uint32_t internalWidth;
@property (nonatomic, assign) uint32_t internalHeight;
@property (nonatomic, assign) BOOL preferMetalFX;
@property (nonatomic, assign) BOOL metalfxActive;
@property (nonatomic, assign) BOOL memorylessDepthActive;
@property (nonatomic, assign) BOOL binaryArchiveHit;
@property (nonatomic, assign) BOOL forceHistoryResetNextFrame;
@property (nonatomic, assign) uint32_t ringSlotIndex;
@property (nonatomic, assign) uint32_t cloudPingIndex;
@property (nonatomic, assign) uint32_t latestRenderedSlot;
@property (nonatomic, assign) BOOL hasRenderedFrame;
@property (nonatomic, assign) uint32_t zeroCopyUmaBuffers;
@property (nonatomic, assign) float lastCpuEncodeMs;
@property (nonatomic, assign) float lastGpuFrameMs;
@property (nonatomic, assign) uint64_t renderedFrames;

- (nullable instancetype)initWithCachePath:(nullable NSString *)cachePath;
- (BOOL)ensureRenderTargetsWidth:(uint32_t)width height:(uint32_t)height enableMetalFX:(BOOL)enableMetalFX;
- (BOOL)loadScene:(const FabushiNativeSceneUploadDesc *)desc;
- (nullable IOSurfaceRef)renderFrameWithUniforms:(const FabushiNativeFrameUniforms *)uniforms
                                     outputWidth:(uint32_t)outputWidth
                                    outputHeight:(uint32_t)outputHeight;
- (void)fillTelemetry:(FabushiNative3DTelemetry *)outTelemetry;
- (BOOL)readbackLatestBgra:(uint8_t *)dstBuffer byteCapacity:(size_t)byteCapacity;
- (void)teardown;

@end

@implementation FabushiNative3DEngine

- (nullable instancetype)initWithCachePath:(nullable NSString *)cachePath {
    self = [super init];
    if (!self) {
        return nil;
    }
    mach_timebase_info(&_timebase);
    _inFlightSemaphore = dispatch_semaphore_create(kFabushiTripleBufferSlots);
    _device = MTLCreateSystemDefaultDevice();
    if (!_device) {
        return nil;
    }
    _commandQueue = [_device newCommandQueue];
    if (!_commandQueue) {
        return nil;
    }
    for (int i = 0; i < kFabushiTripleBufferSlots; ++i) {
        _ioSurfaces[i] = NULL;
        _uniformBuffers[i] = [_device newBufferWithLength:sizeof(FabushiNativeFrameUniforms)
                                                  options:MTLResourceStorageModeShared];
        if (!_uniformBuffers[i]) {
            return nil;
        }
    }
    _cullCountersBuffer = [_device newBufferWithLength:4 * sizeof(uint32_t)
                                               options:MTLResourceStorageModeShared];
    if (!_cullCountersBuffer) {
        return nil;
    }

    if (![self compilePipelinesWithCachePath:cachePath]) {
        return nil;
    }

    MTLDepthStencilDescriptor *skyDs = [[MTLDepthStencilDescriptor alloc] init];
    skyDs.depthCompareFunction = MTLCompareFunctionAlways;
    skyDs.depthWriteEnabled = NO;
    _skyDepthState = [_device newDepthStencilStateWithDescriptor:skyDs];

    MTLDepthStencilDescriptor *worldDs = [[MTLDepthStencilDescriptor alloc] init];
    worldDs.depthCompareFunction = MTLCompareFunctionLessEqual;
    worldDs.depthWriteEnabled = YES;
    _worldDepthState = [_device newDepthStencilStateWithDescriptor:worldDs];
    if (!_skyDepthState || !_worldDepthState) {
        return nil;
    }

    _defaultSeedTexture = fabushi_build_default_seed_texture(_device, _commandQueue);
    _defaultCumulusTexture = fabushi_build_default_cumulus_atlas(_device, _commandQueue);
    if (!_defaultSeedTexture || !_defaultCumulusTexture) {
        return nil;
    }
    _activeSeedTexture = _defaultSeedTexture;
    _activeCumulusTexture = _defaultCumulusTexture;
    _preferMetalFX = YES;
    _forceHistoryResetNextFrame = YES;
    return self;
}

- (BOOL)compilePipelinesWithCachePath:(nullable NSString *)cachePath {
    MTLCompileOptions *opts = [[MTLCompileOptions alloc] init];
    opts.fastMathEnabled = YES;
    NSError *err = nil;
    _shaderLibrary = [_device newLibraryWithSource:kFabushiNative3DMslSource options:opts error:&err];
    if (!_shaderLibrary) {
        NSLog(@"[FabushiNative3D] MSL compile failed: %@", err);
        return NO;
    }

    id<MTLFunction> fnReset = [_shaderLibrary newFunctionWithName:@"fabushi_reset_indirect_args"];
    id<MTLFunction> fnCull = [_shaderLibrary newFunctionWithName:@"fabushi_compute_cull_instances"];
    id<MTLFunction> fnFsVert = [_shaderLibrary newFunctionWithName:@"fabushi_fullscreen_vertex"];
    id<MTLFunction> fnCloud = [_shaderLibrary newFunctionWithName:@"fabushi_quarter_cloud_fragment"];
    id<MTLFunction> fnSky = [_shaderLibrary newFunctionWithName:@"fabushi_sky_background_fragment"];
    id<MTLFunction> fnWorldVert = [_shaderLibrary newFunctionWithName:@"fabushi_world_vertex"];
    id<MTLFunction> fnWorldFrag = [_shaderLibrary newFunctionWithName:@"fabushi_world_fragment"];
    id<MTLFunction> fnCopyDown = [_shaderLibrary newFunctionWithName:@"fabushi_copy_downsample_fragment"];
    id<MTLFunction> fnKawaseDown = [_shaderLibrary newFunctionWithName:@"fabushi_kawase_downsample_fragment"];
    id<MTLFunction> fnKawaseUp = [_shaderLibrary newFunctionWithName:@"fabushi_kawase_upsample_fragment"];
    id<MTLFunction> fnTonemap = [_shaderLibrary newFunctionWithName:@"fabushi_tonemap_present_fragment"];

    if (!fnReset || !fnCull || !fnFsVert || !fnCloud || !fnSky || !fnWorldVert ||
        !fnWorldFrag || !fnCopyDown || !fnKawaseDown || !fnKawaseUp || !fnTonemap) {
        return NO;
    }

    id archiveObj = nil;
    NSURL *archiveURL = nil;
    BOOL loadedExistingArchive = NO;
#if defined(__MAC_OS_X_VERSION_MAX_ALLOWED) && __MAC_OS_X_VERSION_MAX_ALLOWED >= 110000
    if (@available(macOS 11.0, *)) {
        if (cachePath != nil && cachePath.length > 0) {
            NSString *parentDir = [cachePath stringByDeletingLastPathComponent];
            if (parentDir.length > 0) {
                [[NSFileManager defaultManager] createDirectoryAtPath:parentDir
                                          withIntermediateDirectories:YES
                                                           attributes:nil
                                                                error:nil];
            }
            archiveURL = [NSURL fileURLWithPath:cachePath];
            MTLBinaryArchiveDescriptor *archDesc = [[MTLBinaryArchiveDescriptor alloc] init];
            if ([[NSFileManager defaultManager] fileExistsAtPath:cachePath]) {
                archDesc.url = archiveURL;
                NSError *loadErr = nil;
                id<MTLBinaryArchive> loaded = [_device newBinaryArchiveWithDescriptor:archDesc error:&loadErr];
                if (loaded != nil && loadErr == nil) {
                    archiveObj = loaded;
                    loadedExistingArchive = YES;
                    _binaryArchiveHit = YES;
                }
            }
            if (archiveObj == nil) {
                MTLBinaryArchiveDescriptor *freshDesc = [[MTLBinaryArchiveDescriptor alloc] init];
                freshDesc.url = nil;
                archiveObj = [_device newBinaryArchiveWithDescriptor:freshDesc error:nil];
            }
        }
    }
#endif

    // Helper block to compile a compute pipeline and register in binary archive
    id<MTLComputePipelineState> (^makeCompute)(id<MTLFunction>) = ^id<MTLComputePipelineState>(id<MTLFunction> fn) {
        MTLComputePipelineDescriptor *cd = [[MTLComputePipelineDescriptor alloc] init];
        cd.computeFunction = fn;
#if defined(__MAC_OS_X_VERSION_MAX_ALLOWED) && __MAC_OS_X_VERSION_MAX_ALLOWED >= 110000
        if (@available(macOS 11.0, *)) {
            if (archiveObj != nil) {
                id<MTLBinaryArchive> binArch = (id<MTLBinaryArchive>)archiveObj;
                if (loadedExistingArchive) {
                    cd.binaryArchives = @[binArch];
                } else {
                    [binArch addComputePipelineFunctionsWithDescriptor:cd error:nil];
                }
            }
        }
#endif
        NSError *pErr = nil;
        id<MTLComputePipelineState> pso =
            [self->_device newComputePipelineStateWithDescriptor:cd
                                                         options:MTLPipelineOptionNone
                                                      reflection:nil
                                                           error:&pErr];
        if (!pso) {
            pso = [self->_device newComputePipelineStateWithFunction:fn error:&pErr];
        }
        return pso;
    };

    // Helper block to compile a render pipeline and register in binary archive
    id<MTLRenderPipelineState> (^makeRender)(
        id<MTLFunction>,
        id<MTLFunction>,
        MTLPixelFormat,
        MTLPixelFormat,
        MTLPixelFormat
    ) = ^id<MTLRenderPipelineState>(
        id<MTLFunction> vf,
        id<MTLFunction> ff,
        MTLPixelFormat color0Fmt,
        MTLPixelFormat color1Fmt,
        MTLPixelFormat depthFmt
    ) {
        MTLRenderPipelineDescriptor *rd = [[MTLRenderPipelineDescriptor alloc] init];
        rd.vertexFunction = vf;
        rd.fragmentFunction = ff;
        rd.colorAttachments[0].pixelFormat = color0Fmt;
        if (color1Fmt != MTLPixelFormatInvalid) {
            rd.colorAttachments[1].pixelFormat = color1Fmt;
        }
        rd.depthAttachmentPixelFormat = depthFmt;
#if defined(__MAC_OS_X_VERSION_MAX_ALLOWED) && __MAC_OS_X_VERSION_MAX_ALLOWED >= 110000
        if (@available(macOS 11.0, *)) {
            if (archiveObj != nil) {
                id<MTLBinaryArchive> binArch = (id<MTLBinaryArchive>)archiveObj;
                if (loadedExistingArchive) {
                    rd.binaryArchives = @[binArch];
                } else {
                    [binArch addRenderPipelineFunctionsWithDescriptor:rd error:nil];
                }
            }
        }
#endif
        NSError *rErr = nil;
        id<MTLRenderPipelineState> pso =
            [self->_device newRenderPipelineStateWithDescriptor:rd error:&rErr];
        if (!pso && loadedExistingArchive) {
            rd.binaryArchives = @[];
            pso = [self->_device newRenderPipelineStateWithDescriptor:rd error:&rErr];
        }
        return pso;
    };

    _resetIndirectPipeline = makeCompute(fnReset);
    _cullInstancesPipeline = makeCompute(fnCull);
    _quarterCloudPipeline = makeRender(
        fnFsVert, fnCloud, MTLPixelFormatRGBA16Float, MTLPixelFormatInvalid, MTLPixelFormatInvalid
    );
    _skyBackgroundNoMotionPipeline = makeRender(
        fnFsVert, fnSky, MTLPixelFormatRGBA16Float, MTLPixelFormatInvalid, MTLPixelFormatDepth32Float
    );
    _skyBackgroundMotionPipeline = makeRender(
        fnFsVert, fnSky, MTLPixelFormatRGBA16Float, MTLPixelFormatRG16Float, MTLPixelFormatDepth32Float
    );
    _worldNoMotionPipeline = makeRender(
        fnWorldVert, fnWorldFrag, MTLPixelFormatRGBA16Float, MTLPixelFormatInvalid, MTLPixelFormatDepth32Float
    );
    _worldMotionPipeline = makeRender(
        fnWorldVert, fnWorldFrag, MTLPixelFormatRGBA16Float, MTLPixelFormatRG16Float, MTLPixelFormatDepth32Float
    );
    _hdrDownsamplePipeline = makeRender(
        fnFsVert, fnCopyDown, MTLPixelFormatRGBA16Float, MTLPixelFormatInvalid, MTLPixelFormatInvalid
    );
    _kawaseDownPipeline = makeRender(
        fnFsVert, fnKawaseDown, MTLPixelFormatRGBA16Float, MTLPixelFormatInvalid, MTLPixelFormatInvalid
    );
    _kawaseUpPipeline = makeRender(
        fnFsVert, fnKawaseUp, MTLPixelFormatRGBA16Float, MTLPixelFormatInvalid, MTLPixelFormatInvalid
    );
    _tonemapPresentPipeline = makeRender(
        fnFsVert, fnTonemap, MTLPixelFormatBGRA8Unorm, MTLPixelFormatInvalid, MTLPixelFormatInvalid
    );

    if (!_resetIndirectPipeline || !_cullInstancesPipeline || !_quarterCloudPipeline ||
        !_skyBackgroundNoMotionPipeline || !_skyBackgroundMotionPipeline ||
        !_worldNoMotionPipeline || !_worldMotionPipeline || !_hdrDownsamplePipeline ||
        !_kawaseDownPipeline || !_kawaseUpPipeline || !_tonemapPresentPipeline) {
        return NO;
    }

#if defined(__MAC_OS_X_VERSION_MAX_ALLOWED) && __MAC_OS_X_VERSION_MAX_ALLOWED >= 110000
    if (@available(macOS 11.0, *)) {
        if (archiveObj != nil && !loadedExistingArchive && archiveURL != nil) {
            id<MTLBinaryArchive> binArch = (id<MTLBinaryArchive>)archiveObj;
            NSString *tmpPath = [NSString stringWithFormat:@"%@.tmp.%d", archiveURL.path, getpid()];
            NSURL *tmpURL = [NSURL fileURLWithPath:tmpPath];
            NSError *serErr = nil;
            if ([binArch serializeToURL:tmpURL error:&serErr] && serErr == nil) {
                [[NSFileManager defaultManager] removeItemAtURL:archiveURL error:nil];
                [[NSFileManager defaultManager] moveItemAtURL:tmpURL toURL:archiveURL error:nil];
            } else {
                [[NSFileManager defaultManager] removeItemAtURL:tmpURL error:nil];
            }
        }
    }
#endif

    return YES;
}

- (void)releaseOutputSurfaces {
    for (int i = 0; i < kFabushiTripleBufferSlots; ++i) {
        _outputTextures[i] = nil;
        if (_ioSurfaces[i] != NULL) {
            CFRelease(_ioSurfaces[i]);
            _ioSurfaces[i] = NULL;
        }
    }
    _hasRenderedFrame = NO;
}

- (BOOL)ensureRenderTargetsWidth:(uint32_t)width height:(uint32_t)height enableMetalFX:(BOOL)enableMetalFX {
    uint32_t outW = (width < 64u) ? 64u : ((width > 7680u) ? 7680u : width);
    uint32_t outH = (height < 64u) ? 64u : ((height > 4320u) ? 4320u : height);
    BOOL wantMetalFX = enableMetalFX && (outW >= 320u) && (outH >= 240u) &&
                       fabushi_metalfx_supports_device(_device);

    if (_outputWidth == outW && _outputHeight == outH && _metalfxActive == wantMetalFX &&
        _outputTextures[0] != nil && _sceneHdrTexture != nil) {
        return YES;
    }

    if (_lastSubmittedCommandBuffer != nil) {
        [_lastSubmittedCommandBuffer waitUntilCompleted];
        _lastSubmittedCommandBuffer = nil;
    }
    [self releaseOutputSurfaces];

    uint32_t intW = outW;
    uint32_t intH = outH;
    id scaler = nil;
    if (wantMetalFX) {
        intW = (uint32_t)fmaxf(128.0f, floorf((float)outW * 0.67f));
        intH = (uint32_t)fmaxf(128.0f, floorf((float)outH * 0.67f));
        intW = (intW + 1u) & ~1u;
        intH = (intH + 1u) & ~1u;
        scaler = fabushi_create_metalfx_temporal_scaler(_device, intW, intH, outW, outH);
        if (scaler == nil) {
            wantMetalFX = NO;
            intW = outW;
            intH = outH;
        }
    }

    // Allocate Triple-Buffered Shared `32BGRA` IOSurface Pool (Zero-Copy GPUI `SurfaceSource`)
    size_t bytesPerRow = fabushi_align_up((size_t)outW * 4u, 256u);
    size_t allocSize = bytesPerRow * (size_t)outH;
    NSDictionary *surfProps = @{
        (id)kIOSurfaceWidth: @(outW),
        (id)kIOSurfaceHeight: @(outH),
        (id)kIOSurfaceBytesPerElement: @(4),
        (id)kIOSurfaceBytesPerRow: @(bytesPerRow),
        (id)kIOSurfaceAllocSize: @(allocSize),
        (id)kIOSurfacePixelFormat: @((uint32_t)kCVPixelFormatType_32BGRA),
    };
    MTLTextureDescriptor *outTexDesc =
        [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
                                                           width:outW
                                                          height:outH
                                                       mipmapped:NO];
    outTexDesc.storageMode = MTLStorageModeShared;
    outTexDesc.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;

    for (int i = 0; i < kFabushiTripleBufferSlots; ++i) {
        IOSurfaceRef surf = IOSurfaceCreate((__bridge CFDictionaryRef)surfProps);
        if (surf == NULL) {
            [self releaseOutputSurfaces];
            return NO;
        }
        _ioSurfaces[i] = surf;
        id<MTLTexture> tex = [_device newTextureWithDescriptor:outTexDesc iosurface:surf plane:0];
        if (!tex) {
            [self releaseOutputSurfaces];
            return NO;
        }
        _outputTextures[i] = tex;
    }

    MTLTextureUsage extraColorUsage = 0;
    MTLTextureUsage extraDepthUsage = 0;
    MTLTextureUsage extraMotionUsage = 0;
    MTLTextureUsage extraOutUsage = 0;
    if (scaler != nil) {
        extraColorUsage = (MTLTextureUsage)fabushi_objc_get_uint(
            scaler, "colorTextureUsage", MTLTextureUsageShaderRead
        );
        extraDepthUsage = (MTLTextureUsage)fabushi_objc_get_uint(
            scaler, "depthTextureUsage", MTLTextureUsageShaderRead
        );
        extraMotionUsage = (MTLTextureUsage)fabushi_objc_get_uint(
            scaler, "motionTextureUsage", MTLTextureUsageShaderRead
        );
        extraOutUsage = (MTLTextureUsage)fabushi_objc_get_uint(
            scaler, "outputTextureUsage", MTLTextureUsageShaderWrite
        );
    }

    // Memoryless On-Chip Tile SRAM Depth Buffer (0 DRAM traffic on Apple Silicon TBDR!)
    MTLTextureDescriptor *memDepthDesc =
        [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatDepth32Float
                                                           width:intW
                                                          height:intH
                                                       mipmapped:NO];
    BOOL supportsMemoryless = NO;
    if (@available(macOS 11.0, *)) {
        supportsMemoryless = [_device hasUnifiedMemory];
    }
    memDepthDesc.storageMode = supportsMemoryless ? MTLStorageModeMemoryless : MTLStorageModePrivate;
    memDepthDesc.usage = MTLTextureUsageRenderTarget;
    _memorylessDepthTexture = [_device newTextureWithDescriptor:memDepthDesc];
    _memorylessDepthActive = (supportsMemoryless && _memorylessDepthTexture != nil && !wantMetalFX);

    if (wantMetalFX) {
        MTLTextureDescriptor *mfxDepthDesc =
            [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatDepth32Float
                                                               width:intW
                                                              height:intH
                                                           mipmapped:NO];
        mfxDepthDesc.storageMode = MTLStorageModePrivate;
        mfxDepthDesc.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead | extraDepthUsage;
        _metalfxDepthTexture = [_device newTextureWithDescriptor:mfxDepthDesc];

        MTLTextureDescriptor *motDesc =
            [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRG16Float
                                                               width:intW
                                                              height:intH
                                                           mipmapped:NO];
        motDesc.storageMode = MTLStorageModePrivate;
        motDesc.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead | extraMotionUsage;
        _motionTexture = [_device newTextureWithDescriptor:motDesc];

        MTLTextureDescriptor *mfxOutDesc =
            [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float
                                                               width:outW
                                                              height:outH
                                                           mipmapped:NO];
        mfxOutDesc.storageMode = MTLStorageModePrivate;
        mfxOutDesc.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead |
                           MTLTextureUsageShaderWrite | extraOutUsage;
        _metalfxOutputHdrTexture = [_device newTextureWithDescriptor:mfxOutDesc];
    } else {
        _metalfxDepthTexture = nil;
        _motionTexture = nil;
        _metalfxOutputHdrTexture = nil;
    }

    // Scene Linear HDR Color RT (`RGBA16Float`)
    MTLTextureDescriptor *hdrDesc =
        [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float
                                                           width:intW
                                                          height:intH
                                                       mipmapped:NO];
    hdrDesc.storageMode = MTLStorageModePrivate;
    hdrDesc.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead | extraColorUsage;
    _sceneHdrTexture = [_device newTextureWithDescriptor:hdrDesc];

    // Half-Res Mipmapped Previous-Frame Reflection RT (`RGBA16Float`, Zero Mid-Pass Flush!)
    uint32_t halfW = (intW / 2u > 1u) ? (intW / 2u) : 1u;
    uint32_t halfH = (intH / 2u > 1u) ? (intH / 2u) : 1u;
    uint32_t quarterW = (intW / 4u > 1u) ? (intW / 4u) : 1u;
    uint32_t quarterH = (intH / 4u > 1u) ? (intH / 4u) : 1u;
    uint32_t eighthW = (intW / 8u > 1u) ? (intW / 8u) : 1u;
    uint32_t eighthH = (intH / 8u > 1u) ? (intH / 8u) : 1u;

    MTLTextureDescriptor *prevDesc =
        [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float
                                                           width:halfW
                                                          height:halfH
                                                       mipmapped:YES];
    prevDesc.mipmapLevelCount = MIN(prevDesc.mipmapLevelCount, (NSUInteger)3);
    prevDesc.storageMode = MTLStorageModePrivate;
    prevDesc.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
    _prevFrameHdrMipTexture = [_device newTextureWithDescriptor:prevDesc];

    // Quarter-Res Temporal Cloud Ping-Pong RTs
    MTLTextureDescriptor *cloudDesc =
        [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float
                                                           width:quarterW
                                                          height:quarterH
                                                       mipmapped:NO];
    cloudDesc.storageMode = MTLStorageModePrivate;
    cloudDesc.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
    _cloudQuarterTextures[0] = [_device newTextureWithDescriptor:cloudDesc];
    _cloudQuarterTextures[1] = [_device newTextureWithDescriptor:cloudDesc];

    // Dual-Kawase Half / Quarter / Eighth Bloom Pyramid RTs
    MTLTextureDescriptor *bHalfDesc =
        [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float
                                                           width:halfW
                                                          height:halfH
                                                       mipmapped:NO];
    bHalfDesc.storageMode = MTLStorageModePrivate;
    bHalfDesc.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
    _bloomHalfATexture = [_device newTextureWithDescriptor:bHalfDesc];
    _bloomHalfBTexture = [_device newTextureWithDescriptor:bHalfDesc];

    MTLTextureDescriptor *bQuarterDesc =
        [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float
                                                           width:quarterW
                                                          height:quarterH
                                                       mipmapped:NO];
    bQuarterDesc.storageMode = MTLStorageModePrivate;
    bQuarterDesc.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
    _bloomQuarterTexture = [_device newTextureWithDescriptor:bQuarterDesc];

    MTLTextureDescriptor *bEighthDesc =
        [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA16Float
                                                           width:eighthW
                                                          height:eighthH
                                                       mipmapped:NO];
    bEighthDesc.storageMode = MTLStorageModePrivate;
    bEighthDesc.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
    _bloomEighthTexture = [_device newTextureWithDescriptor:bEighthDesc];

    if (!_memorylessDepthTexture || !_sceneHdrTexture || !_prevFrameHdrMipTexture ||
        !_cloudQuarterTextures[0] || !_cloudQuarterTextures[1] ||
        !_bloomHalfATexture || !_bloomHalfBTexture || !_bloomQuarterTexture || !_bloomEighthTexture) {
        return NO;
    }

    _outputWidth = outW;
    _outputHeight = outH;
    _internalWidth = intW;
    _internalHeight = intH;
    _metalfxScaler = scaler;
    _metalfxActive = (scaler != nil);
    _forceHistoryResetNextFrame = YES;
    return YES;
}

- (BOOL)loadScene:(const FabushiNativeSceneUploadDesc *)desc {
    if (!desc) {
        return NO;
    }
    if (_lastSubmittedCommandBuffer != nil) {
        [_lastSubmittedCommandBuffer waitUntilCompleted];
        _lastSubmittedCommandBuffer = nil;
    }
    _zeroCopyUmaBuffers = 0;

    if (desc->vertex_count == 0 || desc->index_count == 0 || desc->mesh_count == 0 ||
        !desc->vertices || !desc->indices || !desc->meshes) {
        _vertexBuffer = nil;
        _indexBuffer = nil;
        _instanceBuffer = nil;
        _meshRangeBuffer = nil;
        _indirectArgsBuffer = nil;
        _visibleInstancesBuffer = nil;
        _vertexCount = 0;
        _indexCount = 0;
        _instanceCount = 0;
        _meshCount = 0;
        _totalVisibleCapacity = 0;
        _forceHistoryResetNextFrame = YES;
        return YES;
    }

    _vertexBuffer = fabushi_make_uma_buffer(
        _device,
        desc->vertices,
        (size_t)desc->vertex_count * sizeof(FabushiNativeVertex32),
        desc->vertices_page_aligned_nocopy != 0,
        &_zeroCopyUmaBuffers
    );
    _indexBuffer = fabushi_make_uma_buffer(
        _device,
        desc->indices,
        (size_t)desc->index_count * sizeof(uint32_t),
        desc->indices_page_aligned_nocopy != 0,
        &_zeroCopyUmaBuffers
    );

    uint32_t totalCap = 0;
    FabushiNativeMeshRange *normalizedMeshes =
        (FabushiNativeMeshRange *)calloc(desc->mesh_count, sizeof(FabushiNativeMeshRange));
    if (!normalizedMeshes) {
        return NO;
    }
    for (uint32_t m = 0; m < desc->mesh_count; ++m) {
        normalizedMeshes[m] = desc->meshes[m];
        uint32_t cap = normalizedMeshes[m].instance_capacity;
        if (cap == 0u) {
            cap = (desc->instance_count > 0u) ? desc->instance_count : 1u;
        }
        normalizedMeshes[m].instance_out_base = totalCap;
        normalizedMeshes[m].instance_capacity = cap;
        totalCap += cap;
    }
    _meshRangeBuffer = [_device newBufferWithBytes:normalizedMeshes
                                            length:(size_t)desc->mesh_count * sizeof(FabushiNativeMeshRange)
                                           options:MTLResourceStorageModeShared];
    free(normalizedMeshes);

    if (desc->instance_count > 0 && desc->instances != NULL) {
        _instanceBuffer = fabushi_make_uma_buffer(
            _device,
            desc->instances,
            (size_t)desc->instance_count * sizeof(FabushiNativeInstance64),
            desc->instances_page_aligned_nocopy != 0,
            &_zeroCopyUmaBuffers
        );
    } else {
        _instanceBuffer = nil;
    }

    _indirectArgsBuffer = [_device newBufferWithLength:(size_t)desc->mesh_count * sizeof(FabushiDrawIndexedIndirectArgs)
                                               options:MTLResourceStorageModePrivate];
    size_t visBytes = (size_t)(totalCap > 0u ? totalCap : 1u) * sizeof(FabushiGpuVisibleInstance);
    _visibleInstancesBuffer = [_device newBufferWithLength:visBytes
                                                   options:MTLResourceStorageModePrivate];

    if (desc->seed_tex_rgba8 != NULL && desc->seed_tex_width > 0 && desc->seed_tex_height > 0) {
        id<MTLTexture> customSeed = fabushi_create_rgba8_texture(
            _device,
            _commandQueue,
            desc->seed_tex_rgba8,
            desc->seed_tex_width,
            desc->seed_tex_height,
            YES
        );
        _activeSeedTexture = (customSeed != nil) ? customSeed : _defaultSeedTexture;
    } else {
        _activeSeedTexture = _defaultSeedTexture;
    }

    if (desc->cumulus_tex_rgba8 != NULL && desc->cumulus_tex_width > 0 && desc->cumulus_tex_height > 0) {
        id<MTLTexture> customCumulus = fabushi_create_rgba8_texture(
            _device,
            _commandQueue,
            desc->cumulus_tex_rgba8,
            desc->cumulus_tex_width,
            desc->cumulus_tex_height,
            NO
        );
        _activeCumulusTexture = (customCumulus != nil) ? customCumulus : _defaultCumulusTexture;
    } else {
        _activeCumulusTexture = _defaultCumulusTexture;
    }

    if (!_vertexBuffer || !_indexBuffer || !_meshRangeBuffer || !_indirectArgsBuffer || !_visibleInstancesBuffer) {
        return NO;
    }
    _vertexCount = desc->vertex_count;
    _indexCount = desc->index_count;
    _instanceCount = desc->instance_count;
    _meshCount = desc->mesh_count;
    _totalVisibleCapacity = totalCap;
    _forceHistoryResetNextFrame = YES;
    return YES;
}

- (void)encodeFullscreenPassOnCommandBuffer:(id<MTLCommandBuffer>)cmdBuf
                              targetTexture:(id<MTLTexture>)targetTex
                                   pipeline:(id<MTLRenderPipelineState>)pipeline
                                       tex0:(nullable id<MTLTexture>)tex0
                                       tex1:(nullable id<MTLTexture>)tex1
                                 postParams:(const float[4])postParams {
    MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
    rp.colorAttachments[0].texture = targetTex;
    rp.colorAttachments[0].loadAction = MTLLoadActionDontCare;
    rp.colorAttachments[0].storeAction = MTLStoreActionStore;
    id<MTLRenderCommandEncoder> enc = [cmdBuf renderCommandEncoderWithDescriptor:rp];
    [enc setRenderPipelineState:pipeline];
    if (postParams != NULL) {
        [enc setFragmentBytes:postParams length:16 atIndex:0];
    }
    if (tex0 != nil) {
        [enc setFragmentTexture:tex0 atIndex:0];
    }
    if (tex1 != nil) {
        [enc setFragmentTexture:tex1 atIndex:1];
    }
    [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    [enc endEncoding];
}

- (nullable IOSurfaceRef)renderFrameWithUniforms:(const FabushiNativeFrameUniforms *)uniforms
                                     outputWidth:(uint32_t)outputWidth
                                    outputHeight:(uint32_t)outputHeight {
    if (!uniforms) {
        return NULL;
    }
    uint64_t tStart = mach_absolute_time();

    BOOL wantMetalFX = _preferMetalFX && ((uniforms->counts_flags[3] & kFabushiFrameFlagEnableMetalFX) != 0u);
    if (![self ensureRenderTargetsWidth:outputWidth height:outputHeight enableMetalFX:wantMetalFX]) {
        return NULL;
    }

    // Wait up to 16ms for one of the 3 triple-buffered IOSurface slots
    long semWait = dispatch_semaphore_wait(
        _inFlightSemaphore,
        dispatch_time(DISPATCH_TIME_NOW, 16 * NSEC_PER_MSEC)
    );
    BOOL acquiredSemaphore = (semWait == 0);

    uint32_t slot = _ringSlotIndex % kFabushiTripleBufferSlots;
    _ringSlotIndex = (_ringSlotIndex + 1u) % kFabushiTripleBufferSlots;

    FabushiNativeFrameUniforms localU = *uniforms;
    localU.resolution_params[0] = (float)_internalWidth;
    localU.resolution_params[1] = (float)_internalHeight;
    localU.resolution_params[2] = (float)_outputWidth;
    localU.resolution_params[3] = (float)_outputHeight;
    localU.counts_flags[0] = _instanceCount;
    localU.counts_flags[1] = _meshCount;
    if (_forceHistoryResetNextFrame) {
        localU.counts_flags[3] |= kFabushiFrameFlagCameraCutReset;
        _forceHistoryResetNextFrame = NO;
    }
    BOOL isHistoryReset = ((localU.counts_flags[3] & kFabushiFrameFlagCameraCutReset) != 0u);
    memcpy(_uniformBuffers[slot].contents, &localU, sizeof(FabushiNativeFrameUniforms));

    id<MTLCommandBuffer> cmdBuf = [_commandQueue commandBuffer];
    if (!cmdBuf) {
        if (acquiredSemaphore) {
            dispatch_semaphore_signal(_inFlightSemaphore);
        }
        return NULL;
    }

    // ------------------------------------------------------------------------
    // Pass 1: GPU Compute Frustum Culling & 3-Tier Distance Material LOD
    // ------------------------------------------------------------------------
    if (_meshCount > 0 && _indirectArgsBuffer != nil && _meshRangeBuffer != nil) {
        id<MTLComputeCommandEncoder> comp = [cmdBuf computeCommandEncoder];
        [comp setComputePipelineState:_resetIndirectPipeline];
        [comp setBuffer:_indirectArgsBuffer offset:0 atIndex:0];
        [comp setBuffer:_meshRangeBuffer offset:0 atIndex:1];
        [comp setBuffer:_cullCountersBuffer offset:0 atIndex:2];
        uint32_t mc = _meshCount;
        [comp setBytes:&mc length:sizeof(uint32_t) atIndex:3];
        NSUInteger resetThreads = MAX((NSUInteger)mc, (NSUInteger)4);
        [comp dispatchThreads:MTLSizeMake(resetThreads, 1, 1)
        threadsPerThreadgroup:MTLSizeMake(MIN(resetThreads, (NSUInteger)64), 1, 1)];

        if (_instanceCount > 0 && _instanceBuffer != nil && _visibleInstancesBuffer != nil) {
            [comp setComputePipelineState:_cullInstancesPipeline];
            [comp setBuffer:_instanceBuffer offset:0 atIndex:0];
            [comp setBuffer:_meshRangeBuffer offset:0 atIndex:1];
            [comp setBuffer:_uniformBuffers[slot] offset:0 atIndex:2];
            [comp setBuffer:_indirectArgsBuffer offset:0 atIndex:3];
            [comp setBuffer:_visibleInstancesBuffer offset:0 atIndex:4];
            [comp setBuffer:_cullCountersBuffer offset:0 atIndex:5];
            NSUInteger tg = MIN((NSUInteger)_cullInstancesPipeline.maxTotalThreadsPerThreadgroup, (NSUInteger)64);
            NSUInteger grid = ((NSUInteger)_instanceCount + tg - 1u) / tg * tg;
            [comp dispatchThreads:MTLSizeMake(grid, 1, 1)
            threadsPerThreadgroup:MTLSizeMake(tg, 1, 1)];
        }
        [comp endEncoding];
    }

    // ------------------------------------------------------------------------
    // Pass 2: Quarter-Res Temporal Reprojected 8-Step Volumetric Cloud Deck
    // ------------------------------------------------------------------------
    uint32_t cloudCurr = _cloudPingIndex & 1u;
    uint32_t cloudPrev = (cloudCurr ^ 1u);
    _cloudPingIndex ^= 1u;
    {
        MTLRenderPassDescriptor *cloudRp = [MTLRenderPassDescriptor renderPassDescriptor];
        cloudRp.colorAttachments[0].texture = _cloudQuarterTextures[cloudCurr];
        cloudRp.colorAttachments[0].loadAction = MTLLoadActionDontCare;
        cloudRp.colorAttachments[0].storeAction = MTLStoreActionStore;
        id<MTLRenderCommandEncoder> cloudEnc = [cmdBuf renderCommandEncoderWithDescriptor:cloudRp];
        [cloudEnc setRenderPipelineState:_quarterCloudPipeline];
        [cloudEnc setFragmentBuffer:_uniformBuffers[slot] offset:0 atIndex:0];
        [cloudEnc setFragmentTexture:_activeSeedTexture atIndex:0];
        [cloudEnc setFragmentTexture:_activeCumulusTexture atIndex:1];
        [cloudEnc setFragmentTexture:_cloudQuarterTextures[cloudPrev] atIndex:2];
        [cloudEnc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
        [cloudEnc endEncoding];
    }

    // ------------------------------------------------------------------------
    // Pass 3: Single-Pass TBDR Forward HDR World Pass (Memoryless Depth on non-MetalFX!)
    // ------------------------------------------------------------------------
    {
        MTLRenderPassDescriptor *worldRp = [MTLRenderPassDescriptor renderPassDescriptor];
        worldRp.colorAttachments[0].texture = _sceneHdrTexture;
        worldRp.colorAttachments[0].loadAction = MTLLoadActionClear;
        worldRp.colorAttachments[0].clearColor = MTLClearColorMake(0.02, 0.04, 0.09, 1.0);
        worldRp.colorAttachments[0].storeAction = MTLStoreActionStore;

        if (_metalfxActive && _motionTexture != nil && _metalfxDepthTexture != nil) {
            worldRp.colorAttachments[1].texture = _motionTexture;
            worldRp.colorAttachments[1].loadAction = MTLLoadActionClear;
            worldRp.colorAttachments[1].clearColor = MTLClearColorMake(0.0, 0.0, 0.0, 0.0);
            worldRp.colorAttachments[1].storeAction = MTLStoreActionStore;

            worldRp.depthAttachment.texture = _metalfxDepthTexture;
            worldRp.depthAttachment.loadAction = MTLLoadActionClear;
            worldRp.depthAttachment.clearDepth = 1.0;
            worldRp.depthAttachment.storeAction = MTLStoreActionStore;
        } else {
            worldRp.depthAttachment.texture = _memorylessDepthTexture;
            worldRp.depthAttachment.loadAction = MTLLoadActionClear;
            worldRp.depthAttachment.clearDepth = 1.0;
            worldRp.depthAttachment.storeAction = MTLStoreActionDontCare;
        }

        id<MTLRenderCommandEncoder> worldEnc = [cmdBuf renderCommandEncoderWithDescriptor:worldRp];

        // 3a: Sky + Quarter-Res Volumetric Cloud Background
        [worldEnc setDepthStencilState:_skyDepthState];
        [worldEnc setRenderPipelineState:(_metalfxActive ? _skyBackgroundMotionPipeline : _skyBackgroundNoMotionPipeline)];
        [worldEnc setFragmentBuffer:_uniformBuffers[slot] offset:0 atIndex:0];
        [worldEnc setFragmentTexture:_cloudQuarterTextures[cloudCurr] atIndex:0];
        [worldEnc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];

        // 3b: GPU-Culled Multi-LOD Indirect World Geometry
        if (_meshCount > 0 && _instanceCount > 0 && _vertexBuffer != nil && _indexBuffer != nil &&
            _visibleInstancesBuffer != nil && _indirectArgsBuffer != nil) {
            [worldEnc setDepthStencilState:_worldDepthState];
            [worldEnc setCullMode:MTLCullModeNone];
            [worldEnc setFrontFacingWinding:MTLWindingCounterClockwise];
            [worldEnc setRenderPipelineState:(_metalfxActive ? _worldMotionPipeline : _worldNoMotionPipeline)];
            [worldEnc setVertexBuffer:_vertexBuffer offset:0 atIndex:0];
            [worldEnc setVertexBuffer:_visibleInstancesBuffer offset:0 atIndex:1];
            [worldEnc setVertexBuffer:_uniformBuffers[slot] offset:0 atIndex:2];
            [worldEnc setFragmentBuffer:_uniformBuffers[slot] offset:0 atIndex:0];
            [worldEnc setFragmentTexture:_activeSeedTexture atIndex:0];
            [worldEnc setFragmentTexture:_prevFrameHdrMipTexture atIndex:1];

            for (uint32_t m = 0; m < _meshCount; ++m) {
                [worldEnc drawIndexedPrimitives:MTLPrimitiveTypeTriangle
                                      indexType:MTLIndexTypeUInt32
                                    indexBuffer:_indexBuffer
                              indexBufferOffset:0
                                 indirectBuffer:_indirectArgsBuffer
                           indirectBufferOffset:(NSUInteger)m * sizeof(FabushiDrawIndexedIndirectArgs)];
            }
        }
        [worldEnc endEncoding];
    }

    // ------------------------------------------------------------------------
    // Pass 4a: Update Previous-Frame Half-Res Mipmapped Reflection RT (Post-Pass!)
    // ------------------------------------------------------------------------
    [self encodeFullscreenPassOnCommandBuffer:cmdBuf
                                targetTexture:_prevFrameHdrMipTexture
                                     pipeline:_hdrDownsamplePipeline
                                         tex0:_sceneHdrTexture
                                         tex1:nil
                                   postParams:NULL];
    if (_prevFrameHdrMipTexture.mipmapLevelCount > 1) {
        id<MTLBlitCommandEncoder> mipBlit = [cmdBuf blitCommandEncoder];
        [mipBlit generateMipmapsForTexture:_prevFrameHdrMipTexture];
        [mipBlit endEncoding];
    }

    // ------------------------------------------------------------------------
    // Pass 4b: Dual-Kawase Bloom Pyramid (Half -> Quarter -> Eighth -> Quarter -> Half)
    // ------------------------------------------------------------------------
    BOOL bloomEnabled = ((localU.counts_flags[3] & kFabushiFrameFlagEnableBloom) != 0u);
    float bloomIntensity = bloomEnabled ? fmaxf(0.0f, localU.fog_sky_params[3]) : 0.0f;
    if (bloomEnabled && bloomIntensity > 1e-4f) {
        float down0[4] = {1.0f / (float)_internalWidth, 1.0f / (float)_internalHeight, 1.05f, 0.0f};
        [self encodeFullscreenPassOnCommandBuffer:cmdBuf
                                    targetTexture:_bloomHalfATexture
                                         pipeline:_kawaseDownPipeline
                                             tex0:_sceneHdrTexture
                                             tex1:nil
                                       postParams:down0];

        float down1[4] = {1.0f / (float)_bloomHalfATexture.width, 1.0f / (float)_bloomHalfATexture.height, 0.0f, 0.0f};
        [self encodeFullscreenPassOnCommandBuffer:cmdBuf
                                    targetTexture:_bloomQuarterTexture
                                         pipeline:_kawaseDownPipeline
                                             tex0:_bloomHalfATexture
                                             tex1:nil
                                       postParams:down1];

        float down2[4] = {1.0f / (float)_bloomQuarterTexture.width, 1.0f / (float)_bloomQuarterTexture.height, 0.0f, 0.0f};
        [self encodeFullscreenPassOnCommandBuffer:cmdBuf
                                    targetTexture:_bloomEighthTexture
                                         pipeline:_kawaseDownPipeline
                                             tex0:_bloomQuarterTexture
                                             tex1:nil
                                       postParams:down2];

        float up0[4] = {1.0f / (float)_bloomEighthTexture.width, 1.0f / (float)_bloomEighthTexture.height, 0.0f, 0.0f};
        [self encodeFullscreenPassOnCommandBuffer:cmdBuf
                                    targetTexture:_bloomQuarterTexture
                                         pipeline:_kawaseUpPipeline
                                             tex0:_bloomEighthTexture
                                             tex1:nil
                                       postParams:up0];

        float up1[4] = {1.0f / (float)_bloomQuarterTexture.width, 1.0f / (float)_bloomQuarterTexture.height, 0.0f, 0.0f};
        [self encodeFullscreenPassOnCommandBuffer:cmdBuf
                                    targetTexture:_bloomHalfBTexture
                                         pipeline:_kawaseUpPipeline
                                             tex0:_bloomQuarterTexture
                                             tex1:nil
                                       postParams:up1];
    }

    // ------------------------------------------------------------------------
    // Pass 4c: Dynamic Hardware MetalFX Temporal Upscale (0.67x -> 1.0x Retina HDR)
    // ------------------------------------------------------------------------
    id<MTLTexture> hdrForPresent = _sceneHdrTexture;
    BOOL usedMetalFXThisFrame = NO;
    if (_metalfxActive && _metalfxScaler != nil && _metalfxOutputHdrTexture != nil &&
        _metalfxDepthTexture != nil && _motionTexture != nil) {
        fabushi_objc_set_id(_metalfxScaler, "setColorTexture:", _sceneHdrTexture);
        fabushi_objc_set_id(_metalfxScaler, "setDepthTexture:", _metalfxDepthTexture);
        fabushi_objc_set_id(_metalfxScaler, "setMotionTexture:", _motionTexture);
        fabushi_objc_set_id(_metalfxScaler, "setOutputTexture:", _metalfxOutputHdrTexture);
        fabushi_objc_set_float(_metalfxScaler, "setJitterOffsetX:", localU.lod_jitter_params[2]);
        fabushi_objc_set_float(_metalfxScaler, "setJitterOffsetY:", localU.lod_jitter_params[3]);
        fabushi_objc_set_float(_metalfxScaler, "setMotionVectorScaleX:", (float)_internalWidth);
        fabushi_objc_set_float(_metalfxScaler, "setMotionVectorScaleY:", (float)_internalHeight);
        fabushi_objc_set_bool(_metalfxScaler, "setDepthReversed:", NO);
        fabushi_objc_set_bool(_metalfxScaler, "setReset:", isHistoryReset);

        SEL encSel = sel_registerName("encodeToCommandBuffer:");
        if ([_metalfxScaler respondsToSelector:encSel]) {
            void (*encFn)(id, SEL, id<MTLCommandBuffer>) =
                (void (*)(id, SEL, id<MTLCommandBuffer>))[_metalfxScaler methodForSelector:encSel];
            if (encFn != NULL) {
                encFn(_metalfxScaler, encSel, cmdBuf);
                hdrForPresent = _metalfxOutputHdrTexture;
                usedMetalFXThisFrame = YES;
            }
        }
    }

    // ------------------------------------------------------------------------
    // Pass 4d: ACES Filmic Tonemap + Crisp Sharpen -> Triple-Buffered `32BGRA` IOSurface
    // ------------------------------------------------------------------------
    float sharpenFlag = (!usedMetalFXThisFrame && (_internalWidth < _outputWidth)) ? 1.0f : 0.35f;
    float presentParams[4] = {
        1.0f / (float)hdrForPresent.width,
        1.0f / (float)hdrForPresent.height,
        sharpenFlag,
        bloomIntensity
    };
    [self encodeFullscreenPassOnCommandBuffer:cmdBuf
                                targetTexture:_outputTextures[slot]
                                     pipeline:_tonemapPresentPipeline
                                         tex0:hdrForPresent
                                         tex1:(bloomIntensity > 1e-4f ? _bloomHalfBTexture : _sceneHdrTexture)
                                   postParams:presentParams];

    __weak FabushiNative3DEngine *weakSelf = self;
    dispatch_semaphore_t sem = _inFlightSemaphore;
    [cmdBuf addCompletedHandler:^(id<MTLCommandBuffer> completedBuf) {
        if (acquiredSemaphore && sem != nil) {
            dispatch_semaphore_signal(sem);
        }
        FabushiNative3DEngine *strongSelf = weakSelf;
        if (strongSelf != nil) {
            if (@available(macOS 10.15, *)) {
                CFTimeInterval gpuDt = completedBuf.GPUEndTime - completedBuf.GPUStartTime;
                if (gpuDt > 0.0 && gpuDt < 1.0) {
                    strongSelf.lastGpuFrameMs = (float)(gpuDt * 1000.0);
                }
            }
        }
    }];

    [cmdBuf commit];
    _lastSubmittedCommandBuffer = cmdBuf;
    _latestRenderedSlot = slot;
    _hasRenderedFrame = YES;
    _renderedFrames += 1ULL;

    uint64_t tEnd = mach_absolute_time();
    double elapsedNs = (double)(tEnd - tStart) * (double)_timebase.numer / (double)MAX(_timebase.denom, 1u);
    _lastCpuEncodeMs = (float)(elapsedNs / 1e6);

    IOSurfaceRef surf = _ioSurfaces[slot];
    if (surf != NULL) {
        CFRetain(surf);
    }
    return surf;
}

- (void)fillTelemetry:(FabushiNative3DTelemetry *)outTelemetry {
    if (!outTelemetry) {
        return;
    }
    memset(outTelemetry, 0, sizeof(FabushiNative3DTelemetry));
    outTelemetry->output_width = _outputWidth;
    outTelemetry->output_height = _outputHeight;
    outTelemetry->internal_width = _internalWidth;
    outTelemetry->internal_height = _internalHeight;
    if (_cullCountersBuffer != nil) {
        const uint32_t *cnt = (const uint32_t *)_cullCountersBuffer.contents;
        outTelemetry->visible_instances = cnt[0];
        outTelemetry->lod0_instances = cnt[1];
        outTelemetry->lod1_instances = cnt[2];
        outTelemetry->lod2_instances = cnt[3];
    }
    outTelemetry->metalfx_active = _metalfxActive ? 1u : 0u;
    outTelemetry->memoryless_depth_active = _memorylessDepthActive ? 1u : 0u;
    outTelemetry->binary_archive_hit = _binaryArchiveHit ? 1u : 0u;
    outTelemetry->zero_copy_uma_buffers = _zeroCopyUmaBuffers;
    outTelemetry->last_cpu_encode_ms = _lastCpuEncodeMs;
    outTelemetry->last_gpu_frame_ms = _lastGpuFrameMs;
    outTelemetry->rendered_frames = _renderedFrames;
}

- (BOOL)readbackLatestBgra:(uint8_t *)dstBuffer byteCapacity:(size_t)byteCapacity {
    if (!dstBuffer || !_hasRenderedFrame || _outputWidth == 0 || _outputHeight == 0) {
        return NO;
    }
    size_t needed = (size_t)_outputWidth * (size_t)_outputHeight * 4u;
    if (byteCapacity < needed) {
        return NO;
    }
    if (_lastSubmittedCommandBuffer != nil) {
        [_lastSubmittedCommandBuffer waitUntilCompleted];
    }
    IOSurfaceRef surf = _ioSurfaces[_latestRenderedSlot];
    if (surf == NULL) {
        return NO;
    }
    if (IOSurfaceLock(surf, kIOSurfaceLockReadOnly, NULL) != kIOReturnSuccess) {
        return NO;
    }
    const uint8_t *base = (const uint8_t *)IOSurfaceGetBaseAddress(surf);
    size_t stride = IOSurfaceGetBytesPerRow(surf);
    size_t rowBytes = (size_t)_outputWidth * 4u;
    if (base != NULL && stride >= rowBytes) {
        for (uint32_t y = 0; y < _outputHeight; ++y) {
            memcpy(dstBuffer + (size_t)y * rowBytes, base + (size_t)y * stride, rowBytes);
        }
        IOSurfaceUnlock(surf, kIOSurfaceLockReadOnly, NULL);
        return YES;
    }
    IOSurfaceUnlock(surf, kIOSurfaceLockReadOnly, NULL);
    return NO;
}

- (void)teardown {
    if (_lastSubmittedCommandBuffer != nil) {
        [_lastSubmittedCommandBuffer waitUntilCompleted];
        _lastSubmittedCommandBuffer = nil;
    }
    [self releaseOutputSurfaces];
    _metalfxScaler = nil;
    _vertexBuffer = nil;
    _indexBuffer = nil;
    _instanceBuffer = nil;
    _meshRangeBuffer = nil;
    _indirectArgsBuffer = nil;
    _visibleInstancesBuffer = nil;
}

- (void)dealloc {
    [self teardown];
}

@end

// ============================================================================
// Hardware AVFoundation / VideoToolbox Zero-Copy `32BGRA` IOSurface Twin Player
// ============================================================================

@interface FabushiVideoTwinPlayer : NSObject {
    IOSurfaceRef _latestSurface;
}

@property (nonatomic, strong) AVPlayer *player;
@property (nonatomic, strong) AVPlayerItem *playerItem;
@property (nonatomic, strong) AVPlayerItemVideoOutput *videoOutput;
@property (nonatomic, strong) id endObserver;
@property (nonatomic, assign) uint32_t frameWidth;
@property (nonatomic, assign) uint32_t frameHeight;
@property (nonatomic, assign) double lastTimestampSecs;
@property (nonatomic, assign) BOOL playing;

- (BOOL)openURLString:(NSString *)urlString;
- (void)play;
- (void)pause;
- (void)seekToSeconds:(double)seconds;
- (nullable IOSurfaceRef)pollRetainedFrameWithTimestamp:(double *)outTimeSecs
                                                  width:(uint32_t *)outWidth
                                                 height:(uint32_t *)outHeight;
- (void)teardown;

@end

@implementation FabushiVideoTwinPlayer

- (instancetype)init {
    self = [super init];
    if (self) {
        _latestSurface = NULL;
    }
    return self;
}

- (void)detachCurrentItem {
    if (_endObserver != nil) {
        [[NSNotificationCenter defaultCenter] removeObserver:_endObserver];
        _endObserver = nil;
    }
    if (_player != nil) {
        [_player pause];
    }
    if (_playerItem != nil && _videoOutput != nil) {
        [_playerItem removeOutput:_videoOutput];
    }
    _videoOutput = nil;
    _playerItem = nil;
    _player = nil;
    _playing = NO;
    if (_latestSurface != NULL) {
        CFRelease(_latestSurface);
        _latestSurface = NULL;
    }
    _frameWidth = 0;
    _frameHeight = 0;
    _lastTimestampSecs = 0.0;
}

- (BOOL)openURLString:(NSString *)urlString {
    [self detachCurrentItem];
    if (urlString == nil || urlString.length == 0) {
        return NO;
    }
    NSURL *url = nil;
    if ([urlString hasPrefix:@"http://"] || [urlString hasPrefix:@"https://"] || [urlString hasPrefix:@"file://"]) {
        url = [NSURL URLWithString:urlString];
    } else {
        url = [NSURL fileURLWithPath:urlString];
    }
    if (!url) {
        return NO;
    }

    NSDictionary *pixAttrs = @{
        (id)kCVPixelBufferPixelFormatTypeKey: @((uint32_t)kCVPixelFormatType_32BGRA),
        (id)kCVPixelBufferMetalCompatibilityKey: @YES,
        (id)kCVPixelBufferIOSurfacePropertiesKey: @{},
    };
    AVPlayerItemVideoOutput *output =
        [[AVPlayerItemVideoOutput alloc] initWithPixelBufferAttributes:pixAttrs];
    if (!output) {
        return NO;
    }
    output.suppressesPlayerRendering = YES;

    AVPlayerItem *item = [AVPlayerItem playerItemWithURL:url];
    if (!item) {
        return NO;
    }
    [item addOutput:output];

    AVPlayer *player = [AVPlayer playerWithPlayerItem:item];
    if (!player) {
        return NO;
    }
    player.muted = YES;
    player.actionAtItemEnd = AVPlayerActionAtItemEndNone;

    __weak AVPlayer *weakPlayer = player;
    _endObserver = [[NSNotificationCenter defaultCenter]
        addObserverForName:AVPlayerItemDidPlayToEndTimeNotification
                    object:item
                     queue:nil
                usingBlock:^(NSNotification *note) {
                    (void)note;
                    AVPlayer *strongPlayer = weakPlayer;
                    if (strongPlayer != nil) {
                        [strongPlayer seekToTime:kCMTimeZero
                                 toleranceBefore:kCMTimeZero
                                  toleranceAfter:kCMTimeZero];
                        [strongPlayer play];
                    }
                }];

    _videoOutput = output;
    _playerItem = item;
    _player = player;
    return YES;
}

- (void)play {
    if (_player != nil) {
        [_player play];
        _playing = YES;
    }
}

- (void)pause {
    if (_player != nil) {
        [_player pause];
        _playing = NO;
    }
}

- (void)seekToSeconds:(double)seconds {
    if (_player != nil && isfinite(seconds) && seconds >= 0.0) {
        CMTime target = CMTimeMakeWithSeconds(seconds, 600);
        [_player seekToTime:target toleranceBefore:kCMTimeZero toleranceAfter:kCMTimeZero];
        _lastTimestampSecs = seconds;
    }
}

- (nullable IOSurfaceRef)pollRetainedFrameWithTimestamp:(double *)outTimeSecs
                                                  width:(uint32_t *)outWidth
                                                 height:(uint32_t *)outHeight {
    if (_playerItem != nil && _videoOutput != nil) {
        CMTime itemTime = [_videoOutput itemTimeForHostTime:CACurrentMediaTime()];
        if (!CMTIME_IS_NUMERIC(itemTime)) {
            itemTime = [_playerItem currentTime];
        }
        if (CMTIME_IS_NUMERIC(itemTime)) {
            double secs = CMTimeGetSeconds(itemTime);
            if (isfinite(secs) && secs >= 0.0) {
                _lastTimestampSecs = secs;
            }
            if ([_videoOutput hasNewPixelBufferForItemTime:itemTime]) {
                CMTime displayTime = kCMTimeInvalid;
                CVPixelBufferRef pixBuf =
                    [_videoOutput copyPixelBufferForItemTime:itemTime itemTimeForDisplay:&displayTime];
                if (pixBuf != NULL) {
                    if (CMTIME_IS_NUMERIC(displayTime)) {
                        double dispSecs = CMTimeGetSeconds(displayTime);
                        if (isfinite(dispSecs) && dispSecs >= 0.0) {
                            _lastTimestampSecs = dispSecs;
                        }
                    }
                    IOSurfaceRef surf = CVPixelBufferGetIOSurface(pixBuf);
                    if (surf != NULL) {
                        CFRetain(surf);
                        if (_latestSurface != NULL) {
                            CFRelease(_latestSurface);
                        }
                        _latestSurface = surf;
                        _frameWidth = (uint32_t)CVPixelBufferGetWidth(pixBuf);
                        _frameHeight = (uint32_t)CVPixelBufferGetHeight(pixBuf);
                    }
                    CVPixelBufferRelease(pixBuf);
                }
            }
        }
    }

    if (outTimeSecs != NULL) {
        *outTimeSecs = _lastTimestampSecs;
    }
    if (outWidth != NULL) {
        *outWidth = _frameWidth;
    }
    if (outHeight != NULL) {
        *outHeight = _frameHeight;
    }
    if (_latestSurface != NULL) {
        CFRetain(_latestSurface);
    }
    return _latestSurface;
}

- (void)teardown {
    [self detachCurrentItem];
}

- (void)dealloc {
    [self teardown];
}

@end

// ============================================================================
// Exported C-ABI Entry Points for Rust (`crates/gpui_telegram_desktop`)
// ============================================================================

void *fabushi_native_3d_create(const uint8_t *cache_path_utf8, size_t cache_path_len) {
    @autoreleasepool {
        NSString *cachePath = nil;
        if (cache_path_utf8 != NULL && cache_path_len > 0) {
            cachePath = [[NSString alloc] initWithBytes:cache_path_utf8
                                                 length:cache_path_len
                                               encoding:NSUTF8StringEncoding];
        }
        FabushiNative3DEngine *engine = [[FabushiNative3DEngine alloc] initWithCachePath:cachePath];
        if (!engine) {
            return NULL;
        }
        return (__bridge_retained void *)engine;
    }
}

void fabushi_native_3d_destroy(void *engine_ptr) {
    @autoreleasepool {
        if (engine_ptr == NULL) {
            return;
        }
        FabushiNative3DEngine *engine = (__bridge_transfer FabushiNative3DEngine *)engine_ptr;
        [engine teardown];
        engine = nil;
    }
}

void fabushi_native_3d_set_prefer_metalfx(void *engine_ptr, bool enable) {
    @autoreleasepool {
        if (engine_ptr == NULL) {
            return;
        }
        FabushiNative3DEngine *engine = (__bridge FabushiNative3DEngine *)engine_ptr;
        engine.preferMetalFX = enable ? YES : NO;
    }
}

bool fabushi_native_3d_load_scene(void *engine_ptr, const FabushiNativeSceneUploadDesc *desc) {
    @autoreleasepool {
        if (engine_ptr == NULL || desc == NULL) {
            return false;
        }
        FabushiNative3DEngine *engine = (__bridge FabushiNative3DEngine *)engine_ptr;
        return [engine loadScene:desc] ? true : false;
    }
}

void *fabushi_native_3d_render_frame(
    void *engine_ptr,
    const FabushiNativeFrameUniforms *uniforms,
    uint32_t output_width,
    uint32_t output_height
) {
    @autoreleasepool {
        if (engine_ptr == NULL || uniforms == NULL) {
            return NULL;
        }
        FabushiNative3DEngine *engine = (__bridge FabushiNative3DEngine *)engine_ptr;
        IOSurfaceRef surf = [engine renderFrameWithUniforms:uniforms
                                                outputWidth:output_width
                                               outputHeight:output_height];
        return (void *)surf;
    }
}

void fabushi_native_3d_get_telemetry(void *engine_ptr, FabushiNative3DTelemetry *out_telemetry) {
    @autoreleasepool {
        if (engine_ptr == NULL || out_telemetry == NULL) {
            return;
        }
        FabushiNative3DEngine *engine = (__bridge FabushiNative3DEngine *)engine_ptr;
        [engine fillTelemetry:out_telemetry];
    }
}

bool fabushi_native_3d_readback_bgra(void *engine_ptr, uint8_t *dst_buf, size_t byte_capacity) {
    @autoreleasepool {
        if (engine_ptr == NULL || dst_buf == NULL) {
            return false;
        }
        FabushiNative3DEngine *engine = (__bridge FabushiNative3DEngine *)engine_ptr;
        return [engine readbackLatestBgra:dst_buf byteCapacity:byte_capacity] ? true : false;
    }
}

bool fabushi_native_3d_device_supports_metalfx(void) {
    @autoreleasepool {
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        return fabushi_metalfx_supports_device(dev) ? true : false;
    }
}

void fabushi_iosurface_release(void *iosurface_ptr) {
    if (iosurface_ptr != NULL) {
        CFRelease((IOSurfaceRef)iosurface_ptr);
    }
}

uint32_t fabushi_iosurface_get_width(const void *iosurface_ptr) {
    if (iosurface_ptr == NULL) {
        return 0;
    }
    return (uint32_t)IOSurfaceGetWidth((IOSurfaceRef)iosurface_ptr);
}

uint32_t fabushi_iosurface_get_height(const void *iosurface_ptr) {
    if (iosurface_ptr == NULL) {
        return 0;
    }
    return (uint32_t)IOSurfaceGetHeight((IOSurfaceRef)iosurface_ptr);
}

void *fabushi_video_twin_create(void) {
    @autoreleasepool {
        FabushiVideoTwinPlayer *player = [[FabushiVideoTwinPlayer alloc] init];
        if (!player) {
            return NULL;
        }
        return (__bridge_retained void *)player;
    }
}

void fabushi_video_twin_destroy(void *player_ptr) {
    @autoreleasepool {
        if (player_ptr == NULL) {
            return;
        }
        FabushiVideoTwinPlayer *player = (__bridge_transfer FabushiVideoTwinPlayer *)player_ptr;
        [player teardown];
        player = nil;
    }
}

bool fabushi_video_twin_open(void *player_ptr, const uint8_t *url_utf8, size_t url_len) {
    @autoreleasepool {
        if (player_ptr == NULL || url_utf8 == NULL || url_len == 0) {
            return false;
        }
        NSString *urlStr = [[NSString alloc] initWithBytes:url_utf8
                                                    length:url_len
                                                  encoding:NSUTF8StringEncoding];
        if (!urlStr) {
            return false;
        }
        FabushiVideoTwinPlayer *player = (__bridge FabushiVideoTwinPlayer *)player_ptr;
        return [player openURLString:urlStr] ? true : false;
    }
}

void fabushi_video_twin_play(void *player_ptr) {
    @autoreleasepool {
        if (player_ptr == NULL) {
            return;
        }
        FabushiVideoTwinPlayer *player = (__bridge FabushiVideoTwinPlayer *)player_ptr;
        [player play];
    }
}

void fabushi_video_twin_pause(void *player_ptr) {
    @autoreleasepool {
        if (player_ptr == NULL) {
            return;
        }
        FabushiVideoTwinPlayer *player = (__bridge FabushiVideoTwinPlayer *)player_ptr;
        [player pause];
    }
}

void fabushi_video_twin_seek(void *player_ptr, double seconds) {
    @autoreleasepool {
        if (player_ptr == NULL) {
            return;
        }
        FabushiVideoTwinPlayer *player = (__bridge FabushiVideoTwinPlayer *)player_ptr;
        [player seekToSeconds:seconds];
    }
}

void *fabushi_video_twin_copy_frame(
    void *player_ptr,
    double *out_time_secs,
    uint32_t *out_width,
    uint32_t *out_height
) {
    @autoreleasepool {
        if (player_ptr == NULL) {
            return NULL;
        }
        FabushiVideoTwinPlayer *player = (__bridge FabushiVideoTwinPlayer *)player_ptr;
        IOSurfaceRef surf = [player pollRetainedFrameWithTimestamp:out_time_secs
                                                             width:out_width
                                                            height:out_height];
        return (void *)surf;
    }
}
