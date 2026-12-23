//! Minecraft Java 26.4 (protocol 778) wire helpers.
//!
//! Modern protocol (states: Handshake -> Status/Login ->
//! Configuration -> Play). Packet IDs follow the documented
//! 26.3/protocol-777 layout carried forward to 778; block-state,
//! item and entity IDs are the vanilla global-palette defaults
//! (1.21.4 data-generator values, stable since then), with the
//! 26.4-only blocks appended after the last 1.21.4 state.
//!
//! Session state and translation live in `lib.rs`; this module is
//! pure packet building (plus small NBT construction for the
//! synchronized registries).

use minecraft_common::block;
use minecraft_common::world::{BlockPos, Chunk};
use minecraft_common::Vec3;

use super::vanilla::{write_string, write_varint, Reader};

// ------------------------------------------------------------------ //
// Primitive encoders
// ------------------------------------------------------------------ //

pub fn write_varlong(out: &mut Vec<u8>, value: i64) {
    let mut v = value as u64;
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

pub fn packet(id: i32, body: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(body.len() + 5);
    write_varint(&mut p, id);
    p.extend_from_slice(body);
    p
}

pub fn pack_position(pos: BlockPos) -> i64 {
    (((pos.x & 0x3ff_ffff) as i64) << 38)
        | (((pos.z & 0x3ff_ffff) as i64) << 12)
        | ((pos.y & 0xfff) as i64)
}

pub fn unpack_position(v: i64) -> BlockPos {
    let x = (v >> 38) as i32;
    let z = ((v << 26) >> 38) as i32;
    let y = ((v << 52) >> 52) as i32;
    BlockPos::new(x, y, z)
}

/// Text component encoded as an unnamed NBT string tag.
pub fn text_component(text: &str) -> Vec<u8> {
    let mut out = vec![8u8];
    out.extend_from_slice(&(text.len() as u16).to_be_bytes());
    out.extend_from_slice(text.as_bytes());
    out
}

fn angle_byte(rad: f32) -> u8 {
    ((rad.to_degrees() * 256.0 / 360.0) as i32 & 0xff) as u8
}

pub fn read_varlong(r: &mut Reader) -> Result<i64, String> {
    let mut result: i64 = 0;
    let mut shift = 0u32;
    loop {
        let b = r.u8()?;
        result |= (((b & 0x7f) as i64) << shift) as i64;
        if b & 0x80 == 0 {
            return Ok(result);
        }
        shift += 7;
        if shift > 63 {
            return Err("varlong too long".into());
        }
    }
}

// ------------------------------------------------------------------ //
// Minimal NBT builder (unnamed root compound on the wire)
// ------------------------------------------------------------------ //

#[derive(Default)]
pub struct NbtComp {
    buf: Vec<u8>,
}

impl NbtComp {
    pub fn new() -> Self {
        Self::default()
    }
    fn head(&mut self, ty: u8, name: &str) {
        self.buf.push(ty);
        self.buf.extend_from_slice(&(name.len() as u16).to_be_bytes());
        self.buf.extend_from_slice(name.as_bytes());
    }
    pub fn byte(&mut self, name: &str, v: i8) {
        self.head(1, name);
        self.buf.push(v as u8);
    }
    pub fn bool_(&mut self, name: &str, v: bool) {
        self.byte(name, v as i8);
    }
    pub fn int(&mut self, name: &str, v: i32) {
        self.head(3, name);
        self.buf.extend_from_slice(&v.to_be_bytes());
    }
    pub fn long(&mut self, name: &str, v: i64) {
        self.head(4, name);
        self.buf.extend_from_slice(&v.to_be_bytes());
    }
    pub fn float(&mut self, name: &str, v: f32) {
        self.head(5, name);
        self.buf.extend_from_slice(&v.to_be_bytes());
    }
    pub fn double(&mut self, name: &str, v: f64) {
        self.head(6, name);
        self.buf.extend_from_slice(&v.to_be_bytes());
    }
    pub fn string(&mut self, name: &str, v: &str) {
        self.head(8, name);
        self.buf.extend_from_slice(&(v.len() as u16).to_be_bytes());
        self.buf.extend_from_slice(v.as_bytes());
    }
    /// `payload` must come from `NbtComp::build`.
    pub fn compound(&mut self, name: &str, payload: &[u8]) {
        self.head(10, name);
        self.buf.extend_from_slice(payload);
    }
    /// List whose items are already-encoded payloads of `elem_type`.
    pub fn list(&mut self, name: &str, elem_type: u8, items: &[Vec<u8>]) {
        self.head(9, name);
        self.buf.push(elem_type);
        self.buf.extend_from_slice(&(items.len() as i32).to_be_bytes());
        for it in items {
            self.buf.extend_from_slice(it);
        }
    }
    pub fn build(mut self) -> Vec<u8> {
        self.buf.push(0);
        self.buf
    }
    /// Wrap a built compound payload as an unnamed root tag.
    pub fn root(payload: &[u8]) -> Vec<u8> {
        let mut out = vec![10u8];
        out.extend_from_slice(payload);
        out
    }
}

// ------------------------------------------------------------------ //
// Vanilla global palettes (block states / items / entity types)
// ------------------------------------------------------------------ //

/// Global block-state ID for one of our block ids (vanilla default
/// state unless a powered/open variant is tracked separately).
pub fn state_id(id: u16) -> i32 {
    match id {
        x if x == block::AIR => 0,
        x if x == block::STONE => 1,
        x if x == block::GRASS_BLOCK => 9,
        x if x == block::DIRT => 10,
        x if x == block::COBBLESTONE => 14,
        x if x == block::PLANKS => 15,
        x if x == block::LOG => 137,
        x if x == block::LEAVES => 279,
        x if x == block::SAND => 118,
        x if x == block::GRAVEL => 124,
        x if x == block::GLASS => 562,
        x if x == block::WATER => 86,
        x if x == block::LAVA => 102,
        x if x == block::BEDROCK => 85,
        x if x == block::BRICKS => 2136,
        x if x == block::SNOW_BLOCK => 5950,
        x if x == block::ICE => 5949,
        x if x == block::PACKED_ICE => 11625,
        x if x == block::SANDSTONE => 578,
        x if x == block::STONE_BRICKS => 6770,
        x if x == block::OBSIDIAN => 2397,
        x if x == block::GLOWSTONE => 6032,
        x if x == block::CRAFTING_TABLE => 4332,
        x if x == block::FURNACE => 4350,
        x if x == block::CHEST => 3010,
        x if x == block::TNT => 2138,
        x if x == block::DIAMOND_ORE => 4329,
        x if x == block::IRON_ORE => 131,
        x if x == block::COAL_ORE => 133,
        x if x == block::GOLD_ORE => 129,
        x if x == block::DEEPSLATE => 25918,
        x if x == block::CLAY => 5967,
        x if x == block::WOOL => 2090,
        // redstone_wire: east/north/power/south/west, connections
        // "none" (2), power 0 for the off wire.
        x if x == block::REDSTONE_WIRE => 4193,
        // Same, power 15 (our powered-wire block tracks no level).
        x if x == block::REDSTONE_WIRE_ON => 4328,
        x if x == block::REDSTONE_LAMP => 8192, // lit=false
        x if x == block::REDSTONE_LAMP_ON => 8191, // lit=true
        x if x == block::DOOR => 4688,
        x if x == block::DOOR_OPEN => 4686,
        x if x == block::LEVER => 5794, // floor, north, off
        x if x == block::LEVER_ON => 5793, // floor, north, on
        x if x == block::BUTTON => 5918, // floor, north, off
        x if x == block::BUTTON_PRESSED => 5917, // floor, north, on
        x if x == block::NETHERRACK => 6018,
        x if x == block::SOUL_SAND => 6019,
        x if x == block::NETHER_BRICK => 8046,
        x if x == block::MAGMA_BLOCK => 13556,
        x if x == block::NETHER_PORTAL => 6033,
        x if x == block::END_PORTAL => 8180,
        x if x == block::END_PORTAL_FRAME_EYE => 8181,
        x if x == block::END_PORTAL_FRAME => 8185,
        x if x == block::END_STONE => 8189,
        x if x == block::CALCITE => 23329,
        // 26.4-only blocks appended after the 1.21.4 palette (27865).
        x if x == block::BRITTLE_ICE => 27866,
        x if x == block::POLISHED_CALCITE => 27867,
        x if x == block::CHISELED_PACKED_ICE => 27868,
        x if x == block::PACKED_ICE_BRICKS => 27869,
        x if x == block::SNOW_BRICKS => 27870,
        _ => 1, // items have no block state; stone as a safe fallback
    }
}

/// `minecraft:item` registry ID, or None for ids our inventory
/// should never hold (portal block, plain fluids).
pub fn item_id(id: u16) -> Option<i32> {
    Some(match id {
        x if x == block::STONE => 1,
        x if x == block::DEEPSLATE => 8,
        x if x == block::CALCITE => 11,
        x if x == block::GRASS_BLOCK => 27,
        x if x == block::DIRT => 28,
        x if x == block::COBBLESTONE => 35,
        x if x == block::PLANKS => 36,
        x if x == block::BEDROCK => 58,
        x if x == block::SAND => 59,
        x if x == block::GRAVEL => 63,
        x if x == block::COAL_ORE => 64,
        x if x == block::IRON_ORE => 66,
        x if x == block::GOLD_ORE => 70,
        x if x == block::DIAMOND_ORE => 78,
        x if x == block::LOG => 134,
        x if x == block::LEAVES => 182,
        x if x == block::GLASS => 195,
        x if x == block::SANDSTONE => 198,
        x if x == block::WOOL => 209,
        x if x == block::BRICKS => 298,
        x if x == block::OBSIDIAN => 303,
        x if x == block::CHEST => 313,
        x if x == block::CRAFTING_TABLE => 314,
        x if x == block::FURNACE => 316,
        x if x == block::ICE => 320,
        x if x == block::SNOW_BLOCK => 321,
        x if x == block::CLAY => 323,
        x if x == block::NETHERRACK => 340,
        x if x == block::SOUL_SAND => 341,
        x if x == block::GLOWSTONE => 347,
        x if x == block::STONE_BRICKS => 355,
        x if x == block::NETHER_BRICK => 388,
        x if x == block::PACKED_ICE => 486,
        x if x == block::MAGMA_BLOCK => 539,
        x if x == block::END_PORTAL_FRAME => 398,
        x if x == block::END_PORTAL_FRAME_EYE => 398,
        x if x == block::END_STONE => 399,
        x if x == block::REDSTONE_WIRE || x == block::REDSTONE_WIRE_ON => 680,
        x if x == block::LEVER || x == block::LEVER_ON => 695,
        x if x == block::TNT => 702,
        x if x == block::REDSTONE_LAMP || x == block::REDSTONE_LAMP_ON => 703,
        x if x == block::BUTTON || x == block::BUTTON_PRESSED => 705,
        x if x == block::DOOR || x == block::DOOR_OPEN => 736,
        x if x == block::ITEM_FLINT_AND_STEEL => 829,
        x if x == block::ITEM_COAL => 834,
        x if x == block::ITEM_DIAMOND => 836,
        x if x == block::ITEM_RAW_IRON => 841,
        x if x == block::ITEM_IRON_INGOT => 842,
        x if x == block::ITEM_RAW_GOLD => 845,
        x if x == block::ITEM_GOLD_INGOT => 846,
        x if x == block::ITEM_WOODEN_PICKAXE => 851,
        x if x == block::ITEM_STICK => 879,
        x if x == block::ITEM_FLINT => 911,
        x if x == block::ITEM_RAW_PORKCHOP => 912,
        x if x == block::ITEM_COOKED_PORKCHOP => 913,
        x if x == block::ITEM_LEATHER => 946,
        x if x == block::ITEM_RAW_BEEF => 1037,
        x if x == block::ITEM_COOKED_BEEF => 1038,
        x if x == block::ITEM_RAW_CHICKEN => 1039,
        x if x == block::ITEM_COOKED_CHICKEN => 1040,
        x if x == block::ITEM_ROTTEN_FLESH => 1041,
        x if x == block::ITEM_GOLD_NUGGET => 1045,
        x if x == block::ITEM_EYE_OF_ENDER => 1055,
        x if x == block::ITEM_LEATHER_HELMET => 887,
        x if x == block::ITEM_LEATHER_CHESTPLATE => 888,
        x if x == block::ITEM_LEATHER_LEGGINGS => 889,
        x if x == block::ITEM_LEATHER_BOOTS => 890,
        x if x == block::ITEM_IRON_HELMET => 895,
        x if x == block::ITEM_IRON_CHESTPLATE => 896,
        x if x == block::ITEM_IRON_LEGGINGS => 897,
        x if x == block::ITEM_IRON_BOOTS => 898,
        x if x == block::ITEM_RAW_MUTTON => 1183,
        x if x == block::ITEM_COOKED_MUTTON => 1184,
        x if x == block::ITEM_FEATHER => 882,
        // 26.4-only blocks (appended item ids).
        x if x == block::BRITTLE_ICE => 1400,
        x if x == block::POLISHED_CALCITE => 1401,
        x if x == block::CHISELED_PACKED_ICE => 1402,
        x if x == block::PACKED_ICE_BRICKS => 1403,
        x if x == block::SNOW_BRICKS => 1404,
        _ => return None,
    })
}

pub fn from_item_id(legacy: i32) -> Option<u16> {
    block::DEFS.iter().find_map(|d| {
        if item_id(d.id) == Some(legacy) {
            Some(d.id)
        } else {
            None
        }
    })
}

/// `minecraft:entity_type` registry ID (vanilla global palette).
pub fn entity_type_id(kind: u8) -> i32 {
    use minecraft_common::entity::MobKind;
    match MobKind::from_id(kind) {
        Some(MobKind::Pig) => 94,
        Some(MobKind::Cow) => 28,
        Some(MobKind::Sheep) => 104,
        Some(MobKind::Chicken) => 25,
        Some(MobKind::Zombie) => 143,
        Some(MobKind::PiglinZombie) => 146,
        Some(MobKind::EnderDragon) => 41,
        None => 147, // player
    }
}

pub fn uuid_for_entity(entity_id: u32) -> [u8; 16] {
    let mut u = [0u8; 16];
    u[0..4].copy_from_slice(&(entity_id ^ 0x4d43_u32).to_be_bytes());
    u[4..8].copy_from_slice(&entity_id.wrapping_mul(2654435761).to_be_bytes());
    u[8..12].copy_from_slice(&(entity_id ^ 0x9e37_79b9).to_be_bytes());
    u[12..16].copy_from_slice(&(entity_id.wrapping_mul(40503) ^ 0x2545_f491).to_be_bytes());
    u[6] = (u[6] & 0x0f) | 0x40;
    u[8] = (u[8] & 0x3f) | 0x80;
    u
}

pub fn hashed_seed(seed: i64) -> i64 {
    minecraft_common::worldgen::hash64(seed as u64 ^ 0xfeed_face_cafe) as i64
}

// ------------------------------------------------------------------ //
// Login / Configuration packets
// ------------------------------------------------------------------ //

pub fn login_success_packet(uuid: &[u8; 16], name: &str) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(uuid);
    write_string(&mut b, name);
    write_varint(&mut b, 0); // profile properties
    packet(0x02, &b)
}

