//! Deterministic procedural terrain generation.
//!
//! Same seed + same edition => same world on every machine. That lets
//! the server store only *player modifications* (see `world::World`)
//! and regenerates untouched terrain on demand, which is both compact
//! and fast.

use crate::block::*;
use crate::version::TargetVersion;
use crate::world::{Chunk, WORLD_HEIGHT, SEA_LEVEL};

/// SplitMix64-style integer hash (fast, good avalanche).
pub fn hash64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^= x >> 31;
    x
}

pub fn hash2(seed: i64, x: i32, z: i32) -> u32 {
    let h = hash64(
        (seed as u64)
            .wrapping_add((x as i64 as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
            .wrapping_add((z as i64 as u64).wrapping_mul(0xc2b2_ae3d_27d4_eb4f)),
    );
    h as u32
}

pub fn hash3(seed: i64, x: i32, y: i32, z: i32) -> u32 {
    let h = hash64(
        (seed as u64)
            .wrapping_add((x as i64 as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
            .wrapping_add((y as i64 as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9))
            .wrapping_add((z as i64 as u64).wrapping_mul(0xc2b2_ae3d_27d4_eb4f)),
    );
    h as u32
}

fn smooth(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

/// 2D value noise in [-1, 1], lattice resolution `cell` blocks.
pub fn noise2(seed: i64, x: i32, z: i32, cell: f32) -> f32 {
    let gx = (x as f32 / cell).floor();
    let gz = (z as f32 / cell).floor();
    let fx = smooth((x as f32 / cell) - gx);
    let fz = smooth((z as f32 / cell) - gz);
    let v = |ix: i32, iz: i32| -> f32 {
        (hash2(seed, ix, iz) as f32 / u32::MAX as f32) * 2.0 - 1.0
    };
    let a = v(gx as i32, gz as i32);
    let b = v(gx as i32 + 1, gz as i32);
    let c = v(gx as i32, gz as i32 + 1);
    let d = v(gx as i32 + 1, gz as i32 + 1);
    a + (b - a) * fx + (c - a) * fz + (a - b - c + d) * fx * fz
}

fn fbm2(seed: i64, x: i32, z: i32) -> f32 {
    let mut sum = 0.0f32;
    let mut amp = 0.55;
    let mut cell = 48.0f32;
    for _ in 0..4 {
        sum += amp * noise2(seed, x, z, cell);
        amp *= 0.5;
        cell *= 0.5;
    }
    sum
}

/// 3D value noise in [-1, 1] for caves.
pub fn noise3(seed: i64, x: i32, y: i32, z: i32, cell: f32) -> f32 {
    let gx = (x as f32 / cell).floor();
    let gy = (y as f32 / cell).floor();
    let gz = (z as f32 / cell).floor();
    let fx = smooth((x as f32 / cell) - gx);
    let fy = smooth((y as f32 / cell) - gy);
    let fz = smooth((z as f32 / cell) - gz);
    let v = |ix: i32, iy: i32, iz: i32| -> f32 {
        (hash3(seed, ix, iy, iz) as f32 / u32::MAX as f32) * 2.0 - 1.0
    };
    let (x0, x1) = (gx as i32, gx as i32 + 1);
    let (y0, y1) = (gy as i32, gy as i32 + 1);
    let (z0, z1) = (gz as i32, gz as i32 + 1);
    let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
    lerp(
        lerp(lerp(v(x0, y0, z0), v(x1, y0, z0), fx), lerp(v(x0, y1, z0), v(x1, y1, z0), fx), fy),
        lerp(lerp(v(x0, y0, z1), v(x1, y0, z1), fx), lerp(v(x0, y1, z1), v(x1, y1, z1), fx), fy),
        fz,
    )
}

/// Surface height (top solid block y) for a column.
pub fn terrain_height(seed: i64, x: i32, z: i32) -> i32 {
    let base = fbm2(seed, x, z);
    // Mountain mask: squares up in rare regions for relief.
    let m = noise2(seed ^ 0x51ab, x, z, 160.0);
    let mountain = (m.max(0.0)).powi(2) * 38.0;
    let h = 66.0 + base * 16.0 + mountain + noise2(seed ^ 0x77, x, z, 7.0) * 1.5;
    (h.round() as i32).clamp(6, WORLD_HEIGHT - 32)
}

/// Crude temperature in [-1, 1]: < -0.45 frozen, > 0.55 hot desert.
pub fn temperature(seed: i64, x: i32, z: i32) -> f32 {
    noise2(seed ^ 0x3d7, x, z, 260.0)
}

pub enum ColumnKind {
    Frozen,
    Temperate,
    Hot,
}

/// Find a pleasant spawn/meadow spot near the origin: temperate
/// climate, dry land at a moderate elevation. Used for player spawn
/// and for the launcher panorama viewpoint so the first thing anyone
/// sees is grass and hills, not frozen ocean. Returns (x, z, surface_y).
pub fn find_nice_spawn(seed: i64) -> (i32, i32, i32) {
    for ring in 0..40i32 {
        let r = ring * 16;
        let mut candidates: Vec<(i32, i32)> = Vec::new();
        if ring == 0 {
            candidates.push((0, 0));
        } else {
            let mut x = -r;
            while x <= r {
                candidates.push((x, -r));
                candidates.push((x, r));
                x += 16;
            }
            let mut z = -r + 16;
            while z < r {
                candidates.push((-r, z));
                candidates.push((r, z));
                z += 16;
            }
        }
        for (x, z) in candidates {
            // Require a homogeneous temperate neighbourhood so the
            // spawn vista (and launcher panorama) is grass, not a
            // biome boundary a few blocks away.
            let homogeneous = [(0, 0), (24, 0), (-24, 0), (0, 24), (0, -24)]
                .iter()
                .all(|(dx, dz)| matches!(column_kind(seed, x + dx, z + dz), ColumnKind::Temperate));
            if !homogeneous {
                continue;
            }
            let h = terrain_height(seed, x, z);
            if ((SEA_LEVEL + 4)..=(SEA_LEVEL + 22)).contains(&h) {
                return (x, z, h);
            }
        }
    }
    (0, 0, terrain_height(seed, 0, 0))
}

/// Choose an initial view yaw (radians, our convention) at a spawn
/// column: prefer a direction whose terrain ~10 blocks ahead is dry
/// land at a similar height, so the first view is a vista rather
/// than a dirt wall one block away.
pub fn spawn_yaw(seed: i64, x: i32, z: i32) -> f32 {
    let here = terrain_height(seed, x, z);
    let mut best_yaw = 0.0f32;
    let mut best_score = f32::MAX;
    for i in 0..16 {
        let yaw = (i as f32) * std::f32::consts::TAU / 16.0;
        let dx = (-yaw.sin() * 10.0).round() as i32;
        let dz = (-yaw.cos() * 10.0).round() as i32;
        let (ex, ez) = (x + dx, z + dz);
        let eh = terrain_height(seed, ex, ez);
        let mut score = (eh - here).unsigned_abs() as f32;
        if eh <= SEA_LEVEL + 1 {
            score += 30.0; // water ahead: deprioritise, don't forbid
        }
        if !matches!(column_kind(seed, ex, ez), ColumnKind::Temperate) {
            score += 10.0;
        }
        // Gentle downhill views read best.
        score += (eh - here).max(0) as f32 * 0.5;
        if score < best_score {
            best_score = score;
            best_yaw = yaw;
        }
    }
    best_yaw
}

pub fn column_kind(seed: i64, x: i32, z: i32) -> ColumnKind {
    let t = temperature(seed, x, z);
    if t < -0.42 {
        ColumnKind::Frozen
    } else if t > 0.5 {
        ColumnKind::Hot
    } else {
        ColumnKind::Temperate
    }
}

fn ore_at(seed: i64, x: i32, y: i32, z: i32, version: TargetVersion) -> u16 {
    let r = hash3(seed ^ 0x09eab, x, y, z) as f32 / u32::MAX as f32;
    let deep = y < 32;
    if deep && version == TargetVersion::Modern264 && r < 0.0012 {
        return DIAMOND_ORE;
    }
    if y < 20 && r < 0.002 {
        return GOLD_ORE;
    }
    if y < 48 && r < 0.006 {
        return IRON_ORE;
    }
    if y < 72 && r < 0.012 {
        return COAL_ORE;
    }
    STONE
}

/// Seed derivation for the Nether dimension (from the overworld seed).
pub fn nether_seed(overworld_seed: i64) -> i64 {
    overworld_seed ^ 0x4e45_5448_4552
}

/// Seed derivation for the End dimension (from the overworld seed).
pub fn end_seed(overworld_seed: i64) -> i64 {
    overworld_seed ^ 0x454e_4450_4f52
}

/// Obsidian pillars around the dragon arena: (center_x, center_z, top_y).
/// Ten pillars in a ring; heights vary deterministically.
pub fn end_pillars() -> Vec<(i32, i32, i32)> {
    let mut out = Vec::new();
    for i in 0..10 {
        let angle = (i as f32) * (std::f32::consts::TAU / 10.0) + 0.35;
        let radius = 44.0 + ((i * 37) % 29) as f32;
        let x = (angle.cos() * radius).round() as i32;
        let z = (angle.sin() * radius).round() as i32;
        let top = 76 + ((i * 13) % 4) as i32 * 10;
        out.push((x, z, top));
    }
    out
}

/// End terrain: one main island of end stone with a flattened
/// arena near the centre, fading out to void at the edges, plus
/// the obsidian pillars (bedrock foot, stone-brick shaft).
pub fn generate_end_chunk(seed: i64, _version: TargetVersion, cx: i32, cz: i32) -> Chunk {
    let mut chunk = Chunk::empty();
    let pillars = end_pillars();
    for lx in 0..16i32 {
        for lz in 0..16i32 {
            let wx = cx * 16 + lx;
            let wz = cz * 16 + lz;
            let r = ((wx * wx + wz * wz) as f32).sqrt();
            if r > 108.0 {
                continue;
            }
            let dome = (1.0 - (r / 108.0).powi(2)).max(0.0) * 20.0;
            let mut h = 46.0 + dome + fbm2(seed ^ 0x454e, wx, wz) * 5.0;
            if r < 30.0 {
                // Flatten the arena around the return portal.
                let flat = 54.0 + fbm2(seed ^ 0x4152, wx, wz) * 1.5;
                let t = (r / 30.0).clamp(0.0, 1.0);
                h = flat * (1.0 - t) + h * t;
            }
            let h = (h.round() as i32).clamp(20, 100);
            for y in 0..=h {
                if y == 0 {
                    chunk.set_local(lx, y, lz, BEDROCK);
                    continue;
                }
                // Sparse caves below the surface.
                if y > 5 && y < h - 5 && noise3(seed ^ 0xca11, wx, y, wz, 12.0) > 0.82 {
                    continue;
                }
                chunk.set_local(lx, y, lz, END_STONE);
            }
            // Obsidian pillars: bedrock foot, stone-brick shaft.
            if let Some(&(_, _, top)) = pillars.iter().find(|(px, pz, _)| *px == wx && *pz == wz) {
                for y in 44..top {
                    let id = if y == 44 { BEDROCK } else { STONE_BRICKS };
                    chunk.set_local(lx, y, lz, id);
                }
                chunk.set_local(lx, top, lz, STONE_BRICKS);
            }
        }
    }
    chunk
}

/// Nether terrain: netherrack caverns under a bedrock ceiling,
/// lava lakes in the low areas, glowstone near the roof, soul-sand
/// flats and magma pockets.
pub fn generate_nether_chunk(seed: i64, _version: TargetVersion, cx: i32, cz: i32) -> Chunk {
    let mut chunk = Chunk::empty();
    for lx in 0..16i32 {
        for lz in 0..16i32 {
            let wx = cx * 16 + lx;
            let wz = cz * 16 + lz;
            let h = (64.0
                + fbm2(seed ^ 0x4e45, wx, wz) * 16.0
                + noise2(seed ^ 0x54, wx, wz, 7.0) * 2.0)
                .round() as i32;
            let h = h.clamp(30, 100);
            let soul = noise2(seed ^ 0x5011, wx, wz, 48.0) > 0.45;
            for y in 0..=h {
                if y <= 1 || (y >= 126 && hash3(seed, wx, y, wz) % 2 == 0) || y == 127 {
                    chunk.set_local(lx, y, lz, BEDROCK);
                    continue;
                }
                let mut id = NETHERRACK;
                if soul && y >= h - 2 {
                    id = SOUL_SAND;
                } else if y < h - 5 && hash3(seed ^ 0x9a6, wx, y, wz) % 90 == 0 {
                    id = MAGMA_BLOCK;
                } else if y > h - 8 && hash3(seed ^ 0x610, wx, y, wz) % 140 == 0 {
                    id = GLOWSTONE;
                }
                // Caves.
                if y > 5 && y < h - 4 {
                    let cn = noise3(seed ^ 0xcabe, wx, y, wz, 11.0);
                    if cn > 0.74 {
                        id = AIR;
                    }
                }
                if id != AIR {
                    chunk.set_local(lx, y, lz, id);
                }
            }
            // Lava lakes in low columns.
            if h < 40 {
                for y in (h + 1)..=36 {
                    chunk.set_local(lx, y, lz, LAVA);
                }
            }
            // Glowstone veins hanging near the ceiling.
            if hash3(seed ^ 0x610, wx, 120, wz) % 90 == 0 {
                for dy in 0..3 {
                    let y = 122 - dy;
                    if chunk.get_local(lx, y, lz) == AIR {
                        chunk.set_local(lx, y, lz, GLOWSTONE);
                    }
                }
            }
        }
    }
    chunk
}

pub fn generate_chunk(seed: i64, version: TargetVersion, cx: i32, cz: i32) -> Chunk {
    let mut chunk = Chunk::empty();
    let modern = version == TargetVersion::Modern264;
    let heights: [[i32; 16]; 16] = std::array::from_fn(|lx| {
        std::array::from_fn(|lz| terrain_height(seed, cx * 16 + lx as i32, cz * 16 + lz as i32))
    });

    for lx in 0..16i32 {
        for lz in 0..16i32 {
            let wx = cx * 16 + lx;
            let wz = cz * 16 + lz;
            let h = heights[lx as usize][lz as usize];
            let kind = column_kind(seed, wx, wz);
            let frozen = matches!(kind, ColumnKind::Frozen);
            let hot = matches!(kind, ColumnKind::Hot);
            let beach = h <= SEA_LEVEL + 1;

            for y in 0..=h {
                let mut id: u16;
                if y == 0 || (y == 1 && hash3(seed, wx, y, wz) % 2 == 0) {
                    id = BEDROCK;
                } else if y == h {
                    id = if h <= SEA_LEVEL - 2 {
                        if hot { SAND } else { GRAVEL }
                    } else if beach {
                        SAND
                    } else {
                        match kind {
                            ColumnKind::Frozen => SNOW_BLOCK,
                            ColumnKind::Hot => SAND,
                            ColumnKind::Temperate => GRASS_BLOCK,
                        }
                    };
                } else if y >= h - 3 {
                    id = if beach || hot { SAND } else { DIRT };
                } else {
                    id = ore_at(seed, wx, y, wz, version);
                    // 26.4 ice caves: cold underground replaces stone
                    // with calcite / packed-ice pockets.
                    if modern && frozen && y > 8 && y < 48 {
                        let n = noise3(seed ^ 0x1ce, wx, y, wz, 9.0);
                        if n > 0.62 {
                            id = if hash3(seed ^ 0xca1, wx, y, wz) % 3 == 0 {
                                PACKED_ICE
                            } else {
                                CALCITE
                            };
                        }
                    }
                    if modern && y < 12 && !matches!(id, DIAMOND_ORE) {
                        id = DEEPSLATE;
                    }
                }
                // Caves (never carve the surface crust or bedrock).
                if y > 4 && y < h - 4 {
                    let cn = noise3(seed ^ 0xcabe, wx, y, wz, 11.0);
                    let cn2 = noise3(seed ^ 0xbeef, wx, y, wz, 23.0);
                    if cn > 0.74 && cn2 > 0.1 {
                        // Deep Freeze ice caves can line caves with
                        // brittle ice in frozen columns.
                        if !(modern && frozen && y < 50 && hash3(seed ^ 0xb17, wx, y, wz) % 9 == 0) {
                            id = AIR;
                        } else {
                            id = BRITTLE_ICE;
                        }
                    }
                }
                if id != AIR {
                    chunk.set_local(lx, y, lz, id);
                }
            }

            // Water / frozen sea.
            if h < SEA_LEVEL {
                for y in (h + 1)..=SEA_LEVEL {
                    let id = if frozen && y == SEA_LEVEL {
                        if modern && hash3(seed, wx, y, wz) % 3 == 0 {
                            PACKED_ICE
                        } else {
                            ICE
                        }
                    } else {
                        WATER
                    };
                    chunk.set_local(lx, y, lz, id);
                }
            }
        }
    }

    // Trees: only trunks fully inside this chunk (canopy clipped),
    // deterministic per column. Kept 2 blocks from chunk borders so
    // canopy stays in-chunk.
    for lx in 2..14i32 {
        for lz in 2..14i32 {
            let wx = cx * 16 + lx;
            let wz = cz * 16 + lz;
            let h = heights[lx as usize][lz as usize];
            if h <= SEA_LEVEL + 1 {
                continue;
            }
            if chunk.get_local(lx, h, lz) != GRASS_BLOCK {
                continue;
            }
            if hash2(seed ^ 0x7ee5, wx, wz) as f32 / u32::MAX as f32 > 0.007 {
                continue;
            }
            let trunk = 4 + (hash2(seed ^ 0x7ee6, wx, wz) % 3) as i32;
            let top = h + trunk;
            if top + 2 >= WORLD_HEIGHT {
                continue;
            }
            for dy in 1..=trunk {
                chunk.set_local(lx, h + dy, lz, LOG);
            }
            for dx in -2..=2i32 {
                for dz in -2..=2i32 {
                    for dy in 0..=2i32 {
                        let corner = dx.abs() == 2 && dz.abs() == 2;
                        if corner && (dy == 2 || hash3(seed, wx + dx, top + dy, wz + dz) % 2 == 0) {
                            continue;
                        }
                        let (x, y, z) = (lx + dx, top - 1 + dy, lz + dz);
                        if chunk.get_local(x, y, z) == AIR {
                            chunk.set_local(x, y, z, LEAVES);
                        }
                    }
                }
            }
            chunk.set_local(lx, top, lz, LEAVES);
        }
    }

    chunk
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic() {
        let a = generate_chunk(42, TargetVersion::Modern264, 3, -2);
        let b = generate_chunk(42, TargetVersion::Modern264, 3, -2);
        assert_eq!(a.serialize(), b.serialize());
        let c = generate_chunk(43, TargetVersion::Modern264, 3, -2);
        assert_ne!(a.serialize(), c.serialize());
    }

    #[test]
    fn nice_spawn_is_temperate_and_dry() {
        for seed in [1i64, 42, 1337, -99, 2026] {
            let (x, z, h) = find_nice_spawn(seed);
            assert!(
                matches!(column_kind(seed, x, z), ColumnKind::Temperate),
                "seed {seed} spawn at {x},{z} not temperate"
            );
            assert!(h > SEA_LEVEL + 2, "seed {seed} spawn underwater");
        }
    }

    #[test]
    fn surface_and_bedrock_present() {
        let chunk = generate_chunk(7, TargetVersion::Legacy189, 0, 0);
        let mut bedrock = false;
        let mut stone = false;
        for y in 0..WORLD_HEIGHT {
            for x in 0..16 {
                for z in 0..16 {
                    match chunk.get_local(x, y, z) {
                        BEDROCK => bedrock = true,
                        STONE => stone = true,
                        _ => {}
                    }
                }
            }
        }
        assert!(bedrock && stone);
    }

    #[test]
    fn modern_blocks_only_in_modern() {
        for edition in [TargetVersion::Legacy189, TargetVersion::Modern264] {
            let chunk = generate_chunk(11, edition, 5, 5);
            let mut modern_found = false;
            for y in 0..crate::world::WORLD_HEIGHT {
                for x in 0..16 {
                    for z in 0..16 {
                        let id = chunk.get_local(x, y, z);
                        if (32..=37).contains(&id) {
                            modern_found = true;
                        }
                    }
                }
            }
            if edition == TargetVersion::Legacy189 {
                assert!(!modern_found, "26.4 blocks leaked into a 1.8.9 world");
            }
        }
    }
}
