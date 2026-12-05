//! Pure-Rust `CrewPile` choreography, film recorder, and reduced-motion summary.

use super::bot_engine_pose::Mulberry32;
use super::crew_pile_physics::*;

#[derive(Debug, Clone)]
struct TrackRecorder {
    frames: Vec<(f64, String)>,
    held: Option<(f64, String)>,
}

impl TrackRecorder {
    fn new() -> Self {
        Self {
            frames: Vec::new(),
            held: None,
        }
    }

    fn add(&mut self, at: f64, value: String) {
        if self.frames.last().is_some_and(|(_, prev)| *prev == value) {
            self.held = Some((at, value));
            return;
        }
        if let Some(held) = self.held.take() {
            self.frames.push(held);
        }
        self.frames.push((at, value));
    }

    fn keyframes(&self, length: f64) -> Vec<CrewKeyframe> {
        let mut all = self.frames.clone();
        if let Some((last_at, last_val)) = all.last().cloned()
            && last_at < length
        {
            all.push((length, last_val));
        }
        all.into_iter()
            .map(|(at, transform)| CrewKeyframe {
                offset: if length > 0.0 {
                    (at / length).min(1.0)
                } else {
                    1.0
                },
                transform,
            })
            .collect()
    }
}

#[derive(Debug, Clone)]
struct ReelRecorder {
    plushes: Vec<TrackRecorder>,
    squashes: Vec<TrackRecorder>,
    faces: Vec<CrewFaceCue>,
    shown: Vec<CrewFace>,
}

impl ReelRecorder {
    fn new(bodies: &[CrewBody]) -> Self {
        Self {
            plushes: (0..bodies.len()).map(|_| TrackRecorder::new()).collect(),
            squashes: (0..bodies.len()).map(|_| TrackRecorder::new()).collect(),
            faces: Vec::new(),
            shown: bodies.iter().map(|b| b.face).collect(),
        }
    }

    fn add(&mut self, at: f64, poses: &[CrewPose], bodies: &[CrewBody]) {
        for (idx, pose) in poses.iter().enumerate() {
            if let Some(track) = self.plushes.get_mut(idx) {
                track.add(at, pose.plush_transform());
            }
            if let Some(track) = self.squashes.get_mut(idx) {
                track.add(at, pose.squash_transform());
            }
        }
        self.cue(at, bodies);
    }

    fn cue(&mut self, at: f64, bodies: &[CrewBody]) {
        for (idx, body) in bodies.iter().enumerate() {
            if let Some(shown) = self.shown.get_mut(idx)
                && body.face != *shown
            {
                *shown = body.face;
                self.faces.push(CrewFaceCue {
                    at,
                    index: idx,
                    face: body.face,
                });
            }
        }
    }