pub fn login_disconnect_packet(reason: &str) -> Vec<u8> {
    packet(0x00, &text_component(reason))
}

pub fn known_packs_packet() -> Vec<u8> {
    let mut b = Vec::new();
    write_varint(&mut b, 1);
    write_string(&mut b, "minecraft");
    write_string(&mut b, "core");
    write_string(&mut b, "5136");
    packet(0x0f, &b)
}

pub fn registry_data_packet(registry: &str, entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut b = Vec::new();
    write_string(&mut b, registry);
    write_varint(&mut b, entries.len() as i32);
    for (name, nbt_root) in entries {
        write_string(&mut b, name);
        b.push(1); // data present
        b.extend_from_slice(nbt_root);
    }
    packet(0x07, &b)
}

fn dimension_type_nbt(kind: &str) -> Vec<u8> {
    let (natural, piglin_safe, bed_works, respawn_anchor, skylight, ultrawarm, ceiling, dragon, effects, infiniburn, scale, logical) = match kind {
        "the_nether" => (false, true, false, true, false, true, true, false, "minecraft:the_nether", "#minecraft:infiniburn_nether", 8.0, 128),
        "the_end" => (false, false, false, false, false, false, false, true, "minecraft:the_end", "#minecraft:infiniburn_overworld", 1.0, 256),
        _ => (true, false, true, false, true, false, false, false, "minecraft:overworld", "#minecraft:infiniburn_overworld", 1.0, 256),
    };
    let mut spawn_light = NbtComp::new();
    spawn_light.string("type", "minecraft:uniform");
    spawn_light.int("min_inclusive", 0);
    spawn_light.int("max_inclusive", 7);
    let spawn_light = spawn_light.build();
    let mut c = NbtComp::new();
    c.float("ambient_light", 0.0);
    c.int("height", 256);
    c.int("logical_height", logical);
    c.string("infiniburn", infiniburn);
    c.int("min_y", 0);
    c.compound("monster_spawn_light_level", &spawn_light);
    c.int("monster_spawn_block_light_limit", 0);
    c.bool_("natural", natural);
    c.bool_("piglin_safe", piglin_safe);
    c.bool_("bed_works", bed_works);
    c.bool_("has_raids", true);
    c.bool_("respawn_anchor_works", respawn_anchor);
    c.bool_("has_skylight", skylight);
    c.bool_("ultrawarm", ultrawarm);
    c.string("effects", effects);
    c.double("coordinate_scale", scale);
    c.bool_("has_ceiling", ceiling);
    c.bool_("dragon_fight", dragon);
    NbtComp::root(&c.build())
}

