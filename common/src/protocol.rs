//! Custom binary multiplayer protocol (our client <-> our server).
//!
//! Design goals, aimed at Java Edition's multiplayer weaknesses:
//! * **Server-authoritative movement** — clients send *input*, the
//!   server simulates physics and only accepts positions it computed.
//! * **Server-validated mining** — break times are enforced server
//!   side (`StartMining`/`FinishMining` with a tick timestamp).
//! * Small, allocation-light frames: one id byte + packed fields,
//!   length-prefixed so TCP coalescing/fragmentation is handled.
//!
//! Frames on the wire: `u32 LE payload_len` then the payload produced
//! by [`encode_client`] / [`encode_server`].

use crate::player::{GameMode, Inventory, ItemStack};
use crate::version::TargetVersion;
use crate::world::BlockPos;
use glam::Vec3;
use std::io::{Read, Write};

pub const MAX_FRAME: usize = 8 * 1024 * 1024;
pub const MAX_SKIN_BYTES: usize = 512 * 1024;
pub const MAX_CHAT_LEN: usize = 256;
pub const OUR_PROTOCOL: u16 = 1;

// ------------------------------------------------------------------ //

#[derive(Debug, Clone, PartialEq)]
pub enum ClientMessage {
    Hello {
        username: String,
        version: TargetVersion,
        /// PNG-encoded skin (64x64 or 64x32), capped. Empty = default skin.
        skin_png: Vec<u8>,
    },
    /// Movement *intent* for one tick. The server simulates physics
    /// from this; `client_pos` is only used for mismatch detection.
    MoveInput {
        seq: u32,
        forward: f32,
        strafe: f32,
        jump: bool,
        sneak: bool,
        sprint: bool,
        fly_up: bool,
        fly_down: bool,
        fly_toggle: bool,
        yaw: f32,
        pitch: f32,
        client_pos: Vec3,
    },
    StartMining {
        pos: BlockPos,
    },
    FinishMining {
        pos: BlockPos,
        face: u8,
    },
    PlaceBlock {
        pos: BlockPos,
        face: u8,
        block_id: u16,
    },
    SelectSlot {
        slot: u8,
    },
    Chat {
        text: String,
    },
    Respawn,
    /// Only honoured for operators (or the integrated-server owner).
    SetGamemode {
        mode: u8,
    },
    Ping {
        seq: u64,
    },
    AttackEntity {
        entity_id: u32,
    },
    Craft {
        recipe_id: u16,
    },
    OpenFurnace {
        pos: BlockPos,
    },
    CloseFurnace,
    /// Swap two GUI slots. Locations: 0-35 inventory, 40 furnace
    /// input, 41 furnace fuel, 42 furnace output, 50 cursor stack,
    /// 60-63 armor (helmet/chestplate/leggings/boots).
    SwapSlots {
        a: u8,
        b: u8,
    },
    /// Right-click a lever or button at `pos` (server resolves by block type).
    InteractBlock {
        pos: BlockPos,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum ServerMessage {
    Welcome {
        player_id: u32,
        seed: i64,
        version: TargetVersion,
        gamemode: GameMode,
        hardcore: bool,
        dimension: i32,
        spawn: Vec3,
        inventory: Inventory,
        motd: String,
    },
    ChunkData {
        cx: i32,
        cz: i32,
        data: Vec<u8>,
    },
    ChunkUnload {
        cx: i32,
        cz: i32,
    },
    BlockUpdate {
        pos: BlockPos,
        block_id: u16,
    },
    PlayerJoined {
        player_id: u32,
        username: String,
        skin_png: Vec<u8>,
        pos: Vec3,
        yaw: f32,
        dimension: i32,
    },
    PlayerLeft {
        player_id: u32,
    },
    PlayerMoved {
        player_id: u32,
        pos: Vec3,
        yaw: f32,
        pitch: f32,
        gamemode: u8,
        sneaking: bool,
        on_ground: bool,
    },
    PlayerGamemode {
        player_id: u32,
        gamemode: u8,
    },
    Chat {
        sender: String,
        text: String,
    },
    System {
        text: String,
    },
    /// Authoritative correction: teleport the client here.
    Correction {
        pos: Vec3,
        vel: Vec3,
        yaw: f32,
        pitch: f32,
    },
    PlayerVitals {
        health: f32,
        hunger: u8,
        xp_level: u8,
        xp_progress: f32,
        armor: u8,
    },
    InventorySync {
        inventory: Inventory,
        armor: [Option<ItemStack>; 4],
    },
    TimeSync {
        /// 0..24000 ticks, 0 = dawn.
        time: u32,
    },
    Pong {
        seq: u64,
    },
    Kick {
        reason: String,
    },
    EntitySpawn {
        entity_id: u32,
        kind: u8,
        pos: Vec3,
        yaw: f32,
    },
    EntityMove {
        entity_id: u32,
        pos: Vec3,
        yaw: f32,
        pitch: f32,
        health: f32,
        on_ground: bool,
    },
    EntityDespawn {
        entity_id: u32,
    },
    FurnaceState {
        pos: BlockPos,
        input: Option<ItemStack>,
        fuel: Option<ItemStack>,
        output: Option<ItemStack>,
        cook_progress: f32,
        burn_progress: f32,
    },
    FurnaceClose {
        pos: BlockPos,
    },
    ChestState {
        pos: BlockPos,
        slots: [Option<ItemStack>; 27],
    },
    ChestClose {
        pos: BlockPos,
    },
    CraftingState {
        pos: BlockPos,
        grid: [Option<ItemStack>; 9],
        result: Option<ItemStack>,
    },
    CraftingClose {
        pos: BlockPos,
    },
    DimensionChange {
        dimension: i32,
    },
}

// ------------------------------------------------------------------ //

struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    fn new() -> Self {
        Writer { buf: Vec::new() }
    }
    fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn bool_(&mut self, v: bool) {
        self.u8(v as u8);
    }
    fn string(&mut self, s: &str) {
        let bytes = s.as_bytes();
        self.u16(bytes.len().min(u16::MAX as usize) as u16);
        self.buf.extend_from_slice(&bytes[..bytes.len().min(u16::MAX as usize)]);
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.buf.extend_from_slice(b);
    }
    fn vec3(&mut self, v: Vec3) {
        self.f32(v.x);
        self.f32(v.y);
        self.f32(v.z);
    }
    fn blockpos(&mut self, p: BlockPos) {
        self.i32(p.x);
        self.i32(p.y);
        self.i32(p.z);
    }
    fn inventory(&mut self, inv: &Inventory) {
        self.u8(inv.selected as u8);
        for slot in inv.slots.iter() {
            match slot {
                Some(s) => {
                    self.bool_(true);
                    self.u16(s.block_id);
                    self.u8(s.count);
                }
                None => self.bool_(false),
            }
        }
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Reader { data, pos: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.pos + n > self.data.len() {
            return Err("truncated message".into());
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, String> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Result<u32, String> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn i32(&mut self) -> Result<i32, String> {
        Ok(self.u32()? as i32)
    }
    fn i64(&mut self) -> Result<i64, String> {
        let b = self.take(8)?;
        Ok(i64::from_le_bytes(b.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, String> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes(b.try_into().unwrap()))
    }
    fn f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn bool_(&mut self) -> Result<bool, String> {
        Ok(self.u8()? != 0)
    }
    fn string(&mut self) -> Result<String, String> {
        let n = self.u16()? as usize;
        let b = self.take(n)?;
        Ok(String::from_utf8_lossy(b).into_owned())
    }
    fn bytes(&mut self, cap: usize) -> Result<Vec<u8>, String> {
        let n = self.u32()? as usize;
        if n > cap {
            return Err(format!("byte field too large: {n} > {cap}"));
        }
        Ok(self.take(n)?.to_vec())
    }
    fn vec3(&mut self) -> Result<Vec3, String> {
        Ok(Vec3::new(self.f32()?, self.f32()?, self.f32()?))
    }
    fn blockpos(&mut self) -> Result<BlockPos, String> {
        Ok(BlockPos::new(self.i32()?, self.i32()?, self.i32()?))
    }
    fn inventory(&mut self) -> Result<Inventory, String> {
        let mut inv = Inventory::empty();
        inv.selected = (self.u8()? as usize).min(8);
        for slot in inv.slots.iter_mut() {
            if self.bool_()? {
                let block_id = self.u16()?;
                let count = self.u8()?;
                *slot = Some(ItemStack { block_id, count });
            }
        }
        Ok(inv)
    }
}

// ------------------------------------------------------------------ //

pub fn encode_client(msg: &ClientMessage) -> Vec<u8> {
    let mut w = Writer::new();
    match msg {
        ClientMessage::Hello {
            username,
            version,
            skin_png,
        } => {
            w.u8(0x01);
            w.u16(OUR_PROTOCOL);
            w.string(username);
            w.u8(version.id_byte());
            w.bytes(&skin_png[..skin_png.len().min(MAX_SKIN_BYTES)]);
        }
        ClientMessage::MoveInput {
            seq,
            forward,
            strafe,
            jump,
            sneak,
            sprint,
            fly_up,
            fly_down,
            fly_toggle,
            yaw,
            pitch,
            client_pos,
        } => {
            w.u8(0x02);
            w.u32(*seq);
            w.f32(*forward);
            w.f32(*strafe);
            let mut flags = 0u8;
            if *jump { flags |= 1; }
            if *sneak { flags |= 2; }
            if *sprint { flags |= 4; }
            if *fly_up { flags |= 8; }
            if *fly_down { flags |= 16; }
            if *fly_toggle { flags |= 32; }
            w.u8(flags);
            w.f32(*yaw);
            w.f32(*pitch);
            w.vec3(*client_pos);
        }
        ClientMessage::StartMining { pos } => {
            w.u8(0x03);
            w.blockpos(*pos);
        }
        ClientMessage::FinishMining { pos, face } => {
            w.u8(0x04);
            w.blockpos(*pos);
            w.u8(*face);
        }
        ClientMessage::PlaceBlock { pos, face, block_id } => {
            w.u8(0x05);
            w.blockpos(*pos);
            w.u8(*face);
            w.u16(*block_id);
        }
        ClientMessage::SelectSlot { slot } => {
            w.u8(0x06);
            w.u8(*slot);
        }
        ClientMessage::Chat { text } => {
            w.u8(0x07);
            w.string(&text[..text.char_indices().nth(MAX_CHAT_LEN).map(|(i, _)| i).unwrap_or(text.len())]);
        }
        ClientMessage::Respawn => w.u8(0x08),
        ClientMessage::SetGamemode { mode } => {
            w.u8(0x09);
            w.u8(*mode);
        }
        ClientMessage::Ping { seq } => {
            w.u8(0x0A);
            w.u64(*seq);
        }
        ClientMessage::AttackEntity { entity_id } => {
            w.u8(0x0B);
            w.u32(*entity_id);
        }
        ClientMessage::Craft { recipe_id } => {
            w.u8(0x0C);
            w.u16(*recipe_id);
        }
        ClientMessage::OpenFurnace { pos } => {
            w.u8(0x0D);
            w.blockpos(*pos);
        }
        ClientMessage::CloseFurnace => {
            w.u8(0x0E);
        }
        ClientMessage::SwapSlots { a, b } => {
            w.u8(0x0F);
            w.u8(*a);
            w.u8(*b);
        }
        ClientMessage::InteractBlock { pos } => {
            w.u8(0x10);
            w.blockpos(*pos);
        }
    }
    w.buf
}

pub fn decode_client(data: &[u8]) -> Result<ClientMessage, String> {
    let mut r = Reader::new(data);
    Ok(match r.u8()? {
        0x01 => {
            let _proto = r.u16()?;
            let username = r.string()?;
            let version =
                TargetVersion::from_byte(r.u8()?).ok_or("unknown target version")?;
            let skin_png = r.bytes(MAX_SKIN_BYTES)?;
            ClientMessage::Hello {
                username,
                version,
                skin_png,
            }
        }
        0x02 => {
            let seq = r.u32()?;
            let forward = r.f32()?;
            let strafe = r.f32()?;
            let flags = r.u8()?;
            ClientMessage::MoveInput {
                seq,
                forward,
                strafe,
                jump: flags & 1 != 0,
                sneak: flags & 2 != 0,
                sprint: flags & 4 != 0,
                fly_up: flags & 8 != 0,
                fly_down: flags & 16 != 0,
                fly_toggle: flags & 32 != 0,
                yaw: r.f32()?,
                pitch: r.f32()?,
                client_pos: r.vec3()?,
            }
        }
        0x03 => ClientMessage::StartMining { pos: r.blockpos()? },
        0x04 => {
            let pos = r.blockpos()?;
            let face = r.u8()?;
            ClientMessage::FinishMining { pos, face }
        }
        0x05 => {
            let pos = r.blockpos()?;
            let face = r.u8()?;
            let block_id = r.u16()?;
            ClientMessage::PlaceBlock { pos, face, block_id }
        }
        0x06 => ClientMessage::SelectSlot { slot: r.u8()? },
        0x07 => ClientMessage::Chat { text: r.string()? },
        0x08 => ClientMessage::Respawn,
        0x09 => ClientMessage::SetGamemode { mode: r.u8()? },
        0x0A => ClientMessage::Ping { seq: r.u64()? },
        0x0B => ClientMessage::AttackEntity { entity_id: r.u32()? },
        0x0C => ClientMessage::Craft { recipe_id: r.u16()? },
        0x0D => ClientMessage::OpenFurnace { pos: r.blockpos()? },
        0x0E => ClientMessage::CloseFurnace,
        0x0F => ClientMessage::SwapSlots { a: r.u8()?, b: r.u8()? },
        0x10 => ClientMessage::InteractBlock { pos: r.blockpos()? },
        other => return Err(format!("unknown client message id {other:#x}")),
    })
}

pub fn encode_server(msg: &ServerMessage) -> Vec<u8> {
    let mut w = Writer::new();
    match msg {
        ServerMessage::Welcome {
            player_id,
            seed,
            version,
            gamemode,
            hardcore,
            dimension,
            spawn,
            inventory,
            motd,
        } => {
            w.u8(0x81);
            w.u32(*player_id);
            w.i64(*seed);
            w.u8(version.id_byte());
            w.u8(gamemode.id());
            w.bool_(*hardcore);
            w.i32(*dimension);
            w.vec3(*spawn);
            w.inventory(inventory);
            w.string(motd);
        }
        ServerMessage::ChunkData { cx, cz, data } => {
            w.u8(0x82);
            w.i32(*cx);
            w.i32(*cz);
            w.bytes(data);
        }
        ServerMessage::ChunkUnload { cx, cz } => {
            w.u8(0x83);
            w.i32(*cx);
            w.i32(*cz);
        }
        ServerMessage::BlockUpdate { pos, block_id } => {
            w.u8(0x84);
            w.blockpos(*pos);
            w.u16(*block_id);
        }
        ServerMessage::PlayerJoined {
            player_id,
            username,
            skin_png,
            pos,
            yaw,
            dimension,
        } => {
            w.u8(0x85);
            w.u32(*player_id);
            w.string(username);
            w.bytes(&skin_png[..skin_png.len().min(MAX_SKIN_BYTES)]);
            w.vec3(*pos);
            w.f32(*yaw);
            w.i32(*dimension);
        }
        ServerMessage::PlayerLeft { player_id } => {
            w.u8(0x86);
            w.u32(*player_id);
        }
        ServerMessage::PlayerMoved {
            player_id,
            pos,
            yaw,
            pitch,
            gamemode,
            sneaking,
            on_ground,
        } => {
            w.u8(0x87);
            w.u32(*player_id);
            w.vec3(*pos);
            w.f32(*yaw);
            w.f32(*pitch);
            w.u8(*gamemode);
            w.bool_(*sneaking);
            w.bool_(*on_ground);
        }
        ServerMessage::PlayerGamemode { player_id, gamemode } => {
            w.u8(0x88);
            w.u32(*player_id);
            w.u8(*gamemode);
        }
        ServerMessage::Chat { sender, text } => {
            w.u8(0x89);
            w.string(sender);
            w.string(text);
        }
        ServerMessage::System { text } => {
            w.u8(0x8A);
            w.string(text);
        }
        ServerMessage::Correction { pos, vel, yaw, pitch } => {
            w.u8(0x8B);
            w.vec3(*pos);
            w.vec3(*vel);
            w.f32(*yaw);
            w.f32(*pitch);
        }
        ServerMessage::PlayerVitals {
            health,
            hunger,
            xp_level,
            xp_progress,
            armor,
        } => {
            w.u8(0x8C);
            w.f32(*health);
            w.u8(*hunger);
            w.u8(*xp_level);
            w.f32(*xp_progress);
            w.u8(*armor);
        }
        ServerMessage::InventorySync { inventory, armor } => {
            w.u8(0x8D);
            w.inventory(inventory);
            for slot in armor.iter() {
                match slot {
                    Some(s) => {
                        w.bool_(true);
                        w.u16(s.block_id);
                        w.u8(s.count);
                    }
                    None => w.bool_(false),
                }
            }
        }
        ServerMessage::TimeSync { time } => {
            w.u8(0x8E);
            w.u32(*time);
        }
        ServerMessage::Pong { seq } => {
            w.u8(0x8F);
            w.u64(*seq);
        }
        ServerMessage::Kick { reason } => {
            w.u8(0x90);
            w.string(reason);
        }
        ServerMessage::EntitySpawn {
            entity_id,
            kind,
            pos,
            yaw,
        } => {
            w.u8(0x91);
            w.u32(*entity_id);
            w.u8(*kind);
            w.vec3(*pos);
            w.f32(*yaw);
        }
        ServerMessage::EntityMove {
            entity_id,
            pos,
            yaw,
            pitch,
            health,
            on_ground,
        } => {
            w.u8(0x92);
            w.u32(*entity_id);
            w.vec3(*pos);
            w.f32(*yaw);
            w.f32(*pitch);
            w.f32(*health);
            w.bool_(*on_ground);
        }
        ServerMessage::EntityDespawn { entity_id } => {
            w.u8(0x93);
            w.u32(*entity_id);
        }
        ServerMessage::FurnaceState {
            pos,
            input,
            fuel,
            output,
            cook_progress,
            burn_progress,
        } => {
            w.u8(0x94);
            w.blockpos(*pos);
            for slot in [input, fuel, output] {
                match slot {
                    Some(s) => {
                        w.bool_(true);
                        w.u16(s.block_id);
                        w.u8(s.count);
                    }
                    None => w.bool_(false),
                }
            }
            w.f32(*cook_progress);
            w.f32(*burn_progress);
        }
        ServerMessage::FurnaceClose { pos } => {
            w.u8(0x95);
            w.blockpos(*pos);
        }
        ServerMessage::DimensionChange { dimension } => {
            w.u8(0x96);
            w.i32(*dimension);
        }
        ServerMessage::ChestState { pos, slots } => {
            w.u8(0x97);
            w.blockpos(*pos);
            for slot in slots.iter() {
                match slot {
                    Some(s) => {
                        w.bool_(true);
                        w.u16(s.block_id);
                        w.u8(s.count);
                    }
                    None => w.bool_(false),
                }
            }
        }
        ServerMessage::ChestClose { pos } => {
            w.u8(0x98);
            w.blockpos(*pos);
        }
        ServerMessage::CraftingState { pos, grid, result } => {
            w.u8(0x99);
            w.blockpos(*pos);
            for slot in grid.iter().chain(std::iter::once(result)) {
                match slot {
                    Some(s) => {
                        w.bool_(true);
                        w.u16(s.block_id);
                        w.u8(s.count);
                    }
                    None => w.bool_(false),
                }
            }
        }
        ServerMessage::CraftingClose { pos } => {
            w.u8(0x9a);
            w.blockpos(*pos);
        }
    }
    w.buf
}

pub fn decode_server(data: &[u8]) -> Result<ServerMessage, String> {
    let mut r = Reader::new(data);
    Ok(match r.u8()? {
        0x81 => ServerMessage::Welcome {
            player_id: r.u32()?,
            seed: r.i64()?,
            version: TargetVersion::from_byte(r.u8()?).ok_or("bad version")?,
            gamemode: GameMode::from_id(r.u8()?).ok_or("bad gamemode")?,
            hardcore: r.bool_()?,
            dimension: r.i32()?,

            spawn: r.vec3()?,
            inventory: r.inventory()?,
            motd: r.string()?,
        },
        0x82 => ServerMessage::ChunkData {
            cx: r.i32()?,
            cz: r.i32()?,
            data: r.bytes(MAX_FRAME)?,
        },
        0x83 => ServerMessage::ChunkUnload { cx: r.i32()?, cz: r.i32()? },
        0x84 => ServerMessage::BlockUpdate {
            pos: r.blockpos()?,
            block_id: r.u16()?,
        },
        0x85 => ServerMessage::PlayerJoined {
            player_id: r.u32()?,
            username: r.string()?,
            skin_png: r.bytes(MAX_SKIN_BYTES)?,
            pos: r.vec3()?,
            yaw: r.f32()?,
            dimension: r.i32()?,
        },
        0x86 => ServerMessage::PlayerLeft { player_id: r.u32()? },
        0x87 => ServerMessage::PlayerMoved {
            player_id: r.u32()?,
            pos: r.vec3()?,
            yaw: r.f32()?,
            pitch: r.f32()?,
            gamemode: r.u8()?,
            sneaking: r.bool_()?,
            on_ground: r.bool_()?,
        },
        0x88 => ServerMessage::PlayerGamemode {
            player_id: r.u32()?,
            gamemode: r.u8()?,
        },
        0x89 => ServerMessage::Chat {
            sender: r.string()?,
            text: r.string()?,
        },
        0x8A => ServerMessage::System { text: r.string()? },
        0x8B => ServerMessage::Correction {
            pos: r.vec3()?,
            vel: r.vec3()?,
            yaw: r.f32()?,
            pitch: r.f32()?,
        },
        0x8C => ServerMessage::PlayerVitals {
            health: r.f32()?,
            hunger: r.u8()?,
            xp_level: r.u8()?,
            xp_progress: r.f32()?,
            armor: r.u8()?,
        },
        0x8D => {
            let inventory = r.inventory()?;
            let mut armor = [None; 4];
            for slot in armor.iter_mut() {
                if r.bool_()? {
                    let block_id = r.u16()?;
                    let count = r.u8()?;
                    *slot = Some(ItemStack { block_id, count });
                }
            }
            ServerMessage::InventorySync { inventory, armor }
        }
        0x8E => ServerMessage::TimeSync { time: r.u32()? },
        0x8F => ServerMessage::Pong { seq: r.u64()? },
        0x90 => ServerMessage::Kick { reason: r.string()? },
        0x91 => ServerMessage::EntitySpawn {
            entity_id: r.u32()?,
            kind: r.u8()?,
            pos: r.vec3()?,
            yaw: r.f32()?,
        },
        0x92 => ServerMessage::EntityMove {
            entity_id: r.u32()?,
            pos: r.vec3()?,
            yaw: r.f32()?,
            pitch: r.f32()?,
            health: r.f32()?,
            on_ground: r.bool_()?,
        },
        0x93 => ServerMessage::EntityDespawn { entity_id: r.u32()? },
        0x94 => {
            let pos = r.blockpos()?;
            let mut read_slot = |r: &mut Reader| -> Result<Option<ItemStack>, String> {
                Ok(if r.bool_()? {
                    Some(ItemStack {
                        block_id: r.u16()?,
                        count: r.u8()?,
                    })
                } else {
                    None
                })
            };
            let input = read_slot(&mut r)?;
            let fuel = read_slot(&mut r)?;
            let output = read_slot(&mut r)?;
            ServerMessage::FurnaceState {
                pos,
                input,
                fuel,
                output,
                cook_progress: r.f32()?,
                burn_progress: r.f32()?,
            }
        }
        0x95 => ServerMessage::FurnaceClose { pos: r.blockpos()? },
        0x96 => ServerMessage::DimensionChange { dimension: r.i32()? },
        0x97 => {
            let pos = r.blockpos()?;
            let mut slots: [Option<ItemStack>; 27] = [None; 27];
            for slot in slots.iter_mut() {
                *slot = if r.bool_()? {
                    Some(ItemStack {
                        block_id: r.u16()?,
                        count: r.u8()?,
                    })
                } else {
                    None
                };
            }
            ServerMessage::ChestState { pos, slots }
        }
        0x98 => ServerMessage::ChestClose { pos: r.blockpos()? },
        0x99 => {
            let pos = r.blockpos()?;
            let mut read_slot = |r: &mut Reader| -> Result<Option<ItemStack>, String> {
                Ok(if r.bool_()? {
                    Some(ItemStack {
                        block_id: r.u16()?,
                        count: r.u8()?,
                    })
                } else {
                    None
                })
            };
            let mut grid: [Option<ItemStack>; 9] = [None; 9];
            for slot in grid.iter_mut() {
                *slot = read_slot(&mut r)?;
            }
            let result = read_slot(&mut r)?;
            ServerMessage::CraftingState { pos, grid, result }
        }
        0x9a => ServerMessage::CraftingClose { pos: r.blockpos()? },
        other => return Err(format!("unknown server message id {other:#x}")),
    })
}

// ------------------------------------------------------------------ //

pub fn write_frame<W: Write>(w: &mut W, payload: &[u8]) -> std::io::Result<()> {
    w.write_all(&(payload.len() as u32).to_le_bytes())?;
    w.write_all(payload)?;
    w.flush()
}

/// Read one frame. `Ok(None)` on clean EOF at a frame boundary.
pub fn read_frame<R: Read>(r: &mut R) -> Result<Option<Vec<u8>>, String> {
    let mut header = [0u8; 4];
    match r.read_exact(&mut header) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.to_string()),
    }
    let len = u32::from_le_bytes(header) as usize;
    if len > MAX_FRAME {
        return Err(format!("frame too large: {len}"));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).map_err(|e| e.to_string())?;
    Ok(Some(buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_roundtrip() {
        let msgs = vec![
            ClientMessage::Hello {
                username: "Andy".into(),
                version: TargetVersion::Legacy189,
                skin_png: vec![1, 2, 3],
            },
            ClientMessage::MoveInput {
                seq: 9,
                forward: 0.5,
                strafe: -1.0,
                jump: true,
                sneak: false,
                sprint: true,
                fly_up: false,
                fly_down: true,
                fly_toggle: false,
                yaw: 1.25,
                pitch: -0.3,
                client_pos: Vec3::new(1.0, 65.0, -2.0),
            },
            ClientMessage::StartMining { pos: BlockPos::new(1, 64, 2) },
            ClientMessage::FinishMining { pos: BlockPos::new(1, 64, 2), face: 1 },
            ClientMessage::PlaceBlock { pos: BlockPos::new(1, 65, 2), face: 0, block_id: 5 },
            ClientMessage::SelectSlot { slot: 4 },
            ClientMessage::Chat { text: "bonjour".into() },
            ClientMessage::Respawn,
            ClientMessage::SetGamemode { mode: 1 },
            ClientMessage::Ping { seq: 77 },
            ClientMessage::AttackEntity { entity_id: 10001 },
            ClientMessage::Craft { recipe_id: 4 },
            ClientMessage::OpenFurnace { pos: BlockPos::new(1, 64, 2) },
            ClientMessage::CloseFurnace,
            ClientMessage::SwapSlots { a: 3, b: 40 },
            ClientMessage::InteractBlock { pos: BlockPos::new(4, 65, 4) },
        ];
        for m in msgs {
            let bytes = encode_client(&m);
            assert_eq!(decode_client(&bytes).unwrap(), m);
        }
    }

    #[test]
    fn server_roundtrip() {
        let mut inv = Inventory::creative_default();
        inv.give(crate::block::GLOWSTONE, 3);
        let msgs = vec![
            ServerMessage::Welcome {
                player_id: 7,
                seed: -42,
                version: TargetVersion::Modern264,
                gamemode: GameMode::Creative,
                hardcore: true,
                dimension: 0,
                spawn: Vec3::new(0.5, 70.0, 0.5),
                inventory: inv.clone(),
                motd: "hello".into(),
            },
            ServerMessage::ChunkData { cx: -1, cz: 2, data: vec![9; 100] },
            ServerMessage::ChunkUnload { cx: 0, cz: 0 },
            ServerMessage::BlockUpdate { pos: BlockPos::new(1, 2, 3), block_id: 21 },
            ServerMessage::PlayerJoined {
                player_id: 8,
                username: "Steve".into(),
                skin_png: vec![1],
                pos: Vec3::ZERO,
                yaw: 0.0,
                dimension: -1,
            },
            ServerMessage::PlayerLeft { player_id: 8 },
            ServerMessage::PlayerMoved {
                player_id: 8,
                pos: Vec3::new(1.0, 2.0, 3.0),
                yaw: 0.1,
                pitch: 0.2,
                gamemode: 0,
                sneaking: true,
                on_ground: true,
            },
            ServerMessage::PlayerGamemode { player_id: 8, gamemode: 3 },
            ServerMessage::Chat { sender: "A".into(), text: "hi".into() },
            ServerMessage::System { text: "x".into() },
            ServerMessage::Correction {
                pos: Vec3::ONE,
                vel: Vec3::ZERO,
                yaw: 0.0,
                pitch: 0.0,
            },
            ServerMessage::PlayerVitals { health: 12.5, hunger: 17, xp_level: 3, xp_progress: 0.25, armor: 7 },
            ServerMessage::InventorySync { inventory: inv, armor: [None; 4] },
            ServerMessage::TimeSync { time: 1000 },
            ServerMessage::Pong { seq: 5 },
            ServerMessage::Kick { reason: "bye".into() },
            ServerMessage::EntitySpawn { entity_id: 10001, kind: 1, pos: Vec3::new(1.0, 2.0, 3.0), yaw: 0.5 },
            ServerMessage::EntityMove { entity_id: 10001, pos: Vec3::ONE, yaw: 0.0, pitch: 0.0, health: 7.0, on_ground: true },
            ServerMessage::EntityDespawn { entity_id: 10001 },
            ServerMessage::FurnaceState {
                pos: BlockPos::new(1, 64, 2),
                input: Some(ItemStack { block_id: 1, count: 3 }),
                fuel: None,
                output: Some(ItemStack { block_id: 5, count: 1 }),
                cook_progress: 0.4,
                burn_progress: 0.9,
            },
            ServerMessage::FurnaceClose { pos: BlockPos::new(1, 64, 2) },
            ServerMessage::ChestState {
                pos: BlockPos::new(3, 65, 4),
                slots: std::array::from_fn(|i| {
                    if i == 0 {
                        Some(ItemStack { block_id: 4, count: 64 })
                    } else {
                        None
                    }
                }),
            },
            ServerMessage::ChestClose { pos: BlockPos::new(3, 65, 4) },
            ServerMessage::CraftingState {
                pos: BlockPos::new(5, 66, 6),
                grid: std::array::from_fn(|i| {
                    if i == 4 {
                        Some(ItemStack { block_id: 280, count: 2 })
                    } else {
                        None
                    }
                }),
                result: Some(ItemStack { block_id: 274, count: 1 }),
            },
            ServerMessage::CraftingClose { pos: BlockPos::new(5, 66, 6) },
            ServerMessage::DimensionChange { dimension: -1 },
        ];
        for m in msgs {
            let bytes = encode_server(&m);
            assert_eq!(decode_server(&bytes).unwrap(), m);
        }
    }

    #[test]
    fn framing_over_pipe() {
        let payload = encode_client(&ClientMessage::Respawn);
        let mut buf = Vec::new();
        write_frame(&mut buf, &payload).unwrap();
        let mut cursor = std::io::Cursor::new(buf);
        let got = read_frame(&mut cursor).unwrap().unwrap();
        assert_eq!(decode_client(&got).unwrap(), ClientMessage::Respawn);
        assert_eq!(read_frame(&mut cursor).unwrap(), None);
    }
}
