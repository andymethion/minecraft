//! Server-side validation helpers (anti-cheat).
//!
//! The guiding principle: the server never trusts client-reported
//! *effects* (positions, block changes). It trusts only *intent*
//! (movement keys, "I want to mine this block") and recomputes the
//! outcome with the shared simulation. The checks here are the pure,
//! unit-testable parts of that.

use crate::block;
use crate::player::GameMode;
use glam::Vec3;

/// Maximum block-interaction distance from the eye, per gamemode.
pub fn max_reach(mode: GameMode) -> f32 {
    match mode {
        GameMode::Creative | GameMode::Spectator => 6.0,
        GameMode::Survival | GameMode::Adventure => 5.0,
    }
}

pub fn within_reach(eye: Vec3, target: Vec3, mode: GameMode) -> bool {
    eye.distance(target) <= max_reach(mode)
}

/// Ticks a block must be mined before it breaks (20 TPS). Creative
/// and instant blocks (torches, TNT) are 0.
pub fn required_mine_ticks(block_id: u16, mode: GameMode) -> u32 {
    if !matches!(mode, GameMode::Survival | GameMode::Adventure) {
        return 0;
    }
    let h = block::hardness(block_id);
    if h >= 100.0 {
        return u32::MAX; // fluids / unbreakable: rejected elsewhere
    }
    (h * 20.0).ceil() as u32
}

/// Distance between the position the client *claims* and the one the
/// server simulated. Beyond tolerance the server teleports the
/// player back and counts a violation.
pub fn movement_mismatch(client_pos: Vec3, server_pos: Vec3) -> f32 {
    client_pos.distance(server_pos)
}

/// How far apart claimed/expected positions may be before correction.
/// Generous enough for latency jitter, far too tight for fly hacks.
pub const MOVEMENT_TOLERANCE: f32 = 2.5;
/// Violations inside the window that trigger a kick.
pub const MAX_VIOLATIONS: u32 = 8;
pub const VIOLATION_WINDOW_MS: u64 = 10_000;

/// Simple sliding-window rate limiter for chat and block actions.
#[derive(Debug, Clone)]
pub struct RateLimiter {
    stamps: std::collections::VecDeque<std::time::Instant>,
    max_burst: usize,
    window: std::time::Duration,
}

impl RateLimiter {
    pub fn new(max_burst: usize, window: std::time::Duration) -> Self {
        RateLimiter {
            stamps: Default::default(),
            max_burst,
            window,
        }
    }

    /// Record an action; false when the bucket is empty.
    pub fn allow(&mut self) -> bool {
        let now = std::time::Instant::now();
        while let Some(front) = self.stamps.front() {
            if now.duration_since(*front) > self.window {
                self.stamps.pop_front();
            } else {
                break;
            }
        }
        if self.stamps.len() >= self.max_burst {
            return false;
        }
        self.stamps.push_back(now);
        true
    }
}

/// Clamp analog movement input to the legal [-1, 1] range; a hacked
/// client sending forward=1000 gets exactly walking speed.
pub fn clamp_input(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reach_rules() {
        let eye = Vec3::ZERO;
        assert!(within_reach(eye, Vec3::new(4.0, 0.0, 0.0), GameMode::Survival));
        assert!(!within_reach(eye, Vec3::new(5.5, 0.0, 0.0), GameMode::Survival));
        assert!(within_reach(eye, Vec3::new(5.5, 0.0, 0.0), GameMode::Creative));
    }

    #[test]
    fn mining_times() {
        assert_eq!(required_mine_ticks(block::STONE, GameMode::Creative), 0);
        assert!(required_mine_ticks(block::STONE, GameMode::Survival) > 20);
        assert_eq!(required_mine_ticks(block::TNT, GameMode::Survival), 0);
    }

    #[test]
    fn input_clamped() {
        assert_eq!(clamp_input(1000.0), 1.0);
        assert_eq!(clamp_input(f32::NAN), 0.0);
        assert_eq!(clamp_input(-0.5), -0.5);
    }

    #[test]
    fn rate_limiter_blocks_burst() {
        let mut rl = RateLimiter::new(3, std::time::Duration::from_secs(60));
        assert!(rl.allow());
        assert!(rl.allow());
        assert!(rl.allow());
        assert!(!rl.allow());
    }
}
