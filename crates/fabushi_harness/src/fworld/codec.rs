//! Bounded zstd decoder/encoder and zero-copy validated `OwnedFWorld` container for `FBWLD002`.

use std::io::Read;

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

pub use super::encoder::{FWorldBuildInput, encode_fworld_raw, encode_fworld_zstd};
use super::format::{
    AlignedWorldBytes, FBWORLD_ALIGNMENT, FBWORLD_DIR_BYTES, FBWORLD_DIR_ENTRY_COUNT,
    FBWORLD_HEADER_BYTES, FBWORLD_MAX_COMPRESSED_BYTES, FBWORLD_MAX_DECOMPRESSED_BYTES,
    FWorldCameraKey, FWorldError, FWorldHeader, FWorldInstance64, FWorldLight, FWorldMeshDesc,
    FWorldMetaJson, FWorldNodeKeyframe, FWorldNodeTrackHeader, FWorldSectionEntry, FWorldVertex24,
    SECTION_CAMERA_KEYS, SECTION_INDICES, SECTION_INSTANCES, SECTION_LIGHTS, SECTION_MESHES,
    SECTION_META_JSON, SECTION_NODE_TRACKS, SECTION_VERTICES, align_up_64, read_u32_le,
};
use super::light_grid::{DEFAULT_LIGHT_GRID_CELL_SIZE, SpatialLightGrid};

/// Validated, 64-byte-aligned in-memory `.fworld` v2 world ready for zero-copy Metal 3 GPU
/// buffer upload and fast CPU rasterization / rig animation.
#[derive(Debug, Clone)]
pub struct OwnedFWorld {
    raw: AlignedWorldBytes,
    header: FWorldHeader,
    sections: [FWorldSectionEntry; FBWORLD_DIR_ENTRY_COUNT],
    meshes: Vec<FWorldMeshDesc>,
    camera_keys: Vec<FWorldCameraKey>,
    node_track_headers: Vec<FWorldNodeTrackHeader>,
    node_keyframes: Vec<FWorldNodeKeyframe>,
    lights: Vec<FWorldLight>,
    light_grid: SpatialLightGrid,
    meta: FWorldMetaJson,
}

impl OwnedFWorld {
    /// Decompresses a zstd-framed `.fworld` archive with a strict 192 MiB ceiling,
    /// places the payload into a 64-byte-aligned buffer, verifies magic/version/alignment/bounds,
    /// and optionally verifies the SHA-256 digest over bytes `128..EOF`.
    pub fn from_zstd_bytes(compressed: &[u8], verify_sha256: bool) -> Result<Self, FWorldError> {
        if compressed.len() > FBWORLD_MAX_COMPRESSED_BYTES {
            return Err(FWorldError::CompressedTooLarge {
                limit: FBWORLD_MAX_COMPRESSED_BYTES,
            });
        }
        let decoder = zstd::stream::read::Decoder::new(compressed)
            .map_err(|e| FWorldError::Zstd(e.to_string()))?;
        let mut bounded = decoder.take((FBWORLD_MAX_DECOMPRESSED_BYTES as u64) + 1);
        let mut decompressed = Vec::new();
        bounded
            .read_to_end(&mut decompressed)
            .map_err(|e| FWorldError::Zstd(e.to_string()))?;
        if decompressed.len() > FBWORLD_MAX_DECOMPRESSED_BYTES {
            return Err(FWorldError::DecompressedTooLarge {
                limit: FBWORLD_MAX_DECOMPRESSED_BYTES,
            });
        }
        let raw = AlignedWorldBytes::from_slice(&decompressed);
        Self::from_raw_aligned(raw, verify_sha256)
    }