fn biome_nbt(kind: &str) -> Vec<u8> {
    let (temp, downfall, precipitation, sky, fog) = match kind {
        "nether_wastes" => (2.0f32, 0.0f32, "none", 0x47040d, 0x3f0a08),
        "the_end" => (0.5, 0.0, "none", 0x0b0b0b, 0x050505),
        _ => (0.8, 0.4, "rain", 0x78a7ff, 0xc0d8ff),
    };
    let mut effects = NbtComp::new();
    effects.int("sky_color", sky as i32);
    effects.int("fog_color", fog as i32);
    effects.int("water_color", 0x3f76e4);
    effects.int("water_fog_color", 0x050533);
    let effects = effects.build();
    // features: 11 empty lists (list of lists).
    let empty_list = {
        let mut v = vec![9u8];
        v.extend_from_slice(&0i32.to_be_bytes());
        v
    };
    let feature_rows: Vec<Vec<u8>> = (0..11).map(|_| empty_list.clone()).collect();
    let mut c = NbtComp::new();
    c.float("temperature", temp);
    c.string("temperature_modifier", "none");
    c.float("downfall", downfall);
    c.string("precipitation", precipitation);
    c.compound("effects", &effects);
    c.list("features", 9, &feature_rows);
    c.compound("spawners", &NbtComp::new().build());
    c.compound("carvers", &NbtComp::new().build());
    NbtComp::root(&c.build())
}

