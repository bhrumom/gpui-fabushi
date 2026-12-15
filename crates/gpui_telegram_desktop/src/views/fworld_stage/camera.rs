//! Interactive `.fworld` camera rig supporting Auto-Tour spline playback, instant click/drag
//! orbit, 6DoF `WASD`/`QE`/`Shift` free flight, scroll zoom, Great-Turn phase toggling (`B`),
//! moving bullet-train/vehicle riding (`C`), and landmark bookmark jumps (`1..9`).

use fabushi_harness::fworld::{CameraPose, OwnedFWorld, quat_normalize, quat_rotate_vec3};

/// Active camera control mode inside [`FWorldCameraController`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FWorldCameraMode {
    /// Guided cinematic tour spline sampled from `.fworld` keyframes.
    AutoTour,
    /// User-controlled click/drag orbit + 6DoF `WASD`/`QE`/`Shift` flight.
    FreeExplore,
    /// Riding a moving dynamic rig node (e.g. bullet train car or marine vehicle via `C`).
    RideNode { node_id: u32 },
}

/// Pressed movement keys for smooth 6DoF free-flight integration.
#[derive(Debug, Clone, Copy, Default)]
pub struct FWorldMoveKeys {
    pub forward: bool,
    pub backward: bool,
    pub left: bool,
    pub right: bool,
    pub up: bool,
    pub down: bool,
    pub boost: bool,
}

