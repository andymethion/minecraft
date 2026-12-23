//! Player skins (Minecraft PNG layout, classic 64x32 and modern 64x64).
//!
//! Any community skin drops in unchanged: the client sends the PNG in
//! its Hello packet, the server relays it to everyone else, and the
//! renderer maps the standard UV regions onto the player model. No
//! Mojang account is required in offline mode — skins are then purely
//! cosmetic data carried by the protocol, never trusted for identity.

use image::{DynamicImage, ImageFormat};
use std::io::Cursor;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyPart {
    Head,
    Torso,
    RightArm,
    LeftArm,
    RightLeg,
    LeftLeg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaceKind {
    Top,
    Bottom,
    Front,
    Back,
    Left,
    Right,
}

#[derive(Debug, Clone)]
pub struct Skin {
    pub width: u32,
    pub height: u32,
    /// RGBA8, row-major.
    pub rgba: Vec<u8>,
    /// True for the modern 64x64 layout (separate left limbs).
    pub modern: bool,
    /// False for the 128px-wide "slim" arm layout variant flag: we
    /// treat the texture as classic-width arms either way in v1.
    pub slim: bool,
}

impl Skin {
    pub fn parse_png(bytes: &[u8]) -> Result<Skin, String> {
        let img = image::load_from_memory(bytes).map_err(|e| format!("skin PNG: {e}"))?;
        Skin::from_image(img)
    }

    pub fn from_image(img: DynamicImage) -> Result<Skin, String> {
        let (w, h) = (img.width(), img.height());
        if w < 8 || h < 8 {
            return Err(format!("skin too small: {w}x{h}"));
        }
        let modern = h >= w * 9 / 10; // 64x64 vs 64x32
        let img = if w == 64 && (h == 64 || h == 32) {
            img
        } else {
            // HD community skins: nearest-neighbour down to 64x64 layout.
            img.resize_exact(64, 64, image::imageops::FilterType::Nearest)
        };
        let rgba_img = img.to_rgba8();
        let (width, height) = (rgba_img.width(), rgba_img.height());
        let slim = width >= 64 && height >= 64 && {
            // Alex (3px arms) skins mark column block unused; detection
            // is heuristic, we store it for future slim modelling.
            false
        };
        Ok(Skin {
            width,
            height,
            rgba: rgba_img.into_raw(),
            modern,
            slim,
        })
    }

    pub fn to_png_bytes(&self) -> Result<Vec<u8>, String> {
        let img = image::RgbaImage::from_raw(self.width, self.height, self.rgba.clone())
            .ok_or("bad skin buffer")?;
        let mut buf = Vec::new();
        DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)
            .map_err(|e| e.to_string())?;
        Ok(buf)
    }

    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        if x >= self.width || y >= self.height {
            return [0, 0, 0, 0];
        }
        // Modern layout from a classic texture: left limbs mirror right.
        let (x, y) = if !self.modern && y >= 32 {
            (x, y - 32)
        } else {
            (x, y)
        };
        let i = ((y.min(self.height - 1) * self.width + x.min(self.width - 1)) * 4) as usize;
        [
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ]
    }

    /// (origin_x, origin_y, width, depth, height) of a body part in
    /// the standard skin layout.
    pub fn part_box(part: BodyPart, modern: bool) -> (u32, u32, u32, u32, u32) {
        match (part, modern) {
            (BodyPart::Head, _) => (0, 0, 8, 8, 8),
            (BodyPart::Torso, _) => (16, 16, 8, 4, 12),
            (BodyPart::RightArm, _) => (40, 16, 4, 4, 12),
            (BodyPart::RightLeg, _) => (4, 16, 4, 4, 12),
            (BodyPart::LeftArm, true) => (32, 48, 4, 4, 12),
            (BodyPart::LeftLeg, true) => (16, 48, 4, 4, 12),
            (BodyPart::LeftArm, false) => (40, 16, 4, 4, 12),
            (BodyPart::LeftLeg, false) => (4, 16, 4, 4, 12),
        }
    }

    /// UV rectangle (x, y, w, h) of one face of a body part.
    pub fn face_rect(part: BodyPart, face: FaceKind, modern: bool) -> (u32, u32, u32, u32) {
        let (ox, oy, w, d, h) = Self::part_box(part, modern);
        match face {
            FaceKind::Top => (ox + d, oy, w, d),
            FaceKind::Bottom => (ox + d + w, oy, d, d),
            FaceKind::Right => (ox, oy + d, d, h),
            FaceKind::Front => (ox + d, oy + d, w, h),
            FaceKind::Left => (ox + d + w, oy + d, d, h),
            FaceKind::Back => (ox + d + w + d, oy + d, w, h),
        }
    }

    /// Procedurally generated default skin (Steve-like colours,
    /// classic 64x32 layout) so the game never depends on external
    /// assets to render a player.
    pub fn default_skin() -> Skin {
        let (w, h) = (64u32, 64u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        macro_rules! put {
            ($x:expr, $y:expr, $c:expr) => {{
                let (px, py, c) = ($x, $y, $c);
                if px < w && py < h {
                    let i = ((py * w + px) * 4) as usize;
                    rgba[i..i + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
                }
            }};
        }
        macro_rules! fill {
            ($x0:expr, $y0:expr, $fw:expr, $fh:expr, $c:expr) => {
                for yy in $y0..$y0 + $fh {
                    for xx in $x0..$x0 + $fw {
                        put!(xx, yy, $c);
                    }
                }
            };
        }
        let skin_tone = [196, 143, 105];
        let hair = [58, 38, 20];
        let shirt = [0, 169, 169];
        let pants = [64, 64, 200];
        let shoes = [110, 110, 110];
        // Classic layout is 64x32; we emit 64x64 with left limbs
        // mirroring right (modern=true tells the renderer both exist).
        // Paint every face of each part box (not just the front), so
        // models/previews/first-person arms never show holes.
        macro_rules! fill_part {
            ($ox:expr, $oy:expr, $pw:expr, $pd:expr, $ph:expr, $c:expr) => {
                fill!($ox, $oy, 2 * ($pw + $pd), $pd + $ph, $c)
            };
        }
        // Head (base) + hat layer copy.
        for layer in [0u32, 32] {
            fill_part!(0, layer, 8, 8, 8, skin_tone);
            fill!(8, layer, 8, 8, hair); // top
            fill!(24, 8 + layer, 8, 8, hair); // back
            fill!(8, 8 + layer, 8, 2, hair); // fringe
            fill!(0, 8 + layer, 8, 2, hair); // side hairlines
            fill!(16, 8 + layer, 8, 2, hair);
            put!(10, 12 + layer, [255, 255, 255]);
            put!(11, 12 + layer, [40, 60, 160]);
            put!(13, 12 + layer, [255, 255, 255]);
            put!(14, 12 + layer, [40, 60, 160]);
        }
        // Torso, both arms (shirt sleeves + hands), both legs (pants + shoes).
        fill_part!(16, 16, 8, 4, 12, shirt);
        for &(ox, oy) in &[(40u32, 16u32), (32, 48)] {
            fill_part!(ox, oy, 4, 4, 12, shirt);
            fill!(ox, oy + 12, 16, 4, skin_tone); // hands across all faces
        }
        for &(ox, oy) in &[(4u32, 16u32), (16, 48)] {
            fill_part!(ox, oy, 4, 4, 12, pants);
            fill!(ox, oy + 12, 16, 4, shoes); // shoes across all faces
        }
        Skin {
            width: w,
            height: h,
            rgba,
            modern: true,
            slim: false,
        }
    }
}

impl Default for Skin {
    fn default() -> Self {
        Skin::default_skin()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uv_regions_standard_layout() {
        // Head front face: (8,8,8,8). Torso front: (20,20,8,12).
        assert_eq!(Skin::face_rect(BodyPart::Head, FaceKind::Front, true), (8, 8, 8, 8));
        assert_eq!(Skin::face_rect(BodyPart::Torso, FaceKind::Front, true), (20, 20, 8, 12));
        assert_eq!(Skin::face_rect(BodyPart::Torso, FaceKind::Top, true), (20, 16, 8, 4));
        // Left arm only exists in modern layout.
        assert_eq!(Skin::part_box(BodyPart::LeftArm, true).0, 32);
        assert_eq!(Skin::part_box(BodyPart::LeftLeg, true).0, 16);
        // Classic falls back to mirroring the right limbs.
        assert_eq!(Skin::part_box(BodyPart::LeftArm, false), Skin::part_box(BodyPart::RightArm, false));
    }

    #[test]
    fn default_skin_roundtrip_png() {
        let skin = Skin::default_skin();
        let png = skin.to_png_bytes().unwrap();
        let parsed = Skin::parse_png(&png).unwrap();
        assert_eq!((parsed.width, parsed.height), (64, 64));
        assert!(parsed.modern);
        assert_ne!(parsed.pixel(10, 10), [0, 0, 0, 0]);
    }

    #[test]
    fn classic_and_hd_skins_parse() {
        let classic = DynamicImage::new_rgba8(64, 32);
        let s = Skin::from_image(classic).unwrap();
        assert!(!s.modern);
        let hd = DynamicImage::new_rgba8(128, 128);
        let s = Skin::from_image(hd).unwrap();
        assert_eq!((s.width, s.height), (64, 64));
    }
}
