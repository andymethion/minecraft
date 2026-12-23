//! Chunk storage, the `World` map, chunk wire serialization, and
//! persistence of player edits.
//!
//! Persistence model: terrain regenerates deterministically from the
//! seed, so a saved world only stores the *diffs* (blocks changed by
//! players). A world file is a few KB for a fresh world instead of
//! hundreds of MB of Anvil region files.

use crate::block::*;
use crate::version::TargetVersion;
use crate::worldgen;
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

pub const CHUNK_SIZE: i32 = 16;
pub const WORLD_HEIGHT: i32 = 256;
pub const SECTION_COUNT: i32 = WORLD_HEIGHT / 16;
pub const SEA_LEVEL: i32 = 62;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockPos {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl BlockPos {
    pub const fn new(x: i32, y: i32, z: i32) -> Self {
        BlockPos { x, y, z }
    }
    pub fn chunk(&self) -> (i32, i32) {
        (self.x.div_euclid(16), self.z.div_euclid(16))
    }
    pub fn offset(self, dx: i32, dy: i32, dz: i32) -> BlockPos {
        BlockPos::new(self.x + dx, self.y + dy, self.z + dz)
    }
}

impl From<[i32; 3]> for BlockPos {
    fn from(a: [i32; 3]) -> Self {
        BlockPos::new(a[0], a[1], a[2])
    }
}

#[derive(Debug, Clone)]
pub struct Section {
    /// 16x16x16, index = (y&15)*256 + (z&15)*16 + (x&15).
    pub data: Box<[u16; 4096]>,
}

impl Section {
    fn new() -> Self {
        Section {
            data: Box::new([AIR; 4096]),
        }
    }
    fn idx(x: i32, y: i32, z: i32) -> usize {
        (((y & 15) << 8) | ((z & 15) << 4) | (x & 15)) as usize
    }
}

#[derive(Debug, Clone)]
pub struct Chunk {
    pub sections: [Option<Box<Section>>; 16],
}

impl Chunk {
    pub fn empty() -> Self {
        Chunk {
            sections: std::array::from_fn(|_| None),
        }
    }

    pub fn get_local(&self, lx: i32, y: i32, lz: i32) -> u16 {
        if !(0..16).contains(&lx) || !(0..16).contains(&lz) || !(0..WORLD_HEIGHT).contains(&y) {
            return AIR;
        }
        match &self.sections[(y >> 4) as usize] {
            Some(s) => s.data[Section::idx(lx, y, lz)],
            None => AIR,
        }
    }

    pub fn set_local(&mut self, lx: i32, y: i32, lz: i32, id: u16) {
        if !(0..16).contains(&lx) || !(0..16).contains(&lz) || !(0..WORLD_HEIGHT).contains(&y) {
            return;
        }
        let sec = self.sections[(y >> 4) as usize]
            .get_or_insert_with(|| Box::new(Section::new()));
        let i = Section::idx(lx, y, lz);
        sec.data[i] = id;
    }

    /// Run-length encoding of the whole 16x256x16 volume:
    /// pairs of (count:u16, block:u16). Air runs compress extremely
    /// well, so a generated chunk is typically a few dozen KB.
    pub fn serialize(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4096);
        let mut cur = AIR;
        let mut run: u32 = 0;
        let push = |out: &mut Vec<u8>, id: u16, run: u32| {
            let mut r = run;
            while r > 0 {
                let take = r.min(u16::MAX as u32);
                out.extend_from_slice(&(take as u16).to_le_bytes());
                out.extend_from_slice(&id.to_le_bytes());
                r -= take;
            }
        };
        for y in 0..WORLD_HEIGHT {
            for z in 0..16 {
                for x in 0..16 {
                    let id = self.get_local(x, y, z);
                    if id == cur && run > 0 {
                        run += 1;
                    } else {
                        if run > 0 {
                            push(&mut out, cur, run);
                        }
                        cur = id;
                        run = 1;
                    }
                }
            }
        }
        if run > 0 {
            push(&mut out, cur, run);
        }
        out
    }

    pub fn deserialize(data: &[u8]) -> Result<Chunk, String> {
        let mut chunk = Chunk::empty();
        let total = (WORLD_HEIGHT * 16 * 16) as usize;
        let mut filled = 0usize;
        let mut i = 0usize;
        while i + 4 <= data.len() && filled < total {
            let count = u16::from_le_bytes([data[i], data[i + 1]]) as usize;
            let id = u16::from_le_bytes([data[i + 2], data[i + 3]]);
            i += 4;
            for _ in 0..count {
                if filled >= total {
                    break;
                }
                let y = (filled / 256) as i32;
                let z = ((filled / 16) % 16) as i32;
                let x = (filled % 16) as i32;
                if id != AIR {
                    chunk.set_local(x, y, z, id);
                }
                filled += 1;
            }
        }
        if filled != total {
            return Err(format!("chunk data truncated: filled {filled}/{total}"));
        }
        Ok(chunk)
    }
}

