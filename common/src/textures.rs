//! Default texture atlas generation (32px tiles, Faithful-32x-scale
//! originals generated in code) and pack-texture overrides.
//!
//! The shipped default tiles are original procedural textures at
//! 32x32 — the same texel density as Faithful 32x. Real Faithful
//! packs (and any other community pack) can be dropped into
//! `resourcepacks/` and their PNGs replace these tiles one-for-one
//! (see `resource_pack`).

use crate::block;
use image::RgbaImage;
use std::collections::HashMap;

pub const TILE_SIZE: u32 = 32;
pub const ATLAS_COLS: u32 = 8;

pub struct Atlas {
    pub image: RgbaImage,
    /// Tile name -> (col, row) in the atlas grid.
    pub tiles: HashMap<String, (u32, u32)>,
}

impl Atlas {
    /// UV rect (u0, v0, u1, v1) for a tile name.
    pub fn uv(&self, name: &str) -> [f32; 4] {
        let (col, row) = self
            .tiles
            .get(name)
            .copied()
            .unwrap_or_else(|| self.tiles.get("missing").copied().unwrap_or((0, 0)));
        let tw = TILE_SIZE as f32 / self.image.width() as f32;
        let th = TILE_SIZE as f32 / self.image.height() as f32;
        let u0 = col as f32 * tw;
        let v0 = row as f32 * th;
        [u0, v0, u0 + tw, v0 + th]
    }
}

fn name_seed(name: &str) -> u32 {
    let mut h = 2166136261u32;
    for b in name.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(16777619);
    }
    h
}

fn px_hash(seed: u32, x: u32, y: u32) -> u32 {
    let mut h = seed ^ x.wrapping_mul(0x9e3779b9) ^ y.wrapping_mul(0x85ebca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2ae35);
    h ^= h >> 16;
    h
}

fn shade(base: [f32; 3], v: f32) -> [u8; 4] {
    let c = |x: f32| ((x * v).clamp(0.0, 255.0)) as u8;
    [c(base[0]), c(base[1]), c(base[2]), 255]
}

