//! Zero-copy `.fbscene` v1 binary encoder, SHA-256 payload verifier, and `< 1 ms` aligned view parser.

use ring::digest;
use subtle::ConstantTimeEq;

use super::bundle_format::{
    AlignedSceneBytes, BakedTextureDescriptor, BakedTextureSection, CameraTourKeyframe,
    CameraTourSpline, FBSCENE_ALIGNMENT, FBSCENE_FLAG_HAS_GREAT_TURN, FBSCENE_FLAG_HAS_LIGHT_GRID,
    FBSCENE_FLAG_HAS_TEXTURES, FBSCENE_FLAG_TOUR_LOOPS, FBSCENE_FORMAT_VERSION,
    FBSCENE_HEADER_BYTES, FBSCENE_MAGIC, InstanceBatchRecord, MAX_FBSCENE_BUNDLE_BYTES,
    NativeSceneMetadata, PackedVertex32, SceneBundleError, SceneSectionKind, SectionDirectoryEntry,
    align_up,
};
pub use super::bundle_owned::OwnedNativeSceneBundle;
use super::bundle_owned::{encode_baked_texture_section, parse_baked_texture_descriptors};
use super::spatial_light_grid::SpatialLightGrid;

/// Complete offline bake output ready to encode into a canonical `.fbscene` v1 binary bundle.
#[derive(Debug, Clone)]
pub struct NativeSceneBakeOutput {
    pub metadata: NativeSceneMetadata,
    pub vertices: Vec<PackedVertex32>,
    pub indices: Vec<u32>,
    pub instances: Vec<InstanceBatchRecord>,
    pub textures: BakedTextureSection,
    pub tour_spline: CameraTourSpline,
    pub light_grid: SpatialLightGrid,
    pub world_bounds_min: [f32; 3],
    pub world_bounds_max: [f32; 3],
}

/// Decoded 128-byte `.fbscene` v1 header metadata.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FbsceneHeaderInfo {
    pub format_version: u32,
    pub section_count: u32,
    pub total_byte_len: u64,
    pub content_flags: u32,
    pub alignment_bytes: u32,
    pub payload_sha256: [u8; 32],
    pub vertex_count: u32,
    pub index_count: u32,
    pub instance_count: u32,
    pub texture_count: u32,
    pub tour_keyframe_count: u32,
    pub light_count: u32,
    pub tour_duration_secs: f32,
    pub world_bounds_min: [f32; 3],
    pub world_bounds_max: [f32; 3],
}