fn chat_type_nbt(translation_key: &str, params: &[&str]) -> Vec<u8> {
    let holder = |key: &str, ps: &[&str]| -> Vec<u8> {
        let pitems: Vec<Vec<u8>> = ps.iter().map(|p| {
            let mut v = Vec::new();
            v.extend_from_slice(&(p.len() as u16).to_be_bytes());
            v.extend_from_slice(p.as_bytes());
            v
        }).collect();
        let mut h = NbtComp::new();
        h.string("translation_key", key);
        h.list("parameters", 8, &pitems);
        h.compound("style", &NbtComp::new().build());
        h.build()
    };
    let mut c = NbtComp::new();
    c.compound("chat", &holder(translation_key, params));
    c.compound("narration", &holder(translation_key, params));
    NbtComp::root(&c.build())
}

fn damage_type_nbt(message_id: &str) -> Vec<u8> {
    let mut c = NbtComp::new();
    c.string("message_id", message_id);
    c.string("scaling", "when_caused_by_living_non_player");
    NbtComp::root(&c.build())
}

/// Configuration packets sent after the known-packs negotiation:
/// synchronized registries, feature flags, (empty) tags, finish.
pub fn configuration_packets() -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    out.push(registry_data_packet(
        "minecraft:dimension_type",
        &[
            ("minecraft:overworld", dimension_type_nbt("overworld")),
            ("minecraft:the_nether", dimension_type_nbt("the_nether")),
            ("minecraft:the_end", dimension_type_nbt("the_end")),
        ],
    ));
    out.push(registry_data_packet(
        "minecraft:worldgen/biome",
        &[
            ("minecraft:plains", biome_nbt("plains")),
            ("minecraft:nether_wastes", biome_nbt("nether_wastes")),
            ("minecraft:the_end", biome_nbt("the_end")),
        ],
    ));
    out.push(registry_data_packet(
        "minecraft:damage_type",
        &[
            ("minecraft:generic", damage_type_nbt("generic")),
            ("minecraft:fall", damage_type_nbt("fall")),
        ],
    ));
    out.push(registry_data_packet(
        "minecraft:chat_type",
        &[
            ("minecraft:chat", chat_type_nbt("chat.type.text", &["sender", "content"])),
            ("minecraft:system", chat_type_nbt("chat.type.system", &["content"])),
            ("minecraft:game_info", chat_type_nbt("chat.type.system", &["content"])),
        ],
    ));
    // Feature flags (0x0d): minecraft:vanilla.
    let mut b = Vec::new();
    write_varint(&mut b, 1);
    write_string(&mut b, "minecraft:vanilla");
    out.push(packet(0x0d, &b));
    // Update tags (0x0e): none (prefixed array of 0).
    out.push(packet(0x0e, &[0]));
    // Finish configuration (0x03).
    out.push(packet(0x03, &[]));
    out
}

