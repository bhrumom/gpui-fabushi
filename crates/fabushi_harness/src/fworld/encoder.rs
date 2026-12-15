//! Canonical `FBWLD002` binary encoder (uncompressed aligned buffer + zstd frame) for
//! roundtrip verification and programmatic world construction.

use sha2::{Digest, Sha256};

use super::format::{
    AlignedWorldBytes, FBWORLD_DIR_BYTES, FBWORLD_DIR_ENTRY_COUNT, FBWORLD_HEADER_BYTES,
    FBWORLD_MAX_DECOMPRESSED_BYTES, FBWORLD_VERSION, FWorldCameraKey, FWorldError, FWorldHeader,
    FWorldInstance64, FWorldLight, FWorldMeshDesc, FWorldMetaJson, FWorldNodeKeyframe,
    FWorldNodeTrackHeader, FWorldSectionEntry, FWorldVertex24, SECTION_CAMERA_KEYS,
    SECTION_INDICES, SECTION_INSTANCES, SECTION_LIGHTS, SECTION_MESHES, SECTION_META_JSON,
    SECTION_NODE_TRACKS, SECTION_VERTICES, align_up_64, write_u32_le,
};

/// Structured input for assembling canonical `FBWLD002` payloads.
#[derive(Debug, Clone)]
pub struct FWorldBuildInput {
    pub flags: u32,
    pub num_nodes: u32,
    pub tour_duration_secs: f32,
    pub sun_dir: [f32; 3],
    pub sky_zenith_rgb: [f32; 3],
    pub sky_horizon_rgb: [f32; 3],
    pub fog_density: f32,
    pub meshes: Vec<FWorldMeshDesc>,
    pub vertices: Vec<FWorldVertex24>,
    pub indices: Vec<u32>,
    pub instances: Vec<FWorldInstance64>,
    pub camera_keys: Vec<FWorldCameraKey>,
    pub node_track_headers: Vec<FWorldNodeTrackHeader>,
    pub node_keyframes: Vec<FWorldNodeKeyframe>,
    pub lights: Vec<FWorldLight>,
    pub meta: FWorldMetaJson,
}

impl Default for FWorldBuildInput {
    fn default() -> Self {
        Self {
            flags: 0,
            num_nodes: 1,
            tour_duration_secs: 60.0,
            sun_dir: [0.4, 0.85, 0.34],
            sky_zenith_rgb: [0.12, 0.34, 0.72],
            sky_horizon_rgb: [0.76, 0.86, 0.96],
            fog_density: 0.0005,
            meshes: Vec::new(),
            vertices: Vec::new(),
            indices: Vec::new(),
            instances: Vec::new(),
            camera_keys: Vec::new(),
            node_track_headers: Vec::new(),
            node_keyframes: Vec::new(),
            lights: Vec::new(),
            meta: FWorldMetaJson::default(),
        }
    }
}

