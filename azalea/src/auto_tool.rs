use std::sync::LazyLock;

use azalea_block::{BlockState, fluid_state::FluidKind};
use azalea_core::position::BlockPos;
use azalea_entity::{ActiveEffects, Attributes, FluidOnEyes, Physics, inventory::Inventory};
use azalea_inventory::{ItemStack, ItemStackData, Menu, components};
use azalea_registry::builtin::{BlockKind, EntityKind};

use crate::{Client, client_impl::error::AzaleaResult};

#[derive(Debug)]
pub struct BestToolResult {
    pub index: usize,
    pub percentage_per_tick: f32,
}

impl Client {
    pub fn best_tool_in_hotbar_for_block(&self, block: BlockState) -> AzaleaResult<BestToolResult> {
        self.query_self::<(
            &Inventory,
            &Physics,
            &FluidOnEyes,
            &Attributes,
            &ActiveEffects,
        ), _>(
            |(inventory, physics, fluid_on_eyes, attributes, active_effects)| {
                let menu = &inventory.inventory_menu;
                accurate_best_tool_in_hotbar_for_block(
                    block,
                    menu,
                    physics,
                    fluid_on_eyes,
                    attributes,
                    active_effects,
                )
            },
        )
    }

    pub async fn mine_with_auto_tool(&self, block_pos: BlockPos) -> AzaleaResult<()> {
        let block_state = self
            .world()?
            .read()
            .get_block_state(block_pos)
            .unwrap_or_default();
        let best_tool_result = self.best_tool_in_hotbar_for_block(block_state)?;
        self.set_selected_hotbar_slot(best_tool_result.index as u8);
        self.mine(block_pos).await;
        Ok(())
    }
}

/// Returns the best tool in the hotbar for the given block.
///
/// Note that this doesn't take into account whether the player is on the ground
/// or in water, use [`accurate_best_tool_in_hotbar_for_block`] instead if you
/// care about those things.
pub fn best_tool_in_hotbar_for_block(block: BlockState, menu: &Menu) -> BestToolResult {
    /// A player's attributes with no modifiers. They're the same for every
    /// call, so they're built once.
    static PLAYER_ATTRIBUTES: LazyLock<Attributes> =
        LazyLock::new(|| Attributes::new(EntityKind::Player));

    let mut physics = Physics::default();
    physics.set_on_ground(true);

    let inactive_effects = ActiveEffects::default();
    accurate_best_tool_in_hotbar_for_block(
        block,
        menu,
        &physics,
        &FluidOnEyes::new(FluidKind::Empty),
        &PLAYER_ATTRIBUTES,
        &inactive_effects,
    )
}

/// Whether using this item wears it down (1.21.4
/// `ItemStack.isDamageableItem`).
///
/// The maximum damage and the damage are default components of an item kind
/// that has durability. (This used to look for a damage component in the
/// stack's own patch, which a tool only gets with its first point of damage:
/// a new pickaxe passed for an item without durability.)
fn is_damageable(item_stack: &ItemStackData) -> bool {
    item_stack
        .get_component::<components::MaxDamage>()
        .is_some()
        && item_stack
            .get_component::<components::Unbreakable>()
            .is_none()
        && item_stack.get_component::<components::Damage>().is_some()
}

