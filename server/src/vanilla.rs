//! Minecraft Java 1.8.9 (protocol 47) wire helpers.
//!
//! Pure packet encoding/decoding primitives (VarInt framing, chunk
//! data re-encoding from the shared chunk format, spawn/teleport
//! packets). Session state and translation live in `lib.rs`.
//! The modern 26.4 protocol (778) lives in `vanilla26.rs`.

use minecraft_common::block;
use minecraft_common::world::{Chunk, WORLD_HEIGHT};
use minecraft_common::Vec3;

pub fn write_varint(out: &mut Vec<u8>, value: i32) {
    let mut v = value as u32;
    loop {
        let mut b = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

pub fn write_string(out: &mut Vec<u8>, s: &str) {
    write_varint(out, s.len() as i32);
    out.extend_from_slice(s.as_bytes());
}

pub fn frame_packet(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 5);
    write_varint(&mut out, payload.len() as i32);
    out.extend_from_slice(payload);
    out
}

pub struct Reader<'a> {
    pub data: &'a [u8],
    pub pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Reader { data, pos: 0 }
    }
    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.pos + n > self.data.len() {
            return Err("truncated".into());
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    pub fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    pub fn bool_(&mut self) -> Result<bool, String> {
        Ok(self.u8()? != 0)
    }
    pub fn i16(&mut self) -> Result<i16, String> {
        let b = self.take(2)?;
        Ok(i16::from_be_bytes([b[0], b[1]]))
    }
    pub fn u16(&mut self) -> Result<u16, String> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }
    pub fn i32(&mut self) -> Result<i32, String> {
        let b = self.take(4)?;
        Ok(i32::from_be_bytes(b.try_into().unwrap()))
    }
    pub fn i64(&mut self) -> Result<i64, String> {
        let b = self.take(8)?;
        Ok(i64::from_be_bytes(b.try_into().unwrap()))
    }
    pub fn f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn f64(&mut self) -> Result<f64, String> {
        Ok(f64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    /// VarInt; Err("incomplete") when the buffer ends mid-varint.
    pub fn varint(&mut self) -> Result<i32, String> {
        let mut result: i32 = 0;
        let mut shift = 0u32;
        loop {
            if self.pos >= self.data.len() {
                return Err("incomplete".into());
            }
            let b = self.data[self.pos];
            self.pos += 1;
            result |= (((b & 0x7f) as i32) << shift) as i32;
            if b & 0x80 == 0 {
                return Ok(result);
            }
            shift += 7;
            if shift > 28 {
                return Err("varint too long".into());
            }
        }
    }
    pub fn string(&mut self) -> Result<String, String> {
        let len = self.varint()?;
        if len < 0 || len as usize > 65536 {
            return Err("string too long".into());
        }
        let b = self.take(len as usize)?;
        Ok(String::from_utf8_lossy(b).into_owned())
    }
}

/// Skip one NBT value of the given tag type (for held-item data).
/// Returns Err on truncation/unknown tags.
pub fn skip_nbt_value(r: &mut Reader, tag: u8) -> Result<(), String> {
    match tag {
        0 => Ok(()),
        1 => {
            r.take(1)?;
            Ok(())
        }
        2 => {
            r.take(2)?;
            Ok(())
        }
        3 | 5 => {
            r.take(4)?;
            Ok(())
        }
        4 | 6 => {
            r.take(8)?;
            Ok(())
        }
        7 => {
            let n = r.i32()?;
            if n < 0 {
                return Err("negative array len".into());
            }
            r.take(n as usize)?;
            Ok(())
        }
        8 => {
            let n = r.u16()? as usize;
            r.take(n)?;
            Ok(())
        }
        9 => {
            let elem = r.u8()?;
            let n = r.i32()?;
            if n < 0 {
                return Err("negative list len".into());
            }
            for _ in 0..n {
                skip_nbt_value(r, elem)?;
            }
            Ok(())
        }
        10 => skip_nbt_compound(r),
        11 => {
            let n = r.i32()?;
            if n < 0 {
                return Err("negative array len".into());
            }
            r.take(n as usize * 4)?;
            Ok(())
        }
        12 => {
            let n = r.i32()?;
            if n < 0 {
                return Err("negative array len".into());
            }
            r.take(n as usize * 8)?;
            Ok(())
        }
        _ => Err(format!("unknown nbt tag {tag}")),
    }
}

pub fn skip_nbt_compound(r: &mut Reader) -> Result<(), String> {
    loop {
        let tag = r.u8()?;
        if tag == 0 {
            return Ok(());
        }
        let nlen = r.u16()? as usize;
        r.take(nlen)?;
        skip_nbt_value(r, tag)?;
    }
}

/// 1.8.9 block state (id<<4 | meta) for one of our block ids.
pub fn legacy_state(id: u16) -> u32 {
    let meta: u32 = match id {
        x if x == block::REDSTONE_WIRE_ON => 14,
        x if x == block::REDSTONE_WIRE => 0,
        x if x == block::REDSTONE_LAMP => 1,
        x if x == block::REDSTONE_LAMP_ON => 0,
        x if x == block::DOOR => 1,
        x if x == block::DOOR_OPEN => 5,
        x if x == block::LEVER => 5,
        x if x == block::LEVER_ON => 13,
        x if x == block::BUTTON => 1,
        x if x == block::BUTTON_PRESSED => 9,
        _ => 0,
    };
    let legacy = block::def(id).and_then(|d| d.legacy_id).unwrap_or(1);
    ((legacy as u32) << 4) | meta
}

/// Reverse map: 1.8.9 numeric item/block id -> our id (blocks only
/// for placement; item ids map to item constants where defined).
pub fn from_legacy_id(legacy: u16) -> Option<u16> {
    block::DEFS
        .iter()
        .filter(|d| d.legacy_id == Some(legacy) && d.id < 1000)
        .map(|d| d.id)
        .next()
        .or_else(|| {
            block::DEFS
                .iter()
                .find(|d| d.legacy_id == Some(legacy))
                .map(|d| d.id)
        })
}

fn angle_byte(rad: f32) -> u8 {
    ((rad.to_degrees() * 256.0 / 360.0) as i32 & 0xff) as u8
}

pub fn position_packet(pos: Vec3, yaw: f32, pitch: f32, on_ground: bool) -> Vec<u8> {
    let mut p = Vec::with_capacity(41);
    write_varint(&mut p, 0x08);
    p.extend_from_slice(&(pos.x as f64).to_be_bytes());
    p.extend_from_slice(&(pos.y as f64).to_be_bytes());
    p.extend_from_slice(&(pos.z as f64).to_be_bytes());
    p.extend_from_slice(&yaw.to_degrees().to_be_bytes());
    p.extend_from_slice(&pitch.to_degrees().to_be_bytes());
    p.push(on_ground as u8);
    p
}

pub fn join_game_packet(
    entity_id: u32,
    gamemode: u8,
    dimension: i32,
    max_players: u8,
) -> Vec<u8> {
    // Real 1.8.9 layout: entity id, dimension-type byte with
    // the hardcore bit (0x08) packed in, dimension id byte,
    // gamemode byte, max players byte, difficulty as a STRING,
    // reduced-debug bool. (The caller passes gamemode with the
    // hardcore bit pre-merged for legacy reasons; unpack it.)
    let hardcore_bit = gamemode & 8;
    let clean_mode = gamemode & 7;
    let mut p = Vec::new();
    write_varint(&mut p, 0x01);
    p.extend_from_slice(&(entity_id as i32).to_be_bytes());
    p.push((dimension as u8) | hardcore_bit);
    p.push(dimension as i8 as u8);
    p.push(clean_mode);
    p.push(max_players);
    write_string(&mut p, "NORMAL");
    p.push(0); // reduced debug info
    p
}

pub fn respawn_packet(dimension: i32, gamemode: u8) -> Vec<u8> {
    // Real 1.8.9 Respawn: dimension id int, gamemode byte,
    // dimension-type byte, difficulty STRING.
    let mut p = Vec::new();
    write_varint(&mut p, 0x07);
    p.extend_from_slice(&dimension.to_be_bytes());
    p.push(gamemode & 7);
    p.push(dimension as u8);
    write_string(&mut p, "NORMAL");
    p
}

pub fn chat_packet(text: &str) -> Vec<u8> {
    let mut p = Vec::new();
    write_varint(&mut p, 0x02);
    let json = format!("{{\"text\":\"{}\"}}", escape_json(text));
    write_string(&mut p, &json);
    p.push(0); // position: chat
    p
}

pub fn disconnect_packet(reason: &str) -> Vec<u8> {
    let mut p = Vec::new();
    write_varint(&mut p, 0x40);
    let json = format!("{{\"text\":\"{}\"}}", escape_json(reason));
    write_string(&mut p, &json);
    p
}

pub fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

pub fn update_health_packet(health: f32, hunger: u8) -> Vec<u8> {
    let mut p = Vec::new();
    write_varint(&mut p, 0x06);
    p.extend_from_slice(&health.to_be_bytes());
    write_varint(&mut p, hunger as i32);
    p.extend_from_slice(&5.0f32.to_be_bytes()); // saturation
    p
}

pub fn time_update_packet(time: u32) -> Vec<u8> {
    let mut p = Vec::new();
    write_varint(&mut p, 0x03);
    p.extend_from_slice(&0i64.to_be_bytes());
    p.extend_from_slice(&(time as i64).to_be_bytes());
    p
}

pub fn held_item_change_packet(slot: u8) -> Vec<u8> {
    let mut p = Vec::new();
    write_varint(&mut p, 0x09);
    p.extend_from_slice(&(slot as i16).to_be_bytes());
    p
}

pub fn block_change_packet(pos: minecraft_common::world::BlockPos, block_id: u16) -> Vec<u8> {
    let mut p = Vec::new();
    write_varint(&mut p, 0x23);
    p.extend_from_slice(&pos.x.to_be_bytes());
    p.push((pos.y & 0xff) as u8); // 1.8.9 uses a single byte for y in block change? (see below)
    // NOTE: 1.8.9 Block Change packs y as one byte (0-255 world height).
    p.extend_from_slice(&pos.z.to_be_bytes());
    write_varint(&mut p, legacy_state(block_id) as i32);
    p
}

pub fn spawn_player_packet(
    entity_id: u32,
    uuid: &[u8; 16],
    pos: Vec3,
    yaw: f32,
    pitch: f32,
) -> Vec<u8> {
    let mut p = Vec::new();
    write_varint(&mut p, 0x0c);
    write_varint(&mut p, entity_id as i32);
    p.extend_from_slice(uuid);
    p.extend_from_slice(&((pos.x * 32.0) as i32).to_be_bytes());
    p.extend_from_slice(&((pos.y * 32.0) as i32).to_be_bytes());
    p.extend_from_slice(&((pos.z * 32.0) as i32).to_be_bytes());
    p.push(angle_byte(yaw));
    p.push(angle_byte(pitch));
    // Metadata must not be empty: a.readWatchableObjects returns
    // null for a bare terminator and the client handler then
    // NPEs dereferencing its watcher. Send the shared flags
    // entry (index 0, byte type, value 0) like a vanilla server.
    p.extend_from_slice(&[0x00, 0x00, 0x7f]);
    p
}

pub fn spawn_mob_packet(entity_id: u32, mob_type: u8, pos: Vec3, yaw: f32, pitch: f32) -> Vec<u8> {
    let mut p = Vec::new();
    write_varint(&mut p, 0x0f);
    write_varint(&mut p, entity_id as i32);
    p.push(mob_type);
    p.extend_from_slice(&((pos.x * 32.0) as i32).to_be_bytes());
    p.extend_from_slice(&((pos.y * 32.0) as i32).to_be_bytes());
    p.extend_from_slice(&((pos.z * 32.0) as i32).to_be_bytes());
    p.push(angle_byte(yaw));
    p.push(angle_byte(pitch));
    p.push(angle_byte(yaw)); // head pitch
    p.extend_from_slice(&0i16.to_be_bytes());
    p.extend_from_slice(&0i16.to_be_bytes());
    p.extend_from_slice(&0i16.to_be_bytes());
    p.extend_from_slice(&[0x00, 0x00, 0x7f]); // flags entry + terminator (see spawn_player_packet)
    p
}

pub fn entity_teleport_packet(
    entity_id: u32,
    pos: Vec3,
    yaw: f32,
    pitch: f32,
    on_ground: bool,
) -> Vec<u8> {
    let mut p = Vec::new();
    write_varint(&mut p, 0x18);
    write_varint(&mut p, entity_id as i32);
    p.extend_from_slice(&((pos.x * 32.0) as i32).to_be_bytes());
    p.extend_from_slice(&((pos.y * 32.0) as i32).to_be_bytes());
    p.extend_from_slice(&((pos.z * 32.0) as i32).to_be_bytes());
    p.push(angle_byte(yaw));
    p.push(angle_byte(pitch));
    p.push(on_ground as u8);
    p
}

pub fn destroy_entities_packet(ids: &[u32]) -> Vec<u8> {
    let mut p = Vec::new();
    write_varint(&mut p, 0x13);
    write_varint(&mut p, ids.len() as i32);
    for id in ids {
        write_varint(&mut p, *id as i32);
    }
    p
}

/// Encode one 16x16 chunk column in the 1.8.9 Chunk Data format:
/// ground-up continuous, 4-bit palettes (rare ids collapse to
/// stone), full block/sky light so vanilla clients see it lit.
pub fn chunk_data_packet(cx: i32, cz: i32, chunk: &Chunk, dimension: i32) -> Vec<u8> {
    // 1.8.9 wire layout (verified against the real client):
    // per section in the mask, 4096 little-endian u16 global
    // block-state ids; then every section's block light (2048
    // bytes), then sky light (2048, unless the dimension has no
    // skylight), then the 256-byte biome array — all inside the
    // varint-sized byte array.
    let has_skylight = dimension != -1;
    let biome_byte: u8 = match dimension {
        -1 => 35, // nether wastes
        1 => 9,   // the end
        _ => 1,   // plains
    };
    let mut data: Vec<u8> = Vec::new();
    let mut bitmask: u16 = 0;
    let mut present: Vec<&minecraft_common::world::Section> = Vec::new();
    for (sec_idx, section) in chunk.sections.iter().enumerate() {
        let Some(section) = section else { continue };
        if section.data.iter().all(|id| *id == block::AIR) {
            continue;
        }
        bitmask |= 1 << sec_idx;
        present.push(section);
    }
    for section in &present {
        for id in section.data.iter() {
            data.extend_from_slice(&(legacy_state(*id) as u16).to_le_bytes());
        }
    }
    for _ in &present {
        data.extend(std::iter::repeat(0xffu8).take(2048)); // block light
    }
    if has_skylight {
        for _ in &present {
            data.extend(std::iter::repeat(0xffu8).take(2048)); // sky light
        }
    }
    data.extend(std::iter::repeat(biome_byte).take(256));
    let mut p = Vec::new();
    write_varint(&mut p, 0x21);
    p.extend_from_slice(&cx.to_be_bytes());
    p.extend_from_slice(&cz.to_be_bytes());
    p.push(1); // ground-up continuous
    p.extend_from_slice(&bitmask.to_be_bytes());
    write_varint(&mut p, data.len() as i32);
    p.extend_from_slice(&data);
    p
}

// ------------------------------------------------------------------ //
// Container / furnace GUI packets (1.8.9 clientbound)
// ------------------------------------------------------------------ //

/// Numeric item id this build shows for a stack in 1.8.9 clients.
pub fn legacy_item_id(id: u16) -> Option<u16> {
    block::def(id).and_then(|d| d.legacy_id).or_else(|| match id {
        block::ITEM_RAW_IRON => Some(15),
        block::ITEM_RAW_GOLD => Some(14),
        _ => None,
    })
}

pub fn write_slot189(out: &mut Vec<u8>, stack: &Option<(u16, u8)>) {
    match stack {
        Some((id, count)) => match legacy_item_id(*id) {
            Some(lid) => {
                out.extend_from_slice(&(lid as i16).to_be_bytes());
                out.push(*count);
                out.extend_from_slice(&0i16.to_be_bytes()); // damage
                out.push(0); // no NBT compound
            }
            None => out.extend_from_slice(&(-1i16).to_be_bytes()),
        },
        None => out.extend_from_slice(&(-1i16).to_be_bytes()),
    }
}

pub fn open_window_packet(window: u8, inventory_type: &str, title: &str, slot_count: u8) -> Vec<u8> {
    let mut p = Vec::new();
    write_varint(&mut p, 0x2d);
    p.push(window);
    write_string(&mut p, inventory_type);
    write_string(&mut p, &format!("{{\"text\":\"{}\"}}", escape_json(title)));
    p.push(slot_count);
    p.extend_from_slice(&0i32.to_be_bytes()); // entity id (unused)
    p
}

pub fn close_window_packet(window: u8) -> Vec<u8> {
    let mut p = Vec::new();
    write_varint(&mut p, 0x2e);
    p.push(window);
    p
}

pub fn set_slot_packet(window: u8, slot: i16, stack: &Option<(u16, u8)>) -> Vec<u8> {
    let mut p = Vec::new();
    write_varint(&mut p, 0x2f);
    p.push(window);
    p.extend_from_slice(&slot.to_be_bytes());
    write_slot189(&mut p, stack);
    p
}

pub fn window_items_packet(window: u8, slots: &[Option<(u16, u8)>]) -> Vec<u8> {
    let mut p = Vec::new();
    write_varint(&mut p, 0x30);
    p.push(window);
    p.extend_from_slice(&(slots.len() as i16).to_be_bytes());
    for s in slots {
        write_slot189(&mut p, s);
    }
    p
}

pub fn window_property_packet(window: u8, property: i16, value: i16) -> Vec<u8> {
    let mut p = Vec::new();
    write_varint(&mut p, 0x31);
    p.push(window);
    p.extend_from_slice(&property.to_be_bytes());
    p.extend_from_slice(&value.to_be_bytes());
    p
}

pub fn confirm_transaction_packet(window: u8, action: i16, accepted: bool) -> Vec<u8> {
    let mut p = Vec::new();
    write_varint(&mut p, 0x32);
    p.push(window);
    p.extend_from_slice(&action.to_be_bytes());
    p.push(accepted as u8);
    p
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_roundtrip() {
        let mut r = Reader::new(&[0x2f]);
        assert_eq!(r.varint().unwrap(), 47);
        let mut buf = Vec::new();
        write_varint(&mut buf, 778);
        write_varint(&mut buf, -5);
        let mut r = Reader::new(&buf);
        assert_eq!(r.varint().unwrap(), 778);
        assert_eq!(r.varint().unwrap(), -5);
    }

    #[test]
    fn legacy_state_maps() {
        assert_eq!(legacy_state(block::STONE), 1 << 4);
        assert_eq!(legacy_state(block::GRASS_BLOCK), 2 << 4);
        assert_eq!(from_legacy_id(1), Some(block::STONE));
        assert_eq!(from_legacy_id(280), Some(block::ITEM_STICK));
    }

    #[test]
    fn chunk_packet_shape() {
        let mut chunk = Chunk::empty();
        chunk.set_local(0, 64, 0, block::STONE);
        let p = chunk_data_packet(0, 0, &chunk, 0);
        let mut r = Reader::new(&p);
        assert_eq!(r.varint().unwrap(), 0x21);
        let _cx = r.i32().unwrap();
        let _cz = r.i32().unwrap();
        assert_eq!(r.u8().unwrap(), 1);
        let mask = r.u16().unwrap();
        assert_ne!(mask, 0);
        let size = r.varint().unwrap() as usize;
        assert_eq!(size, r.remaining(), "size includes sections, light and biome");
    }
}
