//! Block registry.
//!
//! Internal IDs are stable `u16`s shared by client and server. Each entry
//! also carries its modern namespaced name (`minecraft:stone`), its
//! display name, and (where it existed then) the numeric ID used by
//! Minecraft 1.8.9. Blocks introduced after 1.8.9 are flagged
//! `modern_only` and are rejected by 1.8.9 worlds.

pub const AIR: u16 = 0;
pub const STONE: u16 = 1;
pub const GRASS_BLOCK: u16 = 2;
pub const DIRT: u16 = 3;
pub const COBBLESTONE: u16 = 4;
pub const PLANKS: u16 = 5;
pub const LOG: u16 = 6;
pub const LEAVES: u16 = 7;
pub const SAND: u16 = 8;
pub const GRAVEL: u16 = 9;
pub const GLASS: u16 = 10;
pub const WATER: u16 = 11;
pub const LAVA: u16 = 12;
pub const BEDROCK: u16 = 13;
pub const BRICKS: u16 = 14;
pub const SNOW_BLOCK: u16 = 15;
pub const ICE: u16 = 16;
pub const PACKED_ICE: u16 = 17;
pub const SANDSTONE: u16 = 18;
pub const STONE_BRICKS: u16 = 19;
pub const OBSIDIAN: u16 = 20;
pub const GLOWSTONE: u16 = 21;
pub const CRAFTING_TABLE: u16 = 22;
pub const FURNACE: u16 = 23;
pub const CHEST: u16 = 24;
pub const TNT: u16 = 25;
pub const DIAMOND_ORE: u16 = 26;
pub const IRON_ORE: u16 = 27;
pub const COAL_ORE: u16 = 28;
pub const GOLD_ORE: u16 = 29;
pub const DEEPSLATE: u16 = 30;
pub const CLAY: u16 = 31;
// --- 26.4 "Deep Freeze" additions ---
pub const BRITTLE_ICE: u16 = 32;
pub const CALCITE: u16 = 33;
pub const POLISHED_CALCITE: u16 = 34;
pub const CHISELED_PACKED_ICE: u16 = 35;
pub const PACKED_ICE_BRICKS: u16 = 36;
pub const SNOW_BRICKS: u16 = 37;
pub const WOOL: u16 = 38;
pub const REDSTONE_WIRE: u16 = 39;
pub const REDSTONE_WIRE_ON: u16 = 40;
pub const REDSTONE_LAMP: u16 = 41;
pub const REDSTONE_LAMP_ON: u16 = 42;
pub const DOOR: u16 = 43;
pub const DOOR_OPEN: u16 = 44;
pub const LEVER: u16 = 45;
pub const LEVER_ON: u16 = 46;
pub const BUTTON: u16 = 47;
pub const BUTTON_PRESSED: u16 = 48;
pub const NETHERRACK: u16 = 49;
pub const SOUL_SAND: u16 = 50;
pub const NETHER_BRICK: u16 = 51;
pub const MAGMA_BLOCK: u16 = 52;
pub const NETHER_PORTAL: u16 = 53;
pub const END_STONE: u16 = 54;
pub const END_PORTAL_FRAME: u16 = 55;
pub const END_PORTAL_FRAME_EYE: u16 = 56;
pub const END_PORTAL: u16 = 57;

// Item IDs (non-block items share the stack ID space, >= 1000).
pub const ITEM_STICK: u16 = 1000;
pub const ITEM_WOODEN_PICKAXE: u16 = 1001;
pub const ITEM_RAW_PORKCHOP: u16 = 1002;
pub const ITEM_COOKED_PORKCHOP: u16 = 1003;
pub const ITEM_RAW_BEEF: u16 = 1004;
pub const ITEM_COOKED_BEEF: u16 = 1005;
pub const ITEM_LEATHER: u16 = 1006;
pub const ITEM_FEATHER: u16 = 1007;
pub const ITEM_RAW_CHICKEN: u16 = 1008;
pub const ITEM_COOKED_CHICKEN: u16 = 1009;
pub const ITEM_RAW_MUTTON: u16 = 1010;
pub const ITEM_COOKED_MUTTON: u16 = 1011;
pub const ITEM_ROTTEN_FLESH: u16 = 1012;
pub const ITEM_LEATHER_HELMET: u16 = 1013;
pub const ITEM_LEATHER_CHESTPLATE: u16 = 1014;
pub const ITEM_LEATHER_LEGGINGS: u16 = 1015;
pub const ITEM_LEATHER_BOOTS: u16 = 1016;
pub const ITEM_IRON_HELMET: u16 = 1017;
pub const ITEM_IRON_CHESTPLATE: u16 = 1018;
pub const ITEM_IRON_LEGGINGS: u16 = 1019;
pub const ITEM_IRON_BOOTS: u16 = 1020;
pub const ITEM_IRON_INGOT: u16 = 1021;
pub const ITEM_COAL: u16 = 1022;
pub const ITEM_RAW_IRON: u16 = 1023;
pub const ITEM_RAW_GOLD: u16 = 1024;
pub const ITEM_DIAMOND: u16 = 1025;
pub const ITEM_GOLD_INGOT: u16 = 1026;
pub const ITEM_FLINT_AND_STEEL: u16 = 1027;
pub const ITEM_FLINT: u16 = 1028;
pub const ITEM_GOLD_NUGGET: u16 = 1029;
pub const ITEM_EYE_OF_ENDER: u16 = 1030;