    fn into_reel(self, length: f64) -> CrewReel {
        CrewReel {
            length,
            plushes: self
                .plushes
                .into_iter()
                .map(|t| t.keyframes(length))
                .collect(),
            squashes: self
                .squashes
                .into_iter()
                .map(|t| t.keyframes(length))
                .collect(),
            faces: self.faces,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum ScheduledCrewEvent {
    SetFaceState {
        at: f64,
        body_index: usize,
        state: CrewFaceState,
    },
    LaunchExit {
        at: f64,
        body_index: usize,
        reach: f64,
    },
}

impl ScheduledCrewEvent {
    fn at(self) -> f64 {
        match self {
            Self::SetFaceState { at, .. } | Self::LaunchExit { at, .. } => at,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CrewPile {
    pub crew: Vec<CrewMember>,
    pub bodies: Vec<CrewBody>,
    pub reduced: bool,
    pub pit: CrewPit,
    phase: CrewPilePhase,
    seed: u32,
    room: CrewRoom,
    recorded: Option<CrewFilm>,
    time: f64,
    carry: f64,
    exit_started_at: f64,
    exit_delay_ms: f64,
    rush_rate: f64,
    rush_until_exit: bool,
    events: Vec<ScheduledCrewEvent>,
}

impl CrewPile {
    pub fn new(seed: u32, reduced: bool, room: CrewRoom) -> Self {
        let mut pile = Self {
            crew: Vec::new(),
            bodies: Vec::new(),
            reduced,
            pit: pit_for(room, None),
            phase: if reduced {
                CrewPilePhase::Live
            } else {
                CrewPilePhase::Intro
            },
            seed,
            room,
            recorded: None,
            time: 0.0,
            carry: 0.0,
            exit_started_at: -1.0,
            exit_delay_ms: 0.0,
            rush_rate: 1.0,
            rush_until_exit: false,
            events: Vec::new(),
        };
        pile.build();
        pile
    }

    pub fn new_default(seed: u32, reduced: bool) -> Self {
        Self::new(seed, reduced, DEFAULT_ROOM)
    }

    pub fn phase(&self) -> CrewPilePhase {
        self.phase
    }

    pub fn time(&self) -> f64 {
        self.time
    }

    fn build(&mut self) {
        self.time = 0.0;
        self.carry = 0.0;
        self.exit_started_at = -1.0;
        self.exit_delay_ms = 0.0;
        self.rush_rate = 1.0;
        self.rush_until_exit = false;
        self.events.clear();
        let mut rng = Mulberry32::new(self.seed);
        self.crew = create_crew(&mut rng, self.pit);
        self.bodies = self
            .crew
            .iter()
            .cloned()
            .enumerate()
            .map(|(idx, member)| create_body(member, idx, self.reduced, self.pit))
            .collect();

        if self.reduced {
            let end = self.last_drop_at() + 1.5;
            while self.time < end {
                self.advance(STEP * 60.0);
            }
            for body in &mut self.bodies {
                body.squash = 0.0;
                body.squash_speed = 0.0;
                body.tilt = 0.0;
                body.tilt_speed = 0.0;
                body.last_x = body.x;
                body.last_y = body.y;
                body.last_tilt = 0.0;
                body.face = CrewFace {
                    state: CrewFaceState::Idle,
                    happy: false,
                };
            }
            self.events.clear();
            self.phase = CrewPilePhase::Live;
        }
    }

    pub fn fit(&mut self, room: CrewRoom) -> bool {
        if self.recorded.is_some() || room.width <= 0.0 || room.height <= 0.0 {
            return false;
        }
        if (room.width - self.room.width).abs() < 1.0
            && (room.height - self.room.height).abs() < 1.0
        {
            return false;
        }
        self.room = room;
        self.pit = pit_for(room, None);
        self.build();
        true
    }

    pub fn step(&mut self, dt_sec: f64) {
        if dt_sec <= 0.0 || self.reduced {
            return;
        }
        let effective_dt = if self.rush_until_exit {
            dt_sec * self.rush_rate
        } else {
            dt_sec
        };
        self.advance(effective_dt);
        if self.phase == CrewPilePhase::Intro && self.settled() {
            self.phase = CrewPilePhase::Live;
        }
        if self.rush_until_exit && self.phase == CrewPilePhase::Live {
            self.rush_until_exit = false;
            self.rush_rate = 1.0;
            self.start_exit_now();
        }
    }

    pub fn start_faces(&self) -> Vec<CrewFace> {
        if let Some(film) = &self.recorded {
            film.faces.clone()
        } else {
            self.bodies.iter().map(|b| b.face).collect()
        }
    }

    pub fn reduced_motion_summary(&self) -> CrewReducedMotionSummary {
        let max_squash = self
            .bodies
            .iter()
            .map(|b| b.squash.abs())
            .fold(0.0_f64, f64::max);
        let max_tilt = self
            .bodies
            .iter()
            .map(|b| b.tilt.abs())
            .fold(0.0_f64, f64::max);
        let all_faces_idle = self
            .bodies
            .iter()
            .all(|b| b.face.state == CrewFaceState::Idle && !b.face.happy);
        CrewReducedMotionSummary {
            max_squash,
            max_tilt,
            all_faces_idle,
        }
    }

    fn last_drop_at(&self) -> f64 {
        self.crew.last().map_or(0.0, |m| m.drop_at)
    }

    fn spacing(&self, step: f64, total: f64) -> f64 {
        let count = self.crew.len().max(1) as f64;
        step.min(total / count)
    }

    pub fn exit_length(&self) -> f64 {
        let n = self.crew.len().saturating_sub(1) as f64;
        n * self.spacing(EXIT_STAGGER, EXIT_SPREAD) + EXIT_AFTER
    }

    pub fn is_finished(&self) -> bool {
        self.phase == CrewPilePhase::Exit && self.time > self.exit_started_at + self.exit_length()
    }
}

impl CrewPile {
    pub fn poses(&self) -> Vec<CrewPose> {
        let blend = if self.reduced {
            1.0
        } else {
            (self.carry / STEP).clamp(0.0, 1.0)
        };
        self.bodies
            .iter()
            .map(|body| {
                let x = body.last_x + (body.x - body.last_x) * blend;
                let y = body.last_y + (body.y - body.last_y) * blend;
                let tilt = if self.reduced {
                    0.0
                } else {
                    body.last_tilt + (body.tilt - body.last_tilt) * blend
                };
                let squash = if self.reduced { 0.0 } else { body.squash };
                CrewPose {
                    x: x - body.member.size / 2.0,
                    y: y - body.member.size * body.member.cy,
                    tilt,
                    scale: 1.0,
                    squash_x: 1.0 + squash * 0.6,
                    squash_y: 1.0 - squash,
                }
            })
            .collect()
    }

    pub fn poses_at(&self, elapsed_sec: f64) -> Vec<CrewPose> {
        let base = self.poses();
        if self.reduced || elapsed_sec < self.last_drop_at() {
            return base;
        }
        base.into_iter()
            .enumerate()
            .map(|(index, mut pose)| {
                let phase = self.bodies.get(index).map_or(0.0, |b| b.breathe_phase);
                let angle = (std::f64::consts::TAU * elapsed_sec) / BREATHE_PERIOD + phase;
                let breath = BREATHE_AMOUNT * angle.sin();
                pose.squash_x *= 1.0 - breath / 2.0;
                pose.squash_y *= 1.0 + breath;
                pose
            })
            .collect()
    }

    pub fn film(&mut self) -> CrewFilm {
        if let Some(existing) = &self.recorded {
            return existing.clone();
        }
        let faces: Vec<CrewFace> = self.bodies.iter().map(|b| b.face).collect();
        let mut intro = ReelRecorder::new(&self.bodies);
        if !self.reduced {
            intro.add(0.0, &self.poses(), &self.bodies);
            while self.phase == CrewPilePhase::Intro && self.time < FILM_LIMIT {
                self.advance(FILM_FRAME);
                if self.settled() {
                    self.phase = CrewPilePhase::Live;
                }
                intro.add(self.time, &self.poses(), &self.bodies);
            }
        }
        let intro_length = self.time;
        let rest: Vec<CrewRestPose> = self
            .poses()
            .iter()
            .map(|pose| CrewRestPose {
                plush: pose.plush_transform(),
                squash: pose.squash_transform(),
            })
            .collect();

        let mut pending = std::mem::take(&mut self.events);
        pending.sort_by(|a, b| a.at().total_cmp(&b.at()));
        for ev in pending {
            let at = ev.at();
            self.run_scheduled_event(ev);
            intro.cue(at, &self.bodies);
        }

        let mut exit = ReelRecorder::new(&self.bodies);
        let exit_from = self.time;
        if !self.reduced {
            self.phase = CrewPilePhase::Live;
            self.start_exit_now();
            exit.add(0.0, &self.poses(), &self.bodies);
            while !self.is_finished() && (self.time - exit_from) < FILM_LIMIT {
                self.advance(FILM_FRAME);
                exit.add(self.time - exit_from, &self.poses(), &self.bodies);
            }
        }

        let recorded = CrewFilm {
            faces,
            intro: intro.into_reel(intro_length),
            exit: exit.into_reel(self.time - exit_from),
            rest,
            breathe: CrewBreatheSpec {
                from: if self.reduced {
                    0.0
                } else {
                    self.last_drop_at().min(intro_length)
                },
                period: BREATHE_PERIOD,
                amount: BREATHE_AMOUNT,
                phases: self.bodies.iter().map(|b| b.breathe_phase).collect(),
            },
            rush: CrewRushSpec {
                rate: RUSH_RATE,
                time: RUSH_TIME,
            },
        };
        self.recorded = Some(recorded.clone());
        recorded
    }

    pub fn start_exit_now(&mut self) {
        self.phase = CrewPilePhase::Exit;
        self.exit_started_at = self.time;
        let stagger = self.spacing(EXIT_STAGGER, EXIT_SPREAD);
        let reach = (self.pit.width / 620.0).max(1.0);

        let mut order: Vec<(usize, f64)> = self
            .bodies
            .iter()
            .enumerate()
            .map(|(idx, b)| (idx, b.y))
            .collect();
        order.sort_by(|a, b| a.1.total_cmp(&b.1));

        let mut rank_for = vec![0usize; self.bodies.len()];
        for (rank, (body_idx, _)) in order.into_iter().enumerate() {
            if let Some(slot) = rank_for.get_mut(body_idx) {
                *slot = rank;
            }
        }

        for (index, body) in self.bodies.iter_mut().enumerate() {
            wake(body);
            if body.member.reacts {
                body.face.happy = true;
            }
            body.pinned = true;
            body.vx = 0.0;
            body.vy = 0.0;
            let delay = (rank_for[index] as f64) * stagger;
            self.events.push(ScheduledCrewEvent::LaunchExit {
                at: self.time + delay,
                body_index: index,
                reach,
            });
        }
    }

    pub fn hop_out(&mut self) -> CrewHop {
        if self.reduced {
            return CrewHop {
                delay_ms: 0.0,
                length_ms: 0.0,
            };
        }
        let exit_len_ms = self.exit_length() * 1000.0;
        if self.phase == CrewPilePhase::Exit {
            return CrewHop {
                delay_ms: self.exit_delay_ms,
                length_ms: exit_len_ms,
            };
        }
        for body in &mut self.bodies {
            if body.member.reacts {
                body.face.happy = true;
            }
        }
        if self.phase == CrewPilePhase::Intro && !self.settled() {
            let intro_end = self.last_drop_at() + SETTLE_AFTER;
            let left = (intro_end - self.time).max(0.0);
            if left > 0.0 {
                let rate = RUSH_RATE.max(left / RUSH_TIME);
                self.rush_rate = rate;
                self.rush_until_exit = true;
                self.exit_delay_ms = (left / rate) * 1000.0;
                return CrewHop {
                    delay_ms: self.exit_delay_ms,
                    length_ms: exit_len_ms,
                };
            }
        }
        self.exit_delay_ms = 0.0;
        self.start_exit_now();
        CrewHop {
            delay_ms: 0.0,
            length_ms: exit_len_ms,
        }
    }
}

impl CrewPile {
    pub fn hit_test_body(&self, pit_x: f64, pit_y: f64) -> Option<usize> {
        let mut best: Option<(usize, f64)> = None;
        for (idx, body) in self.bodies.iter().enumerate() {
            if !body.active {
                continue;
            }
            let dist = (body.x - pit_x).hypot(body.y - pit_y);
            if dist <= body.radius * 1.15 && best.is_none_or(|(_, prev_dist)| dist < prev_dist) {
                best = Some((idx, dist));
            }
        }
        best.map(|(idx, _)| idx)
    }

    pub fn pointer_drag(
        &mut self,
        index: Option<usize>,
        pit_x: f64,
        pit_y: f64,
        dt_sec: f64,
    ) -> Option<usize> {
        if self.reduced {
            return None;
        }
        let target_idx = index.or_else(|| self.hit_test_body(pit_x, pit_y))?;
        let pit = self.pit;
        let body = self.bodies.get_mut(target_idx)?;
        wake(body);
        body.active = true;
        body.pinned = true;
        let clamped_x = pit_x.clamp(body.radius, (pit.width - body.radius).max(body.radius));
        let clamped_y = pit_y.min(pit.floor - body.radius);
        let safe_dt = dt_sec.max(STEP);
        body.vx = ((clamped_x - body.x) / safe_dt).clamp(-3600.0, 3600.0);
        body.vy = ((clamped_y - body.y) / safe_dt).clamp(-3600.0, 3600.0);
        body.last_x = body.x;
        body.last_y = body.y;
        body.x = clamped_x;
        body.y = clamped_y;
        if body.member.reacts && body.vx.hypot(body.vy) > STARTLE_SPEED {
            body.face.state = CrewFaceState::Wide;
        }
        Some(target_idx)
    }

    pub fn pointer_release(&mut self, index: usize, throw_vx: Option<f64>, throw_vy: Option<f64>) {
        if self.reduced {
            return;
        }
        let time_now = self.time;
        let mut schedule_idle = false;
        if let Some(body) = self.bodies.get_mut(index) {
            body.pinned = false;
            wake(body);
            if let Some(vx) = throw_vx {
                body.vx = vx.clamp(-3600.0, 3600.0);
            }
            if let Some(vy) = throw_vy {
                body.vy = vy.clamp(-3600.0, 3600.0);
            }
            body.tilt_speed += body.vx * TILT_KICK * 0.25;
            if body.member.reacts && body.vx.hypot(body.vy) > STARTLE_SPEED {
                body.face.state = CrewFaceState::Wide;
                schedule_idle = true;
            }
        }
        if schedule_idle {
            self.events.push(ScheduledCrewEvent::SetFaceState {
                at: time_now + 0.35,
                body_index: index,
                state: CrewFaceState::Idle,
            });
        }
    }

    pub fn pointer_repel(&mut self, pit_x: f64, pit_y: f64, radius: f64, strength: f64) {
        if self.reduced || radius <= 0.0 || strength <= 0.0 {
            return;
        }
        let time_now = self.time;
        let mut startled = Vec::new();
        for (idx, body) in self.bodies.iter_mut().enumerate() {
            if !body.active || body.pinned {
                continue;
            }
            let dx = body.x - pit_x;
            let dy = body.y - pit_y;
            let reach = radius + body.radius;
            let dist = dx.hypot(dy);
            if dist >= reach {
                continue;
            }
            wake(body);
            let (nx, ny) = if dist > 1e-4 {
                (dx / dist, dy / dist)
            } else {
                (0.0, -1.0)
            };
            let factor = 1.0 - (dist / reach);
            let kick = strength * factor;
            body.vx = (body.vx + nx * kick).clamp(-3600.0, 3600.0);
            body.vy = (body.vy + ny * kick).clamp(-3600.0, 3600.0);
            body.squash_speed += kick * SQUASH_KICK * 0.5;
            if body.member.reacts && kick > STARTLE_SPEED * 0.5 {
                body.face.state = CrewFaceState::Wide;
                startled.push(idx);
            }
        }
        for idx in startled {
            self.events.push(ScheduledCrewEvent::SetFaceState {
                at: time_now + 0.35,
                body_index: idx,
                state: CrewFaceState::Idle,
            });
        }
    }

    fn run_scheduled_event(&mut self, ev: ScheduledCrewEvent) {
        match ev {
            ScheduledCrewEvent::SetFaceState {
                body_index, state, ..
            } => {
                if let Some(body) = self.bodies.get_mut(body_index) {
                    body.face.state = state;
                }
            }
            ScheduledCrewEvent::LaunchExit {
                body_index, reach, ..
            } => {
                let half_w = self.pit.width / 2.0;
                if let Some(body) = self.bodies.get_mut(body_index) {
                    let diff = body.x - half_w;
                    let side = if diff > 0.0 {
                        1.0
                    } else if diff < 0.0 {
                        -1.0
                    } else if body_index % 2 != 0 {
                        1.0
                    } else {
                        -1.0
                    };
                    body.active = true;
                    body.vx = side * (720.0 + (((body_index * 137) % 5) as f64) * 110.0) * reach;
                    body.vy = -(1500.0 + (((body_index * 61) % 4) as f64) * 160.0);
                    body.pinned = false;
                    body.squash_speed -= 6.0;
                    body.tilt_speed += side * 9.0;
                }
            }
        }
    }

    fn advance(&mut self, seconds: f64) {
        let collide = self.phase != CrewPilePhase::Exit;
        let mut remaining = self.carry + seconds;
        while remaining >= STEP {
            remaining -= STEP;
            self.time += STEP;
            for idx in 0..self.bodies.len() {
                if !self.bodies[idx].active
                    && self.phase != CrewPilePhase::Exit
                    && self.time >= self.bodies[idx].member.drop_at
                {
                    self.bodies[idx].active = true;
                    self.fill_hole(idx);
                    let b = &mut self.bodies[idx];
                    b.last_x = b.x;
                    b.last_y = b.y;
                    b.last_tilt = b.tilt;
                }
            }

            step_bodies(&mut self.bodies, self.pit, collide);

            if self.phase == CrewPilePhase::Intro {
                for idx in 0..self.bodies.len() {
                    let b = &self.bodies[idx];
                    if b.pinned || !b.member.reacts || b.impact < LANDING_SPEED {
                        continue;
                    }
                    if b.face.state == CrewFaceState::Wide {
                        self.events.push(ScheduledCrewEvent::SetFaceState {
                            at: self.time + 0.22,
                            body_index: idx,
                            state: CrewFaceState::Idle,
                        });
                    } else if b.impact > STARTLE_SPEED {
                        self.bodies[idx].face.state = CrewFaceState::Wide;
                        self.events.push(ScheduledCrewEvent::SetFaceState {
                            at: self.time + 0.35,
                            body_index: idx,
                            state: CrewFaceState::Idle,
                        });
                    }
                }
            }

            for i in (0..self.events.len()).rev() {
                if self.events[i].at() <= self.time {
                    let ev = self.events.remove(i);
                    self.run_scheduled_event(ev);
                }
            }
        }
        self.carry = remaining;
    }
}

impl CrewPile {
    fn rest_at(&self, falling_idx: usize, x: f64) -> f64 {
        let falling_r = self.bodies[falling_idx].radius;
        let mut rest = self.pit.floor - falling_r;
        for (idx, body) in self.bodies.iter().enumerate() {
            if idx == falling_idx || !body.active {
                continue;
            }
            let reach = body.radius + falling_r;
            let dx = (body.x - x).abs();
            if dx < reach {
                let lift = (reach * reach - dx * dx).max(0.0).sqrt();
                rest = rest.min(body.y - lift);
            }
        }
        rest
    }

    fn fill_hole(&mut self, falling_idx: usize) {
        let current_x = self.bodies[falling_idx].x;
        let r = self.bodies[falling_idx].radius;
        if self.rest_at(falling_idx, current_x) - r < 0.0 {
            self.bodies[falling_idx].x = self.lowest_point(falling_idx);
        }
    }

    fn lowest_point(&self, falling_idx: usize) -> f64 {
        let falling_x = self.bodies[falling_idx].x;
        let falling_r = self.bodies[falling_idx].radius;
        let mut best = falling_x;
        let mut best_rest = f64::NEG_INFINITY;
        let left = falling_r;
        let right = (self.pit.width - falling_r).max(left);
        for sample in 0..=DROP_SAMPLES {
            let x = left + ((right - left) * (sample as f64)) / (DROP_SAMPLES as f64);
            let rest = self.rest_at(falling_idx, x);
            let score = rest - (x - falling_x).abs() * 0.1;
            if score > best_rest {
                best_rest = score;
                best = x;
            }
        }
        best
    }

    pub fn settled(&self) -> bool {
        let last = self.last_drop_at();
        if self.time < last + SETTLE_AFTER {
            return false;
        }
        if self.time > last + SETTLE_LIMIT {
            return true;
        }
        self.bodies.iter().all(|b| b.vx.hypot(b.vy) < SETTLE_SPEED)
    }
}


