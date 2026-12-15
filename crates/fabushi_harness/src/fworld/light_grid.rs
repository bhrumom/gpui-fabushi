//! `O(1)` zero-allocation 3D spatial hash grid for querying the 4 nearest / highest-influence
//! point lights at any world position.

use std::collections::HashMap;
use std::ops::Range;

use super::format::FWorldLight;

/// Default spatial grid cell width in world units.
pub const DEFAULT_LIGHT_GRID_CELL_SIZE: f32 = 64.0;

/// Maximum per-axis cell span for a single light before it is promoted to the global list.
const MAX_LOCAL_CELL_SPAN: i32 = 2;

/// Immutable 3D spatial hash grid providing zero-allocation `O(1)` nearest-4 light queries.
#[derive(Debug, Clone)]
pub struct SpatialLightGrid {
    cell_size: f32,
    inv_cell_size: f32,
    lights: Vec<FWorldLight>,
    cells: HashMap<(i32, i32, i32), Range<usize>>,
    cell_indices: Vec<u32>,
    global_lights: Vec<u32>,
    fallback_top4: [FWorldLight; 4],
}

impl Default for SpatialLightGrid {
    fn default() -> Self {
        Self::from_lights(&[], DEFAULT_LIGHT_GRID_CELL_SIZE)
    }
}

