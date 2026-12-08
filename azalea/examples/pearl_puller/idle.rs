//! What the bot does between pulls, after ShaysBot's modules: swing its arm
//! now and then so the server doesn't kick it as AFK, look at the nearest
//! player, keep a totem of undying in its offhand, and attack hostile mobs
//! in reach with its best weapon. Each is set in the config.

use azalea::{
    ecs::prelude::*,
    entity::{
        Dead, LocalEntity, Position,
        metadata::{AbstractMonster, Player},
    },
    prelude::*,
    protocol::packets::game::ServerboundSwing,
};
use azalea_inventory::{ItemStack, operations::SwapClick};
use azalea_registry::builtin::{EntityKind, ItemKind};
use serde::Deserialize;

use crate::supplies;

/// Player inventory menu slots.
const OFFHAND: usize = 45;
const HOTBAR_START: usize = 36;
/// The swap target that means the offhand.
const OFFHAND_SWAP: u8 = 40;
/// The hotbar slot a weapon from the main inventory is moved to.
const WEAPON_SLOT: u8 = 0;

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct AntiAfk {
    pub enabled: bool,
    /// Seconds between arm swings while idle.
    pub every_s: u64,
}

impl Default for AntiAfk {
    fn default() -> Self {
        Self {
            enabled: true,
            every_s: 60,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct AutoLook {
    pub enabled: bool,
    /// Blocks; players farther away are ignored.
    pub range: f64,
}

impl Default for AutoLook {
    fn default() -> Self {
        Self {
            enabled: true,
            range: 12.0,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct AutoKill {
    /// Off by default: attacking draws attention and neutral mobs are
    /// never attacked anyway.
    pub enabled: bool,
    /// Blocks from the bot's eyes.
    pub range: f64,
}

impl Default for AutoKill {
    fn default() -> Self {
        Self {
            enabled: false,
            range: 3.5,
        }
    }
}

/// Mobs that count as monsters but only fight back when attacked: never
/// started on.
const NEUTRAL: [EntityKind; 2] = [EntityKind::Enderman, EntityKind::ZombifiedPiglin];

/// Weapons, best first.
const WEAPONS: [ItemKind; 12] = [
    ItemKind::NetheriteSword,
    ItemKind::DiamondSword,
    ItemKind::NetheriteAxe,
    ItemKind::DiamondAxe,
    ItemKind::IronSword,
    ItemKind::IronAxe,
    ItemKind::StoneSword,
    ItemKind::StoneAxe,
    ItemKind::GoldenSword,
    ItemKind::WoodenSword,
    ItemKind::GoldenAxe,
    ItemKind::WoodenAxe,
];

/// The best weapon's inventory slot (hotbar preferred among equals).
pub fn best_weapon(slots: &(impl supplies::Slots + ?Sized)) -> Option<usize> {
    WEAPONS
        .iter()
        .find_map(|w| supplies::find(slots, |s| s.kind() == *w))
}

pub fn swing(bot: &Client) {
    bot.write_packet(ServerboundSwing {
        hand: azalea::protocol::packets::game::s_interact::InteractionHand::MainHand,
    });
}

/// Look at the nearest other player in `range`.
pub fn look_at_player(bot: &Client, range: f64) {
    let Ok(me) = bot.eye_position() else { return };
    let nearest =
        bot.nearest_entity_by::<&Position, (With<Player>, Without<LocalEntity>)>(|p: &Position| {
            me.distance_to(**p) <= range
        });
    if let Ok(Some(player)) = nearest
        && let Ok(pos) = player.position()
    {
        bot.look_at(pos.up(1.62));
    }
}

/// Swap a totem into the offhand if it holds none and the inventory has one.
pub fn equip_totem(bot: &Client) {
    let is_totem = |s: &ItemStack| s.kind() == ItemKind::TotemOfUndying;
    let slot = supplies::with_inventory(bot, |m| {
        if m.slot(OFFHAND).is_some_and(is_totem) {
            None
        } else {
            supplies::find(m, is_totem)
        }
    });
    if let Some(slot) = slot
        && let Ok(inv) = bot.get_inventory()
    {
        inv.click(SwapClick {
            source_slot: slot as u16,
            target_slot: OFFHAND_SWAP,
        });
    }
}

/// Hit the nearest hostile mob in range with the best weapon. Returns
/// whether it attacked.
pub fn attack_nearest(bot: &Client, range: f64) -> bool {
    if bot.has_attack_cooldown() {
        return false;
    }
    let Ok(me) = bot.eye_position() else {
        return false;
    };
    let target = bot.nearest_entities_by::<&Position, (
        With<AbstractMonster>,
        Without<LocalEntity>,
        Without<Dead>,
    )>(|p: &Position| me.distance_to(**p) <= range);
    let Some(target) = target.ok().and_then(|t| {
        t.into_iter()
            .find(|e| e.kind().is_ok_and(|k| !NEUTRAL.contains(&k)))
    }) else {
        return false;
    };
    if let Some(slot) = supplies::with_inventory(bot, best_weapon) {
        let hotbar = if slot >= HOTBAR_START {
            (slot - HOTBAR_START) as u8
        } else {
            if let Ok(inv) = bot.get_inventory() {
                inv.click(SwapClick {
                    source_slot: slot as u16,
                    target_slot: WEAPON_SLOT,
                });
            }
            WEAPON_SLOT
        };
        bot.set_selected_hotbar_slot(hotbar);
    }
    if let Ok(pos) = target.position() {
        bot.look_at(pos.up(1.0));
    }
    target.attack();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn best_weapon_ranks_kind_then_hotbar() {
        let mut slots = vec![ItemStack::Empty; 46];
        slots[10] = ItemStack::new(ItemKind::IronSword, 1);
        slots[38] = ItemStack::new(ItemKind::StoneSword, 1);
        assert_eq!(best_weapon(&slots), Some(10), "iron beats stone");
        slots[40] = ItemStack::new(ItemKind::IronSword, 1);
        assert_eq!(best_weapon(&slots), Some(40), "same kind: the hotbar one");
        assert_eq!(best_weapon(&vec![ItemStack::Empty; 46]), None);
    }

    #[test]
    fn config_defaults() {
        assert!(AntiAfk::default().enabled);
        assert!(AutoLook::default().enabled);
        assert!(!AutoKill::default().enabled, "off unless asked for");
        let k: AutoKill = serde_json::from_str(r#"{"enabled": true}"#).unwrap();
        assert_eq!(k.range, 3.5);
        assert!(serde_json::from_str::<AutoLook>(r#"{"rnage": 1}"#).is_err());
    }
}
