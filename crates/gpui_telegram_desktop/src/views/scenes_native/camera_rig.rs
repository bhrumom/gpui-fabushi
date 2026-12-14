//! Interactive 120Hz 6DoF Camera Rig, Aboard-Bullet-Train Viaduct Mount, Great-Turn Animator,
//! Halton `(2, 3)` MetalFX Sub-Pixel Jitter, and Metal `[0, 1]` Gribb-Hartmann Frustum Builder.

use std::f32::consts::{FRAC_PI_2, PI};

use fabushi_harness::native_scene::{
    CameraPose, NativeSceneMetadata, PointLightSample, look_at_rh_quat, normalize_quat,
    world_slices_xxl_viaduct_track,
};

use super::ffi::{
    FRAME_FLAG_CAMERA_CUT_RESET, FRAME_FLAG_ENABLE_BLOOM, FRAME_FLAG_ENABLE_CLOUDS,
    FRAME_FLAG_ENABLE_METALFX, FRAME_FLAG_ENABLE_SSR, FRAME_FLAG_MATRIX_ROW_MAJOR,
    FabushiNativeFrameUniforms, FabushiNativePointLight,
};

/// Active camera control mode on the Native 3D stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NativeCameraMode {
    /// Guided Catmull-Rom + quaternion slerp camera tour synchronized with `VideoTwinHandoffController`.
    #[default]
    AutoTour,
    /// Interactive 6DoF flight (`WASD` + `QE` + `Shift` + pointer orbit/freelook + wheel zoom).
    FreeRoam6DoF,
    /// Mounted aboard the moving bullet train along the curved sky-bridge viaduct (`C` key).
    AboardBulletTrain,
}

/// Held movement key bitmask for smooth 120Hz 6DoF velocity integration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HeldMoveKeys {
    pub forward_w: bool,
    pub backward_s: bool,
    pub left_a: bool,
    pub right_d: bool,
    pub down_q: bool,
    pub up_e: bool,
    pub sprint_shift: bool,
}

impl HeldMoveKeys {
    pub fn any_active(self) -> bool {
        self.forward_w
            || self.backward_s
            || self.left_a
            || self.right_d
            || self.down_q
            || self.up_e
    }
}

/// Action recognized by [`Native3DCameraRig::handle_key_command`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraKeyCommandOutcome {
    Ignored,
    MovementUpdated,
    TriggeredGreatTurn,
    ToggledAboardTrain(bool),
    ResumedAutoTour,
    JumpedToBookmark(usize),
}

/// Stateful 6DoF / Auto-Tour / Bullet-Train camera controller and temporal matrix tracker.
#[derive(Debug, Clone)]
pub struct Native3DCameraRig {
    mode: NativeCameraMode,
    pose: CameraPose,
    yaw_rad: f32,
    pitch_rad: f32,
    held_keys: HeldMoveKeys,
    pointer_dragging: bool,
    last_pointer_xy: Option<(f32, f32)>,
    manual_turn_override: Option<f32>,
    manual_turn_target: f32,
    train_arc_s: f32,
    train_look_yaw_offset: f32,
    train_look_pitch_offset: f32,
    elapsed_time_secs: f32,
    frame_index: u32,
    near_plane: f32,
    far_plane: f32,
    lod0_max_dist: f32,
    lod1_max_dist: f32,
    prev_unjittered_view_proj: Option<[f32; 16]>,
    pending_camera_cut: bool,
}

impl Default for Native3DCameraRig {
    fn default() -> Self {
        Self::new()
    }
}

