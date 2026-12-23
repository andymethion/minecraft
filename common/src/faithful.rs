//! Built-in DEFAULT texture set: Faithful 32× (subset).
//!
//! Only the block textures this engine's registry uses were taken
//! from the official Faithful-32x-Java pack, per the Faithful License
//! v4 (use/distribute allowed with credit + license copy — see
//! `resourcepacks/default-faithful32/LICENSE.txt`).
//! Source: https://github.com/Faithful-Resource-Pack/Faithful-32x-Java
//! Tiles not present in that pack (26.4 additions) fall back to the
//! procedurally generated atlas in `textures.rs`. A resource pack
//! dropped into `./resourcepacks/` overrides these per-tile.

use image::RgbaImage;
use std::collections::HashMap;

const FILES: &[(&str, &[u8])] = &[
    ("stone", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/stone.png")),
    ("dirt", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/dirt.png")),
    ("cobblestone", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/cobblestone.png")),
    ("planks", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/oak_planks.png")),
    ("planks_dark", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/dark_oak_planks.png")),
    ("log_side", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/oak_log.png")),
    ("log_top", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/oak_log_top.png")),
    ("leaves", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/oak_leaves.png")),
    ("sand", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/sand.png")),
    ("gravel", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/gravel.png")),
    ("glass", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/glass.png")),
    ("water", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/water_still.png")),
    ("lava", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/lava_still.png")),
    ("bedrock", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/bedrock.png")),
    ("bricks", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/bricks.png")),
    ("snow", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/snow.png")),
    ("ice", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/ice.png")),
    ("packed_ice", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/packed_ice.png")),
    ("sandstone", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/sandstone.png")),
    ("stone_bricks", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/stone_bricks.png")),
    ("obsidian", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/obsidian.png")),
    ("glowstone", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/glowstone.png")),
    ("crafting_top", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/crafting_table_top.png")),
    ("crafting_side", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/crafting_table_side.png")),
    ("furnace", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/furnace_front.png")),
    ("chest", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/entity/chest/normal.png")),
    ("tnt_side", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/tnt_side.png")),
    ("tnt_top", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/tnt_top.png")),
    ("tnt_bottom", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/tnt_bottom.png")),
    ("diamond_ore", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/diamond_ore.png")),
    ("iron_ore", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/iron_ore.png")),
    ("coal_ore", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/coal_ore.png")),
    ("gold_ore", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/gold_ore.png")),
    ("deepslate", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/deepslate_top.png")),
    ("clay", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/clay.png")),
    ("calcite", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/calcite.png")),
    ("wool", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/white_wool.png")),
    ("redstone_lamp", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/redstone_lamp.png")),
    ("redstone_lamp_on", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/redstone_lamp_on.png")),
    ("door", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/oak_door_bottom.png")),
    ("netherrack", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/netherrack.png")),
    ("soul_sand", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/soul_sand.png")),
    ("nether_bricks", include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/nether_bricks.png")),
];

const GRASS_TOP: &[u8] = include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/grass_block_top.png");
const GRASS_SIDE: &[u8] = include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/grass_block_side.png");
const GRASS_OVERLAY: &[u8] = include_bytes!("../../resourcepacks/default-faithful32/assets/minecraft/textures/block/grass_block_side_overlay.png");

/// Vanilla plains grass tint (#91BD59).
const GRASS_TINT: [f32; 3] = [145.0 / 255.0, 189.0 / 255.0, 89.0 / 255.0];

/// Default tile overrides from the embedded Faithful 32× subset,
/// keyed by canonical tile name. Grass tiles are composited here:
/// Faithful ships them grayscale, meant to be tinted by the game.
pub fn embedded_textures() -> HashMap<String, RgbaImage> {
    let mut map: HashMap<String, RgbaImage> = HashMap::new();
    for (name, bytes) in FILES {
        if let Ok(img) = image::load_from_memory(bytes) {
            map.insert(name.to_string(), img.to_rgba8());
        }
    }
    // grass_top: grayscale Faithful texture × vanilla tint.
    if let Ok(top) = image::load_from_memory(GRASS_TOP) {
        let mut img = top.to_rgba8();
        for px in img.pixels_mut() {
            px[0] = (px[0] as f32 * GRASS_TINT[0]).round() as u8;
            px[1] = (px[1] as f32 * GRASS_TINT[1]).round() as u8;
            px[2] = (px[2] as f32 * GRASS_TINT[2]).round() as u8;
        }
        map.insert("grass_top".to_string(), img);
    }
    // grass_side: dirt base with tinted green overlay alpha-composited.
    if let (Ok(side), Ok(ov)) = (image::load_from_memory(GRASS_SIDE), image::load_from_memory(GRASS_OVERLAY)) {
        let base = side.to_rgba8();
        let over = ov.to_rgba8();
        let mut img = base.clone();
        if img.dimensions() == over.dimensions() {
            for (px, opx) in img.pixels_mut().zip(over.pixels()) {
                let a = opx[3] as f32 / 255.0;
                for c in 0..3 {
                    let tinted = opx[c] as f32 * GRASS_TINT[c];
                    px[c] = (tinted * a + px[c] as f32 * (1.0 - a)).round() as u8;
                }
                px[3] = 255;
            }
        }
        map.insert("grass_side".to_string(), img);
    }
    // oak_leaves ships grayscale too (foliage-tinted by the game):
    // apply the vanilla oak foliage tint (#48B518).
    if let Some(img) = map.get_mut("leaves") {
        const FOLIAGE: [f32; 3] = [0x48 as f32 / 255.0, 0xB5 as f32 / 255.0, 0x18 as f32 / 255.0];
        for px in img.pixels_mut() {
            px[0] = (px[0] as f32 * FOLIAGE[0]).round() as u8;
            px[1] = (px[1] as f32 * FOLIAGE[1]).round() as u8;
            px[2] = (px[2] as f32 * FOLIAGE[2]).round() as u8;
        }
    }
    map
}
