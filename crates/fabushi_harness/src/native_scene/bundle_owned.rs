//! Owned zero-copy native scene handle (`OwnedNativeSceneBundle`) and 64-byte-aligned
//! `BakedTextureSection` binary encoder/decoder helpers.

use super::bundle_codec::{FbsceneHeaderInfo, parse_fbscene_zero_copy};
use super::bundle_format::{
    AlignedSceneBytes, BakedTexelFormat, BakedTextureDescriptor, BakedTextureKind,
    BakedTextureSection, CameraPose, CameraTourSpline, FBSCENE_ALIGNMENT, InstanceBatchRecord,
    NativeSceneMetadata, PackedVertex32, SceneBundleError, align_up,
};
use super::spatial_light_grid::{PointLightSample, SpatialLightGrid};

/// Ready-to-render owned native scene handle keeping vertex/index/instance/texture buffers
/// zero-copy inside 64-byte-aligned [`AlignedSceneBytes`] while pre-parsing lightweight
/// metadata, `CameraTourSpline`, and `O(1)` `SpatialLightGrid`.
#[derive(Debug, Clone)]
pub struct OwnedNativeSceneBundle {
    aligned_bytes: AlignedSceneBytes,
    header: FbsceneHeaderInfo,
    metadata: NativeSceneMetadata,
    vertices_range: (usize, usize),
    indices_range: (usize, usize),
    instances_range: (usize, usize),
    textures_range: (usize, usize),
    texture_descriptors: Vec<BakedTextureDescriptor>,
    tour_spline: CameraTourSpline,
    light_grid: SpatialLightGrid,
}

impl OwnedNativeSceneBundle {
    pub fn from_aligned_bytes(
        aligned_bytes: AlignedSceneBytes,
        verify_sha256: bool,
    ) -> Result<Self, SceneBundleError> {
        let view = parse_fbscene_zero_copy(&aligned_bytes, verify_sha256)?;
        let header = *view.header();
        let metadata = view.decode_metadata()?;
        let tour_spline = view.decode_tour_spline();
        let light_grid = view.decode_light_grid()?;
        let vertices_range = view.vertices_range;
        let indices_range = view.indices_range;
        let instances_range = view.instances_range;
        let textures_range = view.textures_range;
        let texture_descriptors = view.texture_descriptors;
        Ok(Self {
            aligned_bytes,
            header,
            metadata,
            vertices_range,
            indices_range,
            instances_range,
            textures_range,
            texture_descriptors,
            tour_spline,
            light_grid,
        })
    }

    pub fn aligned_bytes(&self) -> &AlignedSceneBytes {
        &self.aligned_bytes
    }

    pub fn header(&self) -> &FbsceneHeaderInfo {
        &self.header
    }

    pub fn metadata(&self) -> &NativeSceneMetadata {
        &self.metadata
    }

    pub fn tour_spline(&self) -> &CameraTourSpline {
        &self.tour_spline
    }

    pub fn light_grid(&self) -> &SpatialLightGrid {
        &self.light_grid
    }

    pub fn texture_descriptors(&self) -> &[BakedTextureDescriptor] {
        &self.texture_descriptors
    }

    #[inline]
    pub fn vertices_raw_bytes(&self) -> &[u8] {
        &self.aligned_bytes.as_bytes()
            [self.vertices_range.0..self.vertices_range.0 + self.vertices_range.1]
    }

    #[inline]
    pub fn indices_raw_bytes(&self) -> &[u8] {
        &self.aligned_bytes.as_bytes()
            [self.indices_range.0..self.indices_range.0 + self.indices_range.1]
    }

    #[inline]
    pub fn instances_raw_bytes(&self) -> &[u8] {
        &self.aligned_bytes.as_bytes()
            [self.instances_range.0..self.instances_range.0 + self.instances_range.1]
    }

