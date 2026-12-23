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


struct PixRng(u32);
impl PixRng {
    fn next(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x
    }
    fn range(&mut self, n: u32) -> u32 {
        if n == 0 { 0 } else { self.next() % n }
    }
    fn chance(&mut self, pct: u32) -> bool {
        self.range(100) < pct
    }
}

type Px = [u8; 4];
fn px(img: &mut RgbaImage, x: i32, y: i32, c: Px) {
    if x >= 0 && y >= 0 && (x as u32) < img.width() && (y as u32) < img.height() {
        img.put_pixel(x as u32, y as u32, image::Rgba(c));
    }
}
fn rect(img: &mut RgbaImage, x: i32, y: i32, w: i32, h: i32, c: Px) {
    for yy in y..y + h {
        for xx in x..x + w {
            px(img, xx, yy, c);
        }
    }
}
fn vary(c: Px, f: f32) -> Px {
    [
        (c[0] as f32 * f).clamp(0.0, 255.0) as u8,
        (c[1] as f32 * f).clamp(0.0, 255.0) as u8,
        (c[2] as f32 * f).clamp(0.0, 255.0) as u8,
        c[3],
    ]
}
fn crack(img: &mut RgbaImage, rng: &mut PixRng, c: Px, steps: i32) {
    let size = img.width() as i32;
    let mut x = rng.range(size as u32) as i32;
    let mut y = rng.range(size as u32) as i32;
    for _ in 0..steps {
        px(img, x, y, c);
        match rng.range(4) {
            0 => x += 1,
            1 => x -= 1,
            2 => y += 1,
            _ => y -= 1,
        }
        x = x.clamp(0, size - 1);
        y = y.clamp(0, size - 1);
    }
}
fn blob(img: &mut RgbaImage, rng: &mut PixRng, c: Px, count: u32, max_r: i32) {
    let size = img.width() as i32;
    for _ in 0..count {
        let cx = rng.range(size as u32) as i32;
        let cy = rng.range(size as u32) as i32;
        let r = 1 + rng.range(max_r.max(1) as u32) as i32;
        for dy in -r..=r {
            for dx in -r..=r {
                if dx.abs() + dy.abs() <= r {
                    px(img, cx + dx, cy + dy, c);
                }
            }
        }
    }
}
fn brickify(img: &mut RgbaImage, rng: &mut PixRng, brick: Px, mortar: Px) {
    let size = img.width() as i32;
    rect(img, 0, 0, size, size, mortar);
    let row_h = 8;
    let mut row = 0;
    let mut y = 0;
    while y < size {
        let offset = if row % 2 == 0 { 0 } else { -8 };
        let mut x = offset;
        while x < size {
            let w = 16;
            let shade = 0.88 + rng.range(25) as f32 / 100.0;
            rect(img, x + 1, y + 1, w - 1, row_h - 1, vary(brick, shade));
            // speckle inside the brick
            for _ in 0..5 {
                px(img, x + 1 + rng.range((w - 2).max(1) as u32) as i32, y + 1 + rng.range((row_h - 2).max(1) as u32) as i32, vary(brick, shade * 0.82));
            }
            x += w;
        }
        y += row_h;
        row += 1;
    }
}
fn stone_overlay(img: &mut RgbaImage, rng: &mut PixRng, dark: Px, light: Px) {
    blob(img, rng, vary(dark, 0.9), 14, 4);
    blob(img, rng, vary(light, 1.05), 10, 3);
    for _ in 0..5 {
        crack(img, rng, vary(dark, 0.55), 16);
    }
    for _ in 0..40 {
        let s = img.width() as i32;
        px(img, rng.range(s as u32) as i32, rng.range(s as u32) as i32, vary(light, 1.12));
    }
}
fn ore_overlay(img: &mut RgbaImage, rng: &mut PixRng, gem: Px, hi: Px) {
    let size = img.width() as i32;
    for _ in 0..6 {
        let cx = 3 + rng.range((size - 6).max(1) as u32) as i32;
        let cy = 3 + rng.range((size - 6).max(1) as u32) as i32;
        // plus-shaped gem cluster with a bright core pixel
        rect(img, cx - 1, cy - 1, 3, 3, gem);
        px(img, cx - 1, cy - 1, vary(gem, 0.8));
        px(img, cx + 1, cy + 1, vary(gem, 0.8));
        px(img, cx, cy, hi);
        px(img, cx - 1, cy, hi);
        if rng.chance(50) {
            px(img, cx + 2, cy, gem);
            px(img, cx, cy + 2, gem);
        }
    }
}