    /// Parses and validates an already-decompressed 64-byte-aligned `FBWLD002` payload.
    pub fn from_raw_aligned(
        raw: AlignedWorldBytes,
        verify_sha256: bool,
    ) -> Result<Self, FWorldError> {
        let buf = raw.as_slice();
        let min_len = FBWORLD_HEADER_BYTES + FBWORLD_DIR_BYTES;
        if buf.len() < min_len {
            return Err(FWorldError::TruncatedHeader {
                expected: min_len,
                actual: buf.len(),
            });
        }

        let header = FWorldHeader::from_le_bytes(buf)?;
        if header.num_nodes == 0 {
            return Err(FWorldError::InvalidHeader("num_nodes must be >= 1"));
        }

        if verify_sha256 {
            let computed: [u8; 32] = Sha256::digest(&buf[FBWORLD_HEADER_BYTES..]).into();
            if computed.ct_eq(&header.payload_sha256).unwrap_u8() != 1 {
                return Err(FWorldError::Sha256Mismatch {
                    expected: hex::encode(header.payload_sha256),
                    actual: hex::encode(computed),
                });
            }
        }

        let mut sections = [FWorldSectionEntry::default(); FBWORLD_DIR_ENTRY_COUNT];
        for (idx, entry) in sections.iter_mut().enumerate() {
            let off = FBWORLD_HEADER_BYTES + idx * FWorldSectionEntry::BYTE_SIZE;
            *entry = FWorldSectionEntry::from_le_bytes(&buf[off..off + FWorldSectionEntry::BYTE_SIZE]);
            validate_section_bounds(idx, *entry, buf.len())?;
        }

        validate_exact_section_len(
            SECTION_MESHES,
            sections[SECTION_MESHES],
            u64::from(header.num_meshes) * (FWorldMeshDesc::BYTE_SIZE as u64),
        )?;
        validate_exact_section_len(
            SECTION_VERTICES,
            sections[SECTION_VERTICES],
            u64::from(header.num_vertices) * (FWorldVertex24::BYTE_SIZE as u64),
        )?;
        validate_exact_section_len(
            SECTION_INDICES,
            sections[SECTION_INDICES],
            u64::from(header.num_indices) * 4,
        )?;
        validate_exact_section_len(
            SECTION_INSTANCES,
            sections[SECTION_INSTANCES],
            u64::from(header.num_instances) * (FWorldInstance64::BYTE_SIZE as u64),
        )?;
        validate_exact_section_len(
            SECTION_CAMERA_KEYS,
            sections[SECTION_CAMERA_KEYS],
            u64::from(header.num_camera_keys) * (FWorldCameraKey::BYTE_SIZE as u64),
        )?;
        validate_exact_section_len(
            SECTION_LIGHTS,
            sections[SECTION_LIGHTS],
            u64::from(header.num_lights) * (FWorldLight::BYTE_SIZE as u64),
        )?;

        // Section [7] meta_json may store exact `meta_json_len` or 64B-padded length.
        let meta_entry = sections[SECTION_META_JSON];
        let expected_meta_len = u64::from(header.meta_json_len);
        let max_padded_meta_len = align_up_64(header.meta_json_len as usize) as u64;
        if meta_entry.byte_len < expected_meta_len || meta_entry.byte_len > max_padded_meta_len {
            return Err(FWorldError::SectionSizeMismatch {
                section: SECTION_META_JSON,
                expected: expected_meta_len,
                actual: meta_entry.byte_len,
            });
        }

        // Parse & validate meshes.
        let meshes_bytes = section_slice(buf, sections[SECTION_MESHES]);
        let mut meshes = Vec::with_capacity(header.num_meshes as usize);
        for chunk in meshes_bytes.chunks_exact(FWorldMeshDesc::BYTE_SIZE) {
            let desc = FWorldMeshDesc::from_le_bytes(chunk);
            let end_idx = desc
                .first_index
                .checked_add(desc.index_count)
                .ok_or_else(|| FWorldError::InvalidIndex("mesh index range overflow".into()))?;
            if end_idx > header.num_indices {
                return Err(FWorldError::InvalidIndex(format!(
                    "mesh index range {}..{} exceeds num_indices {}",
                    desc.first_index, end_idx, header.num_indices
                )));
            }
            let end_vtx = desc
                .vertex_offset
                .checked_add(desc.vertex_count)
                .ok_or_else(|| FWorldError::InvalidIndex("mesh vertex range overflow".into()))?;
            if end_vtx > header.num_vertices {
                return Err(FWorldError::InvalidIndex(format!(
                    "mesh vertex range {}..{} exceeds num_vertices {}",
                    desc.vertex_offset, end_vtx, header.num_vertices
                )));
            }
            meshes.push(desc);
        }

        // Validate instance mesh_id and node_id bounds without duplicating vertex/instance RAM.
        let instances_bytes = section_slice(buf, sections[SECTION_INSTANCES]);
        for (inst_idx, chunk) in instances_bytes
            .chunks_exact(FWorldInstance64::BYTE_SIZE)
            .enumerate()
        {
            let mesh_id = read_u32_le(chunk, 52);
            if mesh_id >= header.num_meshes {
                return Err(FWorldError::InvalidIndex(format!(
                    "instance {inst_idx} mesh_id {mesh_id} >= num_meshes {}",
                    header.num_meshes
                )));
            }
            let node_id = u16::from_le_bytes([chunk[56], chunk[57]]);
            if u32::from(node_id) >= header.num_nodes {
                return Err(FWorldError::InvalidIndex(format!(
                    "instance {inst_idx} node_id {node_id} >= num_nodes {}",
                    header.num_nodes
                )));
            }
        }

        // Parse camera keys.
        let cam_bytes = section_slice(buf, sections[SECTION_CAMERA_KEYS]);
        let mut camera_keys = Vec::with_capacity(header.num_camera_keys as usize);
        for chunk in cam_bytes.chunks_exact(FWorldCameraKey::BYTE_SIZE) {
            camera_keys.push(FWorldCameraKey::from_le_bytes(chunk));
        }

        // Parse & validate node animation tracks.
        let tracks_bytes = section_slice(buf, sections[SECTION_NODE_TRACKS]);
        let track_hdr_bytes = (header.num_node_anim_tracks as usize)
            .checked_mul(FWorldNodeTrackHeader::BYTE_SIZE)
            .ok_or_else(|| FWorldError::InvalidIndex("node track header byte size overflow".into()))?;
        if tracks_bytes.len() < track_hdr_bytes {
            return Err(FWorldError::SectionSizeMismatch {
                section: SECTION_NODE_TRACKS,
                expected: track_hdr_bytes as u64,
                actual: tracks_bytes.len() as u64,
            });
        }
        let kf_bytes = &tracks_bytes[track_hdr_bytes..];
        if kf_bytes.len() % FWorldNodeKeyframe::BYTE_SIZE != 0 {
            return Err(FWorldError::SectionSizeMismatch {
                section: SECTION_NODE_TRACKS,
                expected: (track_hdr_bytes
                    + (kf_bytes.len() / FWorldNodeKeyframe::BYTE_SIZE)
                        * FWorldNodeKeyframe::BYTE_SIZE) as u64,
                actual: tracks_bytes.len() as u64,
            });
        }
        let total_keyframes = kf_bytes.len() / FWorldNodeKeyframe::BYTE_SIZE;
        let mut node_track_headers = Vec::with_capacity(header.num_node_anim_tracks as usize);
        for chunk in tracks_bytes[..track_hdr_bytes].chunks_exact(FWorldNodeTrackHeader::BYTE_SIZE) {
            let hdr = FWorldNodeTrackHeader::from_le_bytes(chunk);
            if hdr.node_id >= header.num_nodes {
                return Err(FWorldError::InvalidIndex(format!(
                    "node track node_id {} >= num_nodes {}",
                    hdr.node_id, header.num_nodes
                )));
            }
            let end_kf = hdr
                .key_offset
                .checked_add(hdr.key_count)
                .ok_or_else(|| FWorldError::InvalidIndex("node track keyframe range overflow".into()))?;
            if (end_kf as usize) > total_keyframes {
                return Err(FWorldError::InvalidIndex(format!(
                    "node track keyframes {}..{} exceed total keyframes {}",
                    hdr.key_offset, end_kf, total_keyframes
                )));
            }
            node_track_headers.push(hdr);
        }
        let mut node_keyframes = Vec::with_capacity(total_keyframes);
        for chunk in kf_bytes.chunks_exact(FWorldNodeKeyframe::BYTE_SIZE) {
            node_keyframes.push(FWorldNodeKeyframe::from_le_bytes(chunk));
        }

        // Parse lights and build O(1) spatial grid.
        let lights_bytes = section_slice(buf, sections[SECTION_LIGHTS]);
        let mut lights = Vec::with_capacity(header.num_lights as usize);
        for chunk in lights_bytes.chunks_exact(FWorldLight::BYTE_SIZE) {
            lights.push(FWorldLight::from_le_bytes(chunk));
        }
        let light_cell_size = choose_light_grid_cell_size(&lights);
        let light_grid = SpatialLightGrid::from_lights(&lights, light_cell_size);

        // Parse UTF-8 meta JSON.
        let meta_raw = &section_slice(buf, meta_entry)[..header.meta_json_len as usize];
        let meta = if meta_raw.is_empty() {
            FWorldMetaJson::default()
        } else {
            let text = std::str::from_utf8(meta_raw)
                .map_err(|e| FWorldError::InvalidUtf8(e.to_string()))?;
            serde_json::from_str::<FWorldMetaJson>(text)
                .map_err(|e| FWorldError::InvalidMetaJson(e.to_string()))?
        };

        Ok(Self {
            raw,
            header,
            sections,
            meshes,
            camera_keys,
            node_track_headers,
            node_keyframes,
            lights,
            light_grid,
            meta,
        })
    }