// ------------------------------------------------------------------ //
// Play packets
// ------------------------------------------------------------------ //

pub fn login_play_packet(
    entity_id: i32,
    hardcore: bool,
    gamemode: u8,
    dimension: i32,
    seed: i64,
    max_players: i32,
    view_distance: i32,
) -> Vec<u8> {
    let (dim_type, dim_name) = if dimension == -1 {
        (1, "minecraft:the_nether")
    } else if dimension == 1 {
        (2, "minecraft:the_end")
    } else {
        (0, "minecraft:overworld")
    };
    let mut b = Vec::new();
    b.extend_from_slice(&entity_id.to_be_bytes());
    b.push(hardcore as u8);
    let dims = ["minecraft:overworld", "minecraft:the_nether", "minecraft:the_end"];
    write_varint(&mut b, dims.len() as i32);
    for d in dims {
        write_string(&mut b, d);
    }
    write_varint(&mut b, max_players);
    write_varint(&mut b, view_distance);
    write_varint(&mut b, view_distance); // simulation distance
    b.push(0); // reduced debug info
    b.push(1); // enable respawn screen
    b.push(0); // do limited crafting
    write_varint(&mut b, dim_type);
    write_string(&mut b, dim_name);
    b.extend_from_slice(&hashed_seed(seed).to_be_bytes());
    write_varint(&mut b, gamemode as i32);
    write_varint(&mut b, 0); // previous gamemode: undefined
    b.push(0); // is debug
    b.push(0); // is flat
    b.push(0); // has death location
    write_varint(&mut b, 0); // portal cooldown
    write_varint(&mut b, 64); // sea level
    b.push(0); // enforce secure chat (offline server)
    b.push(0); // online mode (offline server)
    packet(0x32, &b)
}

pub fn respawn_play_packet(dimension: i32, gamemode: u8, seed: i64) -> Vec<u8> {
    let (dim_type, dim_name) = if dimension == -1 {
        (1, "minecraft:the_nether")
    } else if dimension == 1 {
        (2, "minecraft:the_end")
    } else {
        (0, "minecraft:overworld")
    };
    let mut b = Vec::new();
    write_varint(&mut b, dim_type);
    write_string(&mut b, dim_name);
    b.extend_from_slice(&hashed_seed(seed).to_be_bytes());
    write_varint(&mut b, gamemode as i32);
    write_varint(&mut b, 0);
    b.push(0); // debug
    b.push(0); // flat
    b.push(0); // has death location
    write_varint(&mut b, 0); // portal cooldown
    write_varint(&mut b, 64); // sea level
    b.push(0x01 | 0x02); // data kept: attributes + metadata
    packet(0x54, &b)
}