#[derive(Debug, Clone, Copy)]
pub struct BlockDef {
    pub id: u16,
    /// Modern namespaced name, e.g. `minecraft:grass_block`.
    pub name: &'static str,
    pub display: &'static str,
    /// Fully opaque cube: culls the neighbouring face entirely.
    pub opaque: bool,
    /// Has a collision box (water/lava do not).
    pub solid: bool,
    pub fluid: bool,
    /// Approximate seconds to break by hand (survival). 0 = instant.
    pub hardness: f32,
    /// Numeric ID in the 1.8.9 registry, if the block existed then.
    pub legacy_id: Option<u16>,
    /// Exists only in modern editions (1.8.9+ content included).
    pub modern_only: bool,
    pub tile_top: &'static str,
    pub tile_bottom: &'static str,
    pub tile_side: &'static str,
}

const fn d(
    id: u16,
    name: &'static str,
    display: &'static str,
    opaque: bool,
    solid: bool,
    fluid: bool,
    hardness: f32,
    legacy_id: Option<u16>,
    modern_only: bool,
    tile_top: &'static str,
    tile_bottom: &'static str,
    tile_side: &'static str,
) -> BlockDef {
    BlockDef {
        id,
        name,
        display,
        opaque,
        solid,
        fluid,
        hardness,
        legacy_id,
        modern_only,
        tile_top,
        tile_bottom,
        tile_side,
    }
}