    pub fn texture_mip_bytes(&self, texture_idx: usize, mip_level: usize) -> Option<&[u8]> {
        let desc = self.texture_descriptors.get(texture_idx)?;
        if mip_level >= usize::from(desc.mip_count) {
            return None;
        }
        let start = self.textures_range.0
            + desc.rel_data_offset as usize
            + desc.mip_rel_offsets[mip_level] as usize;
        let len = desc.mip_byte_lens[mip_level] as usize;
        Some(&self.aligned_bytes.as_bytes()[start..start + len])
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
        let chunk: &[u8; 32] = self.vertices_raw_bytes().get(o..o + 32)?.try_into().ok()?;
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
        let chunk: &[u8; 64] = self.instances_raw_bytes().get(o..o + 64)?.try_into().ok()?;
        Some(InstanceBatchRecord::from_le_bytes(chunk))
    }

    #[inline]
    pub fn sample_tour_pose(&self, t_secs: f32) -> CameraPose {
        self.tour_spline.sample_tour_pose(t_secs)
    }

    #[inline]
    pub fn query_nearest_4_lights(&self, camera_pos: [f32; 3]) -> [PointLightSample; 4] {
        self.light_grid.query_nearest_4_lights(camera_pos)
    }
}

pub(super) fn encode_baked_texture_section(
    section: &BakedTextureSection,
) -> Result<Vec<u8>, SceneBundleError> {
    let tex_count = section.textures.len();
    let header_area = align_up(
        64 + tex_count * BakedTextureDescriptor::BYTE_LEN,
        FBSCENE_ALIGNMENT,
    );
    let mut cursor = header_area;
    let mut descriptors = Vec::with_capacity(tex_count);

    for tex in &section.textures {
        if tex.mips.is_empty() || tex.mips.len() > 12 {
            return Err(SceneBundleError::MalformedSection {
                section: "Textures",
                detail: format!("invalid mip count {}", tex.mips.len()),
            });
        }
        let mut mip_rel_offsets = [0u32; 12];
        let mut mip_byte_lens = [0u32; 12];
        let mut rel = 0usize;
        for (m, mip_bytes) in tex.mips.iter().enumerate() {
            mip_rel_offsets[m] = rel as u32;
            mip_byte_lens[m] = mip_bytes.len() as u32;
            rel += mip_bytes.len();
        }
        descriptors.push(BakedTextureDescriptor {
            kind: tex.kind,
            format: tex.format,
            mip_count: tex.mips.len() as u16,
            width: tex.width,
            height: tex.height,
            depth_or_slices: tex.depth_or_slices,
            atlas_cols: tex.atlas_cols,
            atlas_rows: tex.atlas_rows,
            rel_data_offset: cursor as u32,
            total_texel_bytes: rel as u32,
            mip_rel_offsets,
            mip_byte_lens,
        });
        cursor = align_up(cursor + rel, FBSCENE_ALIGNMENT);
    }

    let mut out = vec![0u8; cursor];
    out[0..4].copy_from_slice(&(tex_count as u32).to_le_bytes());
    for (i, d) in descriptors.iter().enumerate() {
        let o = 64 + i * BakedTextureDescriptor::BYTE_LEN;
        out[o] = d.kind as u8;
        out[o + 1] = d.format as u8;
        out[o + 2..o + 4].copy_from_slice(&d.mip_count.to_le_bytes());
        out[o + 4..o + 6].copy_from_slice(&d.width.to_le_bytes());
        out[o + 6..o + 8].copy_from_slice(&d.height.to_le_bytes());
        out[o + 8..o + 10].copy_from_slice(&d.depth_or_slices.to_le_bytes());
        out[o + 10] = d.atlas_cols;
        out[o + 11] = d.atlas_rows;
        out[o + 12..o + 16].copy_from_slice(&d.rel_data_offset.to_le_bytes());
        out[o + 16..o + 20].copy_from_slice(&d.total_texel_bytes.to_le_bytes());
        for m in 0..12 {
            let mo = o + 20 + m * 4;
            let ml = o + 68 + m * 4;
            out[mo..mo + 4].copy_from_slice(&d.mip_rel_offsets[m].to_le_bytes());
            out[ml..ml + 4].copy_from_slice(&d.mip_byte_lens[m].to_le_bytes());
        }
    }
    for (d, tex) in descriptors.iter().zip(section.textures.iter()) {
        let base = d.rel_data_offset as usize;
        for (m, mip_bytes) in tex.mips.iter().enumerate() {
            let start = base + d.mip_rel_offsets[m] as usize;
            out[start..start + mip_bytes.len()].copy_from_slice(mip_bytes);
        }
    }
    Ok(out)
}

