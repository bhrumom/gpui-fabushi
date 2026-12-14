//! Deterministic procedural 3DGS / Meshlet / Radiance Grid synthesis helpers for [`super::distiller`].

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use super::distiller::{RawTriangleMesh, ScenePerfProfile};
use super::format::{
    CameraKeyframe, FbWorldArchive, GaussianSplatChunk, MeshletChunk, RadianceCell,
    SceneSnapshotMeta, WorldFormatError, WorldHeader,
};
use super::metal_shaders::{ShaderBackendKind, build_default_shader_archive_section};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SceneArchetype {
    PlanetaryDisc,
    CitySkyline,
    CosmicNebula,
    SculpturalTerrain,
}

pub(crate) fn synthesize_world_archive(
    profile: &ScenePerfProfile,
    archetype: SceneArchetype,
    bg_rgba: [u8; 4],
) -> Result<FbWorldArchive, WorldFormatError> {
    let mut rng = SplitMix64::from_hex_seed(&profile.source_sha256);
    let palette: Vec<[f32; 3]> = if profile.palette_rgb.is_empty() {
        vec![
            [0.95, 0.56, 0.24],
            [0.24, 0.72, 0.92],
            [0.34, 0.84, 0.56],
            [0.86, 0.36, 0.62],
            [0.96, 0.84, 0.42],
        ]
    } else {
        profile
            .palette_rgb
            .iter()
            .map(|c| {
                [
                    f32::from(c[0]) / 255.0,
                    f32::from(c[1]) / 255.0,
                    f32::from(c[2]) / 255.0,
                ]
            })
            .collect()
    };

    let mut splats = Vec::with_capacity(1400);
    let mut bounds_min = [f32::INFINITY; 3];
    let mut bounds_max = [f32::NEG_INFINITY; 3];

    match archetype {
        SceneArchetype::PlanetaryDisc => {
            for i in 0..180 {
                let phi = (i as f32 + 0.5) * 2.399_963_2;
                let r = 0.25 + 1.35 * ((i as f32) / 180.0).sqrt();
                let y = -0.75 + rng.next_signed() * 0.45;
                let pos = [r * phi.cos(), y, r * phi.sin()];
                expand_bounds(&mut bounds_min, &mut bounds_max, pos);
                splats.push(GaussianSplatChunk::from_floats(
                    pos,
                    [0.36, 0.28, 0.36],
                    [0.0, 0.0, 0.0, 1.0],
                    0.92,
                    [1.0, 0.48 + 0.35 * rng.next_f32(), 0.14],
                    [0.25, 0.15, 0.05, 0.3, 0.2, 0.05],
                ));
            }
            for slice in 0..8 {
                let base_angle = (slice as f32) * std::f32::consts::TAU / 8.0;
                let col = palette[slice % palette.len()];
                for k in 0..120 {
                    let frac = (k as f32 + 0.5) / 120.0;
                    let radius = 1.65 + frac * 4.4;
                    let angle = base_angle + (rng.next_f32() - 0.5) * 0.62;
                    let elev = 0.15
                        + (1.0 - (frac - 0.5).abs() * 1.6).max(0.0)
                            * (0.75 + 0.55 * (angle * 3.0 + slice as f32).sin().abs());
                    let pos = [radius * angle.cos(), elev, radius * angle.sin()];
                    expand_bounds(&mut bounds_min, &mut bounds_max, pos);
                    let tint = 0.78 + 0.32 * rng.next_f32();
                    let rgb = [
                        (col[0] * tint).clamp(0.05, 1.0),
                        (col[1] * tint).clamp(0.05, 1.0),
                        (col[2] * tint).clamp(0.05, 1.0),
                    ];
                    splats.push(GaussianSplatChunk::from_floats(
                        pos,
                        [0.34, 0.24 + elev * 0.2, 0.34],
                        yaw_quat(angle),
                        0.88,
                        rgb,
                        [0.22, 0.20, 0.16, 0.32, 0.28, 0.22],
                    ));
                }
            }
            for i in 0..160 {
                let angle = (i as f32) * std::f32::consts::TAU / 160.0 + rng.next_signed() * 0.08;
                let radius = 5.4 + rng.next_signed() * 1.1;
                let y = 1.9 + rng.next_signed() * 0.55;
                let pos = [radius * angle.cos(), y, radius * angle.sin()];
                expand_bounds(&mut bounds_min, &mut bounds_max, pos);
                splats.push(GaussianSplatChunk::from_floats(
                    pos,
                    [0.65, 0.22, 0.45],
                    yaw_quat(angle),
                    0.38,
                    [0.90, 0.93, 0.98],
                    [0.18, 0.18, 0.20, 0.24, 0.24, 0.26],
                ));
            }
        }
        SceneArchetype::CitySkyline => {
            for gx in -5i32..=5 {
                for gz in -5i32..=5 {
                    let bx = gx as f32 * 0.95;
                    let bz = gz as f32 * 0.95;
                    let dist = (bx * bx + bz * bz).sqrt();
                    let floors = (2 + ((6.5 - dist).max(0.0) * 1.6) as usize
                        + (rng.next_u64() % 4) as usize)
                        .min(11);
                    let col = palette
                        [((gx.unsigned_abs() + gz.unsigned_abs()) as usize) % palette.len()];
                    for f in 0..floors {
                        let pos = [bx, -0.8 + f as f32 * 0.42, bz];
                        expand_bounds(&mut bounds_min, &mut bounds_max, pos);
                        let lum = 0.55 + 0.45 * (f as f32 / floors.max(1) as f32);
                        splats.push(GaussianSplatChunk::from_floats(
                            pos,
                            [0.36, 0.26, 0.36],
                            [0.0, 0.0, 0.0, 1.0],
                            0.90,
                            [col[0] * lum, col[1] * lum, col[2] * lum],
                            [0.18, 0.22, 0.26, 0.28, 0.24, 0.20],
                        ));
                    }
                }
            }
        }
        SceneArchetype::CosmicNebula => {
            for i in 0..1200 {
                let arm = (i % 3) as f32 * (std::f32::consts::TAU / 3.0);
                let t = (i as f32) / 1200.0;
                let radius = 0.3 + t * 5.8;
                let theta = arm + t * 7.2 + rng.next_signed() * 0.45;
                let y = rng.next_signed() * (1.2 * (1.0 - t * 0.6));
                let pos = [radius * theta.cos(), y, radius * theta.sin()];
                expand_bounds(&mut bounds_min, &mut bounds_max, pos);
                let col = palette[(i / 120) % palette.len()];
                let scale = 0.16 + 0.34 * (1.0 - t * 0.55);
                splats.push(GaussianSplatChunk::from_floats(
                    pos,
                    [scale * 1.3, scale * 0.85, scale],
                    yaw_quat(theta),
                    0.78,
                    col,
                    [0.30, 0.24, 0.28, 0.22, 0.28, 0.32],
                ));
            }
        }
        SceneArchetype::SculpturalTerrain => {
            for ix in -14i32..=14 {
                for iz in -14i32..=14 {
                    if (ix * ix + iz * iz) > 210 {
                        continue;
                    }
                    let x = ix as f32 * 0.38;
                    let z = iz as f32 * 0.38;
                    let r = (x * x + z * z).sqrt();
                    let y = (r * 0.85).cos() * 1.15 * (-r * 0.14).exp()
                        + (x * 0.7).sin() * (z * 0.7).cos() * 0.55;
                    let pos = [x, y, z];
                    expand_bounds(&mut bounds_min, &mut bounds_max, pos);
                    let p_idx = (((y + 2.0) * 1.8).abs() as usize) % palette.len();
                    let col = palette[p_idx];
                    splats.push(GaussianSplatChunk::from_floats(
                        pos,
                        [0.29, 0.24, 0.29],
                        yaw_quat(x.atan2(z)),
                        0.88,
                        col,
                        [0.24, 0.22, 0.20, 0.30, 0.28, 0.24],
                    ));
                }
            }
        }
    }

    let center = [
        0.5 * (bounds_min[0] + bounds_max[0]),
        0.5 * (bounds_min[1] + bounds_max[1]),
        0.5 * (bounds_min[2] + bounds_max[2]),
    ];
    let mut meshlets = Vec::with_capacity(48);
    for idx in 0..48u32 {
        let angle = (idx as f32) * std::f32::consts::TAU / 48.0;
        let ring = if idx % 2 == 0 { 2.4 } else { 4.2 };
        let m_center = [
            center[0] + ring * angle.cos(),
            center[1] + ((idx % 5) as f32 - 2.0) * 0.45,
            center[2] + ring * angle.sin(),
        ];
        let outward = normalize3([
            m_center[0] - center[0],
            m_center[1] - center[1] + 0.25,
            m_center[2] - center[2],
        ]);
        meshlets.push(MeshletChunk::from_unit_cone(
            m_center,
            0.95,
            m_center,
            outward,
            0.35,
            idx * 192,
            64,
            64,
            idx % 8,
            (idx % 3) as u16,
        ));
    }

    let radiance_cells = build_radiance_grid_from_splats(&splats, bounds_min, bounds_max);
    let camera_tour = build_default_orbit_tour(bounds_min, bounds_max, profile.tour_duration_secs);

    let header = WorldHeader {
        world_id: profile.app_id.clone(),
        title: profile.title.clone(),
        bounds_min,
        bounds_max,
        camera_tour: camera_tour.clone(),
        vertex_count: (meshlets.len() as u32) * 64,
        meshlet_count: meshlets.len() as u32,
        splat_count: splats.len() as u32,
        radiance_cell_count: radiance_cells.len() as u32,
        target_fps: 120,
        feature_flags: 0,
        background_rgba: bg_rgba,
        ambient_rgb: [
            0.14 + f32::from(bg_rgba[0]) / 1024.0,
            0.16 + f32::from(bg_rgba[1]) / 1024.0,
            0.22 + f32::from(bg_rgba[2]) / 1024.0,
        ],
        sun_direction: normalize3([0.52, 0.74, 0.42]),
        sun_color: [1.0, 0.93, 0.82],
        source_fapp_sha256: profile.source_sha256.clone(),
    };

    let shader_sec = build_default_shader_archive_section(ShaderBackendKind::Metal, "universal");
    let first_cam = camera_tour[0];
    let snap_tag = &profile.source_sha256[..12.min(profile.source_sha256.len())];
    let snapshot = SceneSnapshotMeta {
        snapshot_id: format!("snap-{snap_tag}"),
        created_at_ms: now_epoch_ms(),
        camera_position: first_cam.position,
        camera_target: first_cam.target,
        camera_fov_deg: first_cam.fov_deg,
        tour_time_secs: 0.0,
        state_digest_sha256: profile.source_sha256.clone(),
        cow_parent_digest: None,
    };

    FbWorldArchive::build(
        header,
        &meshlets,
        &splats,
        &radiance_cells,
        Some(&shader_sec),
        Some(&snapshot),
    )
}

