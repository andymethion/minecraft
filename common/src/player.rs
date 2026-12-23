//! Game modes and the player inventory model shared by client & server.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameMode {
    Survival,
    Creative,
    Adventure,
    Spectator,
}

impl GameMode {
    pub const ALL: [GameMode; 4] = [
        GameMode::Survival,
        GameMode::Creative,
        GameMode::Adventure,
        GameMode::Spectator,
    ];

    pub fn id(self) -> u8 {
        match self {
            GameMode::Survival => 0,
            GameMode::Creative => 1,
            GameMode::Adventure => 2,
            GameMode::Spectator => 3,
        }
    }

    pub fn from_id(id: u8) -> Option<Self> {
        GameMode::ALL.iter().find(|m| m.id() == id).copied()
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "survival" | "0" | "s" => Some(GameMode::Survival),
            "creative" | "1" | "c" => Some(GameMode::Creative),
            "adventure" | "2" | "a" => Some(GameMode::Adventure),
            "spectator" | "3" | "sp" => Some(GameMode::Spectator),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            GameMode::Survival => "Survival",
            GameMode::Creative => "Creative",
            GameMode::Adventure => "Adventure",
            GameMode::Spectator => "Spectator",
        }
    }

    pub fn can_fly(self) -> bool {
        matches!(self, GameMode::Creative | GameMode::Spectator)
    }

    pub fn can_break(self) -> bool {
        matches!(self, GameMode::Survival | GameMode::Creative)
    }

    pub fn can_place(self) -> bool {
        !matches!(self, GameMode::Spectator | GameMode::Adventure)
    }

    /// Survival rules (damage, hunger) apply only in survival.
    pub fn takes_damage(self) -> bool {
        matches!(self, GameMode::Survival | GameMode::Adventure)
    }
}

/// What happens when a player dies, given the world settings. Hardcore
/// is not a gamemode: it is a flag on survival that makes death final
/// (forced permanent spectator, world playable only in spectator).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeathOutcome {
    Respawn,
    PermaSpectate,
}

pub fn death_outcome(_mode: GameMode, hardcore: bool) -> DeathOutcome {
    if hardcore {
        DeathOutcome::PermaSpectate
    } else {
        DeathOutcome::Respawn
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemStack {
    pub block_id: u16,
    pub count: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Inventory {
    /// 36 slots (9 hotbar + 27 main). Blocks are items in v1.
    pub slots: [Option<ItemStack>; 36],
    pub selected: usize,
}

impl Default for Inventory {
    fn default() -> Self {
        Inventory {
            slots: [None; 36],
            selected: 0,
        }
    }
}

impl Inventory {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Creative-style starting hotbar from the palette.
    pub fn creative_default() -> Self {
        let mut inv = Inventory::empty();
        for (i, id) in crate::block::CREATIVE_PALETTE.iter().take(9).enumerate() {
            inv.slots[i] = Some(ItemStack {
                block_id: *id,
                count: 64,
            });
        }
        inv
    }

    pub fn give(&mut self, block_id: u16, count: u8) {
        let mut remaining = count as u32;
        for slot in self.slots.iter_mut() {
            if remaining == 0 {
                break;
            }
            match slot {
                Some(s) if s.block_id == block_id && s.count < 64 => {
                    let add = remaining.min((64 - s.count) as u32);
                    s.count += add as u8;
                    remaining -= add;
                }
                None => {
                    let add = remaining.min(64);
                    *slot = Some(ItemStack {
                        block_id,
                        count: add as u8,
                    });
                    remaining -= add;
                }
                _ => {}
            }
        }
    }

    pub fn count_of(&self, block_id: u16) -> u32 {
        self.slots
            .iter()
            .filter_map(|s| *s)
            .filter(|s| s.block_id == block_id)
            .map(|s| s.count as u32)
            .sum()
    }

    /// Remove one unit of `block_id`; returns false when none is held.
    pub fn take_one(&mut self, block_id: u16) -> bool {
        for slot in self.slots.iter_mut() {
            if let Some(s) = slot {
                if s.block_id == block_id && s.count > 0 {
                    s.count -= 1;
                    if s.count == 0 {
                        *slot = None;
                    }
                    return true;
                }
            }
        }
        false
    }

    /// Remove exactly `count` of an item; all-or-nothing.
    pub fn take_n(&mut self, block_id: u16, count: u8) -> bool {
        if self.count_of(block_id) < count as u32 {
            return false;
        }
        let mut remaining = count;
        for slot in self.slots.iter_mut() {
            if remaining == 0 {
                break;
            }
            if let Some(s) = slot {
                if s.block_id == block_id {
                    let take = remaining.min(s.count);
                    s.count -= take;
                    remaining -= take;
                    if s.count == 0 {
                        *slot = None;
                    }
                }
            }
        }
        true
    }

    pub fn selected_stack(&self) -> Option<ItemStack> {
        self.slots[self.selected]
    }

    pub fn select(&mut self, slot: usize) {
        if slot < 9 {
            self.selected = slot;
        }
    }
}

/// Swap two stack slots, merging same-item stacks up to 64
/// (the vanilla GUI click behaviour). Shared by client prediction
/// and server validation so both agree on the outcome.
pub fn swap_stacks(a: &mut Option<ItemStack>, b: &mut Option<ItemStack>) {
    let (a_id, a_n) = a.map(|s| (s.block_id, s.count)).unwrap_or((0, 0));
    let (b_id, b_n) = b.map(|s| (s.block_id, s.count)).unwrap_or((1, 0));
    if a.is_some() && b.is_some() && a_id == b_id {
        let mv = a_n.min(64 - b_n);
        if mv > 0 {
            if let Some(x) = a {
                x.count -= mv;
                if x.count == 0 {
                    *a = None;
                }
            }
            if let Some(y) = b {
                y.count += mv;
            }
        }
        return;
    }
    std::mem::swap(a, b);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block;

    #[test]
    fn gamemode_rules() {
        assert!(GameMode::Creative.can_fly());
        assert!(GameMode::Spectator.can_fly());
        assert!(!GameMode::Spectator.can_break());
        assert!(!GameMode::Survival.can_fly());
        assert_eq!(GameMode::parse("creative"), Some(GameMode::Creative));
        assert_eq!(death_outcome(GameMode::Survival, true), DeathOutcome::PermaSpectate);
        assert_eq!(death_outcome(GameMode::Survival, false), DeathOutcome::Respawn);
    }

    #[test]
    fn inventory_stacking() {
        let mut inv = Inventory::empty();
        inv.give(block::DIRT, 70);
        assert_eq!(inv.count_of(block::DIRT), 70);
        assert!(inv.take_one(block::DIRT));
        assert_eq!(inv.count_of(block::DIRT), 69);
        assert!(!inv.take_one(block::STONE));
    }
}