pub fn synchronize_position_packet(
    teleport_id: i32,
    pos: Vec3,
    vel: Vec3,
    yaw_rad: f32,
    pitch_rad: f32,
) -> Vec<u8> {
    let mut b = Vec::new();
    write_varint(&mut b, teleport_id);
    for v in [pos.x, pos.y, pos.z, vel.x, vel.y, vel.z] {
        b.extend_from_slice(&(v as f64).to_be_bytes());
    }
    b.extend_from_slice(&yaw_rad.to_degrees().to_be_bytes());
    b.extend_from_slice(&pitch_rad.to_degrees().to_be_bytes());
    b.extend_from_slice(&0i32.to_be_bytes()); // teleport flags: absolute
    packet(0x49, &b)
}

pub fn entity_position_sync_packet(
    entity_id: i32,
    pos: Vec3,
    yaw_rad: f32,
    pitch_rad: f32,
    on_ground: bool,
) -> Vec<u8> {
    let mut b = Vec::new();
    write_varint(&mut b, entity_id);
    write_varint(&mut b, 0); // path type: linear
    for v in [pos.x, pos.y, pos.z] {
        b.extend_from_slice(&(v as f64).to_be_bytes());
    }
    b.extend_from_slice(&yaw_rad.to_degrees().to_be_bytes());
    b.extend_from_slice(&pitch_rad.to_degrees().to_be_bytes());
    b.push(on_ground as u8);
    packet(0x23, &b)
}

pub fn add_entity_packet(
    entity_id: i32,
    uuid: &[u8; 16],
    entity_type: i32,
    pos: Vec3,
    yaw_rad: f32,
    pitch_rad: f32,
) -> Vec<u8> {
    let mut b = Vec::new();
    write_varint(&mut b, entity_id);
    b.extend_from_slice(uuid);
    write_varint(&mut b, entity_type);
    for v in [pos.x, pos.y, pos.z] {
        b.extend_from_slice(&(v as f64).to_be_bytes());
    }
    write_varlong(&mut b, 0); // velocity LpVec3: zero
    write_varlong(&mut b, 0);
    write_varlong(&mut b, 0);
    b.push(angle_byte(pitch_rad));
    b.push(angle_byte(yaw_rad));
    b.push(angle_byte(yaw_rad)); // head yaw
    write_varint(&mut b, 0); // data
    packet(0x01, &b)
}

/// Player Info Update (71) adding one player with gamemode/listed/ping/hat.
pub fn player_info_add_packet(uuid: &[u8; 16], name: &str, gamemode: u8) -> Vec<u8> {
    let mut b = Vec::new();
    b.push(0x01 | 0x04 | 0x08 | 0x10 | 0x80);
    write_varint(&mut b, 1);
    b.extend_from_slice(uuid);
    write_string(&mut b, name);
    write_varint(&mut b, 0); // profile properties
    write_varint(&mut b, gamemode as i32); // update game mode
    b.push(1); // listed
    write_varint(&mut b, 0); // ping (unknown)
    b.push(1); // hat visible
    packet(0x47, &b)
}

/// Player Info Update (71) with only the game-mode action.
pub fn player_info_gamemode_packet(uuid: &[u8; 16], gamemode: u8) -> Vec<u8> {
    let mut b = Vec::new();
    b.push(0x04);
    write_varint(&mut b, 1);
    b.extend_from_slice(uuid);
    write_varint(&mut b, gamemode as i32);
    packet(0x47, &b)
}

pub fn player_info_remove_packet(uuids: &[[u8; 16]]) -> Vec<u8> {
    let mut b = Vec::new();
    write_varint(&mut b, uuids.len() as i32);
    for u in uuids {
        b.extend_from_slice(u);
    }
    packet(0x46, &b)
}

pub fn remove_entities_packet(ids: &[i32]) -> Vec<u8> {
    let mut b = Vec::new();
    write_varint(&mut b, ids.len() as i32);
    for id in ids {
        write_varint(&mut b, *id);
    }
    packet(0x4e, &b)
}

pub fn block_update_packet(pos: BlockPos, block_id: u16) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&pack_position(pos).to_be_bytes());
    write_varint(&mut b, state_id(block_id));
    packet(0x08, &b)
}

pub fn forget_chunk_packet(cx: i32, cz: i32) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&cz.to_be_bytes()); // note: z first
    b.extend_from_slice(&cx.to_be_bytes());
    packet(0x26, &b)
}

pub fn set_center_chunk_packet(cx: i32, cz: i32) -> Vec<u8> {
    let mut b = Vec::new();
    write_varint(&mut b, cx);
    write_varint(&mut b, cz);
    packet(0x60, &b)
}