/// Encodes `scene` into a 64-byte-aligned `.fbscene` v1 binary bundle with SHA-256 payload integrity.
pub fn encode_fbscene_bundle(
    scene: &NativeSceneBakeOutput,
) -> Result<AlignedSceneBytes, SceneBundleError> {
    if scene.indices.len() % 3 != 0 {
        return Err(SceneBundleError::MalformedSection {
            section: "Indices",
            detail: format!("triangle index count {} not divisible by 3", scene.indices.len()),
        });
    }
    let v_count = scene.vertices.len() as u32;
    for &idx in &scene.indices {
        if idx >= v_count {
            return Err(SceneBundleError::MalformedSection {
                section: "Indices",
                detail: format!("triangle index {idx} >= vertex_count {v_count}"),
            });
        }
    }

    let meta_bytes =
        serde_json::to_vec(&scene.metadata).map_err(|e| SceneBundleError::MalformedSection {
            section: "MetadataJson",
            detail: e.to_string(),
        })?;

    let mut vert_bytes = Vec::with_capacity(scene.vertices.len() * PackedVertex32::BYTE_LEN);
    for v in &scene.vertices {
        vert_bytes.extend_from_slice(&v.to_le_bytes());
    }

    let mut idx_bytes = Vec::with_capacity(scene.indices.len() * 4);
    for &idx in &scene.indices {
        idx_bytes.extend_from_slice(&idx.to_le_bytes());
    }

    let mut inst_bytes = Vec::with_capacity(scene.instances.len() * InstanceBatchRecord::BYTE_LEN);
    for inst in &scene.instances {
        inst_bytes.extend_from_slice(&inst.to_le_bytes());
    }

    let tex_bytes = encode_baked_texture_section(&scene.textures)?;

    let keyframes = scene.tour_spline.keyframes();
    let mut tour_bytes = Vec::with_capacity(keyframes.len() * CameraTourKeyframe::BYTE_LEN);
    for kf in keyframes {
        tour_bytes.extend_from_slice(&kf.to_le_bytes());
    }

    let light_grid_bytes = scene.light_grid.to_bytes();

    let raw_sections: [(SceneSectionKind, u32, usize, &[u8]); 7] = [
        (SceneSectionKind::MetadataJson, 1, meta_bytes.len(), &meta_bytes),
        (
            SceneSectionKind::Vertices,
            PackedVertex32::BYTE_LEN as u32,
            scene.vertices.len(),
            &vert_bytes,
        ),
        (SceneSectionKind::Indices, 4, scene.indices.len(), &idx_bytes),
        (
            SceneSectionKind::Instances,
            InstanceBatchRecord::BYTE_LEN as u32,
            scene.instances.len(),
            &inst_bytes,
        ),
        (
            SceneSectionKind::Textures,
            1,
            scene.textures.textures.len(),
            &tex_bytes,
        ),
        (
            SceneSectionKind::CameraTour,
            CameraTourKeyframe::BYTE_LEN as u32,
            keyframes.len(),
            &tour_bytes,
        ),
        (
            SceneSectionKind::SpatialLightGrid,
            1,
            scene.light_grid.lights().len(),
            &light_grid_bytes,
        ),
    ];

    let dir_bytes_len = raw_sections.len() * SectionDirectoryEntry::BYTE_LEN;
    let first_section_offset = align_up(FBSCENE_HEADER_BYTES + dir_bytes_len, FBSCENE_ALIGNMENT);

    let mut cursor = first_section_offset;
    let mut dir_entries = Vec::with_capacity(raw_sections.len());
    for &(kind, stride, elem_count, payload) in &raw_sections {
        let entry = SectionDirectoryEntry {
            kind,
            element_stride: stride,
            byte_offset: cursor as u64,
            byte_len: payload.len() as u64,
            element_count: elem_count as u64,
        };
        dir_entries.push(entry);
        cursor = align_up(cursor + payload.len(), FBSCENE_ALIGNMENT);
    }

    let total_byte_len = cursor;
    if total_byte_len > MAX_FBSCENE_BUNDLE_BYTES {
        return Err(SceneBundleError::BundleTooLarge {
            actual: total_byte_len,
            max: MAX_FBSCENE_BUNDLE_BYTES,
        });
    }

    let mut buf = vec![0u8; total_byte_len];

    // Write section directory starting at byte 128.
    for (i, entry) in dir_entries.iter().enumerate() {
        let o = FBSCENE_HEADER_BYTES + i * SectionDirectoryEntry::BYTE_LEN;
        buf[o..o + SectionDirectoryEntry::BYTE_LEN].copy_from_slice(&entry.to_le_bytes());
    }

    // Write 64-byte-aligned section payloads.
    for (entry, &(_, _, _, payload)) in dir_entries.iter().zip(raw_sections.iter()) {
        let off = entry.byte_offset as usize;
        buf[off..off + payload.len()].copy_from_slice(payload);
    }

    // Compute SHA-256 over the entire payload after the 128-byte header (directory + all sections).
    let sha = digest::digest(&digest::SHA256, &buf[FBSCENE_HEADER_BYTES..]);
    let mut payload_sha256 = [0u8; 32];
    payload_sha256.copy_from_slice(sha.as_ref());

    let mut flags = 0u32;
    if !scene.textures.textures.is_empty() {
        flags |= FBSCENE_FLAG_HAS_TEXTURES;
    }
    if !scene.light_grid.lights().is_empty() {
        flags |= FBSCENE_FLAG_HAS_LIGHT_GRID;
    }
    if scene.metadata.has_great_turn {
        flags |= FBSCENE_FLAG_HAS_GREAT_TURN;
    }
    if scene.tour_spline.loops() {
        flags |= FBSCENE_FLAG_TOUR_LOOPS;
    }

    // Populate 128-byte header.
    buf[0..8].copy_from_slice(FBSCENE_MAGIC);
    buf[8..12].copy_from_slice(&FBSCENE_FORMAT_VERSION.to_le_bytes());
    buf[12..16].copy_from_slice(&(dir_entries.len() as u32).to_le_bytes());
    buf[16..24].copy_from_slice(&(total_byte_len as u64).to_le_bytes());
    buf[24..28].copy_from_slice(&flags.to_le_bytes());
    buf[28..32].copy_from_slice(&(FBSCENE_ALIGNMENT as u32).to_le_bytes());
    buf[32..64].copy_from_slice(&payload_sha256);
    buf[64..68].copy_from_slice(&(scene.vertices.len() as u32).to_le_bytes());
    buf[68..72].copy_from_slice(&(scene.indices.len() as u32).to_le_bytes());
    buf[72..76].copy_from_slice(&(scene.instances.len() as u32).to_le_bytes());
    buf[76..80].copy_from_slice(&(scene.textures.textures.len() as u32).to_le_bytes());
    buf[80..84].copy_from_slice(&(keyframes.len() as u32).to_le_bytes());
    buf[84..88].copy_from_slice(&(scene.light_grid.lights().len() as u32).to_le_bytes());
    buf[88..92].copy_from_slice(&scene.tour_spline.duration_secs().to_le_bytes());
    for axis in 0..3 {
        let o_min = 92 + axis * 4;
        let o_max = 104 + axis * 4;
        buf[o_min..o_min + 4].copy_from_slice(&scene.world_bounds_min[axis].to_le_bytes());
        buf[o_max..o_max + 4].copy_from_slice(&scene.world_bounds_max[axis].to_le_bytes());
    }

    Ok(AlignedSceneBytes::from_slice(&buf))
}