pub const DEFS: &[BlockDef] = &[
    d(AIR, "minecraft:air", "Air", false, false, false, 0.0, Some(0), false, "missing", "missing", "missing"),
    d(STONE, "minecraft:stone", "Stone", true, true, false, 1.6, Some(1), false, "stone", "stone", "stone"),
    d(GRASS_BLOCK, "minecraft:grass_block", "Grass Block", true, true, false, 0.55, Some(2), false, "grass_top", "dirt", "grass_side"),
    d(DIRT, "minecraft:dirt", "Dirt", true, true, false, 0.5, Some(3), false, "dirt", "dirt", "dirt"),
    d(COBBLESTONE, "minecraft:cobblestone", "Cobblestone", true, true, false, 1.8, Some(4), false, "cobblestone", "cobblestone", "cobblestone"),
    d(PLANKS, "minecraft:oak_planks", "Oak Planks", true, true, false, 1.1, Some(5), false, "planks", "planks", "planks"),
    d(LOG, "minecraft:oak_log", "Oak Log", true, true, false, 1.1, Some(17), false, "log_top", "log_top", "log_side"),
    d(LEAVES, "minecraft:oak_leaves", "Oak Leaves", false, true, false, 0.25, Some(18), false, "leaves", "leaves", "leaves"),
    d(SAND, "minecraft:sand", "Sand", true, true, false, 0.5, Some(12), false, "sand", "sand", "sand"),
    d(GRAVEL, "minecraft:gravel", "Gravel", true, true, false, 0.55, Some(13), false, "gravel", "gravel", "gravel"),
    d(GLASS, "minecraft:glass", "Glass", false, true, false, 0.3, Some(20), false, "glass", "glass", "glass"),
    d(WATER, "minecraft:water", "Water", false, false, true, 100.0, Some(9), false, "water", "water", "water"),
    d(LAVA, "minecraft:lava", "Lava", false, false, true, 100.0, Some(11), false, "lava", "lava", "lava"),
    d(BEDROCK, "minecraft:bedrock", "Bedrock", true, true, false, 8.0, Some(7), false, "bedrock", "bedrock", "bedrock"),
    d(BRICKS, "minecraft:bricks", "Bricks", true, true, false, 1.8, Some(45), false, "bricks", "bricks", "bricks"),
    d(SNOW_BLOCK, "minecraft:snow_block", "Snow Block", true, true, false, 0.45, Some(80), false, "snow", "snow", "snow"),
    d(ICE, "minecraft:ice", "Ice", false, true, false, 0.5, Some(79), false, "ice", "ice", "ice"),
    d(PACKED_ICE, "minecraft:packed_ice", "Packed Ice", true, true, false, 0.9, Some(174), true, "packed_ice", "packed_ice", "packed_ice"),
    d(SANDSTONE, "minecraft:sandstone", "Sandstone", true, true, false, 0.9, Some(24), false, "sandstone", "sandstone", "sandstone"),
    d(STONE_BRICKS, "minecraft:stone_bricks", "Stone Bricks", true, true, false, 1.8, Some(98), false, "stone_bricks", "stone_bricks", "stone_bricks"),
    d(OBSIDIAN, "minecraft:obsidian", "Obsidian", true, true, false, 8.0, Some(49), false, "obsidian", "obsidian", "obsidian"),
    d(GLOWSTONE, "minecraft:glowstone", "Glowstone", true, true, false, 0.45, Some(89), false, "glowstone", "glowstone", "glowstone"),
    d(CRAFTING_TABLE, "minecraft:crafting_table", "Crafting Table", true, true, false, 1.1, Some(58), false, "crafting_top", "planks", "crafting_side"),
    d(FURNACE, "minecraft:furnace", "Furnace", true, true, false, 1.8, Some(61), false, "stone_bricks", "stone_bricks", "furnace"),
    d(CHEST, "minecraft:chest", "Chest", false, true, false, 1.1, Some(54), false, "planks_dark", "planks_dark", "chest"),
    d(TNT, "minecraft:tnt", "TNT", true, true, false, 0.0, Some(46), false, "tnt_top", "tnt_bottom", "tnt_side"),
    d(DIAMOND_ORE, "minecraft:diamond_ore", "Diamond Ore", true, true, false, 3.2, Some(56), false, "diamond_ore", "diamond_ore", "diamond_ore"),
    d(IRON_ORE, "minecraft:iron_ore", "Iron Ore", true, true, false, 2.4, Some(15), false, "iron_ore", "iron_ore", "iron_ore"),
    d(COAL_ORE, "minecraft:coal_ore", "Coal Ore", true, true, false, 2.4, Some(16), false, "coal_ore", "coal_ore", "coal_ore"),
    d(GOLD_ORE, "minecraft:gold_ore", "Gold Ore", true, true, false, 2.4, Some(14), false, "gold_ore", "gold_ore", "gold_ore"),
    d(DEEPSLATE, "minecraft:deepslate", "Deepslate", true, true, false, 2.4, Some(1), true, "deepslate", "deepslate", "deepslate"),
    d(CLAY, "minecraft:clay", "Clay", true, true, false, 0.55, Some(82), false, "clay", "clay", "clay"),
    // 26.4 "Deep Freeze" blocks -------------------------------------------
    d(BRITTLE_ICE, "minecraft:brittle_ice", "Brittle Ice", false, true, false, 0.3, None, true, "brittle_ice", "brittle_ice", "brittle_ice"),
    d(CALCITE, "minecraft:calcite", "Calcite", true, true, false, 0.9, None, true, "calcite", "calcite", "calcite"),
    d(POLISHED_CALCITE, "minecraft:polished_calcite", "Polished Calcite", true, true, false, 1.2, None, true, "polished_calcite", "polished_calcite", "polished_calcite"),
    d(CHISELED_PACKED_ICE, "minecraft:chiseled_packed_ice", "Chiseled Packed Ice", true, true, false, 0.9, None, true, "chiseled_packed_ice", "chiseled_packed_ice", "chiseled_packed_ice"),
    d(PACKED_ICE_BRICKS, "minecraft:packed_ice_bricks", "Packed Ice Bricks", true, true, false, 0.9, None, true, "packed_ice_bricks", "packed_ice_bricks", "packed_ice_bricks"),
    d(SNOW_BRICKS, "minecraft:snow_bricks", "Snow Bricks", true, true, false, 0.9, None, true, "snow_bricks", "snow_bricks", "snow_bricks"),
    d(WOOL, "minecraft:white_wool", "White Wool", true, true, false, 0.45, Some(35), false, "wool", "wool", "wool"),
    d(REDSTONE_WIRE, "minecraft:redstone_wire", "Redstone Wire", false, false, false, 0.0, None, false, "redstone_wire", "redstone_wire", "redstone_wire"),
    d(REDSTONE_WIRE_ON, "minecraft:redstone_wire", "Redstone Wire (powered)", false, false, false, 0.0, Some(55), false, "redstone_wire_on", "redstone_wire_on", "redstone_wire_on"),
    d(REDSTONE_LAMP, "minecraft:redstone_lamp", "Redstone Lamp", true, true, false, 0.45, None, false, "redstone_lamp", "redstone_lamp", "redstone_lamp"),
    d(REDSTONE_LAMP_ON, "minecraft:redstone_lamp", "Redstone Lamp (lit)", true, true, false, 0.45, Some(123), false, "redstone_lamp_on", "redstone_lamp_on", "redstone_lamp_on"),
    d(DOOR, "minecraft:oak_door", "Oak Door", false, true, false, 0.9, None, false, "door", "door", "door"),
    d(DOOR_OPEN, "minecraft:oak_door", "Oak Door (open)", false, false, false, 0.9, Some(64), false, "door", "door", "door"),
    d(LEVER, "minecraft:lever", "Lever", false, false, false, 0.3, None, false, "stone", "stone", "stone"),
    d(LEVER_ON, "minecraft:lever", "Lever (on)", false, false, false, 0.3, Some(69), false, "stone", "stone", "stone"),
    d(BUTTON, "minecraft:stone_button", "Stone Button", false, false, false, 0.3, None, false, "stone", "stone", "stone"),
    d(BUTTON_PRESSED, "minecraft:stone_button", "Stone Button (pressed)", false, false, false, 0.3, Some(143), false, "stone", "stone", "stone"),
    d(NETHERRACK, "minecraft:netherrack", "Netherrack", true, true, false, 0.4, Some(87), false, "netherrack", "netherrack", "netherrack"),
    d(SOUL_SAND, "minecraft:soul_sand", "Soul Sand", true, true, false, 0.5, Some(88), false, "soul_sand", "soul_sand", "soul_sand"),
    d(NETHER_BRICK, "minecraft:nether_bricks", "Nether Bricks", true, true, false, 2.0, Some(112), false, "nether_bricks", "nether_bricks", "nether_bricks"),
    d(MAGMA_BLOCK, "minecraft:magma_block", "Magma Block", true, true, false, 0.5, Some(152), true, "magma", "magma", "magma"),
    d(NETHER_PORTAL, "minecraft:nether_portal", "Nether Portal", false, false, false, 100.0, Some(119), false, "nether_portal", "nether_portal", "nether_portal"),
    d(END_STONE, "minecraft:end_stone", "End Stone", true, true, false, 3.0, Some(121), false, "end_stone", "end_stone", "end_stone"),
    d(END_PORTAL_FRAME, "minecraft:end_portal_frame", "End Portal Frame", true, true, false, 100.0, Some(120), false, "end_portal_frame", "end_portal_frame", "end_portal_frame"),
    d(END_PORTAL_FRAME_EYE, "minecraft:end_portal_frame", "End Portal Frame (with Eye)", true, true, false, 100.0, Some(120), false, "end_portal_frame", "end_portal_frame", "end_portal_frame"),
    d(END_PORTAL, "minecraft:end_portal", "End Portal", false, false, false, 100.0, Some(122), false, "end_portal", "end_portal", "end_portal"),
    // Items (not placeable blocks): solid=false, tiles resolve to "missing".
    d(ITEM_STICK, "minecraft:stick", "Stick", false, false, false, 0.0, Some(280), false, "missing", "missing", "missing"),
    d(ITEM_WOODEN_PICKAXE, "minecraft:wooden_pickaxe", "Wooden Pickaxe", false, false, false, 0.0, Some(274), false, "missing", "missing", "missing"),
    d(ITEM_RAW_PORKCHOP, "minecraft:porkchop", "Raw Porkchop", false, false, false, 0.0, Some(319), false, "missing", "missing", "missing"),
    d(ITEM_COOKED_PORKCHOP, "minecraft:cooked_porkchop", "Cooked Porkchop", false, false, false, 0.0, Some(320), false, "missing", "missing", "missing"),
    d(ITEM_RAW_BEEF, "minecraft:beef", "Raw Beef", false, false, false, 0.0, Some(363), false, "missing", "missing", "missing"),
    d(ITEM_COOKED_BEEF, "minecraft:cooked_beef", "Cooked Beef", false, false, false, 0.0, Some(364), false, "missing", "missing", "missing"),
    d(ITEM_LEATHER, "minecraft:leather", "Leather", false, false, false, 0.0, Some(334), false, "missing", "missing", "missing"),
    d(ITEM_FEATHER, "minecraft:feather", "Feather", false, false, false, 0.0, Some(288), false, "missing", "missing", "missing"),
    d(ITEM_RAW_CHICKEN, "minecraft:chicken", "Raw Chicken", false, false, false, 0.0, Some(365), false, "missing", "missing", "missing"),
    d(ITEM_COOKED_CHICKEN, "minecraft:cooked_chicken", "Cooked Chicken", false, false, false, 0.0, Some(366), false, "missing", "missing", "missing"),
    d(ITEM_RAW_MUTTON, "minecraft:mutton", "Raw Mutton", false, false, false, 0.0, Some(424), false, "missing", "missing", "missing"),
    d(ITEM_COOKED_MUTTON, "minecraft:cooked_mutton", "Cooked Mutton", false, false, false, 0.0, Some(425), false, "missing", "missing", "missing"),
    d(ITEM_ROTTEN_FLESH, "minecraft:rotten_flesh", "Rotten Flesh", false, false, false, 0.0, Some(367), false, "missing", "missing", "missing"),
    d(ITEM_LEATHER_HELMET, "minecraft:leather_helmet", "Leather Cap", false, false, false, 0.0, Some(298), false, "missing", "missing", "missing"),
    d(ITEM_LEATHER_CHESTPLATE, "minecraft:leather_chestplate", "Leather Tunic", false, false, false, 0.0, Some(299), false, "missing", "missing", "missing"),
    d(ITEM_LEATHER_LEGGINGS, "minecraft:leather_leggings", "Leather Pants", false, false, false, 0.0, Some(300), false, "missing", "missing", "missing"),
    d(ITEM_LEATHER_BOOTS, "minecraft:leather_boots", "Leather Boots", false, false, false, 0.0, Some(301), false, "missing", "missing", "missing"),
    d(ITEM_IRON_HELMET, "minecraft:iron_helmet", "Iron Helmet", false, false, false, 0.0, Some(306), false, "missing", "missing", "missing"),
    d(ITEM_IRON_CHESTPLATE, "minecraft:iron_chestplate", "Iron Chestplate", false, false, false, 0.0, Some(307), false, "missing", "missing", "missing"),
    d(ITEM_IRON_LEGGINGS, "minecraft:iron_leggings", "Iron Leggings", false, false, false, 0.0, Some(308), false, "missing", "missing", "missing"),
    d(ITEM_IRON_BOOTS, "minecraft:iron_boots", "Iron Boots", false, false, false, 0.0, Some(309), false, "missing", "missing", "missing"),
    d(ITEM_IRON_INGOT, "minecraft:iron_ingot", "Iron Ingot", false, false, false, 0.0, Some(265), false, "missing", "missing", "missing"),
    d(ITEM_COAL, "minecraft:coal", "Coal", false, false, false, 0.0, Some(263), false, "missing", "missing", "missing"),
    d(ITEM_RAW_IRON, "minecraft:raw_iron", "Raw Iron", false, false, false, 0.0, None, true, "missing", "missing", "missing"),
    d(ITEM_RAW_GOLD, "minecraft:raw_gold", "Raw Gold", false, false, false, 0.0, None, true, "missing", "missing", "missing"),
    d(ITEM_DIAMOND, "minecraft:diamond", "Diamond", false, false, false, 0.0, Some(264), false, "missing", "missing", "missing"),
    d(ITEM_GOLD_INGOT, "minecraft:gold_ingot", "Gold Ingot", false, false, false, 0.0, Some(266), false, "missing", "missing", "missing"),
    d(ITEM_FLINT_AND_STEEL, "minecraft:flint_and_steel", "Flint and Steel", false, false, false, 0.0, Some(259), false, "missing", "missing", "missing"),
    d(ITEM_FLINT, "minecraft:flint", "Flint", false, false, false, 0.0, Some(287), false, "missing", "missing", "missing"),
    d(ITEM_GOLD_NUGGET, "minecraft:gold_nugget", "Gold Nugget", false, false, false, 0.0, Some(371), false, "missing", "missing", "missing"),
    d(ITEM_EYE_OF_ENDER, "minecraft:ender_eye", "Eye of Ender", false, false, false, 0.0, Some(381), false, "missing", "missing", "missing"),
];

