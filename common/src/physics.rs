//! Voxel collision physics for the player body.
//!
//! The server runs this same code over the *input* it receives from
//! clients (see `protocol::MoveInput`) and never trusts a claimed
//! position. The client runs it locally to predict, then server
//! corrections snap it back. That removes the classic fly/speed
//! cheats: your position is recomputed, not believed.

use crate::block;
use crate::world::{BlockPos, World};
use glam::Vec3;

pub const PLAYER_HALF_WIDTH: f32 = 0.3;
pub const PLAYER_HEIGHT: f32 = 1.8;
pub const PLAYER_EYE: f32 = 1.62;

// Vanilla-feel constants (blocks & seconds): gravity 0.08/tick²,
// jump 0.42/tick, walk 0.1/tick, sprint ~0.13/tick.
pub const GRAVITY: f32 = 32.0;
pub const JUMP_VELOCITY: f32 = 9.0;
pub const WALK_SPEED: f32 = 4.32;
pub const SPRINT_SPEED: f32 = 5.61;
pub const FLY_SPEED: f32 = 10.9;

#[derive(Debug, Clone, Copy)]
pub struct Body {
    /// Feet position (centre of the AABB footprint at floor level).
    pub pos: Vec3,
    pub vel: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub on_ground: bool,
    /// Distance fallen since leaving the ground (for fall damage).
    pub fall_distance: f32,
    /// Fall distance at the moment of the last landing.
    pub last_landing_fall: f32,
    pub in_water: bool,
}

impl Body {
    pub fn new(pos: Vec3) -> Self {
        Body {
            pos,
            vel: Vec3::ZERO,
            yaw: 0.0,
            pitch: 0.0,
            on_ground: false,
            fall_distance: 0.0,
            last_landing_fall: 0.0,
            in_water: false,
        }
    }

    pub fn eye(&self) -> Vec3 {
        self.pos + Vec3::new(0.0, PLAYER_EYE, 0.0)
    }
}

/// Yaw/pitch (radians) to a unit look vector. yaw=0 faces -Z,
/// yaw increases turning left; pitch > 0 looks up.
pub fn look_dir(yaw: f32, pitch: f32) -> Vec3 {
    Vec3::new(
        -yaw.sin() * pitch.cos(),
        pitch.sin(),
        -yaw.cos() * pitch.cos(),
    )
    .normalize_or_zero()
}

pub fn forward_flat(yaw: f32) -> Vec3 {
    Vec3::new(-yaw.sin(), 0.0, -yaw.cos())
}

pub fn right_flat(yaw: f32) -> Vec3 {
    Vec3::new(yaw.cos(), 0.0, -yaw.sin())
}

fn collides(world: &World, pos: Vec3) -> bool {
    let min = Vec3::new(
        pos.x - PLAYER_HALF_WIDTH,
        pos.y,
        pos.z - PLAYER_HALF_WIDTH,
    );
    let max = Vec3::new(
        pos.x + PLAYER_HALF_WIDTH,
        pos.y + PLAYER_HEIGHT,
        pos.z + PLAYER_HALF_WIDTH,
    );
    let x0 = min.x.floor() as i32;
    let y0 = min.y.floor() as i32;
    let z0 = min.z.floor() as i32;
    let x1 = (max.x - 1e-4).floor() as i32;
    let y1 = (max.y - 1e-4).floor() as i32;
    let z1 = (max.z - 1e-4).floor() as i32;
    for x in x0..=x1 {
        for y in y0..=y1 {
            for z in z0..=z1 {
                if block::is_solid(world.get_block(BlockPos::new(x, y, z))) {
                    return true;
                }
            }
        }
    }
    false
}

fn block_at(world: &World, p: Vec3) -> u16 {
    world.get_block(BlockPos::new(p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32))
}