impl Native3DCameraRig {
    pub fn new() -> Self {
        let default_pose = CameraPose::default();
        let (yaw_rad, pitch_rad) = yaw_pitch_from_forward(default_pose.forward());
        Self {
            mode: NativeCameraMode::AutoTour,
            pose: default_pose,
            yaw_rad,
            pitch_rad,
            held_keys: HeldMoveKeys::default(),
            pointer_dragging: false,
            last_pointer_xy: None,
            manual_turn_override: None,
            manual_turn_target: 0.0,
            train_arc_s: 420.0,
            train_look_yaw_offset: 0.0,
            train_look_pitch_offset: -0.05,
            elapsed_time_secs: 0.0,
            frame_index: 0,
            near_plane: 1.2,
            far_plane: 9000.0,
            lod0_max_dist: 135.0,
            lod1_max_dist: 380.0,
            prev_unjittered_view_proj: None,
            pending_camera_cut: true,
        }
    }

    #[inline]
    pub fn mode(&self) -> NativeCameraMode {
        self.mode
    }

    #[inline]
    pub fn pose(&self) -> CameraPose {
        self.pose
    }

    #[inline]
    pub fn frame_index(&self) -> u32 {
        self.frame_index
    }

    #[inline]
    pub fn held_keys(&self) -> HeldMoveKeys {
        self.held_keys
    }

    /// Resets camera state when activating a new scene bundle.
    pub fn reset_for_scene(&mut self, initial_pose: CameraPose) {
        self.mode = NativeCameraMode::AutoTour;
        self.sync_from_tour_pose(initial_pose, true);
        self.held_keys = HeldMoveKeys::default();
        self.pointer_dragging = false;
        self.last_pointer_xy = None;
        self.manual_turn_override = None;
        self.manual_turn_target = initial_pose.turn_phase;
        self.train_arc_s = 420.0;
        self.train_look_yaw_offset = 0.0;
        self.train_look_pitch_offset = -0.05;
        self.frame_index = 0;
        self.prev_unjittered_view_proj = None;
        self.pending_camera_cut = true;
    }

    /// Synchronizes the camera rig to an exact `CameraTourSpline` pose (e.g. atomic handoff from
    /// `HardwareVideoTwin` or continuous `AutoTour` playback).
    pub fn sync_from_tour_pose(&mut self, mut synced_pose: CameraPose, is_camera_cut: bool) {
        if let Some(turn_ov) = self.manual_turn_override {
            synced_pose.turn_phase = turn_ov;
        }
        self.pose = synced_pose;
        let (yaw, pitch) = yaw_pitch_from_forward(synced_pose.forward());
        self.yaw_rad = yaw;
        self.pitch_rad = pitch;
        if is_camera_cut {
            self.pending_camera_cut = true;
            self.prev_unjittered_view_proj = None;
        }
    }

    /// Switches immediately into interactive 6DoF free-roam preserving the exact current pose (`Δpose == 0`).
    pub fn enter_free_roam(&mut self) {
        if self.mode == NativeCameraMode::AutoTour {
            let (yaw, pitch) = yaw_pitch_from_forward(self.pose.forward());
            self.yaw_rad = yaw;
            self.pitch_rad = pitch;
            self.mode = NativeCameraMode::FreeRoam6DoF;
        }
    }

