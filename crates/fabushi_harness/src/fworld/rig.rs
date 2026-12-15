//! Dynamic rig animation evaluator for `FBWLD002` node tracks (continent blades, bullet train
//! cars, marine wildlife, boats, rotating slices) at `< 0.02 ms` per frame.

use super::camera_spline::{lerp3, mat4_from_trs_col_major, mat4_identity, quat_normalize, quat_slerp};
use super::codec::OwnedFWorld;
use super::format::{
    FWorldCameraKey, FWorldNodeKeyframe, FWorldNodeTrackHeader, NODE_TRACK_FLAG_GREAT_TURN,
    NODE_TRACK_FLAG_TRAIN,
};

impl OwnedFWorld {
    /// Evaluates every rig node (`0..num_nodes`, node `0` = static identity) at `t_secs`
    /// into column-major `4x4` transform matrices.
    ///
    /// When `turn_phase_override` is `Some(phase)` (`0.0..=1.0`), Great-Turn continent tracks
    /// evaluate at the tour timestamp corresponding to `phase` while vehicle/train tracks
    /// continue advancing smoothly at `t_secs`.
    pub fn evaluate_node_matrices(
        &self,
        t_secs: f32,
        turn_phase_override: Option<f32>,
    ) -> Vec<[f32; 16]> {
        let mut out = Vec::with_capacity(self.header().num_nodes.max(1) as usize);
        self.evaluate_node_matrices_into(t_secs, turn_phase_override, &mut out);
        out
    }

    /// Allocation-free variant of [`Self::evaluate_node_matrices`] that reuses `out` across
    /// 120Hz render frames.
    pub fn evaluate_node_matrices_into(
        &self,
        t_secs: f32,
        turn_phase_override: Option<f32>,
        out: &mut Vec<[f32; 16]>,
    ) {
        let num_nodes = self.header().num_nodes.max(1) as usize;
        out.clear();
        out.resize(num_nodes, mat4_identity());

        let tracks = self.node_track_headers();
        if tracks.is_empty() {
            return;
        }

        let duration = effective_tour_duration(self.header().tour_duration_secs, self.camera_keys());
        let base_t = wrap_time(t_secs, duration);
        let has_great_turn = self.header().has_great_turn();
        let any_explicit_turn_flag = tracks
            .iter()
            .any(|tr| (tr.flags & NODE_TRACK_FLAG_GREAT_TURN) != 0);
        let override_turn_t = turn_phase_override.map(|phase| {
            resolve_time_for_turn_phase(self.camera_keys(), duration, phase.clamp(0.0, 1.0))
        });

        let all_kfs = self.node_keyframes();
        for track in tracks {
            let node_idx = track.node_id as usize;
            if node_idx == 0 || node_idx >= num_nodes {
                continue;
            }
            let sample_t = match override_turn_t {
                Some(turn_t)
                    if is_great_turn_track(track, has_great_turn, any_explicit_turn_flag) =>
                {
                    turn_t
                }
                _ => base_t,
            };
            let start = track.key_offset as usize;
            let end = start + (track.key_count as usize);
            let kfs = &all_kfs[start..end];
            if let Some((pos, quat, scale)) = sample_track_keyframes(kfs, duration, sample_t) {
                out[node_idx] = mat4_from_trs_col_major(pos, quat, scale);
            }
        }
    }

    /// Evaluates the world TRS `(pos, quat, scale)` of a single dynamic node at `t_secs`.
    /// Useful for riding moving bullet-train cars or vehicles (`C` camera follow mode).
    pub fn sample_node_trs(
        &self,
        node_id: u32,
        t_secs: f32,
        turn_phase_override: Option<f32>,
    ) -> Option<([f32; 3], [f32; 4], [f32; 3])> {
        if node_id == 0 {
            return Some(([0.0; 3], [0.0, 0.0, 0.0, 1.0], [1.0; 3]));
        }
        let tracks = self.node_track_headers();
        let track = tracks.iter().find(|t| t.node_id == node_id)?;
        let duration = effective_tour_duration(self.header().tour_duration_secs, self.camera_keys());
        let has_great_turn = self.header().has_great_turn();
        let any_explicit_turn_flag = tracks
            .iter()
            .any(|tr| (tr.flags & NODE_TRACK_FLAG_GREAT_TURN) != 0);
        let sample_t = match turn_phase_override {
            Some(phase) if is_great_turn_track(track, has_great_turn, any_explicit_turn_flag) => {
                resolve_time_for_turn_phase(self.camera_keys(), duration, phase.clamp(0.0, 1.0))
            }
            _ => wrap_time(t_secs, duration),
        };
        let start = track.key_offset as usize;
        let end = start + (track.key_count as usize);
        sample_track_keyframes(&self.node_keyframes()[start..end], duration, sample_t)
    }

    /// Lists dynamic node IDs belonging to animated train/vehicle tracks (if present).
    pub fn train_node_ids(&self) -> Vec<u32> {
        let tracks = self.node_track_headers();
        let explicit: Vec<u32> = tracks
            .iter()
            .filter(|t| (t.flags & NODE_TRACK_FLAG_TRAIN) != 0 && t.node_id > 0)
            .map(|t| t.node_id)
            .collect();
        if !explicit.is_empty() {
            return explicit;
        }
        if !self.header().has_train() {
            return Vec::new();
        }
        // In `world-slices-xxl`, nodes 1..=8 are the 8 continent slices and nodes 9.. are train cars.
        let inferred: Vec<u32> = tracks
            .iter()
            .filter(|t| t.node_id >= 9 && (t.flags & NODE_TRACK_FLAG_GREAT_TURN) == 0)
            .map(|t| t.node_id)
            .collect();
        if !inferred.is_empty() {
            inferred
        } else {
            tracks
                .iter()
                .filter(|t| t.node_id > 0)
                .map(|t| t.node_id)
                .collect()
        }
    }
}