pub(crate) fn build_meshlets_from_mesh(mesh: &RawTriangleMesh) -> Vec<MeshletChunk> {
    let tri_total = mesh.indices.len() / 3;
    let mut out = Vec::with_capacity(tri_total.div_ceil(64));
    for (cluster_idx, tri_chunk) in mesh.indices.chunks(64 * 3).enumerate() {
        let tris = tri_chunk.len() / 3;
        if tris == 0 {
            continue;
        }
        let mut sum = [0.0f32; 3];
        let mut count = 0u32;
        let mut avg_n = [0.0f32; 3];
        let mut tri_normals = Vec::with_capacity(tris);
        for t in 0..tris {
            let i0 = tri_chunk[t * 3] as usize;
            let i1 = tri_chunk[t * 3 + 1] as usize;
            let i2 = tri_chunk[t * 3 + 2] as usize;
            let (Some(p0), Some(p1), Some(p2)) = (
                mesh.positions.get(i0),
                mesh.positions.get(i1),
                mesh.positions.get(i2),
            ) else {
                continue;
            };
            for p in [p0, p1, p2] {
                sum[0] += p[0];
                sum[1] += p[1];
                sum[2] += p[2];
                count += 1;
            }
            let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
            let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
            let n = normalize3([
                e1[1] * e2[2] - e1[2] * e2[1],
                e1[2] * e2[0] - e1[0] * e2[2],
                e1[0] * e2[1] - e1[1] * e2[0],
            ]);
            avg_n[0] += n[0];
            avg_n[1] += n[1];
            avg_n[2] += n[2];
            tri_normals.push(n);
        }
        if count == 0 {
            continue;
        }
        let inv = 1.0 / (count as f32);
        let center = [sum[0] * inv, sum[1] * inv, sum[2] * inv];
        let mut radius_sq = 0.0f32;
        for &idx in tri_chunk {
            if let Some(p) = mesh.positions.get(idx as usize) {
                let dx = p[0] - center[0];
                let dy = p[1] - center[1];
                let dz = p[2] - center[2];
                radius_sq = radius_sq.max(dx * dx + dy * dy + dz * dz);
            }
        }
        let cone_axis = normalize3(avg_n);
        let mut min_dot = 1.0f32;
        for n in &tri_normals {
            min_dot =
                min_dot.min(n[0] * cone_axis[0] + n[1] * cone_axis[1] + n[2] * cone_axis[2]);
        }
        let cutoff = if min_dot <= 0.1 {
            1.0
        } else {
            -((1.0 - min_dot * min_dot).max(0.0).sqrt())
        };
        out.push(MeshletChunk::from_unit_cone(
            center,
            radius_sq.sqrt().max(0.01),
            center,
            cone_axis,
            cutoff,
            (cluster_idx * 64 * 3) as u32,
            (tris * 3).min(u16::MAX as usize) as u16,
            tris as u16,
            0,
            0,
        ));
    }
    out
}

