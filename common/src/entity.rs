//! Mob definitions shared by server simulation and client rendering.

use crate::block::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MobKind {
    Pig,
    Cow,
    Sheep,
    Chicken,
    Zombie,
    PiglinZombie,
    EnderDragon,
}

impl MobKind {
    pub fn from_id(id: u8) -> Option<Self> {
        match id {
            1 => Some(MobKind::Pig),
            2 => Some(MobKind::Cow),
            3 => Some(MobKind::Sheep),
            4 => Some(MobKind::Chicken),
            5 => Some(MobKind::Zombie),
            6 => Some(MobKind::PiglinZombie),
            7 => Some(MobKind::EnderDragon),
            _ => None,
        }
    }

    pub fn id(self) -> u8 {
        match self {
            MobKind::Pig => 1,
            MobKind::Cow => 2,
            MobKind::Sheep => 3,
            MobKind::Chicken => 4,
            MobKind::Zombie => 5,
            MobKind::PiglinZombie => 6,
            MobKind::EnderDragon => 7,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            MobKind::Pig => "Pig",
            MobKind::Cow => "Cow",
            MobKind::Sheep => "Sheep",
            MobKind::Chicken => "Chicken",
            MobKind::Zombie => "Zombie",
            MobKind::PiglinZombie => "Zombified Piglin",
            MobKind::EnderDragon => "Ender Dragon",
        }
    }

    pub fn health(self) -> f32 {
        match self {
            MobKind::Pig | MobKind::Cow => 10.0,
            MobKind::Sheep => 8.0,
            MobKind::Chicken => 4.0,
            MobKind::Zombie | MobKind::PiglinZombie => 20.0,
            MobKind::EnderDragon => 200.0,
        }
    }

    pub fn half_width(self) -> f32 {
        match self {
            MobKind::Pig | MobKind::Cow | MobKind::Sheep => 0.45,
            MobKind::Chicken => 0.3,
            MobKind::Zombie | MobKind::PiglinZombie => 0.3,
            MobKind::EnderDragon => 2.5,
        }
    }

    pub fn height(self) -> f32 {
        match self {
            MobKind::Pig => 0.9,
            MobKind::Cow | MobKind::Sheep => 1.3,
            MobKind::Chicken => 0.7,
            MobKind::Zombie | MobKind::PiglinZombie => 1.95,
            MobKind::EnderDragon => 3.0,
        }
    }

    pub fn speed(self) -> f32 {
        match self {
            MobKind::Chicken => 1.8,
            MobKind::Zombie | MobKind::PiglinZombie => 2.4,
            _ => 1.3,
        }
    }

    pub fn hostile(self) -> bool {
        matches!(self, MobKind::Zombie)
    }

    /// Experience points awarded on kill (vanilla-ish table).
    pub fn xp(self) -> f32 {
        match self {
            MobKind::Pig | MobKind::Sheep | MobKind::Chicken => 1.0,
            MobKind::Cow => 2.0,
            MobKind::Zombie | MobKind::PiglinZombie => 5.0,
            MobKind::EnderDragon => 0.0,
        }
    }

    /// Drops as (item_id, min_count, max_count).
    pub fn drops(self) -> &'static [(u16, u8, u8)] {
        match self {
            MobKind::Pig => &[(ITEM_RAW_PORKCHOP, 1, 3)],
            MobKind::Cow => &[(ITEM_RAW_BEEF, 1, 3), (ITEM_LEATHER, 0, 2)],
            MobKind::Sheep => &[(ITEM_RAW_MUTTON, 1, 2), (WOOL, 1, 1)],
            MobKind::Chicken => &[(ITEM_FEATHER, 0, 2), (ITEM_RAW_CHICKEN, 1, 1)],
            MobKind::Zombie => &[(ITEM_ROTTEN_FLESH, 0, 2)],
            MobKind::PiglinZombie => &[(ITEM_ROTTEN_FLESH, 0, 2), (ITEM_GOLD_NUGGET, 0, 2)],
            MobKind::EnderDragon => &[],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_roundtrip_and_drop_items_exist() {
        for k in [MobKind::Pig, MobKind::Cow, MobKind::Sheep, MobKind::Chicken, MobKind::Zombie, MobKind::PiglinZombie, MobKind::EnderDragon] {
            assert_eq!(MobKind::from_id(k.id()), Some(k));
            for (item, min, max) in k.drops() {
                assert!(crate::block::def(*item).is_some(), "drop item {item} not in registry");
                assert!(min <= max);
            }
        }
    }
}
