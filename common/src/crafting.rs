//! Crafting recipes. The server is authoritative: clients send a
//! recipe id, the server checks the ingredient multiset against the
//! player's inventory, consumes it, and adds the output.

use crate::block::*;
use crate::player::Inventory;

#[derive(Debug, Clone, Copy)]
pub struct Recipe {
    pub id: u16,
    pub output_id: u16,
    pub output_count: u8,
    /// Ingredient multiset: (item/block id, count).
    pub inputs: &'static [(u16, u8)],
    /// Shaped pattern for display (3x3 max, rows of a 3-char grid).
    pub pattern: &'static [&'static str],
    pub symbols: &'static [(char, u16)],
}

pub const RECIPES: &[Recipe] = &[
    Recipe {
        id: 1,
        output_id: PLANKS,
        output_count: 4,
        inputs: &[(LOG, 1)],
        pattern: &["L"],
        symbols: &[('L', LOG)],
    },
    Recipe {
        id: 2,
        output_id: CRAFTING_TABLE,
        output_count: 1,
        inputs: &[(PLANKS, 4)],
        pattern: &["PP", "PP"],
        symbols: &[('P', PLANKS)],
    },
    Recipe {
        id: 3,
        output_id: ITEM_STICK,
        output_count: 4,
        inputs: &[(PLANKS, 2)],
        pattern: &["P", "P"],
        symbols: &[('P', PLANKS)],
    },
    Recipe {
        id: 4,
        output_id: ITEM_WOODEN_PICKAXE,
        output_count: 1,
        inputs: &[(PLANKS, 3), (ITEM_STICK, 2)],
        pattern: &["PPP", " S ", " S "],
        symbols: &[('P', PLANKS), ('S', ITEM_STICK)],
    },
    Recipe {
        id: 5,
        output_id: FURNACE,
        output_count: 1,
        inputs: &[(COBBLESTONE, 8)],
        pattern: &["CCC", "C C", "CCC"],
        symbols: &[('C', COBBLESTONE)],
    },
    Recipe {
        id: 6,
        output_id: CHEST,
        output_count: 1,
        inputs: &[(PLANKS, 8)],
        pattern: &["PPP", "P P", "PPP"],
        symbols: &[('P', PLANKS)],
    },
];

pub fn by_id(id: u16) -> Option<&'static Recipe> {
    RECIPES.iter().find(|r| r.id == id)
}

pub fn can_craft(inv: &Inventory, recipe: &Recipe) -> bool {
    recipe
        .inputs
        .iter()
        .all(|(item, n)| inv.count_of(*item) >= *n as u32)
}

/// Consume ingredients and add the output. Returns false (and does
/// not mutate) when ingredients are missing.
pub fn craft(inv: &mut Inventory, recipe: &Recipe) -> bool {
    if !can_craft(inv, recipe) {
        return false;
    }
    for (item, n) in recipe.inputs {
        inv.take_n(*item, *n);
    }
    inv.give(recipe.output_id, recipe.output_count);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipes_roundtrip() {
        let mut inv = Inventory::empty();
        inv.give(LOG, 3);
        let r = by_id(1).unwrap();
        assert!(can_craft(&inv, r));
        assert!(craft(&mut inv, r));
        assert!(craft(&mut inv, r));
        assert_eq!(inv.count_of(PLANKS), 8);
        // One log left: not enough for a third planks craft... (needs exactly 1, so it can)
        assert_eq!(inv.count_of(LOG), 1);
        // Pickaxe from the resulting planks + sticks.
        assert!(craft(&mut inv, by_id(3).unwrap()));
        assert_eq!(inv.count_of(ITEM_STICK), 4);
        assert!(craft(&mut inv, by_id(4).unwrap()));
        assert_eq!(inv.count_of(ITEM_WOODEN_PICKAXE), 1);
    }
}