/// Generate one 32x32 RGBA tile procedurally. Original art generated
/// from per-tile patterns (noise dithering, planks seams, log rings,
/// ore flecks, brick courses...), never copied from Mojang assets.
pub fn generate_tile(name: &str, size: u32) -> RgbaImage {
    let seed = name_seed(name);
    let mut img = RgbaImage::new(size, size);
    let noise = |x: u32, y: u32| -> f32 {
        // 0.82 .. 1.18 deterministic dither.
        0.82 + 0.36 * (px_hash(seed, x, y) % 1000) as f32 / 1000.0
    };
    let speckle = |x: u32, y: u32, density: u32| -> bool {
        px_hash(seed ^ 0x51ab, x, y) % 100 < density
    };

    for y in 0..size {
        for x in 0..size {
            let n = noise(x, y);
            let px: [u8; 4] = match name {
                "stone" | "deepslate" => {
                    let base = if name == "deepslate" { [70.0, 70.0, 78.0] } else { [128.0, 128.0, 128.0] };
                    shade(base, n * if ((x + y) % 7) == 0 { 0.85 } else { 1.0 })
                }
                "dirt" => shade([134.0, 96.0, 67.0], n),
                "grass_top" => shade([106.0, 176.64, 64.0], n),
                "grass_side" => {
                    if y < size / 4 {
                        shade([106.0, 176.0, 64.0], n)
                    } else if y < size / 4 + 2 + (px_hash(seed, x, 0) % 3) {
                        shade([95.0, 159.0, 53.0], n)
                    } else {
                        shade([134.0, 96.0, 67.0], n)
                    }
                }
                "cobblestone" => {
                    let cell = px_hash(seed ^ 7, x / 7, y / 6) as f32 / u32::MAX as f32;
                    let edge = (x % 7 == 0) || (y % 6 == 0);
                    shade([120.0, 120.0, 120.0], (0.7 + cell * 0.5) * if edge { 0.72 } else { 1.0 } * n)
                }
                "planks" | "planks_dark" => {
                    let dark = name == "planks_dark";
                    let base = if dark { [107.0, 79.0, 47.0] } else { [168.0, 135.0, 82.0] };
                    let seam = (y % (size / 4)) == 0;
                    let joint = ((x / 9) + (y / (size / 4))) % 2 == 0 && (x % 9) == 0;
                    shade(base, n * if seam { 0.62 } else if joint { 0.75 } else { 1.0 })
                }
                "log_side" => {
                    let streak = (px_hash(seed, x, 0) % 5) as f32 / 5.0;
                    shade([104.0, 82.0, 50.0], (0.8 + streak * 0.4) * n)
                }
                "log_top" => {
                    let cx = (x as i32 - (size / 2) as i32).abs();
                    let cy = (y as i32 - (size / 2) as i32).abs();
                    let ring = (cx.max(cy) % 5) == 0;
                    shade([177.0, 150.0, 90.0], if ring { 0.72 * n } else { 1.02 * n })
                }
                "leaves" => {
                    if speckle(x, y, 22) {
                        [0, 0, 0, 0]
                    } else {
                        shade([56.0, 118.0, 30.0], n)
                    }
                }
                "sand" => shade([219.0, 207.0, 163.0], n),
                "gravel" => {
                    let c = (px_hash(seed, x / 3, y / 3) % 4) as f32;
                    shade([130.0, 126.0, 126.0], (0.75 + c * 0.12) * n)
                }
                "glass" => {
                    let border = x == 0 || y == 0 || x == size - 1 || y == size - 1;
                    if border {
                        [225.0 as u8, 242.0 as u8, 245.0 as u8, 255]
                    } else if (x as i32 - y as i32).abs() < 2 && x < size / 2 {
                        [255, 255, 255, 70]
                    } else {
                        [200.0 as u8, 230.0 as u8, 240.0 as u8, 28]
                    }
                }
                "water" => {
                    let wave = ((x + y * 2) % 16) < 3;
                    let mut c = shade([52.0, 95.0, 218.0], n * if wave { 1.15 } else { 1.0 });
                    c[3] = 190;
                    c
                }
                "lava" => shade([230.0, 100.0, 20.0], (0.85 + ((x ^ y) % 5) as f32 * 0.05) * n),
                "bedrock" => {
                    let v = px_hash(seed, x / 4, y / 4) as f32 / u32::MAX as f32;
                    shade([85.0, 85.0, 85.0], 0.55 + v * 0.8)
                }
                "bricks" => {
                    let row = y / 8;
                    let offset = if row % 2 == 0 { 0 } else { 8 };
                    let mortar = (y % 8) == 0 || ((x + offset) % 16) == 0;
                    if mortar {
                        shade([188.0, 175.0, 169.0], n)
                    } else {
                        shade([150.0, 97.0, 83.0], n)
                    }
                }
                "snow" => shade([240.0, 251.0, 251.0], n),
                "ice" => {
                    if speckle(x, y, 8) {
                        [255, 255, 255, 255]
                    } else {
                        let mut c = shade([160.0, 200.0, 235.0], n);
                        c[3] = 225;
                        c
                    }
                }
                "packed_ice" | "brittle_ice" => {
                    let crack = ((x * 3 + y) % 13) == 0 || ((x + y * 5) % 17) == 0;
                    if crack {
                        shade([205.0, 232.0, 250.0], 1.1)
                    } else {
                        shade([130.0, 175.0, 225.0], n)
                    }
                }
                "sandstone" => {
                    let band = (y % 8) == 0;
                    shade([216.0, 205.0, 160.0], if band { 0.8 * n } else { n })
                }
                "stone_bricks" => {
                    let row = y / 8;
                    let offset = if row % 2 == 0 { 0 } else { 8 };
                    let mortar = (y % 8) == 0 || ((x + offset) % 16) == 0;
                    if mortar {
                        shade([96.0, 96.0, 96.0], n)
                    } else {
                        shade([125.0, 125.0, 125.0], n)
                    }
                }
                "obsidian" => shade([27.0, 18.0, 45.0], 0.9 + n * 0.25),
                "glowstone" => {
                    let c = (px_hash(seed, x / 4, y / 4) % 3) as f32;
                    shade([255.0, 200.0, 90.0], (0.85 + c * 0.1) * n)
                }
                "crafting_top" => {
                    let grid = (x % 11) == 0 || (y % 11) == 0;
                    shade([168.0, 135.0, 82.0], if grid { 0.7 * n } else { n })
                }
                "crafting_side" => {
                    if y > size * 3 / 4 {
                        shade([120.0, 95.0, 55.0], n)
                    } else {
                        shade([168.0, 135.0, 82.0], n)
                    }
                }
                "furnace" => {
                    if y > size / 3 && y < size * 2 / 3 && x > size / 4 && x < size * 3 / 4 {
                        shade([40.0, 40.0, 40.0], n)
                    } else {
                        shade([115.0, 115.0, 115.0], n)
                    }
                }
                "chest" => {
                    if (y % 8) == 0 {
                        shade([80.0, 55.0, 25.0], n)
                    } else {
                        shade([170.0, 125.0, 55.0], n)
                    }
                }
                "tnt_side" => {
                    if y < size / 4 || y > size * 3 / 4 {
                        shade([219.0, 68.0, 18.0], n)
                    } else {
                        shade([235.0, 225.0, 200.0], n)
                    }
                }
                "tnt_top" | "tnt_bottom" => {
                    let cx = (x as i32 - (size / 2) as i32).abs();
                    let cy = (y as i32 - (size / 2) as i32).abs();
                    shade([219.0, 68.0, 18.0], if cx.max(cy) < 4 { 0.75 * n } else { n })
                }
                "clay" => shade([159.0, 164.0, 177.0], n),
                "calcite" => {
                    let vein = ((x + y * 2) % 11) == 0;
                    shade([225.0, 225.0, 220.0], if vein { 0.88 * n } else { n })
                }
                "polished_calcite" => shade([220.0, 220.0, 215.0], n),
                "chiseled_packed_ice" => {
                    let flake = (x % 8) < 2 || (y % 8) < 2;
                    shade([140.0, 185.0, 230.0], if flake { 1.15 * n } else { n })
                }
                "packed_ice_bricks" => {
                    let row = y / 8;
                    let offset = if row % 2 == 0 { 0 } else { 8 };
                    let mortar = (y % 8) == 0 || ((x + offset) % 16) == 0;
                    if mortar {
                        shade([105.0, 150.0, 205.0], n)
                    } else {
                        shade([135.0, 185.0, 232.0], n)
                    }
                }
                "snow_bricks" => {
                    let row = y / 8;
                    let offset = if row % 2 == 0 { 0 } else { 8 };
                    let mortar = (y % 8) == 0 || ((x + offset) % 16) == 0;
                    if mortar {
                        shade([205.0, 225.0, 230.0], n)
                    } else {
                        shade([238.0, 248.0, 248.0], n)
                    }
                }
                "coal_ore" | "iron_ore" | "gold_ore" | "diamond_ore" => {
                    let ore = speckle(x, y, 14);
                    if ore {
                        match name {
                            "coal_ore" => shade([25.0, 25.0, 25.0], 1.1),
                            "iron_ore" => shade([216.0, 175.0, 147.0], n),
                            "gold_ore" => shade([252.0, 238.0, 75.0], n),
                            _ => shade([93.0, 236.0, 231.0], n),
                        }
                    } else {
                        shade([128.0, 128.0, 128.0], n)
                    }
                }
                _ => {
                    // Missing-texture checkerboard.
                    if ((x / 4) + (y / 4)) % 2 == 0 {
                        [255, 0, 255, 255]
                    } else {
                        [0, 0, 0, 255]
                    }
                }
            };
            img.put_pixel(x, y, image::Rgba(px));
        }
    }
    img
}