/// Generate one 32x32 RGBA tile: flat-shaded base noise, then
/// structured hand-placed detail per block type (cracks, knots,
/// ore clusters, bark strips, brick courses, waves...). Original
/// procedural art — never copied from game assets.
pub fn generate_tile(name: &str, size: u32) -> RgbaImage {
    let seed = name_seed(name);
    let mut rng = PixRng(seed ^ 0x51ab_3f9d);
    let mut img = RgbaImage::new(size, size);
    let s = size as i32;
    let fine = |x: u32, y: u32| -> f32 { 0.90 + 0.20 * (px_hash(seed, x, y) % 1000) as f32 / 1000.0 };

    // ---- base fills ----
    let base: Px = match name {
        "stone" => [128, 128, 128, 255],
        "deepslate" => [74, 74, 84, 255],
        "dirt" | "grass_side" => [134, 96, 67, 255],
        "grass_top" => [102, 172, 60, 255],
        "cobblestone" => [92, 92, 92, 255],
        "planks" => [168, 135, 82, 255],
        "planks_dark" => [104, 78, 46, 255],
        "log_side" => [104, 82, 50, 255],
        "log_top" => [177, 150, 90, 255],
        "leaves" => [48, 104, 26, 255],
        "sand" => [219, 207, 163, 255],
        "gravel" => [128, 124, 124, 255],
        "glass" => [205, 232, 242, 26],
        "water" => [46, 88, 214, 158],
        "lava" => [224, 96, 18, 255],
        "bedrock" => [70, 70, 70, 255],
        "bricks" => [150, 97, 83, 255],
        "snow" | "snow_bricks" => [242, 251, 252, 255],
        "ice" => [158, 198, 232, 232],
        "packed_ice" | "brittle_ice" => [128, 172, 224, 255],
        "sandstone" => [216, 205, 160, 255],
        "stone_bricks" => [122, 122, 122, 255],
        "obsidian" => [28, 19, 48, 255],
        "glowstone" => [238, 170, 60, 255],
        "crafting_top" | "crafting_side" => [168, 135, 82, 255],
        "furnace" => [112, 112, 112, 255],
        "chest" => [168, 122, 52, 255],
        "tnt_side" | "tnt_top" | "tnt_bottom" => [219, 68, 18, 255],
        "clay" => [159, 164, 177, 255],
        "wool" => [238, 238, 238, 255],
        "redstone_wire" | "redstone_wire_on" => [0, 0, 0, 0],
        "redstone_lamp" => [150, 90, 70, 255],
        "redstone_lamp_on" => [255, 190, 90, 255],
        "door" => [160, 120, 70, 255],
        "netherrack" => [111, 63, 63, 255],
        "soul_sand" => [84, 64, 52, 255],
        "nether_bricks" => [70, 28, 28, 255],
        "magma" => [120, 40, 20, 255],
        "nether_portal" => [120, 40, 180, 200],
        "end_stone" => [219, 223, 176, 255],
        "end_portal_frame" => [46, 58, 52, 255],
        "end_portal" => [16, 12, 38, 255],
        "calcite" => [226, 226, 221, 255],
        "polished_calcite" => [218, 218, 212, 255],
        "chiseled_packed_ice" => [138, 183, 230, 255],
        "packed_ice_bricks" => [132, 182, 230, 255],
        "coal_ore" | "iron_ore" | "gold_ore" | "diamond_ore" => [128, 128, 128, 255],
        _ => [255, 0, 255, 255],
    };
    for y in 0..size {
        for x in 0..size {
            let f = fine(x, y);
            let c = if name == "missing" && ((x / 4) + (y / 4)) % 2 == 1 {
                [0, 0, 0, 255]
            } else {
                vary(base, f)
            };
            img.put_pixel(x, y, image::Rgba(c));
        }
    }

    // ---- structured detail ----
    match name {
        "stone" => {
            stone_overlay(&mut img, &mut rng, [96, 96, 96, 255], [150, 150, 150, 255]);
        }
        "coal_ore" | "iron_ore" | "gold_ore" | "diamond_ore" => {
            stone_overlay(&mut img, &mut rng, [96, 96, 96, 255], [150, 150, 150, 255]);
            match name {
                                        _ => ore_overlay(&mut img, &mut rng, [80, 230, 225, 255], [200, 255, 250, 255]),
            }
        }
        "deepslate" => {
            stone_overlay(&mut img, &mut rng, [52, 52, 64, 255], [96, 96, 110, 255]);
            for _ in 0..8 {
                crack(&mut img, &mut rng, [40, 40, 52, 255], 22);
            }
        }
        "dirt" => {
            blob(&mut img, &mut rng, [110, 76, 50, 255], 16, 3);
            blob(&mut img, &mut rng, [158, 116, 82, 255], 10, 2);
            for _ in 0..10 {
                let x = rng.range(s as u32) as i32;
                let y = rng.range(s as u32) as i32;
                rect(&mut img, x, y, 2, 1, [140, 140, 140, 255]);
            }
        }
        "grass_side" => {
            // dirt pebbles low, jagged grass lip on top
            blob(&mut img, &mut rng, [110, 76, 50, 255], 12, 3);
            for x in 0..s {
                let depth = 6 + (px_hash(seed ^ 0x9a, x as u32, 3) % 6) as i32;
                for y in 0..depth.min(s) {
                    let c = if y < 2 { [118, 188, 68, 255] } else { [96, 164, 56, 255] };
                    px(&mut img, x, y, vary(c, fine(x as u32, y as u32)));
                }
            }
            for _ in 0..18 {
                let x = rng.range(s as u32) as i32;
                let len = 2 + rng.range(5) as i32;
                rect(&mut img, x, 4, 1, len, [80, 146, 46, 255]);
            }
        }
        "grass_top" => {
            blob(&mut img, &mut rng, [88, 156, 50, 255], 12, 4);
            blob(&mut img, &mut rng, [124, 196, 76, 255], 8, 3);
            for _ in 0..150 {
                let x = rng.range(s as u32) as i32;
                let y = rng.range(s as u32) as i32;
                let c = if rng.chance(50) { [140, 210, 84, 255] } else { [74, 138, 42, 255] };
                rect(&mut img, x, y, 1, 2, c);
            }
        }
        "cobblestone" => {
            let rows = [8, 9, 7, 8];
            let mut y = 0;
            let mut ri = 0;
            while y < s && ri < rows.len() {
                let h = rows[ri];
                let mut x = if ri % 2 == 0 { 0 } else { -4 };
                while x < s {
                    let w = 8 + rng.range(5) as i32;
                    let g = 118 + rng.range(45) as i32;
                    let stone = [g as u8, g as u8, g as u8, 255];
                    rect(&mut img, x + 1, y + 1, w - 1, h - 1, stone);
                    rect(&mut img, x + 1, y + 1, w - 1, 2, vary(stone, 1.22));
                    rect(&mut img, x + 1, y + h - 2, w - 1, 1, vary(stone, 0.62));
                    rect(&mut img, x + w - 2, y + 1, 1, h - 1, vary(stone, 0.75));
                    for _ in 0..3 {
                        px(&mut img, x + 2 + rng.range((w - 3).max(1) as u32) as i32, y + 2 + rng.range((h - 3).max(1) as u32) as i32, vary(stone, 0.8));
                    }
                    x += w;
                }
                y += h;
                ri += 1;
            }
        }
        "planks" | "planks_dark" => {
            let (light, dark) = if name == "planks" {
                ([184, 150, 94, 255], [146, 112, 62, 255])
            } else {
                ([124, 94, 56, 255], [86, 62, 34, 255])
            };
            for row in 0..4 {
                let y = row * 8;
                let tint = if row % 2 == 0 { light } else { vary(light, 0.92) };
                rect(&mut img, 0, y, s, 8, tint);
                // grain streaks
                for _ in 0..14 {
                    let gy = y + 1 + rng.range(6) as i32;
                    let gx = rng.range(s as u32) as i32;
                    let len = 3 + rng.range(9) as i32;
                    rect(&mut img, gx, gy, len, 1, vary(dark, 0.9));
                }
                // seam + butt joint + nails
                rect(&mut img, 0, y + 7, s, 1, vary(dark, 0.55));
                let joint = ((row * 13) % 24) + 4;
                rect(&mut img, joint, y, 1, 8, vary(dark, 0.7));
                px(&mut img, joint - 2, y + 4, [60, 60, 60, 255]);
                px(&mut img, joint + 3, y + 4, [60, 60, 60, 255]);
                if rng.chance(70) {
                    // knot
                    let kx = rng.range(s as u32) as i32;
                    let ky = y + 2 + rng.range(4) as i32;
                    rect(&mut img, kx - 1, ky - 1, 3, 3, vary(dark, 0.8));
                    px(&mut img, kx, ky, vary(dark, 0.5));
                }
            }
        }
        "log_side" => {
            let mut x = 0;
            while x < s {
                let w = 2 + rng.range(3) as i32;
                let tint = 0.8 + rng.range(45) as f32 / 100.0;
                rect(&mut img, x, 0, w, s, vary([112, 88, 54, 255], tint));
                x += w;
            }
            for _ in 0..26 {
                let cx = rng.range(s as u32) as i32;
                let cy = rng.range(s as u32) as i32;
                let len = 3 + rng.range(9) as i32;
                rect(&mut img, cx, cy, 1, len, [72, 54, 30, 255]);
            }
            for _ in 0..10 {
                let cx = rng.range(s as u32) as i32;
                let cy = rng.range(s as u32) as i32;
                rect(&mut img, cx, cy, 1, 2 + rng.range(4) as i32, [140, 114, 72, 255]);
            }
        }
        "log_top" => {
            for y in 0..s {
                for x in 0..s {
                    let d = (x - s / 2).abs().max(y - s / 2).abs();
                    if d >= s / 2 - 2 {
                        px(&mut img, x, y, vary([104, 82, 50, 255], fine(x as u32, y as u32)));
                    } else if d % 4 == 0 {
                        px(&mut img, x, y, vary([150, 122, 70, 255], fine(x as u32, y as u32)));
                    }
                }
            }
            px(&mut img, s / 2, s / 2, [130, 102, 56, 255]);
        }
        "leaves" => {
            for cy in 0..(s / 4) {
                for cx in 0..(s / 4) {
                    if rng.chance(3) {
                        rect(&mut img, cx * 4 + 1, cy * 4 + 1, 2, 2, [0, 0, 0, 0]);
                    } else if rng.chance(18) {
                        rect(&mut img, cx * 4, cy * 4, 4, 4, [34, 76, 18, 255]);
                    } else {
                        let g = 0.8 + rng.range(50) as f32 / 100.0;
                        rect(&mut img, cx * 4, cy * 4, 4, 4, vary([56, 120, 32, 255], g));
                    }
                }
            }
            blob(&mut img, &mut rng, [86, 160, 52, 255], 7, 2);
            blob(&mut img, &mut rng, [36, 84, 20, 255], 7, 2);
        }
        "sand" => {
            for _ in 0..120 {
                let x = rng.range(s as u32) as i32;
                let y = rng.range(s as u32) as i32;
                let c = if rng.chance(50) { [196, 182, 138, 255] } else { [232, 222, 182, 255] };
                px(&mut img, x, y, c);
            }
            for _ in 0..3 {
                let y = rng.range(s as u32) as i32;
                for x in 0..s {
                    if (x as f32 / 4.0 + y as f32).sin() > 0.6 {
                        px(&mut img, x, y, [204, 190, 150, 255]);
                    }
                }
            }
        }
        "gravel" => {
            let palette: [Px; 5] = [
                [136, 130, 130, 255],
                [112, 106, 104, 255],
                [150, 140, 132, 255],
                [128, 116, 110, 255],
                [96, 92, 94, 255],
            ];
            for _ in 0..46 {
                let x = rng.range(s as u32) as i32;
                let y = rng.range(s as u32) as i32;
                let c = palette[rng.range(5) as usize];
                rect(&mut img, x, y, 2 + rng.range(4) as i32, 2 + rng.range(3) as i32, c);
                px(&mut img, x, y, vary(c, 1.18));
            }
        }
        "glass" => {
            let frame = [228, 244, 250, 255];
            rect(&mut img, 0, 0, s, 1, frame);
            rect(&mut img, 0, s - 1, s, 1, frame);
            rect(&mut img, 0, 0, 1, s, frame);
            rect(&mut img, s - 1, 0, 1, s, frame);
            // diagonal sheen
            for i in 0..14 {
                px(&mut img, 4 + i, 12 - i / 2, [255, 255, 255, 170]);
                px(&mut img, 5 + i, 12 - i / 2, [255, 255, 255, 120]);
            }
        }
        "water" => {
            for y in 0..s {
                for x in 0..s {
                    let w = ((x as f32 * 0.35) + (y as f32 * 0.8)).sin();
                    if w > 0.75 {
                        px(&mut img, x, y, [96, 142, 240, 170]);
                    }
                }
            }
            blob(&mut img, &mut rng, [70, 118, 232, 158], 6, 3);
        }
        "lava" => {
            blob(&mut img, &mut rng, [246, 140, 30, 255], 12, 4);
            blob(&mut img, &mut rng, [252, 196, 60, 255], 7, 3);
            blob(&mut img, &mut rng, [170, 60, 14, 255], 8, 3);
            for _ in 0..5 {
                crack(&mut img, &mut rng, [120, 40, 8, 255], 14);
            }
        }
        "bedrock" => {
            blob(&mut img, &mut rng, [38, 38, 38, 255], 14, 5);
            blob(&mut img, &mut rng, [104, 104, 104, 255], 9, 4);
            blob(&mut img, &mut rng, [142, 142, 142, 255], 5, 2);
        }
        "bricks" => brickify(&mut img, &mut rng, [152, 98, 84, 255], [188, 175, 169, 255]),
        "stone_bricks" => brickify(&mut img, &mut rng, [126, 126, 126, 255], [92, 92, 92, 255]),
        "packed_ice_bricks" => brickify(&mut img, &mut rng, [134, 184, 232, 255], [100, 146, 202, 255]),
        "snow_bricks" => brickify(&mut img, &mut rng, [240, 250, 250, 255], [202, 222, 228, 255]),
        "snow" => {
            blob(&mut img, &mut rng, [224, 238, 246, 255], 6, 4);
            for _ in 0..26 {
                let x = rng.range(s as u32) as i32;
                let y = rng.range(s as u32) as i32;
                px(&mut img, x, y, [255, 255, 255, 255]);
            }
        }
        "ice" | "packed_ice" | "brittle_ice" => {
            blob(&mut img, &mut rng, [186, 220, 246, 255], 7, 4);
            for _ in 0..6 {
                crack(&mut img, &mut rng, [240, 250, 255, 255], 20);
            }
            if name != "ice" {
                blob(&mut img, &mut rng, [104, 152, 210, 255], 6, 3);
            }
        }
        "sandstone" => {
            for y in (0..s).step_by(8) {
                rect(&mut img, 0, y, s, 1, [192, 180, 138, 255]);
            }
            blob(&mut img, &mut rng, [200, 188, 146, 255], 8, 3);
        }
        "obsidian" => {
            blob(&mut img, &mut rng, [44, 30, 74, 255], 10, 4);
            blob(&mut img, &mut rng, [16, 10, 30, 255], 8, 3);
            for _ in 0..14 {
                px(&mut img, rng.range(s as u32) as i32, rng.range(s as u32) as i32, [70, 54, 110, 255]);
            }
        }
        "glowstone" => {
            for cy in 0..(s / 5) {
                for cx in 0..(s / 5) {
                    let c: Px = match rng.range(4) {
                        0 => [252, 202, 88, 255],
                        1 => [240, 168, 56, 255],
                        2 => [255, 220, 120, 255],
                        _ => [226, 142, 44, 255],
                    };
                    rect(&mut img, cx * 5, cy * 5, 5, 5, c);
                    px(&mut img, cx * 5 + 2, cy * 5 + 2, [255, 238, 170, 255]);
                }
            }
            crack(&mut img, &mut rng, [150, 92, 24, 255], 24);
        }
        "crafting_top" => {
            rect(&mut img, 0, 0, s, 1, [120, 94, 54, 255]);
            for i in 1..3 {
                rect(&mut img, i * 11, 0, 1, s, [120, 94, 54, 255]);
                rect(&mut img, 0, i * 11, s, 1, [120, 94, 54, 255]);
            }
            rect(&mut img, 11, 11, 10, 10, [188, 156, 100, 255]);
        }
        "crafting_side" => {
            rect(&mut img, 0, s - 6, s, 6, [120, 94, 54, 255]);
            // tools: hammer-ish + saw-ish silhouettes
            rect(&mut img, 6, 8, 3, 12, [110, 84, 48, 255]);
            rect(&mut img, 4, 5, 8, 4, [150, 150, 150, 255]);
            rect(&mut img, 20, 10, 8, 3, [168, 168, 168, 255]);
            rect(&mut img, 24, 13, 3, 7, [110, 84, 48, 255]);
        }
        "furnace" => {
            brickify(&mut img, &mut rng, [118, 118, 118, 255], [88, 88, 88, 255]);
            rect(&mut img, 0, 0, s, 3, [84, 84, 84, 255]);
            rect(&mut img, 8, 10, 16, 13, [24, 24, 24, 255]);
            rect(&mut img, 9, 11, 14, 3, [52, 52, 52, 255]);
            rect(&mut img, 8, 23, 16, 1, [150, 150, 150, 255]);
        }
        "chest" => {
            rect(&mut img, 0, 0, s, 2, [126, 90, 36, 255]);
            rect(&mut img, 0, 9, s, 2, [126, 90, 36, 255]);
            rect(&mut img, 0, s - 2, s, 2, [126, 90, 36, 255]);
            rect(&mut img, 14, 10, 4, 6, [210, 200, 170, 255]);
            px(&mut img, 15, 13, [70, 70, 70, 255]);
            px(&mut img, 16, 13, [70, 70, 70, 255]);
            for x in [2, s - 4] {
                rect(&mut img, x, 0, 2, s, [110, 76, 30, 255]);
            }
        }
        "tnt_side" => {
            rect(&mut img, 0, 8, s, 16, [232, 226, 204, 255]);
            rect(&mut img, 0, 7, s, 1, [150, 44, 12, 255]);
            rect(&mut img, 0, 24, s, 1, [150, 44, 12, 255]);
            for _ in 0..14 {
                let x = 3 + rng.range((s - 8).max(1) as u32) as i32;
                let y = 11 + rng.range(10) as i32;
                rect(&mut img, x, y, 3, 2, [40, 32, 28, 255]);
            }
        }
        "tnt_top" | "tnt_bottom" => {
            rect(&mut img, 12, 12, 8, 8, [238, 230, 208, 255]);
            rect(&mut img, 14, 14, 4, 4, [40, 32, 28, 255]);
            for i in 0..5 {
                px(&mut img, 16, 12 - i, [180, 170, 150, 255]);
            }
        }
        "redstone_wire" | "redstone_wire_on" => {
            let on = name == "redstone_wire_on";
            let c: Px = if on { [255, 70, 40, 255] } else { [120, 20, 20, 255] };
            let w = if on { 4 } else { 3 };
            let mid = s / 2;
            rect(&mut img, 0, mid - w, s, w * 2, c);
            rect(&mut img, mid - w, 0, w * 2, s, c);
        }
        "redstone_lamp" | "redstone_lamp_on" => {
            let on = name == "redstone_lamp_on";
            let frame: Px = if on { [170, 110, 60, 255] } else { [100, 60, 40, 255] };
            rect(&mut img, 0, 0, s, 3, frame);
            rect(&mut img, 0, s - 3, s, 3, frame);
            rect(&mut img, 0, 0, 3, s, frame);
            rect(&mut img, s - 3, 0, 3, s, frame);
            let center: Px = if on { [255, 214, 110, 255] } else { [168, 104, 80, 255] };
            rect(&mut img, 6, 6, s - 12, s - 12, center);
        }
        "door" => {
            for x in (0..s).step_by(8) {
                rect(&mut img, x, 0, 1, s, [110, 80, 44, 255]);
            }
            rect(&mut img, 10, 4, 12, 10, [40, 34, 28, 255]); // window
            px(&mut img, 26, 17, [210, 210, 210, 255]); // handle
            px(&mut img, 26, 18, [210, 210, 210, 255]);
        }
        "netherrack" => {
            blob(&mut img, &mut rng, [88, 46, 46, 255], 12, 3);
            blob(&mut img, &mut rng, [140, 82, 74, 255], 8, 2);
            stone_overlay(&mut img, &mut rng, [70, 34, 34, 255], [150, 92, 84, 255]);
        }
        "soul_sand" => {
            blob(&mut img, &mut rng, [66, 48, 38, 255], 8, 3);
            for _ in 0..5 {
                let x = rng.range(s as u32) as i32;
                let y = rng.range(s as u32) as i32;
                rect(&mut img, x, y, 2, 3, [40, 30, 24, 255]);
            }
        }
        "nether_bricks" => brickify(&mut img, &mut rng, [74, 30, 30, 255], [40, 16, 16, 255]),
        "magma" => {
            blob(&mut img, &mut rng, [200, 90, 30, 255], 10, 3);
            blob(&mut img, &mut rng, [240, 150, 50, 255], 6, 2);
            crack(&mut img, &mut rng, [60, 16, 8, 255], 20);
        }
        "nether_portal" => {
            for y in 0..s {
                for x in 0..s {
                    let band = ((x as f32 * 0.4).sin() + (y as f32 * 0.3).cos()).abs();
                    if band > 1.2 {
                        px(&mut img, x, y, [190, 110, 240, 210]);
                    } else if band > 0.7 {
                        px(&mut img, x, y, [150, 70, 210, 205]);
                    }
                }
            }
        }
        "end_stone" => {
            blob(&mut img, &mut rng, [226, 222, 168, 255], 10, 3);
            blob(&mut img, &mut rng, [200, 206, 150, 255], 8, 2);
            stone_overlay(&mut img, &mut rng, [176, 186, 130, 255], [232, 230, 190, 255]);
        }
        "end_portal_frame" => {
            blob(&mut img, &mut rng, [62, 78, 70, 255], 10, 3);
            blob(&mut img, &mut rng, [34, 46, 40, 255], 8, 2);
            stone_overlay(&mut img, &mut rng, [28, 38, 34, 255], [92, 108, 96, 255]);
        }
        "end_portal" => {
            for y in 0..s {
                for x in 0..s {
                    let band = ((x as f32 * 0.3).sin() + (y as f32 * 0.22).cos()).abs();
                    if band > 1.3 {
                        px(&mut img, x, y, [30, 22, 70, 255]);
                    } else {
                        px(&mut img, x, y, [12, 10, 34, 255]);
                    }
                }
            }
            for _ in 0..40 {
                let x = rng.range(s as u32) as i32;
                let y = rng.range(s as u32) as i32;
                px(&mut img, x, y, [190, 200, 255, 255]);
            }
        }
        "clay" => {
            blob(&mut img, &mut rng, [146, 152, 166, 255], 8, 3);
            blob(&mut img, &mut rng, [172, 178, 190, 255], 5, 2);
        }
        "calcite" => {
            blob(&mut img, &mut rng, [238, 238, 232, 255], 8, 4);
            for _ in 0..4 {
                crack(&mut img, &mut rng, [196, 196, 190, 255], 18);
            }
        }
        "polished_calcite" => {
            blob(&mut img, &mut rng, [228, 228, 222, 255], 5, 4);
            for _ in 0..20 {
                px(&mut img, rng.range(s as u32) as i32, rng.range(s as u32) as i32, [200, 200, 194, 255]);
            }
        }
        "chiseled_packed_ice" => {
            // snowflake motif
            let c = [240, 250, 255, 255];
            for i in -7i32..=7 {
                px(&mut img, s / 2 + i, s / 2, c);
                px(&mut img, s / 2, s / 2 + i, c);
                if i.abs() % 2 == 0 {
                    px(&mut img, s / 2 + i, s / 2 + i, c);
                    px(&mut img, s / 2 + i, s / 2 - i, c);
                }
            }
            blob(&mut img, &mut rng, [116, 166, 218, 255], 5, 2);
        }
        _ => {}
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