pub fn def(id: u16) -> Option<&'static BlockDef> {
    DEFS.iter().find(|d| d.id == id)
}

pub fn is_air(id: u16) -> bool {
    id == AIR
}

pub fn is_opaque(id: u16) -> bool {
    def(id).map(|d| d.opaque).unwrap_or(true)
}

pub fn is_solid(id: u16) -> bool {
    def(id).map(|d| d.solid).unwrap_or(false)
}

pub fn is_fluid(id: u16) -> bool {
    def(id).map(|d| d.fluid).unwrap_or(false)
}

/// Seconds to break by hand in survival (tools speed this up later).
pub fn hardness(id: u16) -> f32 {
    def(id).map(|d| d.hardness).unwrap_or(1.0)
}

pub fn by_name(name: &str) -> Option<u16> {
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    DEFS.iter()
        .find(|d| {
            d.name == name
                || d.name.strip_prefix("minecraft:").unwrap_or(d.name) == bare
        })
        .map(|d| d.id)
}

/// All distinct texture-tile names used by the registry, stable order.
pub fn tile_names() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for d in DEFS {
        for t in [d.tile_top, d.tile_bottom, d.tile_side] {
            if !out.contains(&t) {
                out.push(t);
            }
        }
    }
    out
}

/// Face indices used across meshing/physics: 0 down, 1 up, 2 north,
/// 3 south, 4 west, 5 east.
pub const FACE_DOWN: usize = 0;
pub const FACE_UP: usize = 1;
pub const FACE_NORTH: usize = 2;
pub const FACE_SOUTH: usize = 3;
pub const FACE_WEST: usize = 4;
pub const FACE_EAST: usize = 5;

