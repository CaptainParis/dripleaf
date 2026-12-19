//! Whether a 1.21.4 client swings its arm after a right click.
//!
//! `Minecraft.startUseItem` swings (`ServerboundSwing`) when the click's
//! result on the client is an `InteractionResult.Success` whose swing source
//! is the client. That result comes out of the block's, the item's or the
//! entity's own code, which isn't simulated here, so these functions know the
//! common cases and say "no swing" for the rest:
//!
//! - blocks that take any click (containers, work stations, doors, buttons)
//! - placing a block
//! - entities that take any click (boats, minecarts, traders, item frames)
//!
//! A swing too many looks like a click that did nothing. A missing one is
//! what "no swing" checks look for after a block was placed, which is why
//! placing is predicted even though the rules for it (`BlockPlaceContext`,
//! `BlockItem.place`) are only approximated: the block's own placement rules
//! and entities in the way aren't checked.

use std::str::FromStr;

use azalea_block::{BlockState, properties};
use azalea_core::{game_type::GameMode, hit_result::BlockHitResult};
use azalea_entity::inventory::Inventory;
use azalea_inventory::{ItemStack, components::EquipmentSlot};
use azalea_protocol::packets::game::s_interact::InteractionHand;
use azalea_registry::{
    builtin::{BlockKind, EntityKind},
    tags,
};
use azalea_world::World;

/// The player that clicks, as far as the swing depends on it.
#[derive(Clone, Copy, Debug)]
pub struct Clicker<'a> {
    pub game_mode: GameMode,
    /// `Entity.isSecondaryUseActive`: the player is sneaking.
    pub sneaking: bool,
    pub hand: InteractionHand,
    pub main_hand: &'a ItemStack,
    pub off_hand: &'a ItemStack,
}

impl<'a> Clicker<'a> {
    pub fn new(
        game_mode: GameMode,
        sneaking: bool,
        hand: InteractionHand,
        inventory: &'a Inventory,
    ) -> Self {
        Self {
            game_mode,
            sneaking,
            hand,
            main_hand: inventory.held_item(),
            off_hand: inventory
                .get_equipment(EquipmentSlot::Offhand)
                .unwrap_or(&ItemStack::Empty),
        }
    }

    fn item_in_hand(&self) -> &'a ItemStack {
        match self.hand {
            InteractionHand::MainHand => self.main_hand,
            InteractionHand::OffHand => self.off_hand,
        }
    }
}

/// Whether the client swings after `ServerboundUseItemOn` for this click
/// (1.21.4 `MultiPlayerGameMode.performUseItemOn`).
pub fn use_item_on_swings(world: &World, hit: &BlockHitResult, clicker: &Clicker) -> bool {
    if clicker.game_mode == GameMode::Spectator {
        return false;
    }
    let Some(clicked) = world.get_block_state(hit.block_pos) else {
        return false;
    };

    // sneaking with an item in either hand skips the block's own answer.
    // Without an item of its own to react to, a block answers the main hand
    // only.
    let skips_the_block =
        clicker.sneaking && (clicker.main_hand.is_present() || clicker.off_hand.is_present());
    if !skips_the_block
        && clicker.hand == InteractionHand::MainHand
        && block_takes_the_click(clicked, clicker.game_mode)
    {
        return true;
    }

    places_a_block(world, hit, clicked, clicker)
}

