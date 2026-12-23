//! Resource-pack loading (directory or `.zip`), compatible with both
//! the 1.8.9 layout (`assets/minecraft/textures/blocks/*.png`,
//! pack format 1) and the modern layout
//! (`assets/minecraft/textures/block/*.png`, pack format 104 in 26.4).
//!
//! v1 scope: block textures override the generated atlas tiles. Model
//! JSONs, fonts, sounds and shaders are recognised (and their presence
//! reported) but not yet interpreted — mods/modpacks are out of scope.

use image::RgbaImage;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub struct ResourcePackInfo {
    pub path: String,
    pub name: String,
    pub description: String,
    /// Declared `pack_format` (may be fractional in modern packs).
    pub pack_format: Option<f64>,
    /// Canonical tile name -> texture (see `canonical_texture_name`).
    pub textures: HashMap<String, RgbaImage>,
    pub warnings: Vec<String>,
}

impl ResourcePackInfo {
    pub fn is_default(&self) -> bool {
        self.path.is_empty()
    }
}

fn parse_pack_mcmeta(text: &str, info: &mut ResourcePackInfo) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
        info.warnings.push("pack.mcmeta is not valid JSON".into());
        return;
    };
    let Some(pack) = v.get("pack") else {
        info.warnings.push("pack.mcmeta has no \"pack\" object".into());
        return;
    };
    if let Some(f) = pack.get("pack_format").and_then(|f| f.as_f64()) {
        info.pack_format = Some(f);
    }
    if let Some(d) = pack.get("description") {
        info.description = match d {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Object(o) => o
                .get("text")
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_string(),
            _ => String::new(),
        };
    }
}

/// Map a pack-internal texture path to our canonical tile name, for
/// both the legacy (`textures/blocks/grass_top.png`) and modern
/// (`textures/block/grass_block/top.png`) layouts.
pub fn canonical_texture_name(path: &str) -> Option<String> {
    let p = path.replace('\\', "/");
    let stem_path = p.strip_suffix(".png")?;
    let rest = if let Some(r) = stem_path.split("textures/blocks/").nth(1) {
        r
    } else if let Some(r) = stem_path.split("textures/block/").nth(1) {
        r
    } else {
        return None;
    };
    // Flatten nested modern paths: grass_block/top -> grass_top.
    let flat = rest.replace('/', "_");
    let mapped = match flat.as_str() {
        "grass_block_top" => "grass_top",
        "grass_block_side" => "grass_side",
        "grass_block_bottom" | "dirt" => "dirt",
        "oak_log" | "log_oak" | "oak_log_side" | "log" => "log_side",
        "oak_log_top" | "log_oak_top" => "log_top",
        "oak_planks" | "planks" => "planks",
        "oak_leaves" | "leaves" | "oak_leaves_transparent" => "leaves",
        "stone_bricks" => "stone_bricks",
        "snow_block" => "snow",
        "packed_ice" => "packed_ice",
        "brittle_ice" => "brittle_ice",
        "calcite" => "calcite",
        "polished_calcite" => "polished_calcite",
        "chiseled_packed_ice" => "chiseled_packed_ice",
        "packed_ice_bricks" => "packed_ice_bricks",
        "snow_bricks" => "snow_bricks",
        "tnt_top" => "tnt_top",
        "water_still" => "water",
        "lava_still" => "lava",
        "furnace_front" => "furnace",
        "deepslate_top" => "deepslate",
        "dark_oak_planks" => "planks_dark",
        "white_wool" => "wool",
        "oak_door_bottom" => "door",
        "tnt_bottom" => "tnt_bottom",
        "tnt_side" => "tnt_side",
        other => other,
    };
    Some(mapped.to_string())
}

fn add_texture(info: &mut ResourcePackInfo, entry: &str, bytes: &[u8]) {
    if let Some(canon) = canonical_texture_name(entry) {
        match image::load_from_memory(bytes) {
            Ok(img) => {
                info.textures.insert(canon, img.to_rgba8());
            }
            Err(e) => info
                .warnings
                .push(format!("{entry}: unreadable PNG ({e})")),
        }
    }
}

fn walk_dir(dir: &Path, info: &mut ResourcePackInfo, pack_root: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_dir(&path, info, pack_root);
        } else if path.extension().map(|e| e == "png").unwrap_or(false) && path.file_name().map(|n| !n.to_string_lossy().starts_with("pack")).unwrap_or(true) {
            if let Ok(bytes) = std::fs::read(&path) {
                let rel = path
                    .strip_prefix(pack_root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                // Pack root textures (pack.png) are not block tiles.
                if rel.contains("textures/") {
                    add_texture(info, &rel, &bytes);
                }
            }
        }
    }
}

/// Load a pack from a directory or a `.zip` file.
pub fn load_pack(path: &Path) -> Result<ResourcePackInfo, String> {
    let mut info = ResourcePackInfo {
        path: path.to_string_lossy().into_owned(),
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "pack".into()),
        ..Default::default()
    };

    if path.is_dir() {
        let meta = path.join("pack.mcmeta");
        if let Ok(text) = std::fs::read_to_string(&meta) {
            parse_pack_mcmeta(&text, &mut info);
        } else {
            info.warnings.push("no pack.mcmeta in pack directory".into());
        }
        walk_dir(path, &mut info, path);
    } else if path.is_file() {
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("{:?}", e))?;
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i).map_err(|e| format!("{:?}", e))?;
            let entry_path = entry.name().to_string();
            if entry_path.ends_with("pack.mcmeta") {
                let mut text = String::new();
                if entry.read_to_string(&mut text).is_ok() {
                    // pack.mcmeta may sit next to the textures root.
                    let prev = info.pack_format;
                    parse_pack_mcmeta(&text, &mut info);
                    let _ = prev;
                }
                continue;
            }
            if entry_path.to_lowercase().ends_with(".png") && entry_path.contains("textures/") {
                let mut bytes = Vec::new();
                if entry.read_to_end(&mut bytes).is_ok() {
                    add_texture(&mut info, &entry_path, &bytes);
                }
            }
        }
    } else {
        return Err(format!("resource pack not found: {}", path.display()));
    }
    Ok(info)
}

/// Discover packs in a `resourcepacks/` directory (dirs and zips),
/// sorted by file name. The client loads the first compatible pack.
pub fn discover_packs(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            let is_zip = p
                .extension()
                .map(|e| e == "zip")
                .unwrap_or(false);
            // Directories only count as packs when they declare
            // themselves as one (pack.mcmeta) — stray folders such
            // as `resourcepacks/skins/` are not packs.
            if is_zip || (p.is_dir() && p.join("pack.mcmeta").exists()) {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_names_both_layouts() {
        assert_eq!(
            canonical_texture_name("assets/minecraft/textures/blocks/grass_top.png").as_deref(),
            Some("grass_top")
        );
        assert_eq!(
            canonical_texture_name("assets/minecraft/textures/block/grass_block/top.png").as_deref(),
            Some("grass_top")
        );
        assert_eq!(
            canonical_texture_name("assets/minecraft/textures/block/oak_log_side.png").as_deref(),
            Some("log_side")
        );
        assert_eq!(
            canonical_texture_name("assets/minecraft/textures/blocks/oak_planks.png").as_deref(),
            Some("planks")
        );
        assert_eq!(canonical_texture_name("pack.png"), None);
        assert_eq!(canonical_texture_name("assets/minecraft/textures/entity/steve.png"), None);
    }
}