    /// Handles key press/release for `WASD`, `QE`, `Shift`, `B` (Great-Turn), `C` (Aboard Train),
    /// `T` (Auto-Tour resume), and `'1'..='9'` bookmarks.
    pub fn handle_key_event(
        &mut self,
        key: &str,
        is_down: bool,
        shift_mod: bool,
        metadata: Option<&NativeSceneMetadata>,
    ) -> CameraKeyCommandOutcome {
        let lower = key.trim().to_ascii_lowercase();
        self.held_keys.sprint_shift = shift_mod;

        match lower.as_str() {
            "w" | "up" | "arrowup" => {
                self.held_keys.forward_w = is_down;
                if is_down {
                    self.enter_free_roam();
                }
                return CameraKeyCommandOutcome::MovementUpdated;
            }
            "s" | "down" | "arrowdown" => {
                self.held_keys.backward_s = is_down;
                if is_down {
                    self.enter_free_roam();
                }
                return CameraKeyCommandOutcome::MovementUpdated;
            }
            "a" | "left" | "arrowleft" => {
                self.held_keys.left_a = is_down;
                if is_down {
                    self.enter_free_roam();
                }
                return CameraKeyCommandOutcome::MovementUpdated;
            }
            "d" | "right" | "arrowright" => {
                self.held_keys.right_d = is_down;
                if is_down {
                    self.enter_free_roam();
                }
                return CameraKeyCommandOutcome::MovementUpdated;
            }
            "q" => {
                self.held_keys.down_q = is_down;
                if is_down {
                    self.enter_free_roam();
                }
                return CameraKeyCommandOutcome::MovementUpdated;
            }
            "e" | "space" => {
                self.held_keys.up_e = is_down;
                if is_down {
                    self.enter_free_roam();
                }
                return CameraKeyCommandOutcome::MovementUpdated;
            }
            "shift" => {
                self.held_keys.sprint_shift = is_down;
                return CameraKeyCommandOutcome::MovementUpdated;
            }
            _ => {}
        }

        if !is_down {
            return CameraKeyCommandOutcome::Ignored;
        }

        match lower.as_str() {
            "b" => {
                // Cycle Great-Turn: Upper World (0.0) -> Ocean Hub (0.5) -> Inverted World (1.0) -> Upper World (0.0)
                let cur = self.manual_turn_override.unwrap_or(self.pose.turn_phase);
                self.manual_turn_target = if cur < 0.25 {
                    0.5
                } else if cur < 0.75 {
                    1.0
                } else {
                    0.0
                };
                self.manual_turn_override = Some(cur);
                CameraKeyCommandOutcome::TriggeredGreatTurn
            }
            "c" => {
                if self.mode == NativeCameraMode::AboardBulletTrain {
                    self.mode = NativeCameraMode::FreeRoam6DoF;
                    let (yaw, pitch) = yaw_pitch_from_forward(self.pose.forward());
                    self.yaw_rad = yaw;
                    self.pitch_rad = pitch;
                    CameraKeyCommandOutcome::ToggledAboardTrain(false)
                } else {
                    self.mode = NativeCameraMode::AboardBulletTrain;
                    self.train_look_yaw_offset = 0.0;
                    self.train_look_pitch_offset = -0.04;
                    self.pending_camera_cut = true;
                    CameraKeyCommandOutcome::ToggledAboardTrain(true)
                }
            }
            "t" => {
                self.mode = NativeCameraMode::AutoTour;
                self.held_keys = HeldMoveKeys::default();
                self.manual_turn_override = None;
                self.pending_camera_cut = true;
                CameraKeyCommandOutcome::ResumedAutoTour
            }
            digit if digit.len() == 1 && digit.as_bytes()[0].is_ascii_digit() => {
                let d = (digit.as_bytes()[0] - b'0') as usize;
                if d >= 1 {
                    if let Some(meta) = metadata {
                        let idx = d - 1;
                        if let Some(bm) = meta.bookmarks.get(idx) {
                            self.mode = NativeCameraMode::FreeRoam6DoF;
                            self.pose.pos = [
                                bm.focus_pos[0],
                                bm.focus_pos[1] + 55.0,
                                bm.focus_pos[2] + 135.0,
                            ];
                            self.pose.quat =
                                look_at_rh_quat(self.pose.pos, bm.focus_pos, [0.0, 1.0, 0.0]);
                            let (yaw, pitch) = yaw_pitch_from_forward(self.pose.forward());
                            self.yaw_rad = yaw;
                            self.pitch_rad = pitch;
                            if bm.ring_layer > 0 {
                                self.manual_turn_target = 1.0;
                                self.manual_turn_override = Some(1.0);
                                self.pose.turn_phase = 1.0;
                            }
                            self.pending_camera_cut = true;
                            return CameraKeyCommandOutcome::JumpedToBookmark(idx);
                        }
                    }
                }
                CameraKeyCommandOutcome::Ignored
            }
            _ => CameraKeyCommandOutcome::Ignored,
        }
    }