/// Encodes `input` into a canonical 64-byte-aligned uncompressed `FBWLD002` buffer with SHA-256.
pub fn encode_fworld_raw(input: &FWorldBuildInput) -> Result<AlignedWorldBytes, FWorldError> {
    if input.num_nodes == 0 {
        return Err(FWorldError::InvalidHeader("num_nodes must be >= 1"));
    }
    let meta_bytes = serde_json::to_vec(&input.meta)
        .map_err(|e| FWorldError::InvalidMetaJson(e.to_string()))?;

    let section_lens: [usize; FBWORLD_DIR_ENTRY_COUNT] = [
        input.meshes.len() * FWorldMeshDesc::BYTE_SIZE,
        input.vertices.len() * FWorldVertex24::BYTE_SIZE,
        input.indices.len() * 4,
        input.instances.len() * FWorldInstance64::BYTE_SIZE,
        input.camera_keys.len() * FWorldCameraKey::BYTE_SIZE,
        input.node_track_headers.len() * FWorldNodeTrackHeader::BYTE_SIZE
            + input.node_keyframes.len() * FWorldNodeKeyframe::BYTE_SIZE,
        input.lights.len() * FWorldLight::BYTE_SIZE,
        meta_bytes.len(),
    ];

    let mut sections = [FWorldSectionEntry::default(); FBWORLD_DIR_ENTRY_COUNT];
    let mut cursor = FBWORLD_HEADER_BYTES + FBWORLD_DIR_BYTES;
    for (idx, &byte_len) in section_lens.iter().enumerate() {
        cursor = align_up_64(cursor);
        sections[idx] = FWorldSectionEntry {
            offset: cursor as u64,
            byte_len: byte_len as u64,
        };
        cursor = cursor.saturating_add(byte_len);
    }
    let total_len = align_up_64(cursor);
    if total_len > FBWORLD_MAX_DECOMPRESSED_BYTES {
        return Err(FWorldError::DecompressedTooLarge {
            limit: FBWORLD_MAX_DECOMPRESSED_BYTES,
        });
    }

    let mut aligned = AlignedWorldBytes::new_zeroed(total_len);
    let out = aligned.as_mut_slice();

    // Write section directory (128..256).
    for (idx, entry) in sections.iter().enumerate() {
        let off = FBWORLD_HEADER_BYTES + idx * FWorldSectionEntry::BYTE_SIZE;
        entry.write_le_bytes(&mut out[off..off + FWorldSectionEntry::BYTE_SIZE]);
    }

    write_section_items(
        out,
        sections[SECTION_MESHES],
        &input.meshes,
        FWorldMeshDesc::BYTE_SIZE,
        FWorldMeshDesc::write_le_bytes,
    );
    write_section_items(
        out,
        sections[SECTION_VERTICES],
        &input.vertices,
        FWorldVertex24::BYTE_SIZE,
        FWorldVertex24::write_le_bytes,
    );
    {
        let base = sections[SECTION_INDICES].offset as usize;
        for (i, &val) in input.indices.iter().enumerate() {
            write_u32_le(out, base + i * 4, val);
        }
    }
    write_section_items(
        out,
        sections[SECTION_INSTANCES],
        &input.instances,
        FWorldInstance64::BYTE_SIZE,
        FWorldInstance64::write_le_bytes,
    );
    write_section_items(
        out,
        sections[SECTION_CAMERA_KEYS],
        &input.camera_keys,
        FWorldCameraKey::BYTE_SIZE,
        FWorldCameraKey::write_le_bytes,
    );
    {
        let base = sections[SECTION_NODE_TRACKS].offset as usize;
        for (i, hdr) in input.node_track_headers.iter().enumerate() {
            let off = base + i * FWorldNodeTrackHeader::BYTE_SIZE;
            hdr.write_le_bytes(&mut out[off..off + FWorldNodeTrackHeader::BYTE_SIZE]);
        }
        let kf_base = base + input.node_track_headers.len() * FWorldNodeTrackHeader::BYTE_SIZE;
        for (i, kf) in input.node_keyframes.iter().enumerate() {
            let off = kf_base + i * FWorldNodeKeyframe::BYTE_SIZE;
            kf.write_le_bytes(&mut out[off..off + FWorldNodeKeyframe::BYTE_SIZE]);
        }
    }
    write_section_items(
        out,
        sections[SECTION_LIGHTS],
        &input.lights,
        FWorldLight::BYTE_SIZE,
        FWorldLight::write_le_bytes,
    );
    {
        let base = sections[SECTION_META_JSON].offset as usize;
        out[base..base + meta_bytes.len()].copy_from_slice(&meta_bytes);
    }

    // Compute SHA-256 over 128..EOF and write header (0..128).
    let payload_sha256: [u8; 32] = Sha256::digest(&out[FBWORLD_HEADER_BYTES..]).into();
    let header = FWorldHeader {
        version: FBWORLD_VERSION,
        flags: input.flags,
        payload_sha256,
        num_nodes: input.num_nodes,
        num_meshes: input.meshes.len() as u32,
        num_vertices: input.vertices.len() as u32,
        num_indices: input.indices.len() as u32,
        num_instances: input.instances.len() as u32,
        num_camera_keys: input.camera_keys.len() as u32,
        num_node_anim_tracks: input.node_track_headers.len() as u32,
        num_lights: input.lights.len() as u32,
        tour_duration_secs: input.tour_duration_secs,
        sun_dir: input.sun_dir,
        sky_zenith_rgb: input.sky_zenith_rgb,
        sky_horizon_rgb: input.sky_horizon_rgb,
        fog_density: input.fog_density,
        meta_json_len: meta_bytes.len() as u32,
    };
    header.write_le_bytes(&mut out[..FBWORLD_HEADER_BYTES]);

    Ok(aligned)
}

/// Encodes `input` into a canonical zstd-compressed `.fworld` archive (`zstd_level` e.g. `3` or `9`).
pub fn encode_fworld_zstd(
    input: &FWorldBuildInput,
    zstd_level: i32,
) -> Result<Vec<u8>, FWorldError> {
    let raw = encode_fworld_raw(input)?;
    zstd::stream::encode_all(raw.as_slice(), zstd_level)
        .map_err(|e| FWorldError::Zstd(e.to_string()))
}

fn write_section_items<T>(
    out: &mut [u8],
    entry: FWorldSectionEntry,
    items: &[T],
    stride: usize,
    writer: fn(&T, &mut [u8]),
) {
    let base = entry.offset as usize;
    for (i, item) in items.iter().enumerate() {
        let off = base + i * stride;
        writer(item, &mut out[off..off + stride]);
    }
}