/// Borrowed zero-copy view over an [`AlignedSceneBytes`] `.fbscene` v1 buffer.
///
/// Every raw section slice returned by this view is guaranteed to start at a 64-byte-aligned
/// memory address (`(slice.as_ptr() as usize) % 64 == 0`).
#[derive(Debug, Clone)]
pub struct ZeroCopySceneView<'a> {
    bytes: &'a AlignedSceneBytes,
    header: FbsceneHeaderInfo,
    metadata_range: (usize, usize),
    pub(super) vertices_range: (usize, usize),
    pub(super) indices_range: (usize, usize),
    pub(super) instances_range: (usize, usize),
    pub(super) textures_range: (usize, usize),
    tour_range: (usize, usize),
    light_grid_range: (usize, usize),
    pub(super) texture_descriptors: Vec<BakedTextureDescriptor>,
}

/// Validates and maps an [`AlignedSceneBytes`] `.fbscene` bundle in `< 1 ms` without copying
/// vertex, index, instance, or texture payloads.
pub fn parse_fbscene_zero_copy<'a>(
    bytes: &'a AlignedSceneBytes,
    verify_sha256: bool,
) -> Result<ZeroCopySceneView<'a>, SceneBundleError> {
    if !bytes.is_aligned_to(FBSCENE_ALIGNMENT) {
        return Err(SceneBundleError::UnalignedOffset {
            offset: bytes.as_ptr() as usize,
        });
    }
    let raw = bytes.as_bytes();
    if raw.len() < FBSCENE_HEADER_BYTES {
        return Err(SceneBundleError::Truncated {
            actual: raw.len(),
            expected: FBSCENE_HEADER_BYTES,
        });
    }
    if raw.len() > MAX_FBSCENE_BUNDLE_BYTES {
        return Err(SceneBundleError::BundleTooLarge {
            actual: raw.len(),
            max: MAX_FBSCENE_BUNDLE_BYTES,
        });
    }
    if &raw[0..8] != FBSCENE_MAGIC {
        return Err(SceneBundleError::BadMagic);
    }

    let u32_at = |o: usize| u32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
    let u64_at = |o: usize| {
        u64::from_le_bytes([
            raw[o],
            raw[o + 1],
            raw[o + 2],
            raw[o + 3],
            raw[o + 4],
            raw[o + 5],
            raw[o + 6],
            raw[o + 7],
        ])
    };
    let f32_at = |o: usize| f32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);

    let version = u32_at(8);
    if version != FBSCENE_FORMAT_VERSION {
        return Err(SceneBundleError::UnsupportedVersion(version));
    }
    let section_count = u32_at(12);
    if section_count == 0 || section_count > 16 {
        return Err(SceneBundleError::MalformedSection {
            section: "Header",
            detail: format!("invalid section_count {section_count}"),
        });
    }
    let total_byte_len = u64_at(16);
    if total_byte_len as usize != raw.len() || (raw.len() % FBSCENE_ALIGNMENT) != 0 {
        return Err(SceneBundleError::MalformedSection {
            section: "Header",
            detail: format!(
                "total_byte_len mismatch ({total_byte_len} vs actual {}) or not 64B padded",
                raw.len()
            ),
        });
    }
    let alignment_bytes = u32_at(28);
    if alignment_bytes as usize != FBSCENE_ALIGNMENT {
        return Err(SceneBundleError::InvalidAlignment(alignment_bytes as usize));
    }

    let mut payload_sha256 = [0u8; 32];
    payload_sha256.copy_from_slice(&raw[32..64]);

    if verify_sha256 {
        let actual_sha = digest::digest(&digest::SHA256, &raw[FBSCENE_HEADER_BYTES..]);
        if actual_sha.as_ref().ct_eq(&payload_sha256).unwrap_u8() != 1 {
            return Err(SceneBundleError::Sha256Mismatch);
        }
    }

    let header = FbsceneHeaderInfo {
        format_version: version,
        section_count,
        total_byte_len,
        content_flags: u32_at(24),
        alignment_bytes,
        payload_sha256,
        vertex_count: u32_at(64),
        index_count: u32_at(68),
        instance_count: u32_at(72),
        texture_count: u32_at(76),
        tour_keyframe_count: u32_at(80),
        light_count: u32_at(84),
        tour_duration_secs: f32_at(88),
        world_bounds_min: [f32_at(92), f32_at(96), f32_at(100)],
        world_bounds_max: [f32_at(104), f32_at(108), f32_at(112)],
    };

    let min_payload_start = align_up(
        FBSCENE_HEADER_BYTES + (section_count as usize) * SectionDirectoryEntry::BYTE_LEN,
        FBSCENE_ALIGNMENT,
    );
    if raw.len() < min_payload_start {
        return Err(SceneBundleError::Truncated {
            actual: raw.len(),
            expected: min_payload_start,
        });
    }

    let mut metadata_range = None;
    let mut vertices_range = None;
    let mut indices_range = None;
    let mut instances_range = None;
    let mut textures_range = None;
    let mut tour_range = None;
    let mut light_grid_range = None;
    let mut occupied_spans: Vec<(usize, usize)> = Vec::with_capacity(section_count as usize);

    for i in 0..(section_count as usize) {
        let o = FBSCENE_HEADER_BYTES + i * SectionDirectoryEntry::BYTE_LEN;
        let kind_raw = u32_at(o);
        let stride = u32_at(o + 4) as usize;
        let offset = u64_at(o + 8) as usize;
        let len = u64_at(o + 16) as usize;
        let _elem_count = u64_at(o + 24) as usize;

        if offset < min_payload_start || offset % FBSCENE_ALIGNMENT != 0 {
            return Err(SceneBundleError::UnalignedOffset { offset });
        }
        let end = offset
            .checked_add(len)
            .ok_or(SceneBundleError::SectionOutOfBounds {
                kind: kind_raw,
                offset,
                len,
                total: raw.len(),
            })?;
        if end > raw.len() || stride == 0 || len % stride != 0 {
            return Err(SceneBundleError::SectionOutOfBounds {
                kind: kind_raw,
                offset,
                len,
                total: raw.len(),
            });
        }
        for &(s_off, s_end) in &occupied_spans {
            if offset < s_end && s_off < end {
                return Err(SceneBundleError::MalformedSection {
                    section: "SectionDirectory",
                    detail: format!("overlapping sections [{offset}..{end}) vs [{s_off}..{s_end})"),
                });
            }
        }
        if len > 0 {
            occupied_spans.push((offset, align_up(end, FBSCENE_ALIGNMENT)));
        }

        if let Some(kind) = SceneSectionKind::from_u32(kind_raw) {
            match kind {
                SceneSectionKind::MetadataJson => metadata_range = Some((offset, len)),
                SceneSectionKind::Vertices => {
                    if stride != PackedVertex32::BYTE_LEN {
                        return Err(SceneBundleError::MalformedSection {
                            section: "Vertices",
                            detail: format!("invalid vertex stride {stride}"),
                        });
                    }
                    vertices_range = Some((offset, len));
                }
                SceneSectionKind::Indices => {
                    if stride != 4 || (len / 4) % 3 != 0 {
                        return Err(SceneBundleError::MalformedSection {
                            section: "Indices",
                            detail: format!("invalid index stride {stride} or triangle count"),
                        });
                    }
                    indices_range = Some((offset, len));
                }
                SceneSectionKind::Instances => {
                    if stride != InstanceBatchRecord::BYTE_LEN {
                        return Err(SceneBundleError::MalformedSection {
                            section: "Instances",
                            detail: format!("invalid instance stride {stride}"),
                        });
                    }
                    instances_range = Some((offset, len));
                }
                SceneSectionKind::Textures => textures_range = Some((offset, len)),
                SceneSectionKind::CameraTour => {
                    if stride != CameraTourKeyframe::BYTE_LEN {
                        return Err(SceneBundleError::MalformedSection {
                            section: "CameraTour",
                            detail: format!("invalid tour stride {stride}"),
                        });
                    }
                    tour_range = Some((offset, len));
                }
                SceneSectionKind::SpatialLightGrid => light_grid_range = Some((offset, len)),
            }
        }
    }

    let metadata_range = metadata_range.ok_or(SceneBundleError::MissingSection("MetadataJson"))?;
    let vertices_range = vertices_range.ok_or(SceneBundleError::MissingSection("Vertices"))?;
    let indices_range = indices_range.ok_or(SceneBundleError::MissingSection("Indices"))?;
    let instances_range = instances_range.ok_or(SceneBundleError::MissingSection("Instances"))?;
    let textures_range = textures_range.ok_or(SceneBundleError::MissingSection("Textures"))?;
    let tour_range = tour_range.ok_or(SceneBundleError::MissingSection("CameraTour"))?;
    let light_grid_range =
        light_grid_range.ok_or(SceneBundleError::MissingSection("SpatialLightGrid"))?;

    let tex_slice = &raw[textures_range.0..textures_range.0 + textures_range.1];
    let texture_descriptors = parse_baked_texture_descriptors(tex_slice)?;

    Ok(ZeroCopySceneView {
        bytes,
        header,
        metadata_range,
        vertices_range,
        indices_range,
        instances_range,
        textures_range,
        tour_range,
        light_grid_range,
        texture_descriptors,
    })
}