pub fn accurate_best_tool_in_hotbar_for_block(
    block: BlockState,
    menu: &Menu,
    physics: &Physics,
    fluid_on_eyes: &FluidOnEyes,
    attributes: &Attributes,
    active_effects: &ActiveEffects,
) -> BestToolResult {
    let hotbar_slots = &menu.slots()[menu.hotbar_slots_range()];

    let mut best_speed = 0.;
    let mut best_slot = None;

    let block = block.to_trait();
    let registry_block = block.as_block_kind();

    if matches!(registry_block, BlockKind::Water | BlockKind::Lava) {
        // can't mine fluids
        return BestToolResult {
            index: 0,
            percentage_per_tick: 0.,
        };
    }

    // find the first slot that has an item without durability, so that a
    // tool isn't worn down for a block that something else breaks as fast
    for (i, item_stack_data) in hotbar_slots.iter().enumerate() {
        let this_item_speed;
        match item_stack_data {
            ItemStack::Empty => {
                this_item_speed = Some(azalea_entity::mining::get_mine_progress(
                    block,
                    &ItemStack::Empty,
                    fluid_on_eyes,
                    physics,
                    attributes,
                    active_effects,
                ));
            }
            ItemStack::Present(item_stack) => {
                if !is_damageable(item_stack) {
                    this_item_speed = Some(azalea_entity::mining::get_mine_progress(
                        block,
                        item_stack_data,
                        fluid_on_eyes,
                        physics,
                        attributes,
                        active_effects,
                    ));
                } else {
                    this_item_speed = None;
                }
            }
        }
        if let Some(this_item_speed) = this_item_speed
            && this_item_speed > best_speed
        {
            best_slot = Some(i);
            best_speed = this_item_speed;
        }
    }

    // now check every item
    for (i, item_stack) in hotbar_slots.iter().enumerate() {
        if item_stack.is_present() {
            let this_item_speed = azalea_entity::mining::get_mine_progress(
                block,
                item_stack,
                fluid_on_eyes,
                physics,
                attributes,
                active_effects,
            );
            if this_item_speed > best_speed {
                best_slot = Some(i);
                best_speed = this_item_speed;
            }
        }
    }

    BestToolResult {
        index: best_slot.unwrap_or(0),
        percentage_per_tick: best_speed,
    }
}

#[cfg(test)]
mod tests {
    use azalea_registry::builtin::ItemKind;

    use super::*;

    /// A player's inventory with `items` in the first slots of its hotbar.
    fn hotbar(items: &[ItemStack]) -> Menu {
        let mut menu = Menu::Player(azalea_inventory::Player::default());
        let first = *menu.hotbar_slots_range().start();
        for (i, item) in items.iter().enumerate() {
            *menu.slot_mut(first + i).unwrap() = item.clone();
        }
        menu
    }

    fn best(block: BlockKind, menu: &Menu) -> usize {
        best_tool_in_hotbar_for_block(block.into(), menu).index
    }

    /// A tool that had taken no damage passed for an item without
    /// durability, so it was used (and worn down) on blocks that a bare hand
    /// breaks as fast.
    #[test]
    fn a_new_tool_is_not_worn_down_on_a_block_that_the_hand_breaks_as_fast() {
        let pickaxe = ItemStack::new(ItemKind::DiamondPickaxe, 1);
        let worn_pickaxe = pickaxe
            .clone()
            .with_component(components::Damage { amount: 10 });
        for pickaxe in [pickaxe, worn_pickaxe] {
            let ItemStack::Present(data) = &pickaxe else {
                unreachable!()
            };
            assert!(is_damageable(data));

            let menu = hotbar(&[pickaxe.clone(), ItemStack::new(ItemKind::Dirt, 64)]);
            // a pickaxe is no faster on dirt: the dirt in the next slot is
            // held instead
            assert_eq!(best(BlockKind::Dirt, &menu), 1);
            // and it's taken for what it is faster on
            assert_eq!(best(BlockKind::Stone, &menu), 0);

            // with nothing else in the hotbar, an empty slot
            let menu = hotbar(std::slice::from_ref(&pickaxe));
            assert_eq!(best(BlockKind::Dirt, &menu), 1);
            assert_eq!(best(BlockKind::Stone, &menu), 0);
        }

        // an item without durability, and an unbreakable tool
        let ItemStack::Present(dirt) = ItemStack::new(ItemKind::Dirt, 1) else {
            unreachable!()
        };
        assert!(!is_damageable(&dirt));
        let unbreakable =
            ItemStack::new(ItemKind::DiamondPickaxe, 1).with_component(components::Unbreakable {
                show_in_tooltip: true,
            });
        let ItemStack::Present(data) = &unbreakable else {
            unreachable!()
        };
        assert!(!is_damageable(data));
        assert_eq!(best(BlockKind::Dirt, &hotbar(&[unbreakable])), 0);
    }
}