/// Blocks whose `useWithoutItem` is a success on the client whatever the
/// player holds.
fn block_takes_the_click(state: BlockState, game_mode: GameMode) -> bool {
    let kind = BlockKind::from(state);
    match kind {
        BlockKind::Furnace
        | BlockKind::BlastFurnace
        | BlockKind::Smoker
        | BlockKind::Barrel
        | BlockKind::Beacon
        | BlockKind::BrewingStand
        | BlockKind::CartographyTable
        | BlockKind::Chest
        | BlockKind::TrappedChest
        | BlockKind::EnderChest
        | BlockKind::Crafter
        | BlockKind::CraftingTable
        | BlockKind::Dispenser
        | BlockKind::Dropper
        | BlockKind::EnchantingTable
        | BlockKind::Grindstone
        | BlockKind::Hopper
        | BlockKind::Lever
        | BlockKind::Loom
        | BlockKind::NoteBlock
        | BlockKind::SmithingTable
        | BlockKind::Stonecutter => true,
        // `abilities.mayBuild`, which is false in adventure mode
        BlockKind::Repeater | BlockKind::Comparator | BlockKind::DaylightDetector => {
            game_mode != GameMode::Adventure
        }
        // `BlockSetType.canOpenByHand`
        BlockKind::IronDoor | BlockKind::IronTrapdoor => false,
        _ => {
            tags::blocks::ANVIL.contains(&kind)
                || tags::blocks::SHULKER_BOXES.contains(&kind)
                || tags::blocks::DOORS.contains(&kind)
                || tags::blocks::TRAPDOORS.contains(&kind)
                || tags::blocks::FENCE_GATES.contains(&kind)
                // a pressed button consumes the click without a swing
                || (tags::blocks::BUTTONS.contains(&kind)
                    && state.property::<properties::Powered>() == Some(false))
        }
    }
}

/// Whether the item in the hand is a block that has a place to go: the
/// clicked block if it gives way (grass, water), or else the block next to
/// the clicked face (1.21.4 `BlockPlaceContext`).
fn places_a_block(
    world: &World,
    hit: &BlockHitResult,
    clicked: BlockState,
    clicker: &Clicker,
) -> bool {
    // `ItemStack.useOn` passes without `mayBuild`
    if clicker.game_mode == GameMode::Adventure {
        return false;
    }
    let Some(item) = clicker.item_in_hand().as_present() else {
        return false;
    };
    // a block item has its block's name, but for a few (seeds, redstone
    // dust, string), which aren't predicted
    let Ok(placed) = BlockKind::from_str(item.kind.to_str()) else {
        return false;
    };

    // a block doesn't give way to its own item
    let gives_way = |state: BlockState| {
        let kind = BlockKind::from(state);
        kind != placed && tags::blocks::REPLACEABLE.contains(&kind)
    };
    gives_way(clicked)
        || world
            .get_block_state(hit.block_pos.offset_with_direction(hit.direction))
            .is_some_and(gives_way)
}

/// Whether the client swings after `ServerboundInteract` for this entity
/// (1.21.4 `Entity.interact` and `Mob.mobInteract` of the kinds that answer
/// any click with a success on the client).
///
/// `frame_item` is what an item frame shows, if the entity is one.
pub fn entity_interact_swings(
    kind: EntityKind,
    frame_item: Option<&ItemStack>,
    clicker: &Clicker,
) -> bool {
    if clicker.game_mode == GameMode::Spectator {
        return false;
    }
    match kind {
        // a seat, when not sneaking (whether it's taken isn't checked)
        EntityKind::Minecart => !clicker.sneaking,
        _ if tags::entities::BOAT.contains(&kind) => !clicker.sneaking,
        // a seat when not sneaking, and the chest otherwise
        EntityKind::AcaciaChestBoat
        | EntityKind::BambooChestRaft
        | EntityKind::BirchChestBoat
        | EntityKind::CherryChestBoat
        | EntityKind::DarkOakChestBoat
        | EntityKind::JungleChestBoat
        | EntityKind::MangroveChestBoat
        | EntityKind::OakChestBoat
        | EntityKind::PaleOakChestBoat
        | EntityKind::SpruceChestBoat
        | EntityKind::ChestMinecart
        | EntityKind::HopperMinecart => true,
        // trading (a villager that's asleep or busy isn't told apart)
        EntityKind::Villager | EntityKind::WanderingTrader => true,
        // an item to put in, or one in it to turn
        EntityKind::ItemFrame | EntityKind::GlowItemFrame => {
            clicker.item_in_hand().is_present() || frame_item.is_some_and(ItemStack::is_present)
        }
        _ => false,
    }
}