/// Move one axis by `amount`, binary-searching the largest free
/// fraction when the full step would collide. Sets the matching
/// velocity component to zero on a hard block. Returns hit flag.
fn move_axis(world: &World, body: &mut Body, axis: usize, amount: f32) -> bool {
    if amount == 0.0 {
        return false;
    }
    let start = body.pos;
    let mut trial = body.pos;
    match axis {
        0 => trial.x += amount,
        1 => trial.y += amount,
        _ => trial.z += amount,
    }
    if !collides(world, trial) {
        body.pos = trial;
        return false;
    }
    // Binary search between the free start and the blocked trial.
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..10 {
        let mid = (lo + hi) / 2.0;
        let mut p = body.pos;
        match axis {
            0 => p.x = start.x + amount * mid,
            1 => p.y = start.y + amount * mid,
            _ => p.z = start.z + amount * mid,
        }
        if collides(world, p) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let mut p = body.pos;
    match axis {
        0 => {
            p.x = start.x + amount * lo;
            body.vel.x = 0.0;
        }
        1 => {
            p.y = start.y + amount * lo;
            body.vel.y = 0.0;
        }
        _ => {
            p.z = start.z + amount * lo;
            body.vel.z = 0.0;
        }
    }
    body.pos = p;
    true
}

/// Advance the body one step. Velocity/integration order: apply
/// gravity (unless the caller drives velocity directly, e.g. flight),
/// then move axis-by-axis (y last for stable ground detection).
pub fn step(world: &World, body: &mut Body, dt: f32, apply_gravity: bool) {
    body.in_water = block::is_fluid(block_at(world, body.pos + Vec3::new(0.0, 0.4, 0.0)))
        && block_at(world, body.pos + Vec3::new(0.0, 0.4, 0.0)) == block::WATER;

    if apply_gravity {
        if body.in_water {
            body.vel.y -= GRAVITY * 0.18 * dt;
            body.vel *= 1.0 - 2.2 * dt.min(0.1);
            if body.vel.y < -3.5 {
                body.vel.y = -3.5;
            }
        } else {
            body.vel.y -= GRAVITY * dt;
            if body.vel.y < -55.0 {
                body.vel.y = -55.0;
            }
        }
    }

    let was_airborne = !body.on_ground;
    let prev_y = body.pos.y;

    move_axis(world, body, 0, body.vel.x * dt);
    move_axis(world, body, 2, body.vel.z * dt);
    let hit_floor = move_axis(world, body, 1, body.vel.y * dt);

    if body.in_water && body.vel.y < 0.0 && was_airborne {
        // tracked below via fall distance reset on water entry
    }

    if hit_floor && body.vel.y <= 0.0 {
        // move_axis zeroed vel.y already when blocked downward.
        body.on_ground = true;
    } else if body.pos.y < prev_y - 1e-6 {
        body.on_ground = false;
    }
    // Ground probe: standing exactly on a block counts as grounded.
    if body.vel.y <= 0.0 {
        let probe = body.pos + Vec3::new(0.0, -0.02, 0.0);
        if collides(world, probe) {
            body.on_ground = true;
        }
    }

    if !body.on_ground && body.vel.y < 0.0 {
        body.fall_distance += prev_y - body.pos.y;
    }
    if body.on_ground {
        if was_airborne && body.fall_distance > 0.0 {
            body.last_landing_fall = body.fall_distance;
        }
        body.fall_distance = 0.0;
    }
    if body.in_water {
        body.fall_distance = 0.0;
        body.last_landing_fall = 0.0;
    }
}

/// One tick of movement *intent* — exactly what the client sends and
/// the server simulates. Raw analog values are clamped here so a
/// tampered client cannot exceed legal speeds.
#[derive(Debug, Clone, Copy)]
pub struct MoveIntent {
    pub forward: f32,
    pub strafe: f32,
    pub jump: bool,
    pub sneak: bool,
    pub sprint: bool,
    pub fly_up: bool,
    pub fly_down: bool,
    pub fly_toggle: bool,
    pub yaw: f32,
    pub pitch: f32,
}

impl MoveIntent {
    pub fn idle(yaw: f32, pitch: f32) -> Self {
        MoveIntent {
            forward: 0.0,
            strafe: 0.0,
            jump: false,
            sneak: false,
            sprint: false,
            fly_up: false,
            fly_down: false,
            fly_toggle: false,
            yaw,
            pitch,
        }
    }
}

/// Apply an intent to a body for one step and advance physics.
/// `flying` is the caller's persistent fly state (creative double-
/// space toggle); it is ignored unless the gamemode allows flight.
/// Spectator mode (and spectator-death) moves without collision.
/// Both client prediction and server simulation call this, so their
/// trajectories agree bit-for-bit given the same inputs.
pub fn drive_body(
    world: &World,
    body: &mut Body,
    intent: MoveIntent,
    mode: crate::player::GameMode,
    flying: &mut bool,
    dt: f32,
) {
    body.yaw = intent.yaw;
    body.pitch = intent.pitch.clamp(-1.55, 1.55);

    if intent.fly_toggle && mode.can_fly() && mode != crate::player::GameMode::Spectator {
        *flying = !*flying;
        if *flying {
            body.vel.y = 0.0;
        }
    }
    let active_fly = *flying && mode.can_fly();
    let spectator = mode == crate::player::GameMode::Spectator;

    let fwd = forward_flat(intent.yaw);
    let right = right_flat(intent.yaw);
    let wish = fwd * intent.forward.clamp(-1.0, 1.0) + right * intent.strafe.clamp(-1.0, 1.0);
    let wish_len = wish.length();
    let wish = if wish_len > 1.0 { wish / wish_len } else { wish };

    let speed = if spectator || active_fly {
        if intent.sprint { FLY_SPEED * 1.8 } else { FLY_SPEED }
    } else if intent.sneak {
        WALK_SPEED * 0.3
    } else if intent.sprint {
        SPRINT_SPEED
    } else {
        WALK_SPEED
    };

    // Vanilla-style ground/air acceleration: horizontal velocity
    // approaches the wish velocity exponentially instead of snapping
    // to it. Ground control is firm, air control keeps momentum —
    // strafing, jump direction and knockback-feel all emerge from
    // this instead of instant velocity replacement.
    let in_water_now = block::is_fluid(block_at(world, body.pos + Vec3::new(0.0, 0.4, 0.0)))
        && block_at(world, body.pos + Vec3::new(0.0, 0.4, 0.0)) == block::WATER;
    let accel_rate = if spectator || active_fly {
        10.0
    } else if in_water_now {
        3.0
    } else if body.on_ground {
        13.0
    } else {
        1.7
    };
    let k = 1.0 - (-accel_rate * dt).exp();
    body.vel.x += (wish.x * speed - body.vel.x) * k;
    body.vel.z += (wish.z * speed - body.vel.z) * k;

    if spectator {
        // Flight is implicit; no collision, no gravity.
        let target_y = (intent.fly_up as i32 - intent.fly_down as i32) as f32 * speed * 0.8;
        body.vel.y += (target_y - body.vel.y) * k;
        body.pos += body.vel * dt;
        body.on_ground = false;
        body.in_water = false;
        return;
    }

    if active_fly {
        let target_y = (intent.fly_up as i32 - intent.fly_down as i32) as f32 * speed * 0.9;
        body.vel.y += (target_y - body.vel.y) * k;
        step(world, body, dt, false);
        body.on_ground = false;
        return;
    }

    let in_water = in_water_now;
    if intent.jump && body.on_ground && !in_water {
        body.vel.y = JUMP_VELOCITY;
        body.on_ground = false;
    } else if intent.jump && in_water {
        body.vel.y = 3.9;
    }
    step(world, body, dt, true);
}

#[derive(Debug, Clone, Copy)]
pub struct RayHit {
    pub block: BlockPos,
    pub face: usize,
    pub distance: f32,
}

/// Voxel raycast (Amanatides & Woo DDA) against a block getter.
/// Fluids are skipped so you target blocks through water.
#[allow(unused_assignments)]
pub fn raycast<F: Fn(i32, i32, i32) -> u16>(
    origin: Vec3,
    dir: Vec3,
    max_dist: f32,
    get: F,
) -> Option<RayHit> {
    let dir = dir.normalize_or_zero();
    if dir == Vec3::ZERO {
        return None;
    }
    let mut pos = BlockPos::new(
        origin.x.floor() as i32,
        origin.y.floor() as i32,
        origin.z.floor() as i32,
    );
    let step = |d: f32| -> i32 {
        if d > 0.0 {
            1
        } else if d < 0.0 {
            -1
        } else {
            0
        }
    };
    let (sx, sy, sz) = (step(dir.x), step(dir.y), step(dir.z));
    let t_delta = |d: f32| -> f32 {
        if d.abs() < 1e-8 {
            f32::INFINITY
        } else {
            (1.0 / d).abs()
        }
    };
    let (tdx, tdy, tdz) = (t_delta(dir.x), t_delta(dir.y), t_delta(dir.z));
    let t_max = |axis_pos: f32, block_i: i32, s: i32, d: f32| -> f32 {
        if s == 0 {
            return f32::INFINITY;
        }
        let boundary = if s > 0 {
            (block_i + 1) as f32
        } else {
            block_i as f32
        };
        ((boundary - axis_pos) / d).abs()
    };
    let (mut tmx, mut tmy, mut tmz) = (
        t_max(origin.x, pos.x, sx, dir.x),
        t_max(origin.y, pos.y, sy, dir.y),
        t_max(origin.z, pos.z, sz, dir.z),
    );

    // The starting voxel itself (eye inside a block in spectator).
    let id0 = get(pos.x, pos.y, pos.z);
    if id0 != block::AIR && !block::is_fluid(id0) {
        return Some(RayHit {
            block: pos,
            face: block::FACE_UP,
            distance: 0.0,
        });
    }

    let mut t = 0.0f32;
    let mut face = block::FACE_UP;
    for _ in 0..512 {
        if tmx < tmy && tmx < tmz {
            pos.x += sx;
            t = tmx;
            tmx += tdx;
            face = if sx > 0 { block::FACE_WEST } else { block::FACE_EAST };
        } else if tmy < tmz {
            pos.y += sy;
            t = tmy;
            tmy += tdy;
            face = if sy > 0 { block::FACE_DOWN } else { block::FACE_UP };
        } else {
            pos.z += sz;
            t = tmz;
            tmz += tdz;
            face = if sz > 0 { block::FACE_NORTH } else { block::FACE_SOUTH };
        }
        if t > max_dist {
            return None;
        }
        let id = get(pos.x, pos.y, pos.z);
        if id != block::AIR && !block::is_fluid(id) {
            return Some(RayHit {
                block: pos,
                face,
                distance: t,
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::version::TargetVersion;

    #[test]
    fn gravity_lands_on_ground() {
        let mut w = World::new(5, TargetVersion::Modern264);
        w.ensure_chunk(0, 0);
        let spawn = w.spawn_point();
        let mut body = Body::new(spawn + Vec3::new(0.0, 12.0, 0.0));
        for _ in 0..200 {
            step(&w, &mut body, 0.05, true);
            if body.on_ground {
                break;
            }
        }
        assert!(body.on_ground, "body should land, y={}", body.pos.y);
        assert!(body.last_landing_fall > 3.0);
    }

    #[test]
    fn wall_blocks_motion() {
        let mut w = World::new(5, TargetVersion::Modern264);
        w.ensure_chunk(0, 0);
        let ground = w.surface_y(0, 0);
        // Build a 3-high wall at x=3.
        for y in 0..3 {
            w.set_block(BlockPos::new(3, ground + 1 + y, 0), crate::block::STONE);
        }
        let start = Vec3::new(0.5, (ground + 1) as f32, 0.5);
        let mut body = Body::new(start);
        body.vel = Vec3::new(4.0, 0.0, 0.0);
        for _ in 0..60 {
            step(&w, &mut body, 0.05, true);
        }
        assert!(body.pos.x < 3.0, "should stop at wall, x={}", body.pos.x);
    }

    #[test]
    fn raycast_hits_block() {
        let mut w = World::new(5, TargetVersion::Modern264);
        w.ensure_chunk(0, 0);
        let ground = w.surface_y(0, 0);
        w.set_block(BlockPos::new(2, ground + 1, 0), crate::block::STONE);
        let hit = raycast(
            Vec3::new(0.5, (ground + 1) as f32 + 0.5, 0.5),
            Vec3::new(1.0, 0.0, 0.0),
            6.0,
            |x, y, z| w.get_block(BlockPos::new(x, y, z)),
        )
        .expect("should hit the placed stone");
        assert_eq!(hit.block, BlockPos::new(2, ground + 1, 0));
        assert_eq!(hit.face, block::FACE_WEST);
    }
}