    /// Entire 64-byte-aligned decompressed `FBWLD002` payload slice.
    #[inline]
    pub fn payload_bytes(&self) -> &[u8] {
        self.raw.as_slice()
    }

    /// Zero-copy 64-byte-aligned `FWorldMeshDesc` byte buffer for Metal `MTLBuffer` upload.
    #[inline]
    pub fn meshes_raw_bytes(&self) -> &[u8] {
        section_slice(self.raw.as_slice(), self.sections[SECTION_MESHES])
    }

    /// Zero-copy 64-byte-aligned `FWorldVertex24` byte buffer for Metal `MTLBuffer` upload.
    #[inline]
    pub fn vertices_raw_bytes(&self) -> &[u8] {
        section_slice(self.raw.as_slice(), self.sections[SECTION_VERTICES])
    }

    /// Zero-copy 64-byte-aligned `u32` index byte buffer for Metal `MTLBuffer` upload.
    #[inline]
    pub fn indices_raw_bytes(&self) -> &[u8] {
        section_slice(self.raw.as_slice(), self.sections[SECTION_INDICES])
    }

    /// Zero-copy 64-byte-aligned `FWorldInstance64` byte buffer for Metal `MTLBuffer` upload.
    #[inline]
    pub fn instances_raw_bytes(&self) -> &[u8] {
        section_slice(self.raw.as_slice(), self.sections[SECTION_INSTANCES])
    }

