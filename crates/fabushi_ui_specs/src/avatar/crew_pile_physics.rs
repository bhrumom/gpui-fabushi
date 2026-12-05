//! Pure-Rust 240Hz 4-iteration `CrewPile` soft-body physics core (zero GPUI dependency).

use crate::contracts::avatar::{BloubExpression, EngineShapeId, PlushState};
use serde::{Deserialize, Serialize};

use super::bot_engine_pose::Mulberry32;
use super::plush_tint::PlushCharacterId;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CrewCharacterCollider {
    pub character: PlushCharacterId,
    pub slug: &'static str,
    pub ink_hex: &'static str,
    pub engine_shape: EngineShapeId,
    pub cy: f64,
    pub w: f64,
    pub h: f64,
}

pub const CHARACTERS: [CrewCharacterCollider; 6] = [
    CrewCharacterCollider {
        character: PlushCharacterId::Yoshi,
        slug: "yoshi",
        ink_hex: "#e94741",
        engine_shape: EngineShapeId::Capsule,
        cy: 0.500,
        w: 0.664,
        h: 0.622,
    },
    CrewCharacterCollider {
        character: PlushCharacterId::Nexo,
        slug: "nexo",
        ink_hex: "#e45206",
        engine_shape: EngineShapeId::Squircle,
        cy: 0.501,
        w: 0.651,
        h: 0.650,
    },
    CrewCharacterCollider {
        character: PlushCharacterId::Malu,
        slug: "malu",
        ink_hex: "#9a55ef",
        engine_shape: EngineShapeId::Cercle,
        cy: 0.500,
        w: 0.660,
        h: 0.682,
    },
    CrewCharacterCollider {
        character: PlushCharacterId::Fred,
        slug: "fred",
        ink_hex: "#efb428",
        engine_shape: EngineShapeId::Hexagone,
        cy: 0.499,
        w: 0.667,
        h: 0.655,
    },
    CrewCharacterCollider {
        character: PlushCharacterId::Vita,
        slug: "vita",
        ink_hex: "#22c377",
        engine_shape: EngineShapeId::Hexagone,
        cy: 0.499,
        w: 0.667,
        h: 0.655,
    },
    CrewCharacterCollider {
        character: PlushCharacterId::Cloe,
        slug: "cloe",
        ink_hex: "#df2986",
        engine_shape: EngineShapeId::Triangle,
        cy: 0.499,
        w: 0.663,
        h: 0.645,
    },
];

pub const CREW_SIZE: f64 = 168.0;
pub const CREW_RADIUS: f64 = (0.25
    * CREW_SIZE
    * ((0.664 + 0.622)
        + (0.651 + 0.650)
        + (0.660 + 0.682)
        + (0.667 + 0.655)
        + (0.667 + 0.655)
        + (0.663 + 0.645)))
    / 6.0;
pub const CREW_AREA: f64 = std::f64::consts::PI * CREW_RADIUS * CREW_RADIUS;

pub const FILL_SHARE: f64 = 0.24;
pub const FILL_WIDTH_SHARE: f64 = 0.42;
pub const FILL_MIN_SIZE: f64 = 120.0;
pub const FILL_MAX_SIZE: f64 = 480.0;
pub const FILL_DENSITY: f64 = 0.78;
pub const FILL_MIN_COUNT: usize = 8;
pub const FILL_MAX_COUNT: usize = 64;