    pub fn handle_pointer_down(&mut self, x: f32, y: f32) {
        self.pointer_dragging = true;
        self.last_pointer_xy = Some((x, y));
        if self.mode == NativeCameraMode::AutoTour {
            self.enter_free_roam();
        }
    }

    pub fn handle_pointer_move(&mut self, x: f32, y: f32) -> bool {
        if !self.pointer_dragging {
            return false;
        }
        let Some((px, py)) = self.last_pointer_xy.replace((x, y)) else {
            return false;
        };
        let dx = x - px;
        let dy = y - py;
        if !dx.is_finite() || !dy.is_finite() || (dx.abs() < 0.05 && dy.abs() < 0.05) {
            return false;
        }
        let sensitivity = 0.0034f32;
        match self.mode {
            NativeCameraMode::AboardBulletTrain => {
                self.train_look_yaw_offset =
                    (self.train_look_yaw_offset - dx * sensitivity).rem_euclid(2.0 * PI);
                self.train_look_pitch_offset = (self.train_look_pitch_offset - dy * sensitivity)
                    .clamp(-FRAC_PI_2 + 0.08, FRAC_PI_2 - 0.08);
            }
            NativeCameraMode::AutoTour | NativeCameraMode::FreeRoam6DoF => {
                self.enter_free_roam();
                self.yaw_rad = (self.yaw_rad - dx * sensitivity).rem_euclid(2.0 * PI);
                self.pitch_rad =
                    (self.pitch_rad - dy * sensitivity).clamp(-FRAC_PI_2 + 0.05, FRAC_PI_2 - 0.05);
                self.pose.quat = quat_from_yaw_pitch(self.yaw_rad, self.pitch_rad);
            }
        }
        true
    }

    pub fn handle_pointer_up(&mut self) {
        self.pointer_dragging = false;
        self.last_pointer_xy = None;
    }

    /// Applies mouse wheel / pinch zoom (dolly forward/back in 6DoF or FOV zoom aboard train).
    pub fn handle_wheel_zoom(&mut self, delta_y: f32) {
        if !delta_y.is_finite() || delta_y.abs() < 1e-4 {
            return;
        }
        if self.mode == NativeCameraMode::AutoTour {
            self.enter_free_roam();
        }
        match self.mode {
            NativeCameraMode::AboardBulletTrain => {
                self.pose.fov_deg = (self.pose.fov_deg - delta_y * 0.08).clamp(26.0, 92.0);
            }
            NativeCameraMode::FreeRoam6DoF | NativeCameraMode::AutoTour => {
                let fwd = self.pose.forward();
                let step = (delta_y * 1.45).clamp(-160.0, 160.0);
                self.pose.pos[0] += fwd[0] * step;
                self.pose.pos[1] += fwd[1] * step;
                self.pose.pos[2] += fwd[2] * step;
            }
        }
    }

