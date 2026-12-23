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
    Recipe {
        id: 7,
        output_id: ITEM_LEATHER_HELMET,
        output_count: 1,
        inputs: &[(ITEM_LEATHER, 5)],
        pattern: &["LLL", "L L"],
        symbols: &[('L', ITEM_LEATHER)],
    },
    Recipe {
        id: 8,
        output_id: ITEM_LEATHER_CHESTPLATE,
        output_count: 1,
        inputs: &[(ITEM_LEATHER, 8)],
        pattern: &["L L", "LLL", "LLL"],
        symbols: &[('L', ITEM_LEATHER)],
    },
    Recipe {
        id: 9,
        output_id: ITEM_LEATHER_LEGGINGS,
        output_count: 1,
        inputs: &[(ITEM_LEATHER, 7)],
        pattern: &["LLL", "L L", "L L"],
        symbols: &[('L', ITEM_LEATHER)],
    },
    Recipe {
        id: 10,
        output_id: ITEM_LEATHER_BOOTS,
        output_count: 1,
        inputs: &[(ITEM_LEATHER, 4)],
        pattern: &["L L", "L L"],
        symbols: &[('L', ITEM_LEATHER)],
    },
    Recipe {
        id: 11,
        output_id: ITEM_IRON_HELMET,
        output_count: 1,
        inputs: &[(ITEM_IRON_INGOT, 5)],
        pattern: &["III", "I I"],
        symbols: &[('I', ITEM_IRON_INGOT)],
    },
    Recipe {
        id: 12,
        output_id: ITEM_IRON_CHESTPLATE,
        output_count: 1,
        inputs: &[(ITEM_IRON_INGOT, 8)],
        pattern: &["I I", "III", "III"],
        symbols: &[('I', ITEM_IRON_INGOT)],
    },
    Recipe {
        id: 13,
        output_id: ITEM_IRON_LEGGINGS,
        output_count: 1,
        inputs: &[(ITEM_IRON_INGOT, 7)],
        pattern: &["III", "I I", "I I"],
        symbols: &[('I', ITEM_IRON_INGOT)],
    },
    Recipe {
        id: 15,
        output_id: ITEM_FLINT_AND_STEEL,
        output_count: 1,
        inputs: &[(ITEM_IRON_INGOT, 1), (ITEM_FLINT, 1)],
        pattern: &["IF"],
        symbols: &[('I', ITEM_IRON_INGOT), ('F', ITEM_FLINT)],
    },
    Recipe {
        id: 14,
        output_id: ITEM_IRON_BOOTS,
        output_count: 1,
        inputs: &[(ITEM_IRON_INGOT, 4)],
        pattern: &["I I", "I I"],
        symbols: &[('I', ITEM_IRON_INGOT)],
    },
];

/// Armor piece -> (slot 0=helmet,1=chestplate,2=leggings,3=boots, armor points).
pub fn armor_slot(item: u16) -> Option<(usize, u8)> {
    Some(match item {
        ITEM_LEATHER_HELMET => (0, 1),
        ITEM_LEATHER_CHESTPLATE => (1, 3),
        ITEM_LEATHER_LEGGINGS => (2, 2),
        ITEM_LEATHER_BOOTS => (3, 1),
        ITEM_IRON_HELMET => (0, 2),
        ITEM_IRON_CHESTPLATE => (1, 6),
        ITEM_IRON_LEGGINGS => (2, 5),
        ITEM_IRON_BOOTS => (3, 2),
        _ => return None,
    })
}

pub fn armor_points_of(item: u16) -> u8 {
    armor_slot(item).map(|(_, p)| p).unwrap_or(0)
}

/// Furnace smelting: input item -> output item.
pub fn smelt_output(input: u16) -> Option<u16> {
    Some(match input {
        ITEM_RAW_PORKCHOP => ITEM_COOKED_PORKCHOP,
        ITEM_RAW_BEEF => ITEM_COOKED_BEEF,
        ITEM_RAW_CHICKEN => ITEM_COOKED_CHICKEN,
        ITEM_RAW_MUTTON => ITEM_COOKED_MUTTON,
        ITEM_RAW_IRON => ITEM_IRON_INGOT,
        ITEM_RAW_GOLD => ITEM_GOLD_INGOT,
        IRON_ORE => ITEM_IRON_INGOT,
        GOLD_ORE => ITEM_RAW_GOLD,
        COBBLESTONE => STONE,
        SAND => GLASS,
        _ => return None,
    })
}

/// Furnace fuel burn time in ticks (demo-scaled: coal 100, wood 30, stick 10).
pub fn fuel_ticks(item: u16) -> u32 {
    match item {
        ITEM_COAL | COAL_ORE => 100,
        PLANKS | LOG => 30,
        ITEM_STICK => 10,
        _ => 0,
    }
}

/// Ticks to smelt one item (vanilla is 200; demo uses 100).
pub const SMELT_TICKS: u32 = 100;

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