impl FWorldMoveKeys {
    pub fn any_pressed(&self) -> bool {
        self.forward || self.backward || self.left || self.right || self.up || self.down
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Stateful camera & tour playback controller for an active `.fworld`.
#[derive(Debug, Clone)]
pub struct FWorldCameraController {
    mode: FWorldCameraMode,
    tour_time_secs: f32,
    tour_paused: bool,
    // Free-explore camera pose (yaw in radians around +Y, pitch in radians)
    free_pos: [f32; 3],
    free_yaw: f32,
    free_pitch: f32,
    free_fov_deg: f32,
    // Ride-node look offset relative to moving node heading
    ride_yaw_offset: f32,
    ride_pitch_offset: f32,
    ride_index: usize,
    // Smooth Great-Turn phase override (`B` hotkey)
    turn_override_enabled: bool,
    turn_target_phase: f32,
    turn_current_phase: f32,
    // Smooth transition blend when jumping to a bookmark
    transition_elapsed: f32,
    transition_duration: f32,
    transition_start: Option<([f32; 3], f32, f32, f32)>,
    transition_goal: Option<([f32; 3], f32, f32, f32)>,
    // Movement key state
    move_keys: FWorldMoveKeys,
    // Camera cut flag to reset temporal reprojection / shadow cache
    pending_cut_reset: bool,
}

impl Default for FWorldCameraController {
    fn default() -> Self {
        Self::new()
    }
}

impl FWorldCameraController {
    pub fn new() -> Self {
        Self {
            mode: FWorldCameraMode::AutoTour,
            tour_time_secs: 0.0,
            tour_paused: false,
            free_pos: [0.0, 28.0, 85.0],
            free_yaw: 0.0,
            free_pitch: -0.25,
            free_fov_deg: 55.0,
            ride_yaw_offset: 0.0,
            ride_pitch_offset: -0.14,
            ride_index: 0,
            turn_override_enabled: false,
            turn_target_phase: 0.0,
            turn_current_phase: 0.0,
            transition_elapsed: 0.0,
            transition_duration: 0.0,
            transition_start: None,
            transition_goal: None,
            move_keys: FWorldMoveKeys::default(),
            pending_cut_reset: true,
        }
    }

    /// Resets controller to start of the newly active world's guided auto-tour.
    pub fn reset_for_world(&mut self, world: &OwnedFWorld) {
        self.mode = FWorldCameraMode::AutoTour;
        self.tour_time_secs = 0.0;
        self.tour_paused = false;
        self.ride_yaw_offset = 0.0;
        self.ride_pitch_offset = -0.14;
        self.ride_index = 0;
        self.turn_override_enabled = false;
        self.turn_target_phase = 0.0;
        self.turn_current_phase = 0.0;
        self.transition_start = None;
        self.transition_goal = None;
        self.move_keys.clear();
        self.pending_cut_reset = true;

        let initial = world.sample_camera_pose(0.0);
        self.sync_free_from_pose(initial);
    }

    #[inline]
    pub fn mode(&self) -> FWorldCameraMode {
        self.mode
    }

    #[inline]
    pub fn tour_time_secs(&self) -> f32 {
        self.tour_time_secs
    }

    #[inline]
    pub fn is_tour_paused(&self) -> bool {
        self.tour_paused
    }

    #[inline]
    pub fn is_great_turn_active(&self) -> bool {
        self.turn_override_enabled && self.turn_target_phase >= 0.5
    }

    #[inline]
    pub fn turn_phase_override(&self) -> Option<f32> {
        if self.turn_override_enabled {
            Some(self.turn_current_phase)
        } else {
            None
        }
    }

    /// Consumes the pending camera-cut flag (true after world swap, bookmark jump, or mode cut).
    pub fn take_cut_reset(&mut self) -> bool {
        let v = self.pending_cut_reset;
        self.pending_cut_reset = false;
        v
    }

    pub fn resume_auto_tour(&mut self) {
        self.mode = FWorldCameraMode::AutoTour;
        self.tour_paused = false;
        self.transition_start = None;
        self.transition_goal = None;
        self.move_keys.clear();
        self.pending_cut_reset = true;
    }

    pub fn restart_tour(&mut self, world: &OwnedFWorld) {
        self.reset_for_world(world);
    }

    pub fn toggle_pause(&mut self) {
        self.tour_paused = !self.tour_paused;
    }

    pub fn set_tour_time(&mut self, t_secs: f32) {
        if t_secs.is_finite() {
            self.tour_time_secs = t_secs.max(0.0);
            self.pending_cut_reset = true;
        }
    }

    /// Toggles Great-Turn dual-hemisphere phase override (`B` hotkey).
    pub fn toggle_great_turn(&mut self, world: &OwnedFWorld) -> bool {
        if !world.header().has_great_turn() && world.node_track_headers().is_empty() {
            return false;
        }
        if !self.turn_override_enabled {
            let current = world.sample_camera_pose(self.tour_time_secs).phase.clamp(0.0, 1.0);
            self.turn_current_phase = current;
            self.turn_target_phase = if current < 0.5 { 1.0 } else { 0.0 };
            self.turn_override_enabled = true;
        } else {
            self.turn_target_phase = if self.turn_target_phase < 0.5 { 1.0 } else { 0.0 };
        }
        true
    }

    /// Cycles riding available animated train/vehicle nodes (`C` hotkey), or exits back to tour.
    pub fn toggle_ride_train(&mut self, world: &OwnedFWorld) -> bool {
        let train_nodes = world.train_node_ids();
        if train_nodes.is_empty() {
            return false;
        }
        match self.mode {
            FWorldCameraMode::RideNode { .. } => {
                self.ride_index += 1;
                if self.ride_index >= train_nodes.len() {
                    self.ride_index = 0;
                    self.mode = FWorldCameraMode::AutoTour;
                } else {
                    self.mode = FWorldCameraMode::RideNode {
                        node_id: train_nodes[self.ride_index],
                    };
                }
            }
            _ => {
                self.ride_index = 0;
                self.ride_yaw_offset = 0.0;
                self.ride_pitch_offset = -0.12;
                self.mode = FWorldCameraMode::RideNode {
                    node_id: train_nodes[0],
                };
            }
        }
        self.pending_cut_reset = true;
        true
    }

    /// Jumps smoothly to landmark bookmark index `0..9` (`1..9` hotkeys).
    pub fn jump_to_bookmark(&mut self, world: &OwnedFWorld, index: usize) -> bool {
        let current = self.evaluate_pose(world);
        self.sync_free_from_pose(current);

        let bookmarks = &world.meta().bookmarks;
        if let Some(bm) = bookmarks.get(index) {
            let pose = if let Some(q) = bm.quat {
                CameraPose {
                    pos: bm.pos,
                    quat: quat_normalize(q),
                    fov_deg: bm.fov_deg.unwrap_or(55.0),
                    phase: current.phase,
                }
            } else if let Some(target) = bm.target {
                CameraPose::from_look_at(
                    bm.pos,
                    target,
                    [0.0, 1.0, 0.0],
                    bm.fov_deg.unwrap_or(55.0),
                    current.phase,
                )
            } else if bm.t_secs.is_finite() && bm.t_secs >= 0.0 {
                world.sample_camera_pose(bm.t_secs)
            } else {
                CameraPose::from_look_at(
                    bm.pos,
                    [0.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0],
                    bm.fov_deg.unwrap_or(55.0),
                    current.phase,
                )
            };
            let (goal_yaw, goal_pitch) = yaw_pitch_from_forward(pose.forward());
            self.begin_free_transition(pose.pos, goal_yaw, goal_pitch, pose.fov_deg);
            return true;
        }

        // Fallback: jump evenly across the world's real tour keyframes when bookmarks aren't listed.
        let dur = world.header().tour_duration_secs;
        if dur > 0.1 && index < 9 {
            let target_t = (index as f32 / 9.0) * dur;
            let pose = world.sample_camera_pose(target_t);
            let (goal_yaw, goal_pitch) = yaw_pitch_from_forward(pose.forward());
            self.tour_time_secs = target_t;
            self.begin_free_transition(pose.pos, goal_yaw, goal_pitch, pose.fov_deg);
            return true;
        }
        false
    }

    /// Handles click-drag orbit / look rotation (instantly takes over from Auto-Tour cleanly).
    pub fn on_mouse_drag(&mut self, world: &OwnedFWorld, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        const SENSITIVITY: f32 = 0.0045;
        match self.mode {
            FWorldCameraMode::RideNode { .. } => {
                self.ride_yaw_offset -= dx * SENSITIVITY;
                self.ride_pitch_offset =
                    (self.ride_pitch_offset - dy * SENSITIVITY).clamp(-1.15, 1.15);
            }
            FWorldCameraMode::AutoTour => {
                let pose = self.evaluate_pose(world);
                self.sync_free_from_pose(pose);
                self.mode = FWorldCameraMode::FreeExplore;
                self.transition_start = None;
                self.transition_goal = None;
                self.free_yaw -= dx * SENSITIVITY;
                self.free_pitch = (self.free_pitch - dy * SENSITIVITY).clamp(-1.48, 1.48);
            }
            FWorldCameraMode::FreeExplore => {
                self.transition_start = None;
                self.transition_goal = None;
                self.free_yaw -= dx * SENSITIVITY;
                self.free_pitch = (self.free_pitch - dy * SENSITIVITY).clamp(-1.48, 1.48);
            }
        }
    }

    /// Handles scroll-wheel dolly zoom along the active view direction.
    pub fn on_scroll_zoom(&mut self, world: &OwnedFWorld, delta_y: f32) {
        if !delta_y.is_finite() || delta_y.abs() < 1e-4 {
            return;
        }
        if matches!(self.mode, FWorldCameraMode::AutoTour) {
            let pose = self.evaluate_pose(world);
            self.sync_free_from_pose(pose);
            self.mode = FWorldCameraMode::FreeExplore;
        }
        self.transition_start = None;
        self.transition_goal = None;
        let pose = self.evaluate_pose(world);
        let fwd = pose.forward();
        let step = (delta_y * 0.22).clamp(-28.0, 28.0);
        self.free_pos[0] += fwd[0] * step;
        self.free_pos[1] += fwd[1] * step;
        self.free_pos[2] += fwd[2] * step;
    }

    /// Updates movement key state (`WASD`, `Q`/`E`, `Shift`); pressing any movement key
    /// immediately transitions into 6DoF free exploration from the current pose.
    pub fn set_move_key(&mut self, world: &OwnedFWorld, key: &str, pressed: bool) -> bool {
        let lower = key.trim().to_ascii_lowercase();
        let matched = match lower.as_str() {
            "w" | "arrowup" | "up" => {
                self.move_keys.forward = pressed;
                true
            }
            "s" | "arrowdown" | "down" => {
                self.move_keys.backward = pressed;
                true
            }
            "a" | "arrowleft" | "left" => {
                self.move_keys.left = pressed;
                true
            }
            "d" | "arrowright" | "right" => {
                self.move_keys.right = pressed;
                true
            }
            "e" => {
                self.move_keys.up = pressed;
                true
            }
            "q" => {
                self.move_keys.down = pressed;
                true
            }
            "shift" => {
                self.move_keys.boost = pressed;
                true
            }
            _ => false,
        };
        if matched && pressed && self.move_keys.any_pressed() && self.mode != FWorldCameraMode::FreeExplore {
            let pose = self.evaluate_pose(world);
            self.sync_free_from_pose(pose);
            self.mode = FWorldCameraMode::FreeExplore;
            self.transition_start = None;
            self.transition_goal = None;
        }
        matched
    }

    pub fn set_boost(&mut self, boost: bool) {
        self.move_keys.boost = boost;
    }

    /// Advances simulation time, smooth transitions, Great-Turn interpolation, and 6DoF flight.
    pub fn tick(&mut self, world: &OwnedFWorld, dt_secs: f32) {
        let dt = if dt_secs.is_finite() {
            dt_secs.clamp(0.0, 0.1)
        } else {
            0.016
        };

        if !self.tour_paused {
            let dur = world.header().tour_duration_secs;
            self.tour_time_secs += dt;
            if dur.is_finite() && dur > 1e-3 {
                self.tour_time_secs = self.tour_time_secs.rem_euclid(dur);
            }
        }

        // Smooth Great-Turn phase transition (`B` hotkey)
        if self.turn_override_enabled {
            let diff = self.turn_target_phase - self.turn_current_phase;
            let step = dt * 0.72;
            if diff.abs() <= step {
                self.turn_current_phase = self.turn_target_phase;
            } else {
                self.turn_current_phase += diff.signum() * step;
            }
        }

        // Smooth bookmark transition blend
        if let (Some(start), Some(goal)) = (self.transition_start, self.transition_goal) {
            self.transition_elapsed += dt;
            let raw_u = if self.transition_duration > 1e-4 {
                (self.transition_elapsed / self.transition_duration).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let u = raw_u * raw_u * (3.0 - 2.0 * raw_u);
            self.free_pos = [
                start.0[0] + (goal.0[0] - start.0[0]) * u,
                start.0[1] + (goal.0[1] - start.0[1]) * u,
                start.0[2] + (goal.0[2] - start.0[2]) * u,
            ];
            self.free_yaw = lerp_angle(start.1, goal.1, u);
            self.free_pitch = start.2 + (goal.2 - start.2) * u;
            self.free_fov_deg = start.3 + (goal.3 - start.3) * u;
            if raw_u >= 1.0 {
                self.transition_start = None;
                self.transition_goal = None;
            }
        }

        // 6DoF free-flight movement integration
        if self.mode == FWorldCameraMode::FreeExplore && self.move_keys.any_pressed() {
            let speed = if self.move_keys.boost { 115.0 } else { 38.0 };
            let step = speed * dt;
            let pose = self.free_pose(self.effective_phase(world));
            let fwd = pose.forward();
            let right = pose.right();
            let mut delta = [0.0f32; 3];
            if self.move_keys.forward {
                delta[0] += fwd[0];
                delta[1] += fwd[1];
                delta[2] += fwd[2];
            }
            if self.move_keys.backward {
                delta[0] -= fwd[0];
                delta[1] -= fwd[1];
                delta[2] -= fwd[2];
            }
            if self.move_keys.right {
                delta[0] += right[0];
                delta[1] += right[1];
                delta[2] += right[2];
            }
            if self.move_keys.left {
                delta[0] -= right[0];
                delta[1] -= right[1];
                delta[2] -= right[2];
            }
            if self.move_keys.up {
                delta[1] += 1.0;
            }
            if self.move_keys.down {
                delta[1] -= 1.0;
            }
            let len = (delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2]).sqrt();
            if len > 1e-4 {
                let scale = step / len;
                self.free_pos[0] += delta[0] * scale;
                self.free_pos[1] += delta[1] * scale;
                self.free_pos[2] += delta[2] * scale;
            }
        }
    }

    /// Evaluates the active [`CameraPose`] for rendering the current frame.
    pub fn evaluate_pose(&self, world: &OwnedFWorld) -> CameraPose {
        let phase = self.effective_phase(world);
        match self.mode {
            FWorldCameraMode::AutoTour => {
                let mut pose = world.sample_camera_pose(self.tour_time_secs);
                if self.turn_override_enabled {
                    pose.phase = self.turn_current_phase;
                }
                pose
            }
            FWorldCameraMode::FreeExplore => self.free_pose(phase),
            FWorldCameraMode::RideNode { node_id } => {
                self.evaluate_ride_pose(world, node_id, phase)
            }
        }
    }

    fn effective_phase(&self, world: &OwnedFWorld) -> f32 {
        if self.turn_override_enabled {
            self.turn_current_phase
        } else {
            world.sample_camera_pose(self.tour_time_secs).phase
        }
    }

    fn evaluate_ride_pose(&self, world: &OwnedFWorld, node_id: u32, phase: f32) -> CameraPose {
        let turn_ovr = self.turn_phase_override();
        let Some((pos, quat, _scale)) =
            world.sample_node_trs(node_id, self.tour_time_secs, turn_ovr)
        else {
            return world.sample_camera_pose(self.tour_time_secs);
        };

        // Estimate instantaneous velocity tangent so camera looks naturally along the track.
        let dt_probe = 0.25;
        let next_pos = world
            .sample_node_trs(node_id, self.tour_time_secs + dt_probe, turn_ovr)
            .map(|(p, _, _)| p)
            .unwrap_or(pos);
        let vel = [
            next_pos[0] - pos[0],
            next_pos[1] - pos[1],
            next_pos[2] - pos[2],
        ];
        let vel_len = (vel[0] * vel[0] + vel[1] * vel[1] + vel[2] * vel[2]).sqrt();
        let heading = if vel_len > 1e-3 {
            [vel[0] / vel_len, vel[1] / vel_len, vel[2] / vel_len]
        } else {
            quat_rotate_vec3(quat, [0.0, 0.0, -1.0])
        };

        // Adapt chase standoff to actual train-car scale (measured from adjacent train nodes).
        let train_ids = world.train_node_ids();
        let mut car_spacing = 12.0f32;
        if train_ids.len() >= 2 {
            let other_id = if train_ids[0] == node_id {
                train_ids[1]
            } else {
                train_ids[0]
            };
            if let Some((other_pos, _, _)) =
                world.sample_node_trs(other_id, self.tour_time_secs, turn_ovr)
            {
                let d = ((other_pos[0] - pos[0]).powi(2)
                    + (other_pos[1] - pos[1]).powi(2)
                    + (other_pos[2] - pos[2]).powi(2))
                .sqrt();
                if d.is_finite() && d > 2.0 && d < 200.0 {
                    car_spacing = d;
                }
            }
        }

        // Compute horizontal right perpendicular to heading (avoiding degeneracy on vertical loops).
        let mut side = [-heading[2], 0.0, heading[0]];
        let side_len = (side[0] * side[0] + side[2] * side[2]).sqrt();
        if side_len > 1e-3 {
            side[0] /= side_len;
            side[2] /= side_len;
        } else {
            side = [1.0, 0.0, 0.0];
        }

        // Sweeping panoramic side-elevated chase vantage framing the full train & viaduct.
        let cam_pos = [
            pos[0] - heading[0] * (car_spacing * 1.45) + side[0] * (car_spacing * 1.25),
            pos[1] - heading[1] * (car_spacing * 0.85) + car_spacing * 0.90,
            pos[2] - heading[2] * (car_spacing * 1.45) + side[2] * (car_spacing * 1.25),
        ];
        let look_at = [
            pos[0] + heading[0] * (car_spacing * 1.35),
            pos[1] + heading[1] * (car_spacing * 1.10),
            pos[2] + heading[2] * (car_spacing * 1.35),
        ];
        let base_dir = [
            look_at[0] - cam_pos[0],
            look_at[1] - cam_pos[1],
            look_at[2] - cam_pos[2],
        ];
        let base_len = (base_dir[0].powi(2) + base_dir[1].powi(2) + base_dir[2].powi(2))
            .sqrt()
            .max(1e-4);
        let base_fwd = [
            base_dir[0] / base_len,
            base_dir[1] / base_len,
            base_dir[2] / base_len,
        ];
        let (base_yaw, base_pitch) = yaw_pitch_from_forward(base_fwd);
        let yaw = base_yaw + self.ride_yaw_offset;
        let pitch = (base_pitch + self.ride_pitch_offset * 0.35).clamp(-1.35, 1.35);
        let cam_fwd = forward_from_yaw_pitch(yaw, pitch);
        let target = [
            cam_pos[0] + cam_fwd[0] * (car_spacing * 2.5),
            cam_pos[1] + cam_fwd[1] * (car_spacing * 2.5),
            cam_pos[2] + cam_fwd[2] * (car_spacing * 2.5),
        ];
        CameraPose::from_look_at(cam_pos, target, [0.0, 1.0, 0.0], 58.0, phase)
    }

    fn free_pose(&self, phase: f32) -> CameraPose {
        let fwd = forward_from_yaw_pitch(self.free_yaw, self.free_pitch);
        let target = [
            self.free_pos[0] + fwd[0] * 10.0,
            self.free_pos[1] + fwd[1] * 10.0,
            self.free_pos[2] + fwd[2] * 10.0,
        ];
        CameraPose::from_look_at(self.free_pos, target, [0.0, 1.0, 0.0], self.free_fov_deg, phase)
    }

    fn sync_free_from_pose(&mut self, pose: CameraPose) {
        self.free_pos = pose.pos;
        let (yaw, pitch) = yaw_pitch_from_forward(pose.forward());
        self.free_yaw = yaw;
        self.free_pitch = pitch;
        self.free_fov_deg = pose.fov_deg;
    }

    fn begin_free_transition(&mut self, pos: [f32; 3], yaw: f32, pitch: f32, fov_deg: f32) {
        self.mode = FWorldCameraMode::FreeExplore;
        self.transition_start = Some((self.free_pos, self.free_yaw, self.free_pitch, self.free_fov_deg));
        self.transition_goal = Some((pos, yaw, pitch, fov_deg));
        self.transition_elapsed = 0.0;
        self.transition_duration = 0.75;
        self.pending_cut_reset = true;
    }
}

#[inline]
fn yaw_pitch_from_forward(fwd: [f32; 3]) -> (f32, f32) {
    let yaw = (-fwd[0]).atan2(-fwd[2]);
    let pitch = fwd[1].clamp(-0.999, 0.999).asin();
    (yaw, pitch)
}

#[inline]
fn forward_from_yaw_pitch(yaw: f32, pitch: f32) -> [f32; 3] {
    let cp = pitch.cos();
    [-yaw.sin() * cp, pitch.sin(), -yaw.cos() * cp]
}

#[inline]
fn lerp_angle(a: f32, b: f32, u: f32) -> f32 {
    let mut diff = (b - a) % std::f32::consts::TAU;
    if diff > std::f32::consts::PI {
        diff -= std::f32::consts::TAU;
    } else if diff < -std::f32::consts::PI {
        diff += std::f32::consts::TAU;
    }
    a + diff * u
}

/// Exact general 4x4 column-major matrix inversion (`None` if singular).
pub fn mat4_invert_col_major(m: &[f32; 16]) -> Option<[f32; 16]> {
    let mut inv = [0.0f32; 16];

    inv[0] = m[5] * m[10] * m[15] - m[5] * m[11] * m[14] - m[9] * m[6] * m[15]
        + m[9] * m[7] * m[14] + m[13] * m[6] * m[11] - m[13] * m[7] * m[10];
    inv[4] = -m[4] * m[10] * m[15] + m[4] * m[11] * m[14] + m[8] * m[6] * m[15]
        - m[8] * m[7] * m[14] - m[12] * m[6] * m[11] + m[12] * m[7] * m[10];
    inv[8] = m[4] * m[9] * m[15] - m[4] * m[11] * m[13] - m[8] * m[5] * m[15]
        + m[8] * m[7] * m[13] + m[12] * m[5] * m[11] - m[12] * m[7] * m[9];
    inv[12] = -m[4] * m[9] * m[14] + m[4] * m[10] * m[13] + m[8] * m[5] * m[14]
        - m[8] * m[6] * m[13] - m[12] * m[5] * m[10] + m[12] * m[6] * m[9];

    inv[1] = -m[1] * m[10] * m[15] + m[1] * m[11] * m[14] + m[9] * m[2] * m[15]
        - m[9] * m[3] * m[14] - m[13] * m[2] * m[11] + m[13] * m[3] * m[10];
    inv[5] = m[0] * m[10] * m[15] - m[0] * m[11] * m[14] - m[8] * m[2] * m[15]
        + m[8] * m[3] * m[14] + m[12] * m[2] * m[11] - m[12] * m[3] * m[10];
    inv[9] = -m[0] * m[9] * m[15] + m[0] * m[11] * m[13] + m[8] * m[1] * m[15]
        - m[8] * m[3] * m[13] - m[12] * m[1] * m[11] + m[12] * m[3] * m[9];
    inv[13] = m[0] * m[9] * m[14] - m[0] * m[10] * m[13] - m[8] * m[1] * m[14]
        + m[8] * m[2] * m[13] + m[12] * m[1] * m[10] - m[12] * m[2] * m[9];

    inv[2] = m[1] * m[6] * m[15] - m[1] * m[7] * m[14] - m[5] * m[2] * m[15]
        + m[5] * m[3] * m[14] + m[13] * m[2] * m[7] - m[13] * m[3] * m[6];
    inv[6] = -m[0] * m[6] * m[15] + m[0] * m[7] * m[14] + m[4] * m[2] * m[15]
        - m[4] * m[3] * m[14] - m[12] * m[2] * m[7] + m[12] * m[3] * m[6];
    inv[10] = m[0] * m[5] * m[15] - m[0] * m[7] * m[13] - m[4] * m[1] * m[15]
        + m[4] * m[3] * m[13] + m[12] * m[1] * m[7] - m[12] * m[3] * m[5];
    inv[14] = -m[0] * m[5] * m[14] + m[0] * m[6] * m[13] + m[4] * m[1] * m[14]
        - m[4] * m[2] * m[13] - m[12] * m[1] * m[6] + m[12] * m[2] * m[5];

    inv[3] = -m[1] * m[6] * m[11] + m[1] * m[7] * m[10] + m[5] * m[2] * m[11]
        - m[5] * m[3] * m[10] - m[9] * m[2] * m[7] + m[9] * m[3] * m[6];
    inv[7] = m[0] * m[6] * m[11] - m[0] * m[7] * m[10] - m[4] * m[2] * m[11]
        + m[4] * m[3] * m[10] + m[8] * m[2] * m[7] - m[8] * m[3] * m[6];
    inv[11] = -m[0] * m[5] * m[11] + m[0] * m[7] * m[9] + m[4] * m[1] * m[11]
        - m[4] * m[3] * m[9] - m[8] * m[1] * m[7] + m[8] * m[3] * m[5];
    inv[15] = m[0] * m[5] * m[10] - m[0] * m[6] * m[9] - m[4] * m[1] * m[10]
        + m[4] * m[2] * m[9] + m[8] * m[1] * m[6] - m[8] * m[2] * m[5];

    let det = m[0] * inv[0] + m[1] * inv[4] + m[2] * inv[8] + m[3] * inv[12];
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let inv_det = 1.0 / det;
    for v in &mut inv {
        *v *= inv_det;
    }
    Some(inv)
}