    /// Steps 6DoF movement, Great-Turn phase animation, or Bullet-Train viaduct motion by `dt_secs`.
    pub fn step_simulation(&mut self, dt_secs: f32) {
        let dt = if dt_secs.is_finite() {
            dt_secs.clamp(0.0, 0.25)
        } else {
            1.0 / 120.0
        };
        self.elapsed_time_secs += dt;

        // Smooth Great-Turn phase interpolation when user pressed `B`.
        if let Some(cur) = self.manual_turn_override {
            let diff = self.manual_turn_target - cur;
            let next = if diff.abs() <= 0.002 {
                self.manual_turn_target
            } else {
                cur + diff * (dt * 2.8).min(1.0)
            };
            self.manual_turn_override = Some(next);
            self.pose.turn_phase = next;
        }

        match self.mode {
            NativeCameraMode::AutoTour => {}
            NativeCameraMode::FreeRoam6DoF => {
                let base_speed = if self.held_keys.sprint_shift {
                    340.0
                } else {
                    115.0
                };
                let fwd = self.pose.forward();
                let right = self.pose.right();
                let mut vel = [0.0f32; 3];
                if self.held_keys.forward_w {
                    vel[0] += fwd[0];
                    vel[1] += fwd[1];
                    vel[2] += fwd[2];
                }
                if self.held_keys.backward_s {
                    vel[0] -= fwd[0];
                    vel[1] -= fwd[1];
                    vel[2] -= fwd[2];
                }
                if self.held_keys.right_d {
                    vel[0] += right[0];
                    vel[1] += right[1];
                    vel[2] += right[2];
                }
                if self.held_keys.left_a {
                    vel[0] -= right[0];
                    vel[1] -= right[1];
                    vel[2] -= right[2];
                }
                if self.held_keys.up_e {
                    vel[1] += 1.0;
                }
                if self.held_keys.down_q {
                    vel[1] -= 1.0;
                }
                let vlen = (vel[0] * vel[0] + vel[1] * vel[1] + vel[2] * vel[2]).sqrt();
                if vlen > 1e-5 {
                    let scale = (base_speed * dt) / vlen;
                    self.pose.pos[0] += vel[0] * scale;
                    self.pose.pos[1] += vel[1] * scale;
                    self.pose.pos[2] += vel[2] * scale;
                }
                self.pose.quat = quat_from_yaw_pitch(self.yaw_rad, self.pitch_rad);
            }
            NativeCameraMode::AboardBulletTrain => {
                let train_speed = if self.held_keys.sprint_shift {
                    185.0
                } else {
                    92.0
                };
                self.train_arc_s += train_speed * dt;
                let (track_p0, _ang0) = world_slices_xxl_viaduct_track(self.train_arc_s);
                let (track_p1, _ang1) = world_slices_xxl_viaduct_track(self.train_arc_s + 6.0);
                // Elevated panoramic cabin mount slightly above the viaduct rail
                let eye = [track_p0[0] + 4.5, track_p0[1] + 11.0, track_p0[2]];
                let target = [track_p1[0] + 4.5, track_p1[1] + 10.5, track_p1[2]];
                let base_quat = look_at_rh_quat(eye, target, [0.0, 1.0, 0.0]);
                let offset_quat =
                    quat_from_yaw_pitch(self.train_look_yaw_offset, self.train_look_pitch_offset);
                self.pose.pos = eye;
                self.pose.quat = mul_quat(base_quat, offset_quat);
            }
        }
    }

