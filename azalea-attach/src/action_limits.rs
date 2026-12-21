//! What the controlling client may do (ZenithProxy's action limiter). The
//! app sets a policy per client (or a default for everyone); the proxy
//! refuses what the policy forbids and puts the client back in step.

use std::{collections::HashMap, sync::Arc};

use azalea::registry::builtin::ItemKind;
use uuid::Uuid;

/// A policy for the pilot. The default allows everything.
#[derive(Clone, Debug, PartialEq)]
pub struct Limits {
    /// Position changes at all. Looking around is always allowed.
    pub allow_movement: bool,
    /// The farthest the pilot may go from its home point, in blocks (x and
    /// z). `None`: no limit.
    pub movement_distance: Option<f64>,
    /// The home point (x, z). `None`: where the bot stood when the client
    /// got control.
    pub movement_home: Option<(f64, f64)>,
    /// The lowest y the pilot may move to. `None`: no limit.
    pub movement_min_y: Option<f64>,
    /// Container clicks and other inventory moves, dropping items.
    pub allow_inventory: bool,
    /// Starting, stopping and aborting block breaking.
    pub allow_block_breaking: bool,
    /// Using an item on a block, interacting with or attacking entities.
    pub allow_interact: bool,
    /// Opening an ender chest (also needs `allow_interact`).
    pub allow_ender_chest: bool,
    /// Using the held item in the air (eating, throwing, drawing a bow).
    pub allow_use_item: bool,
    /// Signing books (writing without signing is not limited).
    pub allow_book_signing: bool,
    /// Plain chat sent to the server.
    pub allow_chat: bool,
    /// Slash commands sent to the server. The app's own commands always
    /// work.
    pub allow_server_commands: bool,
    /// Respawning after death.
    pub allow_respawn: bool,
    /// Items that can't be used, placed or dropped.
    pub items_blacklist: Vec<ItemKind>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            allow_movement: true,
            movement_distance: None,
            movement_home: None,
            movement_min_y: None,
            allow_inventory: true,
            allow_block_breaking: true,
            allow_interact: true,
            allow_ender_chest: true,
            allow_use_item: true,
            allow_book_signing: true,
            allow_chat: true,
            allow_server_commands: true,
            allow_respawn: true,
            items_blacklist: Vec::new(),
        }
    }
}

impl Limits {
    /// Everything allowed (the default).
    pub fn unrestricted() -> Self {
        Self::default()
    }

    pub fn is_unrestricted(&self) -> bool {
        *self == Self::default()
    }

    pub(crate) fn blocks_item(&self, item: ItemKind) -> bool {
        item != ItemKind::Air && self.items_blacklist.contains(&item)
    }
}

/// The policies of one bot's attach: a default and per-client overrides.
#[derive(Debug, Default)]
pub struct LimitTable {
    default: Arc<Limits>,
    per_client: HashMap<Uuid, Arc<Limits>>,
}

impl LimitTable {
    /// `uuid`: that client only; `None`: everyone without a policy of their
    /// own.
    pub fn set(&mut self, uuid: Option<Uuid>, limits: Limits) {
        let l = Arc::new(limits);
        match uuid {
            Some(u) => {
                self.per_client.insert(u, l);
            }
            None => self.default = l,
        }
    }

    /// Drop a client's own policy: it falls back to the default.
    pub fn clear(&mut self, uuid: Uuid) {
        self.per_client.remove(&uuid);
    }

    pub fn get(&self, uuid: Uuid) -> Arc<Limits> {
        self.per_client.get(&uuid).unwrap_or(&self.default).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_allows_everything_and_a_client_policy_wins() {
        let mut t = LimitTable::default();
        assert!(t.get(Uuid::from_u128(1)).is_unrestricted());
        t.set(
            None,
            Limits {
                allow_chat: false,
                ..Limits::default()
            },
        );
        t.set(Some(Uuid::from_u128(2)), Limits::default());
        assert!(!t.get(Uuid::from_u128(1)).allow_chat);
        assert!(t.get(Uuid::from_u128(2)).allow_chat);
        t.clear(Uuid::from_u128(2));
        assert!(!t.get(Uuid::from_u128(2)).allow_chat);
    }

    #[test]
    fn air_is_never_blacklisted() {
        let l = Limits {
            items_blacklist: vec![ItemKind::EnderPearl, ItemKind::Air],
            ..Limits::default()
        };
        assert!(l.blocks_item(ItemKind::EnderPearl));
        assert!(!l.blocks_item(ItemKind::Air));
        assert!(!l.blocks_item(ItemKind::Dirt));
    }
}