impl SpatialLightGrid {
    /// Builds a uniform 3D spatial hash grid from `lights`.
    pub fn from_lights(lights: &[FWorldLight], cell_size: f32) -> Self {
        let cell_size = if cell_size.is_finite() && cell_size >= 1.0 {
            cell_size
        } else {
            DEFAULT_LIGHT_GRID_CELL_SIZE
        };
        let inv_cell_size = 1.0 / cell_size;
        let stored_lights = lights.to_vec();

        let mut temp_cells: HashMap<(i32, i32, i32), Vec<u32>> = HashMap::new();
        let mut global_lights = Vec::new();
        let mut ranked_all: Vec<(f32, u32)> = Vec::with_capacity(stored_lights.len());

        for (idx, light) in stored_lights.iter().enumerate() {
            if !light.intensity.is_finite() || light.intensity <= 0.0 {
                continue;
            }
            let light_idx = idx as u32;
            let radius = if light.radius.is_finite() && light.radius > 0.0 {
                light.radius
            } else {
                cell_size
            };
            ranked_all.push((light.intensity * radius.max(1.0), light_idx));

            let cx = (light.pos[0] * inv_cell_size).floor() as i32;
            let cy = (light.pos[1] * inv_cell_size).floor() as i32;
            let cz = (light.pos[2] * inv_cell_size).floor() as i32;
            let span = (radius * inv_cell_size).ceil() as i32;

            if span > MAX_LOCAL_CELL_SPAN {
                global_lights.push(light_idx);
            } else {
                let r = span.clamp(0, MAX_LOCAL_CELL_SPAN);
                for dx in -r..=r {
                    for dy in -r..=r {
                        for dz in -r..=r {
                            temp_cells
                                .entry((cx + dx, cy + dy, cz + dz))
                                .or_default()
                                .push(light_idx);
                        }
                    }
                }
            }
        }

        // Sort global lights strongest-first and cap global scan cost to keep queries O(1).
        global_lights.sort_by(|&a, &b| {
            let la = &stored_lights[a as usize];
            let lb = &stored_lights[b as usize];
            let sa = la.intensity * la.radius.max(1.0);
            let sb = lb.intensity * lb.radius.max(1.0);
            sb.total_cmp(&sa)
        });
        if global_lights.len() > 24 {
            global_lights.truncate(24);
        }

        // Flatten cell lists into a single contiguous index buffer for cache locality.
        let mut cells = HashMap::with_capacity(temp_cells.len());
        let mut cell_indices = Vec::new();
        for (coord, mut list) in temp_cells {
            if list.len() > 16 {
                list.sort_by(|&a, &b| {
                    let la = &stored_lights[a as usize];
                    let lb = &stored_lights[b as usize];
                    lb.intensity.total_cmp(&la.intensity)
                });
                list.truncate(16);
            }
            let start = cell_indices.len();
            cell_indices.extend_from_slice(&list);
            let end = cell_indices.len();
            cells.insert(coord, start..end);
        }

        ranked_all.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut fallback_top4 = [FWorldLight::zero(); 4];
        for (slot, (_, idx)) in ranked_all.iter().take(4).enumerate() {
            fallback_top4[slot] = stored_lights[*idx as usize];
        }

        Self {
            cell_size,
            inv_cell_size,
            lights: stored_lights,
            cells,
            cell_indices,
            global_lights,
            fallback_top4,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.lights.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.lights.is_empty()
    }

    #[inline]
    pub fn cell_size(&self) -> f32 {
        self.cell_size
    }

    #[inline]
    pub fn cell_count(&self) -> usize {
        self.cells.len()
    }

    /// Returns the 4 nearest / highest-influence lights around `pos` with zero heap allocations.
    pub fn query_nearest_4(&self, pos: [f32; 3]) -> [FWorldLight; 4] {
        if self.lights.is_empty() {
            return [FWorldLight::zero(); 4];
        }

        let mut best_idx = [u32::MAX; 4];
        let mut best_dist_sq = [f32::INFINITY; 4];

        let cx = (pos[0] * self.inv_cell_size).floor() as i32;
        let cy = (pos[1] * self.inv_cell_size).floor() as i32;
        let cz = (pos[2] * self.inv_cell_size).floor() as i32;

        // Check 3x3x3 cell neighborhood around `pos` (strictly O(1) bounded work).
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    if let Some(range) = self.cells.get(&(cx + dx, cy + dy, cz + dz)) {
                        for &light_idx in &self.cell_indices[range.clone()] {
                            consider_light(
                                &self.lights,
                                light_idx,
                                pos,
                                &mut best_idx,
                                &mut best_dist_sq,
                            );
                        }
                    }
                }
            }
        }

        // Include capped large-radius global lights.
        for &light_idx in &self.global_lights {
            consider_light(
                &self.lights,
                light_idx,
                pos,
                &mut best_idx,
                &mut best_dist_sq,
            );
        }

        // If fewer than 4 lights matched locally and total light table is small, do an exact scan.
        let found_count = best_idx.iter().filter(|&&id| id != u32::MAX).count();
        if found_count < 4 && self.lights.len() <= 32 {
            for idx in 0..self.lights.len() {
                if self.lights[idx].intensity > 0.0 {
                    consider_light(
                        &self.lights,
                        idx as u32,
                        pos,
                        &mut best_idx,
                        &mut best_dist_sq,
                    );
                }
            }
        }

        let mut out = [FWorldLight::zero(); 4];
        let mut written = 0usize;
        for &id in &best_idx {
            if id != u32::MAX {
                out[written] = self.lights[id as usize];
                written += 1;
            }
        }

        // Fill any remaining slots with precomputed strongest global fallback lights if distinct.
        if written < 4 && self.lights.len() > 32 {
            for fb in &self.fallback_top4 {
                if written >= 4 || fb.intensity <= 0.0 {
                    break;
                }
                let already = out[..written].iter().any(|existing| existing == fb);
                if !already {
                    out[written] = *fb;
                    written += 1;
                }
            }
        }

        out
    }
}

#[inline]
fn consider_light(
    lights: &[FWorldLight],
    light_idx: u32,
    pos: [f32; 3],
    best_idx: &mut [u32; 4],
    best_dist_sq: &mut [f32; 4],
) {
    for &existing in best_idx.iter() {
        if existing == light_idx {
            return;
        }
    }
    let l = &lights[light_idx as usize];
    let dx = l.pos[0] - pos[0];
    let dy = l.pos[1] - pos[1];
    let dz = l.pos[2] - pos[2];
    let dist_sq = dx * dx + dy * dy + dz * dz;
    if !dist_sq.is_finite() || dist_sq >= best_dist_sq[3] {
        return;
    }

    // Insert into sorted 4-element top list (ascending distance squared).
    let mut slot = 3usize;
    while slot > 0 && dist_sq < best_dist_sq[slot - 1] {
        best_dist_sq[slot] = best_dist_sq[slot - 1];
        best_idx[slot] = best_idx[slot - 1];
        slot -= 1;
    }
    best_dist_sq[slot] = dist_sq;
    best_idx[slot] = light_idx;
}