    /// Builds the 592-byte 16-byte-aligned [`FabushiNativeFrameUniforms`] block for the current frame
    /// and updates temporal `prev_view_proj` history.
    pub fn build_frame_uniforms(
        &mut self,
        output_width: u32,
        output_height: u32,
        enable_metalfx_jitter: bool,
        metadata: Option<&NativeSceneMetadata>,
        nearest_lights: &[PointLightSample; 4],
    ) -> FabushiNativeFrameUniforms {
        let out_w = output_width.max(1) as f32;
        let out_h = output_height.max(1) as f32;
        let aspect = out_w / out_h;

        let unjittered_vp =
            self.pose
                .view_proj_metal_col_major(aspect, self.near_plane, self.far_plane);
        let frustum_planes = extract_metal_frustum_planes(&unjittered_vp);
        let inv_vp = invert_mat4_col_major(&unjittered_vp).unwrap_or(IDENTITY_MAT4);

        let (int_w, int_h) = if enable_metalfx_jitter {
            (
                (out_w * 0.67).floor().max(128.0),
                (out_h * 0.67).floor().max(128.0),
            )
        } else {
            (out_w, out_h)
        };

        let (jitter_px_x, jitter_px_y, view_proj) = if enable_metalfx_jitter {
            let phase = (self.frame_index % 16) + 1;
            let jx = halton_sequence(phase, 2) - 0.5;
            let jy = halton_sequence(phase, 3) - 0.5;
            let mut jittered_proj =
                self.pose
                    .proj_matrix_metal_col_major(aspect, self.near_plane, self.far_plane);
            // Offset NDC projection center by 2 * jitter_px / internal_dim
            jittered_proj[8] += (2.0 * jx) / int_w;
            jittered_proj[9] -= (2.0 * jy) / int_h;
            let view = self.pose.view_matrix_col_major();
            (jx, jy, mul_mat4_col_major(&jittered_proj, &view))
        } else {
            (0.0, 0.0, unjittered_vp)
        };

        let prev_vp = self.prev_unjittered_view_proj.unwrap_or(unjittered_vp);
        let is_cut = self.pending_camera_cut || self.prev_unjittered_view_proj.is_none();
        self.prev_unjittered_view_proj = Some(unjittered_vp);
        self.pending_camera_cut = false;

        let (sun_dir, sun_color, fog_density, water_y) = if let Some(meta) = metadata {
            let sd = normalize_vec3(meta.sun_direction);
            (sd, meta.sun_color_rgb, meta.fog_density, meta.water_level_y)
        } else {
            (
                normalize_vec3([0.42, 0.56, 0.71]),
                [1.35, 1.18, 0.98],
                0.00028,
                0.0,
            )
        };

        let mut flags = FRAME_FLAG_MATRIX_ROW_MAJOR
            | FRAME_FLAG_ENABLE_SSR
            | FRAME_FLAG_ENABLE_CLOUDS
            | FRAME_FLAG_ENABLE_BLOOM;
        if is_cut {
            flags |= FRAME_FLAG_CAMERA_CUT_RESET;
        }
        if enable_metalfx_jitter {
            flags |= FRAME_FLAG_ENABLE_METALFX;
        }

        let point_lights = [
            FabushiNativePointLight::from(nearest_lights[0]),
            FabushiNativePointLight::from(nearest_lights[1]),
            FabushiNativePointLight::from(nearest_lights[2]),
            FabushiNativePointLight::from(nearest_lights[3]),
        ];

        let current_frame_idx = self.frame_index;
        self.frame_index = self.frame_index.wrapping_add(1);

        FabushiNativeFrameUniforms {
            view_proj,
            unjittered_view_proj: unjittered_vp,
            prev_view_proj: prev_vp,
            inv_view_proj: inv_vp,
            frustum_planes,
            camera_pos_time: [
                self.pose.pos[0],
                self.pose.pos[1],
                self.pose.pos[2],
                self.elapsed_time_secs,
            ],
            sun_dir_elev: [sun_dir[0], sun_dir[1], sun_dir[2], sun_dir[1]],
            sun_color_turn: [
                sun_color[0],
                sun_color[1],
                sun_color[2],
                self.pose.turn_phase,
            ],
            fog_sky_params: [fog_density.max(0.0001), water_y, 520.0, 0.34],
            lod_jitter_params: [self.lod0_max_dist, self.lod1_max_dist, jitter_px_x, jitter_px_y],
            resolution_params: [int_w, int_h, out_w, out_h],
            point_lights,
            counts_flags: [0, 0, current_frame_idx, flags],
        }
    }
}

const IDENTITY_MAT4: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0, //
    0.0, 1.0, 0.0, 0.0, //
    0.0, 0.0, 1.0, 0.0, //
    0.0, 0.0, 0.0, 1.0,
];