pub const FACE_DIRS: [(i32, i32, i32); 6] = [
    (0, -1, 0),
    (0, 1, 0),
    (0, 0, -1),
    (0, 0, 1),
    (-1, 0, 0),
    (1, 0, 0),
];

pub fn tile_for_face(def: &BlockDef, face: usize) -> &'static str {
    match face {
        FACE_UP => def.tile_top,
        FACE_DOWN => def.tile_bottom,
        _ => def.tile_side,
    }
}

/// Blocks offered in the creative hotbar/palette, in display order.
pub const CREATIVE_PALETTE: &[u16] = &[
    STONE,
    GRASS_BLOCK,
    DIRT,
    COBBLESTONE,
    PLANKS,
    LOG,
    LEAVES,
    SAND,
    GLASS,
    BRICKS,
    STONE_BRICKS,
    GLOWSTONE,
    CRAFTING_TABLE,
    FURNACE,
    CHEST,
    TNT,
    SNOW_BLOCK,
    ICE,
    OBSIDIAN,
    WATER,
    REDSTONE_WIRE,
    REDSTONE_LAMP,
    DOOR,
    LEVER,
    BUTTON,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_sane() {
        assert!(def(AIR).is_some());
        assert!(def(9999).is_none());
        assert!(!is_solid(WATER));
        assert!(is_solid(STONE));
        assert!(is_opaque(STONE));
        assert!(!is_opaque(GLASS));
        assert_eq!(by_name("minecraft:grass_block"), Some(GRASS_BLOCK));
        assert_eq!(by_name("stone"), Some(STONE));
        assert_eq!(by_name("minecraft:brittle_ice"), Some(BRITTLE_ICE));
        for d in DEFS {
            assert!(d.id != 0 || d.name == "minecraft:air");
        }
    }

    #[test]
    fn tiles_unique_and_bounded_by_atlas() {
        let tiles = tile_names();
        assert!(tiles.len() <= 64, "atlas is 8x8 tiles, got {}", tiles.len());
        assert!(tiles.contains(&"grass_top"));
        assert!(tiles.contains(&"brittle_ice"));
    }
}