    /// Zero-copy 64-byte-aligned `FWorldLight` byte buffer for Metal `MTLBuffer` upload.
    #[inline]
    pub fn lights_raw_bytes(&self) -> &[u8] {
        section_slice(self.raw.as_slice(), self.sections[SECTION_LIGHTS])
    }

    /// Raw UTF-8 JSON bytes of `SECTION_META_JSON`.
    #[inline]
    pub fn meta_raw_bytes(&self) -> &[u8] {
        let s = section_slice(self.raw.as_slice(), self.sections[SECTION_META_JSON]);
        &s[..self.header.meta_json_len as usize]
    }

    #[inline]
    pub fn header(&self) -> &FWorldHeader {
        &self.header
    }

    #[inline]
    pub fn sections(&self) -> &[FWorldSectionEntry; FBWORLD_DIR_ENTRY_COUNT] {
        &self.sections
    }

    #[inline]
    pub fn meshes(&self) -> &[FWorldMeshDesc] {
        &self.meshes
    }

    #[inline]
    pub fn camera_keys(&self) -> &[FWorldCameraKey] {
        &self.camera_keys
    }

    #[inline]
    pub fn node_track_headers(&self) -> &[FWorldNodeTrackHeader] {
        &self.node_track_headers
    }

    #[inline]
    pub fn node_keyframes(&self) -> &[FWorldNodeKeyframe] {
        &self.node_keyframes
    }