pub struct World {
    pub seed: i64,
    pub version: TargetVersion,
    pub gamemode: crate::player::GameMode,
    pub hardcore: bool,
    pub nether: bool,
    pub end: bool,
    pub chunks: HashMap<(i32, i32), Chunk>,
    /// Player edits over generated terrain (persisted).
    pub diffs: HashMap<BlockPos, u16>,
}

impl World {
    pub fn new(seed: i64, version: TargetVersion) -> Self {
        World {
            seed,
            version,
            gamemode: crate::player::GameMode::Survival,
            hardcore: false,
            nether: false,
            end: false,
            chunks: HashMap::new(),
            diffs: HashMap::new(),
        }
    }

    pub fn ensure_chunk(&mut self, cx: i32, cz: i32) -> &mut Chunk {
        if !self.chunks.contains_key(&(cx, cz)) {
            let mut chunk = if self.end {
                worldgen::generate_end_chunk(self.seed, self.version, cx, cz)
            } else if self.nether {
                worldgen::generate_nether_chunk(self.seed, self.version, cx, cz)
            } else {
                worldgen::generate_chunk(self.seed, self.version, cx, cz)
            };
            // Replay saved edits inside this chunk.
            let keys: Vec<BlockPos> = self
                .diffs
                .keys()
                .filter(|p| p.chunk() == (cx, cz))
                .copied()
                .collect();
            for p in keys {
                let id = self.diffs[&p];
                chunk.set_local(p.x.rem_euclid(16), p.y, p.z.rem_euclid(16), id);
            }
            self.chunks.insert((cx, cz), chunk);
        }
        self.chunks.get_mut(&(cx, cz)).unwrap()
    }

    pub fn chunk(&self, cx: i32, cz: i32) -> Option<&Chunk> {
        self.chunks.get(&(cx, cz))
    }

    pub fn get_block(&self, pos: BlockPos) -> u16 {
        if pos.y < 0 {
            return BEDROCK;
        }
        if pos.y >= WORLD_HEIGHT {
            return AIR;
        }
        let (cx, cz) = pos.chunk();
        match self.chunks.get(&(cx, cz)) {
            Some(c) => c.get_local(pos.x.rem_euclid(16), pos.y, pos.z.rem_euclid(16)),
            None => AIR,
        }
    }

    /// Set a block, generating the chunk first if needed. Player
    /// edits are recorded as persistent diffs.
    pub fn set_block(&mut self, pos: BlockPos, id: u16) {
        let (cx, cz) = pos.chunk();
        self.ensure_chunk(cx, cz);
        if let Some(c) = self.chunks.get_mut(&(cx, cz)) {
            c.set_local(pos.x.rem_euclid(16), pos.y, pos.z.rem_euclid(16), id);
        }
        self.diffs.insert(pos, id);
    }

    pub fn unload_chunk(&mut self, cx: i32, cz: i32) {
        self.chunks.remove(&(cx, cz));
    }

    /// Highest non-air block y in a column (chunk must be generated).
    pub fn surface_y(&self, x: i32, z: i32) -> i32 {
        let (cx, cz) = (x.div_euclid(16), z.div_euclid(16));
        if let Some(c) = self.chunks.get(&(cx, cz)) {
            for y in (0..WORLD_HEIGHT).rev() {
                let id = c.get_local(x.rem_euclid(16), y, z.rem_euclid(16));
                if id != AIR && id != WATER {
                    return y;
                }
            }
        }
        SEA_LEVEL
    }

    pub fn spawn_point(&mut self) -> glam::Vec3 {
        let (x, z, h) = worldgen::find_nice_spawn(self.seed);
        self.ensure_chunk(x.div_euclid(16), z.div_euclid(16));
        let y = self.surface_y(x, z).max(h);
        glam::Vec3::new(x as f32 + 0.5, (y + 1) as f32, z as f32 + 0.5)
    }

    pub fn serialize_chunk(&mut self, cx: i32, cz: i32) -> Vec<u8> {
        self.ensure_chunk(cx, cz).serialize()
    }