pub fn set_health_packet(health: f32, hunger: u8) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&health.to_be_bytes());
    write_varint(&mut b, hunger as i32);
    b.extend_from_slice(&5.0f32.to_be_bytes());
    packet(0x6a, &b)
}

pub fn set_experience_packet(level: i32, progress: f32) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&progress.to_be_bytes());
    write_varint(&mut b, level);
    write_varint(&mut b, level * 100);
    packet(0x69, &b)
}

pub fn set_time_packet(_time: u32) -> Vec<u8> {
    // Time is carried by world clocks in 778; with no clocks
    // registered the client keeps its default daylight cycle.
    let mut b = Vec::new();
    b.extend_from_slice(&0i64.to_be_bytes()); // world age
    write_varint(&mut b, 0); // no clocks
    packet(0x73, &b)
}

pub fn set_held_slot_packet(slot: u8) -> Vec<u8> {
    let mut b = Vec::new();
    write_varint(&mut b, slot as i32);
    packet(0x6b, &b)
}

pub fn system_chat_packet(text: &str) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&text_component(text));
    b.push(0); // overlay: false
    packet(0x7c, &b)
}

pub fn play_disconnect_packet(reason: &str) -> Vec<u8> {
    packet(0x20, &text_component(reason))
}

pub fn game_event_gamemode_packet(gamemode: u8) -> Vec<u8> {
    let mut b = Vec::new();
    b.push(3); // change game mode
    b.extend_from_slice(&(gamemode as f32).to_be_bytes());
    packet(0x27, &b)
}

/// Modern slot: VarInt count; if >0: VarInt item id, VarInt
/// components-to-add count (0), VarInt components-to-remove (0).
pub fn slot_bytes(block_id: u16, count: u8) -> Vec<u8> {
    let mut b = Vec::new();
    match (count, item_id(block_id)) {
        (0, _) | (_, None) => write_varint(&mut b, 0),
        (n, Some(id)) => {
            write_varint(&mut b, n as i32);
            write_varint(&mut b, id);
            write_varint(&mut b, 0);
            write_varint(&mut b, 0);
        }
    }
    b
}

/// Set Container Content (18) for window 0 (player inventory).
/// `container_slots` is already in modern container order (46).
pub fn container_content_packet(
    window_id: i32,
    state_id_counter: i32,
    container_slots: &[(u16, u8)],
    carried: Option<(u16, u8)>,
) -> Vec<u8> {
    let mut b = Vec::new();
    write_varint(&mut b, window_id);
    write_varint(&mut b, state_id_counter);
    write_varint(&mut b, container_slots.len() as i32);
    for (id, count) in container_slots {
        b.extend_from_slice(&slot_bytes(*id, *count));
    }
    match carried {
        Some((id, count)) => b.extend_from_slice(&slot_bytes(id, count)),
        None => write_varint(&mut b, 0),
    }
    packet(0x12, &b)
}

// ------------------------------------------------------------------ //
// Chunk Data and Update Light (46)
// ------------------------------------------------------------------ //

fn paletted_container(data: &[u16]) -> Vec<u8> {
    let mut distinct: Vec<u16> = Vec::new();
    for id in data {
        if !distinct.contains(id) {
            distinct.push(*id);
        }
    }
    if distinct.len() == 1 {
        let mut b = vec![0u8]; // bits per entry: single-valued
        write_varint(&mut b, state_id(distinct[0]));
        return b;
    }
    if distinct.len() <= 16 {
        distinct.sort_unstable_by_key(|id| state_id(*id));
        let index_of = |id: u16| distinct.iter().position(|p| *p == id).unwrap() as u64;
        let mut b = vec![4u8];
        write_varint(&mut b, distinct.len() as i32);
        for id in &distinct {
            write_varint(&mut b, state_id(*id));
        }
        let mut longs = [0u64; 256];
        for (i, id) in data.iter().enumerate() {
            longs[i / 16] |= index_of(*id) << ((i % 16) * 4);
        }
        for l in longs {
            b.extend_from_slice(&l.to_be_bytes());
        }
        return b;
    }
    // Direct palette: 15 bits per entry, no span across longs.
    let mut b = vec![15u8];
    let mut longs = vec![0u64; 1024];
    for (i, id) in data.iter().enumerate() {
        let state = state_id(*id) as u64;
        longs[i / 4] |= (state & 0x7fff) << ((i % 4) * 15);
    }
    for l in longs {
        b.extend_from_slice(&l.to_be_bytes());
    }
    b
}