pub(crate) fn build_radiance_grid_from_splats(
    splats: &[GaussianSplatChunk],
    bounds_min: [f32; 3],
    bounds_max: [f32; 3],
) -> Vec<RadianceCell> {
    let mut accum: HashMap<[i32; 3], ([f32; 3], u32)> = HashMap::new();
    let span = (bounds_max[0] - bounds_min[0])
        .max(bounds_max[1] - bounds_min[1])
        .max(bounds_max[2] - bounds_min[2])
        .max(2.0);
    let cell_size = (span / 4.0).max(0.5);

    for s in splats {
        let coord = [
            (s.position[0] / cell_size).floor() as i32,
            (s.position[1] / cell_size).floor() as i32,
            (s.position[2] / cell_size).floor() as i32,
        ];
        let rgb = s.decode_sh0_rgb();
        let entry = accum.entry(coord).or_insert(([0.0; 3], 0));
        entry.0[0] += rgb[0];
        entry.0[1] += rgb[1];
        entry.0[2] += rgb[2];
        entry.1 += 1;
    }

    let mut coords: Vec<_> = accum.into_iter().collect();
    coords.sort_by_key(|(c, _)| *c);
    coords
        .into_iter()
        .take(256)
        .map(|(coord, (sum, cnt))| {
            let inv = 1.0 / (cnt.max(1) as f32);
            RadianceCell::from_probe(
                coord,
                [sum[0] * inv, sum[1] * inv, sum[2] * inv],
                cnt.min(u16::MAX as u32) as u16,
                [0.0, 1.0, 0.0],
                (cnt as f32 / 16.0).clamp(0.15, 1.0),
            )
        })
        .collect()
}