impl<'a> ZeroCopySceneView<'a> {
    pub fn header(&self) -> &FbsceneHeaderInfo {
        &self.header
    }

    pub fn aligned_bytes(&self) -> &'a AlignedSceneBytes {
        self.bytes
    }

    #[inline]
    pub fn vertices_raw_bytes(&self) -> &'a [u8] {
        &self.bytes.as_bytes()[self.vertices_range.0..self.vertices_range.0 + self.vertices_range.1]
    }

    #[inline]
    pub fn indices_raw_bytes(&self) -> &'a [u8] {
        &self.bytes.as_bytes()[self.indices_range.0..self.indices_range.0 + self.indices_range.1]
    }

    #[inline]
    pub fn instances_raw_bytes(&self) -> &'a [u8] {
        &self.bytes.as_bytes()
            [self.instances_range.0..self.instances_range.0 + self.instances_range.1]
    }

    #[inline]
    pub fn textures_raw_bytes(&self) -> &'a [u8] {
        &self.bytes.as_bytes()[self.textures_range.0..self.textures_range.0 + self.textures_range.1]
    }

    #[inline]
    pub fn camera_tour_raw_bytes(&self) -> &'a [u8] {
        &self.bytes.as_bytes()[self.tour_range.0..self.tour_range.0 + self.tour_range.1]
    }

    #[inline]
    pub fn light_grid_raw_bytes(&self) -> &'a [u8] {
        &self.bytes.as_bytes()
            [self.light_grid_range.0..self.light_grid_range.0 + self.light_grid_range.1]
    }

    pub fn texture_descriptors(&self) -> &[BakedTextureDescriptor] {
        &self.texture_descriptors
    }

    /// Zero-copy slice for `mip_level` of texture `texture_idx` (mip 0 starts at a 64-byte aligned address!).
    pub fn texture_mip_bytes(&self, texture_idx: usize, mip_level: usize) -> Option<&'a [u8]> {
        let desc = self.texture_descriptors.get(texture_idx)?;
        if mip_level >= usize::from(desc.mip_count) {
            return None;
        }
        let start = self.textures_range.0
            + desc.rel_data_offset as usize
            + desc.mip_rel_offsets[mip_level] as usize;
        let len = desc.mip_byte_lens[mip_level] as usize;
        Some(&self.bytes.as_bytes()[start..start + len])
    }

    #[inline]
    pub fn vertex_count(&self) -> usize {
        self.vertices_range.1 / PackedVertex32::BYTE_LEN
    }

    #[inline]
    pub fn index_count(&self) -> usize {
        self.indices_range.1 / 4
    }

    #[inline]
    pub fn instance_count(&self) -> usize {
        self.instances_range.1 / InstanceBatchRecord::BYTE_LEN
    }

    #[inline]
    pub fn read_vertex(&self, index: usize) -> Option<PackedVertex32> {
        let o = index.checked_mul(PackedVertex32::BYTE_LEN)?;
        let raw = self.vertices_raw_bytes();
        let chunk: &[u8; 32] = raw.get(o..o + 32)?.try_into().ok()?;
        Some(PackedVertex32::from_le_bytes(chunk))
    }

    #[inline]
    pub fn read_index(&self, index: usize) -> Option<u32> {
        let o = index.checked_mul(4)?;
        let b = self.indices_raw_bytes().get(o..o + 4)?;
        Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    pub fn read_instance(&self, index: usize) -> Option<InstanceBatchRecord> {
        let o = index.checked_mul(InstanceBatchRecord::BYTE_LEN)?;
        let raw = self.instances_raw_bytes();
        let chunk: &[u8; 64] = raw.get(o..o + 64)?.try_into().ok()?;
        Some(InstanceBatchRecord::from_le_bytes(chunk))
    }

    pub fn decode_metadata(&self) -> Result<NativeSceneMetadata, SceneBundleError> {
        let raw = &self.bytes.as_bytes()
            [self.metadata_range.0..self.metadata_range.0 + self.metadata_range.1];
        serde_json::from_slice(raw).map_err(|e| SceneBundleError::MalformedSection {
            section: "MetadataJson",
            detail: e.to_string(),
        })
    }

    pub fn decode_tour_spline(&self) -> CameraTourSpline {
        let raw = self.camera_tour_raw_bytes();
        let count = raw.len() / CameraTourKeyframe::BYTE_LEN;
        let mut keyframes = Vec::with_capacity(count);
        for i in 0..count {
            let o = i * CameraTourKeyframe::BYTE_LEN;
            let chunk: &[u8; 40] = raw[o..o + 40].try_into().expect("40-byte keyframe");
            keyframes.push(CameraTourKeyframe::from_le_bytes(chunk));
        }
        let loops = (self.header.content_flags & FBSCENE_FLAG_TOUR_LOOPS) != 0;
        CameraTourSpline::new(keyframes, self.header.tour_duration_secs, loops)
    }

    pub fn decode_light_grid(&self) -> Result<SpatialLightGrid, SceneBundleError> {
        SpatialLightGrid::from_bytes(self.light_grid_raw_bytes())
    }
}