pub fn chunk_data_light_packet(cx: i32, cz: i32, chunk: &Chunk, biome_id: i32) -> Vec<u8> {
    let mut data: Vec<u8> = Vec::new();
    for sec in chunk.sections.iter() {
        match sec {
            None => {
                data.extend_from_slice(&0i16.to_be_bytes()); // block count
                data.extend_from_slice(&0i16.to_be_bytes()); // fluid count
                data.push(0); // single-valued blocks
                write_varint(&mut data, 0); // air
            }
            Some(s) => {
                let non_air = s.data.iter().filter(|id| **id != block::AIR).count() as i16;
                let fluids = s
                    .data
                    .iter()
                    .filter(|id| block::is_fluid(**id))
                    .count() as i16;
                data.extend_from_slice(&non_air.to_be_bytes());
                data.extend_from_slice(&fluids.to_be_bytes());
                data.extend_from_slice(&paletted_container(&s.data[..]));
            }
        }
        // Biomes: single-valued (0 plains, 1 nether_wastes, 2 the_end).
        data.push(0);
        write_varint(&mut data, biome_id);
    }
    let mut b = Vec::new();
    b.extend_from_slice(&cx.to_be_bytes());
    b.extend_from_slice(&cz.to_be_bytes());
    write_varint(&mut b, 0); // heightmaps: none
    write_varint(&mut b, data.len() as i32);
    b.extend_from_slice(&data);
    write_varint(&mut b, 0); // block entities
    // Light data: full brightness everywhere (16 sections + 2).
    let full_mask = ((1u64 << 16) - 1) << 1;
    for mask in [full_mask, full_mask, 0u64, 0u64] {
        if mask == 0 {
            write_varint(&mut b, 0); // bitset: no longs
        } else {
            write_varint(&mut b, 1);
            b.extend_from_slice(&mask.to_be_bytes());
        }
    }
    for _arrays in 0..2 {
        write_varint(&mut b, 16);
        for _ in 0..16 {
            write_varint(&mut b, 2048);
            b.extend(std::iter::repeat(0xffu8).take(2048));
        }
    }
    packet(0x2e, &b)
}


pub fn open_screen_packet(window_id: i32, menu_type: i32, title: &str) -> Vec<u8> {
    let mut b = Vec::new();
    write_varint(&mut b, window_id);
    write_varint(&mut b, menu_type);
    b.extend_from_slice(&text_component(title));
    packet(0x3c, &b)
}

pub fn container_close_packet(window_id: i32) -> Vec<u8> {
    let mut b = Vec::new();
    write_varint(&mut b, window_id);
    packet(0x11, &b)
}

pub fn container_set_slot_packet(
    window_id: i32,
    state_id_counter: i32,
    slot: i16,
    stack: Option<(u16, u8)>,
) -> Vec<u8> {
    let mut b = Vec::new();
    write_varint(&mut b, window_id);
    write_varint(&mut b, state_id_counter);
    b.extend_from_slice(&slot.to_be_bytes());
    match stack {
        Some((id, count)) => b.extend_from_slice(&slot_bytes(id, count)),
        None => write_varint(&mut b, 0),
    }
    packet(0x14, &b)
}

pub fn container_set_property_packet(window_id: i32, property: i16, value: i16) -> Vec<u8> {
    let mut b = Vec::new();
    write_varint(&mut b, window_id);
    b.extend_from_slice(&property.to_be_bytes());
    b.extend_from_slice(&value.to_be_bytes());
    packet(0x13, &b)
}

/// minecraft:menu registry id for the furnace screen.
pub const MENU_FURNACE: i32 = 14;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn position_pack_roundtrip() {
        for p in [
            BlockPos::new(0, 64, 0),
            BlockPos::new(-300, 10, 301),
            BlockPos::new(33554431, -2048, -33554432),
        ] {
            assert_eq!(unpack_position(pack_position(p)), p);
        }
    }

    #[test]
    fn palettes_match_vanilla_defaults() {
        assert_eq!(state_id(block::STONE), 1);
        assert_eq!(state_id(block::GRASS_BLOCK), 9);
        assert_eq!(state_id(block::REDSTONE_WIRE_ON), 4328);
        assert_eq!(state_id(block::REDSTONE_LAMP), 8192);
        assert_eq!(state_id(block::REDSTONE_LAMP_ON), 8191);
        assert_eq!(item_id(block::STONE), Some(1));
        assert_eq!(item_id(block::ITEM_STICK), Some(879));
    }

    #[test]
    fn chunk_packet_shape() {
        let mut chunk = Chunk::empty();
        chunk.set_local(0, 64, 0, block::STONE);
        let p = chunk_data_light_packet(3, -2, &chunk, 0);
        let mut r = Reader::new(&p);
        assert_eq!(r.varint().unwrap(), 0x2e);
        assert_eq!(r.i32().unwrap(), 3);
        assert_eq!(r.i32().unwrap(), -2);
        assert_eq!(r.varint().unwrap(), 0); // heightmaps
        let size = r.varint().unwrap() as usize;
        let rest = r.take(size).unwrap();
        assert!(!rest.is_empty());
        assert_eq!(r.varint().unwrap(), 0); // block entities
        // Sky mask: one long with sections 1..16 set.
        assert_eq!(r.varint().unwrap(), 1);
        assert_ne!(r.i64().unwrap(), 0);
    }
}