#[inline]
fn is_great_turn_track(
    track: &FWorldNodeTrackHeader,
    world_has_great_turn: bool,
    any_explicit_turn_flag: bool,
) -> bool {
    if (track.flags & NODE_TRACK_FLAG_GREAT_TURN) != 0 {
        return true;
    }
    if any_explicit_turn_flag || !world_has_great_turn {
        return false;
    }
    (track.flags & NODE_TRACK_FLAG_TRAIN) == 0 && (1..=8).contains(&track.node_id)
}

#[inline]
fn effective_tour_duration(tour_duration_secs: f32, camera_keys: &[FWorldCameraKey]) -> f32 {
    if tour_duration_secs.is_finite() && tour_duration_secs > 1e-4 {
        return tour_duration_secs;
    }
    if let Some(last) = camera_keys.last() {
        if last.t_secs.is_finite() && last.t_secs > 1e-4 {
            return last.t_secs;
        }
    }
    1.0
}

#[inline]
fn wrap_time(t_secs: f32, duration: f32) -> f32 {
    let clean = if t_secs.is_finite() { t_secs } else { 0.0 };
    clean.rem_euclid(duration)
}

/// Finds the tour timestamp whose `camera_keys.phase` best matches `target_phase` (`0.0..=1.0`).
fn resolve_time_for_turn_phase(
    camera_keys: &[FWorldCameraKey],
    duration: f32,
    target_phase: f32,
) -> f32 {
    if camera_keys.len() >= 2 {
        let mut min_p = f32::INFINITY;
        let mut max_p = f32::NEG_INFINITY;
        for k in camera_keys {
            if k.phase.is_finite() {
                min_p = min_p.min(k.phase);
                max_p = max_p.max(k.phase);
            }
        }
        if max_p - min_p > 0.05 {
            // Prefer exact crossing segment where phase spans `target_phase`.
            for win in camera_keys.windows(2) {
                let p0 = win[0].phase;
                let p1 = win[1].phase;
                let lo = p0.min(p1);
                let hi = p0.max(p1);
                if target_phase >= lo && target_phase <= hi {
                    let dp = p1 - p0;
                    if dp.abs() > 1e-5 {
                        let u = ((target_phase - p0) / dp).clamp(0.0, 1.0);
                        return win[0].t_secs + (win[1].t_secs - win[0].t_secs) * u;
                    }
                    return win[0].t_secs;
                }
            }
            // Otherwise snap to the closest phase keyframe.
            let mut best_t = camera_keys[0].t_secs;
            let mut best_err = f32::INFINITY;
            for k in camera_keys {
                let err = (k.phase - target_phase).abs();
                if err < best_err {
                    best_err = err;
                    best_t = k.t_secs;
                }
            }
            return best_t;
        }
    }
    target_phase * duration
}

/// Samples a sorted keyframe slice at wrapped time `t` with linear pos/scale and shortest-arc slerp.
fn sample_track_keyframes(
    kfs: &[FWorldNodeKeyframe],
    duration: f32,
    t: f32,
) -> Option<([f32; 3], [f32; 4], [f32; 3])> {
    if kfs.is_empty() {
        return None;
    }
    if kfs.len() == 1 {
        let k = &kfs[0];
        return Some((k.pos, quat_normalize(k.quat), k.scale));
    }

    let first = &kfs[0];
    let last = &kfs[kfs.len() - 1];

    let (k0, k1, alpha) = if t <= first.t_secs {
        let wrap_span = (duration - last.t_secs).max(0.0) + first.t_secs.max(0.0);
        if wrap_span > 1e-5 {
            let u = (((duration - last.t_secs).max(0.0) + t) / wrap_span).clamp(0.0, 1.0);
            (last, first, u)
        } else {
            (first, first, 0.0)
        }
    } else if t >= last.t_secs {
        let wrap_span = (duration - last.t_secs).max(0.0) + first.t_secs.max(0.0);
        if wrap_span > 1e-5 {
            let u = ((t - last.t_secs) / wrap_span).clamp(0.0, 1.0);
            (last, first, u)
        } else {
            (last, last, 0.0)
        }
    } else {
        let upper = kfs.partition_point(|k| k.t_secs <= t).clamp(1, kfs.len() - 1);
        let lo = upper - 1;
        let dt = kfs[upper].t_secs - kfs[lo].t_secs;
        let u = if dt > 1e-6 {
            ((t - kfs[lo].t_secs) / dt).clamp(0.0, 1.0)
        } else {
            0.0
        };
        (&kfs[lo], &kfs[upper], u)
    };

    let pos = lerp3(k0.pos, k1.pos, alpha);
    let quat = quat_slerp(k0.quat, k1.quat, alpha);
    let scale = lerp3(k0.scale, k1.scale, alpha);
    Some((pos, quat, scale))
}