pub(super) fn parse_baked_texture_descriptors(
    raw: &[u8],
) -> Result<Vec<BakedTextureDescriptor>, SceneBundleError> {
    if raw.len() < 64 {
        return Err(SceneBundleError::MalformedSection {
            section: "Textures",
            detail: "textures section smaller than 64B header".to_string(),
        });
    }
    let count = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
    let min_header = 64usize
        .checked_add(
            count
                .checked_mul(BakedTextureDescriptor::BYTE_LEN)
                .ok_or_else(|| SceneBundleError::MalformedSection {
                    section: "Textures",
                    detail: "texture header overflow".to_string(),
                })?,
        )
        .ok_or_else(|| SceneBundleError::MalformedSection {
            section: "Textures",
            detail: "texture header overflow".to_string(),
        })?;
    if raw.len() < min_header {
        return Err(SceneBundleError::MalformedSection {
            section: "Textures",
            detail: "truncated texture descriptor table".to_string(),
        });
    }
    let u32_at = |o: usize| u32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let o = 64 + i * BakedTextureDescriptor::BYTE_LEN;
        let kind = BakedTextureKind::from_u8(raw[o]).ok_or_else(|| {
            SceneBundleError::MalformedSection {
                section: "Textures",
                detail: format!("unknown texture kind {}", raw[o]),
            }
        })?;
        let format = BakedTexelFormat::from_u8(raw[o + 1]).ok_or_else(|| {
            SceneBundleError::MalformedSection {
                section: "Textures",
                detail: format!("unknown texel format {}", raw[o + 1]),
            }
        })?;
        let mip_count = u16::from_le_bytes([raw[o + 2], raw[o + 3]]);
        if mip_count == 0 || mip_count > 12 {
            return Err(SceneBundleError::MalformedSection {
                section: "Textures",
                detail: format!("invalid mip_count {mip_count}"),
            });
        }
        let width = u16::from_le_bytes([raw[o + 4], raw[o + 5]]);
        let height = u16::from_le_bytes([raw[o + 6], raw[o + 7]]);
        let depth_or_slices = u16::from_le_bytes([raw[o + 8], raw[o + 9]]);
        let atlas_cols = raw[o + 10];
        let atlas_rows = raw[o + 11];
        let rel_data_offset = u32_at(o + 12);
        let total_texel_bytes = u32_at(o + 16);
        if (rel_data_offset as usize) % FBSCENE_ALIGNMENT != 0 {
            return Err(SceneBundleError::UnalignedOffset {
                offset: rel_data_offset as usize,
            });
        }
        let data_end = (rel_data_offset as usize)
            .checked_add(total_texel_bytes as usize)
            .ok_or_else(|| SceneBundleError::MalformedSection {
                section: "Textures",
                detail: "texel range overflow".to_string(),
            })?;
        if data_end > raw.len() {
            return Err(SceneBundleError::MalformedSection {
                section: "Textures",
                detail: "texel payload exceeds Textures section".to_string(),
            });
        }
        let mut mip_rel_offsets = [0u32; 12];
        let mut mip_byte_lens = [0u32; 12];
        for m in 0..12 {
            mip_rel_offsets[m] = u32_at(o + 20 + m * 4);
            mip_byte_lens[m] = u32_at(o + 68 + m * 4);
            if m < usize::from(mip_count) {
                let mend = (mip_rel_offsets[m] as usize).saturating_add(mip_byte_lens[m] as usize);
                if mend > total_texel_bytes as usize {
                    return Err(SceneBundleError::MalformedSection {
                        section: "Textures",
                        detail: format!("mip {m} out of texel bounds"),
                    });
                }
            }
        }
        out.push(BakedTextureDescriptor {
            kind,
            format,
            mip_count,
            width,
            height,
            depth_or_slices,
            atlas_cols,
            atlas_rows,
            rel_data_offset,
            total_texel_bytes,
            mip_rel_offsets,
            mip_byte_lens,
        });
    }
    Ok(out)
}