pub const DEFAULT_ROOM: CrewRoom = CrewRoom {
    width: 960.0,
    height: 640.0,
};
pub const FLOOR_INSET: f64 = 8.0;
pub const SPAWN_Y: f64 = -520.0;
pub const SPAWN_SPEED: f64 = 1400.0;
pub const GRAVITY: f64 = 5200.0;
pub const STEP: f64 = 1.0 / 240.0;
pub const ITERATIONS: usize = 4;
pub const FLOOR_BOUNCE: f64 = 0.32;
pub const BODY_BOUNCE: f64 = 0.22;
pub const BOUNCE_SPEED: f64 = 90.0;
pub const SLOP: f64 = 0.5;
pub const SLEEP_SPEED: f64 = 24.0;
pub const SLEEP_SPRING: f64 = 0.6;
pub const SLEEP_AFTER: f64 = 0.3;
pub const SLEEP_WAKE: f64 = 80.0;
pub const SLEEP_REACH: f64 = 3.0;
pub const REACTING_SHARE: f64 = 0.25;
pub const REACTING_MIN: usize = 4;
pub const FRICTION: f64 = 0.5;
pub const AIR_DRAG: f64 = 0.4;
pub const SQUASH_STIFFNESS: f64 = 1100.0;
pub const SQUASH_DAMPING: f64 = 21.0;
pub const SQUASH_KICK: f64 = 0.0011;
pub const SQUASH_MIN: f64 = -0.16;
pub const SQUASH_MAX: f64 = 0.28;
pub const TILT_STIFFNESS: f64 = 420.0;
pub const TILT_DAMPING: f64 = 12.0;
pub const TILT_KICK: f64 = 0.006;
pub const TILT_MAX: f64 = 0.3;
pub const BREATHE_PERIOD: f64 = 3.2;
pub const BREATHE_AMOUNT: f64 = 0.012;
pub const LANDING_SPEED: f64 = 500.0;
pub const STARTLE_SPEED: f64 = 700.0;
pub const SETTLE_AFTER: f64 = 0.55;
pub const SETTLE_SPEED: f64 = 28.0;
pub const SETTLE_LIMIT: f64 = 3.0;
pub const RUSH_RATE: f64 = 2.2;
pub const RUSH_TIME: f64 = 0.8;
pub const DROP_SAMPLES: usize = 24;
pub const EXIT_STAGGER: f64 = 0.05;
pub const EXIT_SPREAD: f64 = 0.8;
pub const EXIT_AFTER: f64 = 0.7;
pub const FILM_FRAME: f64 = 1.0 / 60.0;
pub const FILM_LIMIT: f64 = 30.0;
pub const INTRO_HOLD_S: f64 = 3600.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CrewPilePhase {
    Intro,
    Live,
    Exit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CrewFaceState {
    Idle,
    Wide,
}

impl CrewFaceState {
    pub const fn to_plush_state(self) -> PlushState {
        match self {
            Self::Idle => PlushState::Idle,
            Self::Wide => PlushState::Wide,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrewFace {
    pub state: CrewFaceState,
    pub happy: bool,
}

impl CrewFace {
    pub const fn expression(self) -> BloubExpression {
        if self.happy {
            BloubExpression::Heureux
        } else {
            BloubExpression::Neutre
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CrewRoom {
    pub width: f64,
    pub height: f64,
}

impl Default for CrewRoom {
    fn default() -> Self {
        DEFAULT_ROOM
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CrewPit {
    pub width: f64,
    pub height: f64,
    pub floor: f64,
    pub unit: f64,
}

#[inline]
pub(crate) fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

#[inline]
pub(crate) fn between(rng: &mut Mulberry32, min: f64, max: f64) -> f64 {
    min + rng.next_f64() * (max - min)
}

pub fn pit_for(room: CrewRoom, unit: Option<f64>) -> CrewPit {
    let shown = ((room.width * room.height).max(0.0).sqrt() * FILL_SHARE)
        .min(room.width * FILL_WIDTH_SHARE)
        .clamp(FILL_MIN_SIZE, FILL_MAX_SIZE);
    let scale = unit.unwrap_or(shown / CREW_SIZE).max(1e-6);
    let width = (room.width / scale).max(CREW_SIZE);
    let height = (room.height / scale).max(CREW_SIZE);
    CrewPit {
        width,
        height,
        floor: height - FLOOR_INSET,
        unit: scale,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CrewMember {
    pub id: String,
    pub character: PlushCharacterId,
    pub slug: &'static str,
    pub ink_hex: &'static str,
    pub engine_shape: EngineShapeId,
    pub size: f64,
    pub cy: f64,
    pub w: f64,
    pub h: f64,
    pub drop_x: f64,
    pub drop_at: f64,
    pub spawn_lift: f64,
    pub drop_vx: f64,
    pub drop_tilt: f64,
    pub drop_spin: f64,
    pub rest_tilt: f64,
    pub reacts: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CrewBody {
    pub member: CrewMember,
    pub radius: f64,
    pub mass: f64,
    pub active: bool,
    pub x: f64,
    pub y: f64,
    pub last_x: f64,
    pub last_y: f64,
    pub last_tilt: f64,
    pub vx: f64,
    pub vy: f64,
    pub squash: f64,
    pub squash_speed: f64,
    pub tilt: f64,
    pub tilt_speed: f64,
    pub impact: f64,
    pub breathe_phase: f64,
    pub pinned: bool,
    pub asleep: bool,
    pub still_for: f64,
    pub face: CrewFace,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CrewPose {
    pub x: f64,
    pub y: f64,
    pub tilt: f64,
    pub scale: f64,
    pub squash_x: f64,
    pub squash_y: f64,
}

impl CrewPose {
    pub fn plush_transform(&self) -> String {
        format!(
            "translate3d({:.2}px, {:.2}px, 0) rotate({:.4}rad) scale({:.4})",
            self.x, self.y, self.tilt, self.scale
        )
    }

    pub fn squash_transform(&self) -> String {
        format!("scale({:.4}, {:.4})", self.squash_x, self.squash_y)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrewKeyframe {
    pub offset: f64,
    pub transform: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CrewFaceCue {
    pub at: f64,
    pub index: usize,
    pub face: CrewFace,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrewReel {
    pub length: f64,
    pub plushes: Vec<Vec<CrewKeyframe>>,
    pub squashes: Vec<Vec<CrewKeyframe>>,
    pub faces: Vec<CrewFaceCue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrewRestPose {
    pub plush: String,
    pub squash: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrewBreatheSpec {
    pub from: f64,
    pub period: f64,
    pub amount: f64,
    pub phases: Vec<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CrewRushSpec {
    pub rate: f64,
    pub time: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrewFilm {
    pub faces: Vec<CrewFace>,
    pub intro: CrewReel,
    pub exit: CrewReel,
    pub rest: Vec<CrewRestPose>,
    pub breathe: CrewBreatheSpec,
    pub rush: CrewRushSpec,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CrewHop {
    pub delay_ms: f64,
    pub length_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CrewReducedMotionSummary {
    pub max_squash: f64,
    pub max_tilt: f64,
    pub all_faces_idle: bool,
}

pub(crate) fn create_crew(rng: &mut Mulberry32, pit: CrewPit) -> Vec<CrewMember> {
    let raw_count = js_round((FILL_DENSITY * pit.width * pit.floor) / CREW_AREA);
    let count = (raw_count as usize).clamp(FILL_MIN_COUNT, FILL_MAX_COUNT);
    let drop_window = 0.12 + (count as f64) * 0.05;
    let mut crew = Vec::with_capacity(count);
    for index in 0..count {
        let char_idx = ((rng.next_f64() * (CHARACTERS.len() as f64)).floor() as usize)
            .min(CHARACTERS.len() - 1);
        let body = CHARACTERS[char_idx];
        let size = js_round(CREW_SIZE * between(rng, 0.86, 1.12));
        let side = (pit.width / 2.0 - size * 0.42).max(0.0);
        let drop_x = between(rng, -side, side);
        let drop_at = (((index as f64) + rng.next_f64() * 0.8) / (count as f64)) * drop_window;
        let spawn_lift = rng.next_f64() * 220.0;
        let drop_vx = between(rng, -280.0, 280.0);
        let drop_tilt = between(rng, -0.5, 0.5);
        let drop_spin = between(rng, -7.0, 7.0);
        let rest_tilt = between(rng, -0.14, 0.14);
        crew.push(CrewMember {
            id: format!("{}-{index}", body.slug),
            character: body.character,
            slug: body.slug,
            ink_hex: body.ink_hex,
            engine_shape: body.engine_shape,
            size,
            cy: body.cy,
            w: body.w,
            h: body.h,
            drop_x,
            drop_at,
            spawn_lift,
            drop_vx,
            drop_tilt,
            drop_spin,
            rest_tilt,
            reacts: false,
        });
    }
    crew.sort_by(|a, b| a.drop_at.total_cmp(&b.drop_at));

    let reacting = (js_round((count as f64) * REACTING_SHARE) as usize)
        .max(REACTING_MIN)
        .min(count);
    let mut keyed: Vec<(usize, f64)> = (0..count).map(|idx| (idx, rng.next_f64())).collect();
    keyed.sort_by(|a, b| a.1.total_cmp(&b.1));
    for (idx, _) in keyed.into_iter().take(reacting) {
        if let Some(member) = crew.get_mut(idx) {
            member.reacts = true;
        }
    }
    crew
}

pub(crate) fn create_body(
    member: CrewMember,
    index: usize,
    reduced: bool,
    pit: CrewPit,
) -> CrewBody {
    let radius = 0.25 * (member.w + member.h) * member.size;
    let x = pit.width / 2.0 + member.drop_x;
    let y = SPAWN_Y - member.spawn_lift;
    let drop_tilt = member.drop_tilt;
    let drop_vx = member.drop_vx;
    let drop_spin = member.drop_spin;
    let initial_state = if reduced || !member.reacts {
        CrewFaceState::Idle
    } else {
        CrewFaceState::Wide
    };
    CrewBody {
        member,
        radius,
        mass: radius * radius,
        active: false,
        x,
        y,
        last_x: x,
        last_y: y,
        last_tilt: drop_tilt,
        vx: drop_vx,
        vy: SPAWN_SPEED,
        squash: 0.0,
        squash_speed: 0.0,
        tilt: drop_tilt,
        tilt_speed: drop_spin,
        impact: 0.0,
        breathe_phase: (index as f64) * 0.9,
        pinned: false,
        asleep: false,
        still_for: 0.0,
        face: CrewFace {
            state: initial_state,
            happy: false,
        },
    }
}

#[inline]
pub(crate) fn wake(body: &mut CrewBody) {
    body.asleep = false;
    body.still_for = 0.0;
}

#[inline]
pub(crate) fn motion_squared(body: &CrewBody) -> f64 {
    let dx = body.x - body.last_x;
    let dy = body.y - body.last_y;
    (dx * dx + dy * dy) / (STEP * STEP)
}

pub(crate) fn collide_floor(body: &mut CrewBody, pit: CrewPit) {
    let depth = body.y + body.radius - pit.floor;
    if depth <= 0.0 {
        return;
    }
    body.y -= depth;
    if body.vy <= 0.0 {
        return;
    }
    body.impact = body.impact.max(body.vy);
    body.vy = if body.vy > BOUNCE_SPEED {
        -FLOOR_BOUNCE * body.vy
    } else {
        0.0
    };
    let tangent = body.vx;
    body.vx -= FRICTION * tangent;
    body.tilt_speed += tangent * TILT_KICK * 0.5;
}

pub(crate) fn collide_walls(body: &mut CrewBody, pit: CrewPit) {
    if body.x < body.radius {
        body.x = body.radius;
        body.vx = body.vx.abs() * FLOOR_BOUNCE;
    } else if body.x > pit.width - body.radius {
        body.x = pit.width - body.radius;
        body.vx = -body.vx.abs() * FLOOR_BOUNCE;
    }
}

pub(crate) fn collide_pair(a: &mut CrewBody, b: &mut CrewBody) {
    if a.asleep && b.asleep {
        return;
    }
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let reach = a.radius + b.radius + SLEEP_REACH;
    if dx.abs() > reach || dy.abs() > reach {
        return;
    }
    let distance_sq = dx * dx + dy * dy;
    if distance_sq >= reach * reach {
        return;
    }
    let wake_speed_sq = SLEEP_WAKE * SLEEP_WAKE;
    if a.asleep && motion_squared(b) > wake_speed_sq {
        wake(a);
    } else if b.asleep && motion_squared(a) > wake_speed_sq {
        wake(b);
    }
    let raw_dist = distance_sq.sqrt();
    let distance = if raw_dist == 0.0 { 0.001 } else { raw_dist };
    let overlap = a.radius + b.radius - distance;
    if overlap <= 0.0 {
        return;
    }
    let nx = dx / distance;
    let ny = dy / distance;
    let inv_a = if a.pinned || a.asleep {
        0.0
    } else {
        1.0 / a.mass
    };
    let inv_b = if b.pinned || b.asleep {
        0.0
    } else {
        1.0 / b.mass
    };
    if inv_a + inv_b == 0.0 {
        return;
    }
    let share = inv_a / (inv_a + inv_b);
    let push = (overlap - SLOP).max(0.0);
    a.x -= nx * push * share;
    a.y -= ny * push * share;
    b.x += nx * push * (1.0 - share);
    b.y += ny * push * (1.0 - share);

    let rvx = b.vx - a.vx;
    let rvy = b.vy - a.vy;
    let normal = rvx * nx + rvy * ny;
    if normal >= 0.0 {
        return;
    }
    a.impact = a.impact.max(-normal * share);
    b.impact = b.impact.max(-normal * (1.0 - share));
    let bounce = if -normal > BOUNCE_SPEED {
        BODY_BOUNCE
    } else {
        0.0
    };
    let impulse = (-(1.0 + bounce) * normal) / (inv_a + inv_b);
    a.vx -= impulse * nx * inv_a;
    a.vy -= impulse * ny * inv_a;
    b.vx += impulse * nx * inv_b;
    b.vy += impulse * ny * inv_b;

    let tangent = rvx * -ny + rvy * nx;
    a.vx += FRICTION * tangent * -ny * share;
    a.vy += FRICTION * tangent * nx * share;
    b.vx -= FRICTION * tangent * -ny * (1.0 - share);
    b.vy -= FRICTION * tangent * nx * (1.0 - share);
    a.tilt_speed -= tangent * TILT_KICK * share;
    b.tilt_speed += tangent * TILT_KICK * (1.0 - share);
}

pub(crate) fn settle_body(body: &mut CrewBody) {
    let still = motion_squared(body) < SLEEP_SPEED * SLEEP_SPEED
        && body.squash_speed.abs() < SLEEP_SPRING
        && (body.tilt - body.last_tilt).abs() < SLEEP_SPRING * STEP;
    body.still_for = if still { body.still_for + STEP } else { 0.0 };
    if body.still_for < SLEEP_AFTER {
        return;
    }
    body.asleep = true;
    body.vx = 0.0;
    body.vy = 0.0;
    body.squash_speed = 0.0;
    body.tilt_speed = 0.0;
}

pub(crate) fn step_bodies(bodies: &mut [CrewBody], pit: CrewPit, collide: bool) {
    for body in bodies.iter_mut() {
        body.last_x = body.x;
        body.last_y = body.y;
        body.last_tilt = body.tilt;
        if !body.active || body.pinned {
            continue;
        }
        body.impact = 0.0;
        if body.asleep {
            continue;
        }
        body.vy += GRAVITY * STEP;
        body.vx *= 1.0 - AIR_DRAG * STEP;
        body.vy *= 1.0 - AIR_DRAG * STEP;
        body.x += body.vx * STEP;
        body.y += body.vy * STEP;
    }

    if collide {
        for _ in 0..ITERATIONS {
            for body in bodies.iter_mut() {
                if body.active && !body.pinned && !body.asleep {
                    collide_floor(body, pit);
                    collide_walls(body, pit);
                }
            }
            let len = bodies.len();
            for a in 0..len {
                if !bodies[a].active {
                    continue;
                }
                let (left, right) = bodies.split_at_mut(a + 1);
                let first = &mut left[a];
                for second in right.iter_mut() {
                    if second.active {
                        collide_pair(first, second);
                    }
                }
            }
        }
    }

    for body in bodies.iter_mut() {
        if !body.active || body.asleep {
            continue;
        }
        body.squash_speed += body.impact * SQUASH_KICK;
        body.squash_speed +=
            (-SQUASH_STIFFNESS * body.squash - SQUASH_DAMPING * body.squash_speed) * STEP;
        body.squash = (body.squash + body.squash_speed * STEP).clamp(SQUASH_MIN, SQUASH_MAX);
        body.tilt_speed += (-TILT_STIFFNESS * (body.tilt - body.member.rest_tilt)
            - TILT_DAMPING * body.tilt_speed)
            * STEP;
        body.tilt = (body.tilt + body.tilt_speed * STEP).clamp(-TILT_MAX, TILT_MAX);
        if collide && !body.pinned {
            let fall = (body.y - body.last_y) / STEP;
            if body.vy > 0.0 {
                body.vy = body.vy.min(fall.max(0.0));
            }
            settle_body(body);
        }
    }
}