pub(crate) fn build_default_orbit_tour(
    bounds_min: [f32; 3],
    bounds_max: [f32; 3],
    duration_secs: f32,
) -> Vec<CameraKeyframe> {
    let center = [
        0.5 * (bounds_min[0] + bounds_max[0]),
        0.5 * (bounds_min[1] + bounds_max[1]),
        0.5 * (bounds_min[2] + bounds_max[2]),
    ];
    let radius = (((bounds_max[0] - bounds_min[0]).powi(2)
        + (bounds_max[1] - bounds_min[1]).powi(2)
        + (bounds_max[2] - bounds_min[2]).powi(2))
    .sqrt()
        * 0.92)
        .clamp(6.0, 28.0);
    let dur = duration_secs.clamp(8.0, 300.0);
    let mut keys = Vec::with_capacity(8);
    for i in 0..8 {
        let frac = (i as f32) / 8.0;
        let angle = frac * std::f32::consts::TAU;
        let elev = radius * (0.28 + 0.16 * (angle * 2.0).sin());
        let dist = radius * (1.0 - 0.12 * (angle * 3.0).cos());
        keys.push(CameraKeyframe {
            time_secs: frac * dur,
            position: [
                center[0] + dist * angle.cos(),
                center[1] + elev,
                center[2] + dist * angle.sin(),
            ],
            target: center,
            up: [0.0, 1.0, 0.0],
            fov_deg: 46.0 + 4.0 * (angle * 2.0).cos(),
        });
    }
    keys
}

pub(crate) fn expand_bounds(min: &mut [f32; 3], max: &mut [f32; 3], p: [f32; 3]) {
    for k in 0..3 {
        if p[k].is_finite() {
            min[k] = min[k].min(p[k]);
            max[k] = max[k].max(p[k]);
        }
    }
}

pub(crate) fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len > 1e-6 {
        [v[0] / len, v[1] / len, v[2] / len]
    } else {
        [0.0, 1.0, 0.0]
    }
}

pub(crate) fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn yaw_quat(yaw_rad: f32) -> [f32; 4] {
    let half = yaw_rad * 0.5;
    [0.0, half.sin(), 0.0, half.cos()]
}

struct SplitMix64(u64);

impl SplitMix64 {
    fn from_hex_seed(hex_str: &str) -> Self {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for (idx, b) in hex_str.bytes().take(16).enumerate() {
            seed ^= u64::from(b).wrapping_shl((idx as u32 * 4) % 60);
        }
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / ((1u32 << 24) as f32)
    }

    fn next_signed(&mut self) -> f32 {
        self.next_f32() * 2.0 - 1.0
    }
}