/// Extracts 6 inward-pointing normalized Gribb-Hartmann frustum planes `[nx, ny, nz, d]`
/// for a column-major Metal `[0, 1]` NDC `ViewProj` matrix (`nx*x + ny*y + nz*z + d >= -radius`).
pub fn extract_metal_frustum_planes(vp: &[f32; 16]) -> [[f32; 4]; 6] {
    let row = |r: usize| -> [f32; 4] { [vp[r], vp[4 + r], vp[8 + r], vp[12 + r]] };
    let r0 = row(0);
    let r1 = row(1);
    let r2 = row(2);
    let r3 = row(3);

    let norm_plane = |p: [f32; 4]| -> [f32; 4] {
        let len = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt().max(1e-9);
        [p[0] / len, p[1] / len, p[2] / len, p[3] / len]
    };

    [
        // Left: w + x >= 0
        norm_plane([r3[0] + r0[0], r3[1] + r0[1], r3[2] + r0[2], r3[3] + r0[3]]),
        // Right: w - x >= 0
        norm_plane([r3[0] - r0[0], r3[1] - r0[1], r3[2] - r0[2], r3[3] - r0[3]]),
        // Bottom: w + y >= 0
        norm_plane([r3[0] + r1[0], r3[1] + r1[1], r3[2] + r1[2], r3[3] + r1[3]]),
        // Top: w - y >= 0
        norm_plane([r3[0] - r1[0], r3[1] - r1[1], r3[2] - r1[2], r3[3] - r1[3]]),
        // Near (Metal z_ndc >= 0): z >= 0
        norm_plane(r2),
        // Far (Metal z_ndc <= 1): w - z >= 0
        norm_plane([r3[0] - r2[0], r3[1] - r2[1], r3[2] - r2[2], r3[3] - r2[3]]),
    ]
}

/// Computes the analytical inverse of a column-major 4x4 matrix.
pub fn invert_mat4_col_major(m: &[f32; 16]) -> Option<[f32; 16]> {
    let mut inv = [0.0f32; 16];

    inv[0] = m[5] * m[10] * m[15] - m[5] * m[11] * m[14] - m[9] * m[6] * m[15]
        + m[9] * m[7] * m[14]
        + m[13] * m[6] * m[11]
        - m[13] * m[7] * m[10];
    inv[4] = -m[4] * m[10] * m[15] + m[4] * m[11] * m[14] + m[8] * m[6] * m[15]
        - m[8] * m[7] * m[14]
        - m[12] * m[6] * m[11]
        + m[12] * m[7] * m[10];
    inv[8] = m[4] * m[9] * m[15] - m[4] * m[11] * m[13] - m[8] * m[5] * m[15]
        + m[8] * m[7] * m[13]
        + m[12] * m[5] * m[11]
        - m[12] * m[7] * m[9];
    inv[12] = -m[4] * m[9] * m[14] + m[4] * m[10] * m[13] + m[8] * m[5] * m[14]
        - m[8] * m[6] * m[13]
        - m[12] * m[5] * m[10]
        + m[12] * m[6] * m[9];

    inv[1] = -m[1] * m[10] * m[15] + m[1] * m[11] * m[14] + m[9] * m[2] * m[15]
        - m[9] * m[3] * m[14]
        - m[13] * m[2] * m[11]
        + m[13] * m[3] * m[10];
    inv[5] = m[0] * m[10] * m[15] - m[0] * m[11] * m[14] - m[8] * m[2] * m[15]
        + m[8] * m[3] * m[14]
        + m[12] * m[2] * m[11]
        - m[12] * m[3] * m[10];
    inv[9] = -m[0] * m[9] * m[15] + m[0] * m[11] * m[13] + m[8] * m[1] * m[15]
        - m[8] * m[3] * m[13]
        - m[12] * m[1] * m[11]
        + m[12] * m[3] * m[9];
    inv[13] = m[0] * m[9] * m[14] - m[0] * m[10] * m[13] - m[8] * m[1] * m[14]
        + m[8] * m[2] * m[13]
        + m[12] * m[1] * m[10]
        - m[12] * m[2] * m[9];

    inv[2] = m[1] * m[6] * m[15] - m[1] * m[7] * m[14] - m[5] * m[2] * m[15]
        + m[5] * m[3] * m[14]
        + m[13] * m[2] * m[7]
        - m[13] * m[3] * m[6];
    inv[6] = -m[0] * m[6] * m[15] + m[0] * m[7] * m[14] + m[4] * m[2] * m[15]
        - m[4] * m[3] * m[14]
        - m[12] * m[2] * m[7]
        + m[12] * m[3] * m[6];
    inv[10] = m[0] * m[5] * m[15] - m[0] * m[7] * m[13] - m[4] * m[1] * m[15]
        + m[4] * m[3] * m[13]
        + m[12] * m[1] * m[7]
        - m[12] * m[3] * m[5];
    inv[14] = -m[0] * m[5] * m[14] + m[0] * m[6] * m[13] + m[4] * m[1] * m[14]
        - m[4] * m[2] * m[13]
        - m[12] * m[1] * m[6]
        + m[12] * m[2] * m[5];

    inv[3] = -m[1] * m[6] * m[11] + m[1] * m[7] * m[10] + m[5] * m[2] * m[11]
        - m[5] * m[3] * m[10]
        - m[9] * m[2] * m[7]
        + m[9] * m[3] * m[6];
    inv[7] = m[0] * m[6] * m[11] - m[0] * m[7] * m[10] - m[4] * m[2] * m[11]
        + m[4] * m[3] * m[10]
        + m[8] * m[2] * m[7]
        - m[8] * m[3] * m[6];
    inv[11] = -m[0] * m[5] * m[11] + m[0] * m[7] * m[9] + m[4] * m[1] * m[11]
        - m[4] * m[3] * m[9]
        - m[8] * m[1] * m[7]
        + m[8] * m[3] * m[5];
    inv[15] = m[0] * m[5] * m[10] - m[0] * m[6] * m[9] - m[4] * m[1] * m[10]
        + m[4] * m[2] * m[9]
        + m[8] * m[1] * m[6]
        - m[8] * m[2] * m[5];

    let det = m[0] * inv[0] + m[1] * inv[4] + m[2] * inv[8] + m[3] * inv[12];
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let inv_det = 1.0 / det;
    for slot in &mut inv {
        *slot *= inv_det;
    }
    Some(inv)
}