/// Build the full atlas, replacing generated tiles with pack-provided
/// textures (resized to the tile size) whenever available.
pub fn build_atlas(overrides: &HashMap<String, RgbaImage>) -> Atlas {
    let tiles: Vec<&'static str> = block::tile_names();
    let rows = ((tiles.len() as u32) + ATLAS_COLS - 1) / ATLAS_COLS;
    let mut image = RgbaImage::new(ATLAS_COLS * TILE_SIZE, rows.max(1) * TILE_SIZE);
    let mut map = HashMap::new();
    for (i, name) in tiles.iter().enumerate() {
        let col = (i as u32) % ATLAS_COLS;
        let row = (i as u32) / ATLAS_COLS;
        let tile: RgbaImage = match overrides.get(*name) {
            Some(pack_img) => {
                if pack_img.width() == TILE_SIZE && pack_img.height() == TILE_SIZE {
                    pack_img.clone()
                } else {
                    image::imageops::resize(
                        pack_img,
                        TILE_SIZE,
                        TILE_SIZE,
                        image::imageops::FilterType::Nearest,
                    )
                }
            }
            None => generate_tile(name, TILE_SIZE),
        };
        image::imageops::overlay(
            &mut image,
            &tile,
            (col * TILE_SIZE) as i64,
            (row * TILE_SIZE) as i64,
        );
        map.insert(name.to_string(), (col, row));
    }
    Atlas { image, tiles: map }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atlas_covers_registry() {
        let atlas = build_atlas(&HashMap::new());
        for t in block::tile_names() {
            assert!(atlas.tiles.contains_key(t), "missing tile {t}");
            let uv = atlas.uv(t);
            assert!(uv[2] > uv[0] && uv[3] > uv[1]);
        }
        assert_eq!(atlas.image.width(), ATLAS_COLS * TILE_SIZE);
    }

    #[test]
    fn pack_override_wins() {
        let mut overrides = HashMap::new();
        overrides.insert(
            "stone".to_string(),
            RgbaImage::from_pixel(16, 16, image::Rgba([10, 20, 30, 255])),
        );
        let atlas = build_atlas(&overrides);
        let (col, row) = atlas.tiles["stone"];
        let px = atlas.image.get_pixel(col * TILE_SIZE, row * TILE_SIZE);
        assert_eq!(px.0, [10, 20, 30, 255]);
    }
}