    #[inline]
    pub fn lights(&self) -> &[FWorldLight] {
        &self.lights
    }

    #[inline]
    pub fn light_grid(&self) -> &SpatialLightGrid {
        &self.light_grid
    }

    /// Convenience `O(1)` nearest-4 light query backed by the prebuilt [`SpatialLightGrid`].
    #[inline]
    pub fn query_nearest_4_lights(&self, pos: [f32; 3]) -> [FWorldLight; 4] {
        self.light_grid.query_nearest_4(pos)
    }

    #[inline]
    pub fn meta(&self) -> &FWorldMetaJson {
        &self.meta
    }

    #[inline]
    pub fn sha256_hex(&self) -> String {
        hex::encode(self.header.payload_sha256)
    }

    #[inline]
    pub fn num_vertices(&self) -> usize {
        self.header.num_vertices as usize
    }

    #[inline]
    pub fn num_indices(&self) -> usize {
        self.header.num_indices as usize
    }

    #[inline]
    pub fn num_instances(&self) -> usize {
        self.header.num_instances as usize
    }

    /// Reads vertex `idx` directly from the 64B-aligned backing buffer without duplicating RAM.
    #[inline]
    pub fn vertex(&self, idx: usize) -> Option<FWorldVertex24> {
        let off = idx.checked_mul(FWorldVertex24::BYTE_SIZE)?;
        let bytes = self.vertices_raw_bytes();
        let slice = bytes.get(off..off + FWorldVertex24::BYTE_SIZE)?;
        Some(FWorldVertex24::from_le_bytes(slice))
    }

    /// Reads a mesh-local vertex (`mesh.vertex_offset + local_idx`).
    #[inline]
    pub fn mesh_vertex(&self, mesh: &FWorldMeshDesc, local_idx: u32) -> Option<FWorldVertex24> {
        if local_idx >= mesh.vertex_count {
            return None;
        }
        self.vertex((mesh.vertex_offset as usize).checked_add(local_idx as usize)?)
    }