pub(crate) fn detect_preserve_drawing_buffer_true(html: &str) -> bool {
    let mut offset = 0usize;
    while let Some(pos) = html[offset..].find("preserveDrawingBuffer") {
        let abs = offset + pos + "preserveDrawingBuffer".len();
        let rest = html[abs..html.len().min(abs + 32)].trim_start();
        if let Some(after_sep) = rest.strip_prefix(':').or_else(|| rest.strip_prefix('=')) {
            let val = after_sep.trim_start();
            if !val.is_empty()
                && !val.starts_with("false")
                && !val.starts_with('0')
                && !val.starts_with("!1")
            {
                return true;
            }
        }
        offset = abs;
    }
    false
}

pub(crate) fn detect_antialias_true(html: &str) -> bool {
    let mut offset = 0usize;
    while let Some(pos) = html[offset..].find("antialias") {
        let abs = offset + pos + "antialias".len();
        if html[abs..html.len().min(abs + 20)].contains("true") {
            return true;
        }
        offset = abs;
    }
    false
}

pub(crate) fn detect_shadow_resolution(html: &str, needle: &str) -> bool {
    if !html.contains(needle) {
        return false;
    }
    let has_shadow_ctx = contains_ci(html, "shadow")
        || contains_ci(html, "csm")
        || html.contains("DepthTexture");
    if !has_shadow_ctx {
        return false;
    }
    let mut offset = 0usize;
    let mut hits = 0usize;
    while let Some(pos) = html[offset..].find(needle) {
        hits += 1;
        let abs = offset + pos;
        let slice = &html[abs.saturating_sub(80)..(abs + 80).min(html.len())];
        if contains_ci(slice, "shadow")
            || contains_ci(slice, "mapsize")
            || contains_ci(slice, "csm")
            || slice.contains("WebGLRenderTarget")
        {
            return true;
        }
        offset = abs + needle.len();
    }
    hits >= 2
}

pub(crate) fn extract_palette_rgb(html: &str) -> Vec<[u8; 3]> {
    let bytes = html.as_bytes();
    let mut out: Vec<[u8; 3]> = Vec::new();
    let mut i = 0usize;
    while i + 7 < bytes.len() && out.len() < 8 {
        let parsed = if bytes[i] == b'#' {
            parse_hex_rgb(&bytes[i + 1..i + 7]).map(|rgb| (rgb, 7usize))
        } else if bytes[i] == b'0'
            && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X')
            && i + 8 <= bytes.len()
        {
            parse_hex_rgb(&bytes[i + 2..i + 8]).map(|rgb| (rgb, 8usize))
        } else {
            None
        };
        if let Some((rgb, step)) = parsed {
            let max_c = rgb[0].max(rgb[1]).max(rgb[2]);
            let min_c = rgb[0].min(rgb[1]).min(rgb[2]);
            if max_c >= 48 && min_c <= 235 && max_c.saturating_sub(min_c) >= 24 {
                let distinct = out.iter().all(|prev| {
                    (i32::from(prev[0]) - i32::from(rgb[0])).abs()
                        + (i32::from(prev[1]) - i32::from(rgb[1])).abs()
                        + (i32::from(prev[2]) - i32::from(rgb[2])).abs()
                        > 65
                });
                if distinct {
                    out.push(rgb);
                }
            }
            i += step;
        } else {
            i += 1;
        }
    }
    out
}

pub(crate) fn extract_background_rgba(html: &str, palette: &[[u8; 3]]) -> [u8; 4] {
    if let Some(pos) = html.find("background:") {
        let tail = &html[pos..html.len().min(pos + 64)];
        if let Some(hash_pos) = tail.find('#') {
            let b = tail.as_bytes();
            if hash_pos + 7 <= b.len() {
                if let Some(rgb) = parse_hex_rgb(&b[hash_pos + 1..hash_pos + 7]) {
                    return [rgb[0], rgb[1], rgb[2], 255];
                }
            }
        }
    }
    if let Some(first) = palette.first() {
        return [first[0] / 6 + 6, first[1] / 6 + 8, first[2] / 5 + 14, 255];
    }
    [13, 21, 38, 255]
}

fn parse_hex_rgb(slice: &[u8]) -> Option<[u8; 3]> {
    if slice.len() < 6 {
        return None;
    }
    let hex_val = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let r = (hex_val(slice[0])? << 4) | hex_val(slice[1])?;
    let g = (hex_val(slice[2])? << 4) | hex_val(slice[3])?;
    let b = (hex_val(slice[4])? << 4) | hex_val(slice[5])?;
    Some([r, g, b])
}

pub(crate) fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return false;
    }
    h.windows(n.len())
        .any(|w| w.iter().zip(n.iter()).all(|(a, b)| a.to_ascii_lowercase() == *b))
}
