//! The two Java Edition targets supported by this reimplementation.
//!
//! * **1.8.9** (9 Dec 2015) — protocol 47, resource-pack format 1.
//!   Numeric block/item IDs, no attack cooldown, no off-hand, legacy
//!   `assets/minecraft/textures/blocks/` pack layout.
//! * **26.4 "Deep Freeze"** (8 Dec 2026) — protocol 778, data version
//!   5136, resource-pack format 104.0. Namespaced registries, attack
//!   cooldown, off-hand, modern `textures/block/` layout, and the new
//!   ice-cave content (brittle ice, calcite set, packed-ice bricks,
//!   snow bricks, the Frostbite mob, Freezing effect).
//!
//! Networking between *our* client and *our* server always uses the
//! custom binary protocol in [`crate::protocol`]; a vanilla wire-protocol
//! adapter is layered on top of these constants later. Version-gated
//! gameplay differences (attack cooldown, registry gating, pack layout)
//! are applied through this type from day one.

use crate::block;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetVersion {
    Legacy189,
    Modern264,
}

impl TargetVersion {
    pub const ALL: [TargetVersion; 2] = [TargetVersion::Legacy189, TargetVersion::Modern264];

    pub fn id_byte(self) -> u8 {
        match self {
            TargetVersion::Legacy189 => 1,
            TargetVersion::Modern264 => 2,
        }
    }

    pub fn from_byte(b: u8) -> Option<Self> {
        match b {
            1 => Some(TargetVersion::Legacy189),
            2 => Some(TargetVersion::Modern264),
            _ => None,
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim().to_ascii_lowercase();
        if s.starts_with("1.8") {
            Some(TargetVersion::Legacy189)
        } else if s.starts_with("26.4") {
            Some(TargetVersion::Modern264)
        } else {
            None
        }
    }

    /// Human-readable edition label, e.g. `"1.8.9"`.
    pub fn label(self) -> &'static str {
        match self {
            TargetVersion::Legacy189 => "1.8.9",
            TargetVersion::Modern264 => "26.4",
        }
    }

    pub fn display(self) -> &'static str {
        match self {
            TargetVersion::Legacy189 => "1.8.9",
            TargetVersion::Modern264 => "26.4 (Deep Freeze)",
        }
    }

    /// Vanilla network protocol number (47 / 778).
    pub fn protocol_version(self) -> u32 {
        match self {
            TargetVersion::Legacy189 => 47,
            TargetVersion::Modern264 => 778,
        }
    }

    /// Vanilla data version. 26.4 = 5136; 1.8.9 predates the concept.
    pub fn data_version(self) -> u32 {
        match self {
            TargetVersion::Legacy189 => 0,
            TargetVersion::Modern264 => 5136,
        }
    }

    /// `pack_format` expected in a resource pack's `pack.mcmeta`
    /// (1 for 1.8.9, 104.0 for 26.4).
    pub fn resource_pack_format(self) -> f64 {
        match self {
            TargetVersion::Legacy189 => 1.0,
            TargetVersion::Modern264 => 104.0,
        }
    }

    /// Whether a pack declaring `format` may be loaded for this edition.
    /// Packs without a declared format are accepted (with a warning in
    /// the client log) so community packs keep working.
    pub fn pack_format_accepted(self, format: Option<f64>) -> bool {
        match (self, format) {
            (_, None) => true,
            (TargetVersion::Legacy189, Some(f)) => (f - 1.0).abs() < 0.01,
            (TargetVersion::Modern264, Some(f)) => (f - 104.0).abs() < 0.01,
        }
    }

    /// 1.9+ combat introduced an attack cooldown; 1.8.9 has none
    /// (spam-clicking with the sword compulsory). The server enforces
    /// the matching rule per edition.
    pub fn has_attack_cooldown(self) -> bool {
        matches!(self, TargetVersion::Modern264)
    }

    /// Dual wielding / off-hand exists only in modern editions.
    pub fn has_off_hand(self) -> bool {
        matches!(self, TargetVersion::Modern264)
    }

    /// Whether `block_id` exists in this edition's registry.
    pub fn supports_block(self, block_id: u16) -> bool {
        match block::def(block_id) {
            None => false,
            Some(d) => !d.modern_only || matches!(self, TargetVersion::Modern264),
        }
    }
}

impl Default for TargetVersion {
    fn default() -> Self {
        TargetVersion::Modern264
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_constants() {
        assert_eq!(TargetVersion::Legacy189.protocol_version(), 47);
        assert_eq!(TargetVersion::Modern264.protocol_version(), 778);
        assert_eq!(TargetVersion::Modern264.data_version(), 5136);
        assert_eq!(TargetVersion::Legacy189.resource_pack_format(), 1.0);
        assert_eq!(TargetVersion::Modern264.resource_pack_format(), 104.0);
    }

    #[test]
    fn parse_and_roundtrip() {
        assert_eq!(TargetVersion::parse("1.8.9"), Some(TargetVersion::Legacy189));
        assert_eq!(TargetVersion::parse("26.4.1"), Some(TargetVersion::Modern264));
        assert_eq!(TargetVersion::parse("1.21"), None);
        for v in TargetVersion::ALL {
            assert_eq!(TargetVersion::from_byte(v.id_byte()), Some(v));
        }
    }

    #[test]
    fn modern_only_blocks_gated() {
        assert!(!TargetVersion::Legacy189.supports_block(block::BRITTLE_ICE));
        assert!(TargetVersion::Modern264.supports_block(block::BRITTLE_ICE));
        assert!(TargetVersion::Legacy189.supports_block(block::STONE));
    }
}