    /// Iterates over all packed vertices in order.
    #[inline]
    pub fn vertices_iter(&self) -> impl ExactSizeIterator<Item = FWorldVertex24> + '_ {
        self.vertices_raw_bytes()
            .chunks_exact(FWorldVertex24::BYTE_SIZE)
            .map(FWorldVertex24::from_le_bytes)
    }

    /// Reads index `idx` (`u32`, mesh-local `0..mesh.vertex_count`).
    #[inline]
    pub fn index(&self, idx: usize) -> Option<u32> {
        let off = idx.checked_mul(4)?;
        let bytes = self.indices_raw_bytes();
        let slice = bytes.get(off..off + 4)?;
        Some(read_u32_le(slice, 0))
    }

    /// Iterates over all `u32` indices.
    #[inline]
    pub fn indices_iter(&self) -> impl ExactSizeIterator<Item = u32> + '_ {
        self.indices_raw_bytes()
            .chunks_exact(4)
            .map(|c| read_u32_le(c, 0))
    }

    /// Iterates over the mesh-local `u32` indices of `mesh`.
    #[inline]
    pub fn mesh_indices(&self, mesh: &FWorldMeshDesc) -> impl ExactSizeIterator<Item = u32> + '_ {
        let start = (mesh.first_index as usize) * 4;
        let end = start + (mesh.index_count as usize) * 4;
        self.indices_raw_bytes()[start..end]
            .chunks_exact(4)
            .map(|c| read_u32_le(c, 0))
    }

    /// Reads instance `idx` directly from the 64B-aligned backing buffer.
    #[inline]
    pub fn instance(&self, idx: usize) -> Option<FWorldInstance64> {
        let off = idx.checked_mul(FWorldInstance64::BYTE_SIZE)?;
        let bytes = self.instances_raw_bytes();
        let slice = bytes.get(off..off + FWorldInstance64::BYTE_SIZE)?;
        Some(FWorldInstance64::from_le_bytes(slice))
    }

    /// Iterates over all instances in order.
    #[inline]
    pub fn instances_iter(&self) -> impl ExactSizeIterator<Item = FWorldInstance64> + '_ {
        self.instances_raw_bytes()
            .chunks_exact(FWorldInstance64::BYTE_SIZE)
            .map(FWorldInstance64::from_le_bytes)
    }

    /// Computes total instanced triangle count across the world.
    pub fn total_world_triangles(&self) -> u64 {
        if self.header.num_instances == 0 {
            return self
                .meshes
                .iter()
                .map(|m| u64::from(m.index_count / 3))
                .sum();
        }
        self.instances_iter()
            .map(|inst| {
                self.meshes
                    .get(inst.mesh_id as usize)
                    .map_or(0, |m| u64::from(m.index_count / 3))
            })
            .sum()
    }

    /// Estimated heap RAM footprint in bytes (used for bounded LRU eviction).
    pub fn estimated_ram_bytes(&self) -> usize {
        self.raw.allocated_bytes()
            + self.meshes.capacity() * std::mem::size_of::<FWorldMeshDesc>()
            + self.camera_keys.capacity() * std::mem::size_of::<FWorldCameraKey>()
            + self.node_track_headers.capacity() * std::mem::size_of::<FWorldNodeTrackHeader>()
            + self.node_keyframes.capacity() * std::mem::size_of::<FWorldNodeKeyframe>()
            + self.lights.capacity() * std::mem::size_of::<FWorldLight>()
    }
}

fn validate_section_bounds(
    section: usize,
    entry: FWorldSectionEntry,
    payload_len: usize,
) -> Result<(), FWorldError> {
    if entry.offset % (FBWORLD_ALIGNMENT as u64) != 0 {
        return Err(FWorldError::InvalidAlignment {
            section,
            offset: entry.offset,
        });
    }
    let min_offset = (FBWORLD_HEADER_BYTES + FBWORLD_DIR_BYTES) as u64;
    if entry.byte_len > 0 && entry.offset < min_offset {
        return Err(FWorldError::OutOfBounds {
            section,
            offset: entry.offset,
            byte_len: entry.byte_len,
            payload_len,
        });
    }
    let end = entry.offset.checked_add(entry.byte_len);
    match end {
        Some(e) if e <= payload_len as u64 => Ok(()),
        _ => Err(FWorldError::OutOfBounds {
            section,
            offset: entry.offset,
            byte_len: entry.byte_len,
            payload_len,
        }),
    }
}

fn validate_exact_section_len(
    section: usize,
    entry: FWorldSectionEntry,
    expected: u64,
) -> Result<(), FWorldError> {
    if entry.byte_len != expected {
        return Err(FWorldError::SectionSizeMismatch {
            section,
            expected,
            actual: entry.byte_len,
        });
    }
    Ok(())
}

#[inline]
fn section_slice(buf: &[u8], entry: FWorldSectionEntry) -> &[u8] {
    let start = entry.offset as usize;
    let end = start + (entry.byte_len as usize);
    &buf[start..end]
}

fn choose_light_grid_cell_size(lights: &[FWorldLight]) -> f32 {
    let mut sum_radius = 0.0f32;
    let mut count = 0u32;
    for light in lights {
        if light.intensity > 0.0 && light.radius.is_finite() && light.radius > 0.5 {
            sum_radius += light.radius;
            count += 1;
        }
    }
    if count == 0 {
        DEFAULT_LIGHT_GRID_CELL_SIZE
    } else {
        ((sum_radius / (count as f32)) * 1.25).clamp(8.0, 256.0)
    }
}