/// Low-discrepancy Halton sequence in `(0, 1)` for temporal AA / MetalFX jitter phases.
pub fn halton_sequence(mut index: u32, base: u32) -> f32 {
    let b = base.max(2) as f32;
    let mut f = 1.0f32;
    let mut r = 0.0f32;
    while index > 0 {
        f /= b;
        r += f * (index % base.max(2)) as f32;
        index /= base.max(2);
    }
    r
}

fn yaw_pitch_from_forward(fwd: [f32; 3]) -> (f32, f32) {
    let f = normalize_vec3(fwd);
    let pitch = f[1].clamp(-0.999, 0.999).asin();
    let yaw = (-f[0]).atan2(-f[2]).rem_euclid(2.0 * PI);
    (yaw, pitch)
}

fn quat_from_yaw_pitch(yaw: f32, pitch: f32) -> [f32; 4] {
    let (sy, cy) = (0.5 * yaw).sin_cos();
    let (sp, cp) = (0.5 * pitch).sin_cos();
    let q_yaw = [0.0, sy, 0.0, cy];
    let q_pitch = [sp, 0.0, 0.0, cp];
    mul_quat(q_yaw, q_pitch)
}

fn mul_quat(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    normalize_quat([
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ])
}

fn normalize_vec3(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if !l.is_finite() || l < 1e-8 {
        [0.0, 0.0, -1.0]
    } else {
        [v[0] / l, v[1] / l, v[2] / l]
    }
}

fn mul_mat4_col_major(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0f32;
            for k in 0..4 {
                sum += a[k * 4 + row] * b[col * 4 + k];
            }
            out[col * 4 + row] = sum;
        }
    }
    out
}