    // ---- persistence -------------------------------------------------

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"MCRW2");
        buf.extend_from_slice(&self.seed.to_le_bytes());
        buf.push(self.version.id_byte());
        buf.push(self.gamemode.id());
        buf.push(self.hardcore as u8);
        buf.extend_from_slice(&(self.diffs.len() as u32).to_le_bytes());
        let mut entries: Vec<_> = self.diffs.iter().collect();
        entries.sort_by_key(|(p, _)| (p.x, p.y, p.z));
        for (p, id) in entries {
            buf.extend_from_slice(&p.x.to_le_bytes());
            buf.extend_from_slice(&p.y.to_le_bytes());
            buf.extend_from_slice(&p.z.to_le_bytes());
            buf.extend_from_slice(&id.to_le_bytes());
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(path, buf).map_err(|e| format!("writing {}: {e}", path.display()))
    }

    pub fn load(path: &Path) -> Result<Option<World>, String> {
        let mut f = match std::fs::File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("opening {}: {e}", path.display())),
        };
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).map_err(|e| e.to_string())?;
        let v2 = buf.len() >= 5 && &buf[0..5] == b"MCRW2";
        if buf.len() < 18 || !v2 && &buf[0..5] != b"MCRW1" {
            return Err("bad world file magic".into());
        }
        let seed = i64::from_le_bytes(buf[5..13].try_into().unwrap());
        let version = TargetVersion::from_byte(buf[13]).ok_or("bad world version")?;
        let (gamemode, hardcore, n, mut off) = if v2 {
            if buf.len() < 20 {
                return Err("world file truncated".into());
            }
            (
                crate::player::GameMode::from_id(buf[14]).unwrap_or(crate::player::GameMode::Survival),
                buf[15] != 0,
                u32::from_le_bytes(buf[16..20].try_into().unwrap()) as usize,
                20,
            )
        } else {
            (
                crate::player::GameMode::Survival,
                false,
                u32::from_le_bytes(buf[14..18].try_into().unwrap()) as usize,
                18,
            )
        };
        let mut diffs = HashMap::new();
        for _ in 0..n {
            if off + 14 > buf.len() {
                return Err("world file truncated".into());
            }
            let x = i32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
            let y = i32::from_le_bytes(buf[off + 4..off + 8].try_into().unwrap());
            let z = i32::from_le_bytes(buf[off + 8..off + 12].try_into().unwrap());
            let id = u16::from_le_bytes(buf[off + 12..off + 14].try_into().unwrap());
            off += 14;
            diffs.insert(BlockPos::new(x, y, z), id);
        }
        let mut w = World::new(seed, version);
        w.gamemode = gamemode;
        w.hardcore = hardcore;
        w.diffs = diffs;
        Ok(Some(w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_roundtrip() {
        let mut c = Chunk::empty();
        c.set_local(0, 0, 0, BEDROCK);
        c.set_local(15, 200, 3, GLOWSTONE);
        c.set_local(3, 64, 9, GRASS_BLOCK);
        let bytes = c.serialize();
        let back = Chunk::deserialize(&bytes).unwrap();
        assert_eq!(back.get_local(0, 0, 0), BEDROCK);
        assert_eq!(back.get_local(15, 200, 3), GLOWSTONE);
        assert_eq!(back.get_local(3, 64, 9), GRASS_BLOCK);
        assert_eq!(back.get_local(1, 1, 1), AIR);
    }

    #[test]
    fn spawn_is_not_inside_a_block() {
        for seed in [42i64, 1337, 7, 2026] {
            let mut w = World::new(seed, TargetVersion::Modern264);
            let spawn = w.spawn_point();
            let feet = BlockPos::new(spawn.x.floor() as i32, spawn.y.floor() as i32, spawn.z.floor() as i32);
            let below = w.get_block(feet.offset(0, -1, 0));
            assert!(
                crate::block::is_solid(below) || feet.y == 0,
                "seed {seed}: nothing solid under feet at {feet:?} (below={below})"
            );
            let eye_block = w.get_block(BlockPos::new(
                spawn.x.floor() as i32,
                (spawn.y + crate::physics::PLAYER_EYE).floor() as i32,
                spawn.z.floor() as i32,
            ));
            assert!(
                !crate::block::is_solid(eye_block),
                "seed {seed}: eye inside solid block {eye_block} at spawn {spawn:?}"
            );
            // And it stays out of the ground after settling physics.
            let mut body = crate::physics::Body::new(spawn);
            for _ in 0..120 {
                crate::physics::step(&w, &mut body, 0.05, true);
            }
            assert!(body.on_ground, "seed {seed}: body never lands at spawn");
            let feet2 = BlockPos::new(body.pos.x.floor() as i32, body.pos.y.floor() as i32, body.pos.z.floor() as i32);
            let block_at_feet = w.get_block(feet2);
            assert!(
                !crate::block::is_solid(block_at_feet),
                "seed {seed}: settled body sunk into block {block_at_feet} at {body:?}"
            );
        }
    }

    #[test]
    fn diffs_persist() {
        let dir = std::env::temp_dir().join("mc-rust-world-test");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("world.dat");
        let mut w = World::new(99, TargetVersion::Modern264);
        w.set_block(BlockPos::new(4, 80, -3), GLOWSTONE);
        w.save(&path).unwrap();
        let loaded = World::load(&path).unwrap().unwrap();
        assert_eq!(loaded.seed, 99);
        assert_eq!(loaded.version, TargetVersion::Modern264);
        let mut w2 = loaded;
        w2.ensure_chunk(0, -1); // (4,-3) is in chunk (0,-1)
        assert_eq!(
            w2.get_block(BlockPos::new(4, 80, -3)),
            crate::block::GLOWSTONE
        );
    }
}
