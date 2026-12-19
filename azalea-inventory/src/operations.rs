use std::ops::RangeInclusive;

use azalea_buf::AzBuf;
use azalea_core::registry_holder::RegistryHolder;
use azalea_registry::builtin::ItemKind;

use crate::{
    AnvilMenuLocation, BeaconMenuLocation, BlastFurnaceMenuLocation, BrewingStandMenuLocation,
    CartographyTableMenuLocation, Crafter3x3MenuLocation, CraftingMenuLocation,
    EnchantmentMenuLocation, FurnaceMenuLocation, Generic3x3MenuLocation, Generic9x1MenuLocation,
    Generic9x2MenuLocation, Generic9x3MenuLocation, Generic9x4MenuLocation, Generic9x5MenuLocation,
    Generic9x6MenuLocation, GrindstoneMenuLocation, HopperMenuLocation, ItemStack, ItemStackData,
    LecternMenuLocation, LoomMenuLocation, Menu, MenuLocation, MerchantMenuLocation, Player,
    PlayerMenuLocation, ShulkerBoxMenuLocation, SmithingMenuLocation, SmokerMenuLocation,
    StonecutterMenuLocation,
    components::{EquipmentSlot, Equippable, MapId},
    item::MaxStackSizeExt,
};

/// A type of click in a Minecraft inventory.
#[derive(Clone, Debug)]
pub enum ClickOperation {
    Pickup(PickupClick),
    QuickMove(QuickMoveClick),
    Swap(SwapClick),
    Clone(CloneClick),
    Throw(ThrowClick),
    QuickCraft(QuickCraftClick),
    PickupAll(PickupAllClick),
}

#[derive(Clone, Debug)]
pub enum PickupClick {
    /// Left mouse click.
    ///
    /// Note that in the protocol, None is represented as -999.
    Left { slot: Option<u16> },
    /// Right mouse click.
    ///
    /// Note that in the protocol, None is represented as -999.
    Right { slot: Option<u16> },
    /// Drop cursor stack.
    LeftOutside,
    /// Drop cursor single item.
    RightOutside,
}
impl From<PickupClick> for ClickOperation {
    fn from(click: PickupClick) -> Self {
        ClickOperation::Pickup(click)
    }
}

/// Shift click
#[derive(Clone, Debug)]
pub enum QuickMoveClick {
    /// Shift + left mouse click
    Left { slot: u16 },
    /// Shift + right mouse click (identical behavior)
    Right { slot: u16 },
}
impl From<QuickMoveClick> for ClickOperation {
    fn from(click: QuickMoveClick) -> Self {
        ClickOperation::QuickMove(click)
    }
}

/// Used when you press number keys or F in an inventory.
#[derive(Clone, Debug)]
pub struct SwapClick {
    pub source_slot: u16,
    /// 0-8 for hotbar slots, 40 for offhand, everything else is treated as a
    /// slot index.
    pub target_slot: u8,
}

impl From<SwapClick> for ClickOperation {
    fn from(click: SwapClick) -> Self {
        ClickOperation::Swap(click)
    }
}
/// Middle click, only defined for creative players in non-player
/// inventories.
#[derive(Clone, Debug)]
pub struct CloneClick {
    pub slot: u16,
}
impl From<CloneClick> for ClickOperation {
    fn from(click: CloneClick) -> Self {
        ClickOperation::Clone(click)
    }
}
#[derive(Clone, Debug)]
pub enum ThrowClick {
    /// Drop key (Q)
    Single { slot: u16 },
    /// Ctrl + drop key (Q)
    All { slot: u16 },
}
impl From<ThrowClick> for ClickOperation {
    fn from(click: ThrowClick) -> Self {
        ClickOperation::Throw(click)
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuickCraftClick {
    pub kind: QuickCraftKind,
    pub status: QuickCraftStatus,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QuickCraftKind {
    Left,
    Right,
    Middle,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QuickCraftStatusKind {
    /// Starting drag
    Start,
    /// Add slot
    Add,
    /// Ending drag
    End,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QuickCraftStatus {
    /// Starting drag
    Start,
    /// Add a slot.
    Add { slot: u16 },
    /// Ending drag
    End,
}
impl From<QuickCraftStatus> for QuickCraftStatusKind {
    fn from(status: QuickCraftStatus) -> Self {
        match status {
            QuickCraftStatus::Start => QuickCraftStatusKind::Start,
            QuickCraftStatus::Add { .. } => QuickCraftStatusKind::Add,
            QuickCraftStatus::End => QuickCraftStatusKind::End,
        }
    }
}

/// Double click.
#[derive(Clone, Debug)]
pub struct PickupAllClick {
    /// The slot that we're double clicking on.
    ///
    /// It should be empty or at least not pickup-able (since the carried item
    /// is used as the filter).
    pub slot: u16,
    /// Impossible in vanilla clients.
    pub reversed: bool,
}
impl From<PickupAllClick> for ClickOperation {
    fn from(click: PickupAllClick) -> Self {
        ClickOperation::PickupAll(click)
    }
}

impl ClickOperation {
    /// Return the slot number that this operation is acting on, if any.
    ///
    /// Note that in the protocol, "None" is represented as -999.
    pub fn slot_num(&self) -> Option<u16> {
        match self {
            ClickOperation::Pickup(pickup) => match pickup {
                PickupClick::Left { slot } => *slot,
                PickupClick::Right { slot } => *slot,
                PickupClick::LeftOutside => None,
                PickupClick::RightOutside => None,
            },
            ClickOperation::QuickMove(quick_move) => match quick_move {
                QuickMoveClick::Left { slot } => Some(*slot),
                QuickMoveClick::Right { slot } => Some(*slot),
            },
            ClickOperation::Swap(swap) => Some(swap.source_slot),
            ClickOperation::Clone(clone) => Some(clone.slot),
            ClickOperation::Throw(throw) => match throw {
                ThrowClick::Single { slot } => Some(*slot),
                ThrowClick::All { slot } => Some(*slot),
            },
            ClickOperation::QuickCraft(quick_craft) => match quick_craft.status {
                QuickCraftStatus::Start => None,
                QuickCraftStatus::Add { slot } => Some(slot),
                QuickCraftStatus::End => None,
            },
            ClickOperation::PickupAll(pickup_all) => Some(pickup_all.slot),
        }
    }

    pub fn button_num(&self) -> u8 {
        match self {
            ClickOperation::Pickup(pickup) => match pickup {
                PickupClick::Left { .. } => 0,
                PickupClick::Right { .. } => 1,
                PickupClick::LeftOutside => 0,
                PickupClick::RightOutside => 1,
            },
            ClickOperation::QuickMove(quick_move) => match quick_move {
                QuickMoveClick::Left { .. } => 0,
                QuickMoveClick::Right { .. } => 1,
            },
            ClickOperation::Swap(swap) => swap.target_slot,
            ClickOperation::Clone(_) => 2,
            ClickOperation::Throw(throw) => match throw {
                ThrowClick::Single { .. } => 0,
                ThrowClick::All { .. } => 1,
            },
            ClickOperation::QuickCraft(quick_craft) => match quick_craft {
                QuickCraftClick {
                    kind: QuickCraftKind::Left,
                    status: QuickCraftStatus::Start,
                } => 0,
                QuickCraftClick {
                    kind: QuickCraftKind::Right,
                    status: QuickCraftStatus::Start,
                } => 4,
                QuickCraftClick {
                    kind: QuickCraftKind::Middle,
                    status: QuickCraftStatus::Start,
                } => 8,
                QuickCraftClick {
                    kind: QuickCraftKind::Left,
                    status: QuickCraftStatus::Add { .. },
                } => 1,
                QuickCraftClick {
                    kind: QuickCraftKind::Right,
                    status: QuickCraftStatus::Add { .. },
                } => 5,
                QuickCraftClick {
                    kind: QuickCraftKind::Middle,
                    status: QuickCraftStatus::Add { .. },
                } => 9,
                QuickCraftClick {
                    kind: QuickCraftKind::Left,
                    status: QuickCraftStatus::End,
                } => 2,
                QuickCraftClick {
                    kind: QuickCraftKind::Right,
                    status: QuickCraftStatus::End,
                } => 6,
                QuickCraftClick {
                    kind: QuickCraftKind::Middle,
                    status: QuickCraftStatus::End,
                } => 10,
            },
            ClickOperation::PickupAll(_) => 0,
        }
    }

    pub fn click_type(&self) -> ClickType {
        match self {
            ClickOperation::Pickup(_) => ClickType::Pickup,
            ClickOperation::QuickMove(_) => ClickType::QuickMove,
            ClickOperation::Swap(_) => ClickType::Swap,
            ClickOperation::Clone(_) => ClickType::Clone,
            ClickOperation::Throw(_) => ClickType::Throw,
            ClickOperation::QuickCraft(_) => ClickType::QuickCraft,
            ClickOperation::PickupAll(_) => ClickType::PickupAll,
        }
    }
}

#[derive(AzBuf, Clone, Copy, Debug, PartialEq)]
pub enum ClickType {
    Pickup = 0,
    QuickMove = 1,
    Swap = 2,
    Clone = 3,
    Throw = 4,
    QuickCraft = 5,
    PickupAll = 6,
}

/// What a click needs to know about the player that's clicking: the `Player`
/// that vanilla passes to `AbstractContainerMenu.clicked` and
/// `Slot.mayPickup`.
///
/// The default is a survival player on a server whose registries aren't
/// known.
#[derive(Clone, Copy, Debug, Default)]
pub struct ClickingPlayer<'a> {
    /// Whether the player's game mode is creative (1.21.4 `Player.isCreative`).
    /// A creative player can take off armor that has Curse of Binding.
    pub creative: bool,
    /// Whether the player has the `instabuild` ability
    /// (`Player.hasInfiniteMaterials`), which allows middle clicks to clone
    /// stacks.
    pub has_infinite_materials: bool,
    /// The registries that the server sent, which is where the effects of an
    /// enchantment are. Without them, no item is known to have Curse of
    /// Binding, and worn armor can always be picked up.
    pub registries: Option<&'a RegistryHolder>,
}

/// The inventory menu's armor slots and what goes in them (1.21.4
/// `InventoryMenu`: slot `8 - EquipmentSlot.getIndex()`).
const PLAYER_ARMOR_SLOTS: [(usize, EquipmentSlot); 4] = [
    (5, EquipmentSlot::Head),
    (6, EquipmentSlot::Chest),
    (7, EquipmentSlot::Legs),
    (8, EquipmentSlot::Feet),
];

/// 1.21.4 `LivingEntity.getEquipmentSlotForItem` for a player: the slot of the
/// item's `equippable` component, or the main hand without one. Players
/// can't use the body slot (`Player.canUseSlot`).
fn player_equipment_slot_for(item: &ItemStackData) -> EquipmentSlot {
    item.get_component::<Equippable>()
        .map(|equippable| equippable.slot)
        .filter(|&slot| slot != EquipmentSlot::Body)
        .unwrap_or(EquipmentSlot::Mainhand)
}

/// 1.21.4 `Item.canFitInsideContainerItems`: false for shulker boxes, which
/// can't go in shulker boxes or bundles.
pub(crate) fn can_fit_inside_container_items(kind: ItemKind) -> bool {
    !azalea_registry::tags::items::SHULKER_BOXES.contains(&kind)
}

/// Whether an item goes in the ingredient slot of a brewing stand: the
/// ingredients of 1.21.4 `PotionBrewing.addVanillaMixes` (the container
/// recipes and the potion mixes).
fn is_brewing_ingredient(kind: ItemKind) -> bool {
    matches!(
        kind,
        ItemKind::Gunpowder
            | ItemKind::DragonBreath
            | ItemKind::GlowstoneDust
            | ItemKind::Redstone
            | ItemKind::NetherWart
            | ItemKind::BreezeRod
            | ItemKind::SlimeBlock
            | ItemKind::Stone
            | ItemKind::Cobweb
            | ItemKind::GoldenCarrot
            | ItemKind::FermentedSpiderEye
            | ItemKind::MagmaCream
            | ItemKind::RabbitFoot
            | ItemKind::TurtleHelmet
            | ItemKind::Sugar
            | ItemKind::Pufferfish
            | ItemKind::GlisteringMelonSlice
            | ItemKind::SpiderEye
            | ItemKind::GhastTear
            | ItemKind::BlazePowder
            | ItemKind::PhantomMembrane
    )
}

impl Menu {
    /// Shift-click a slot in this menu, like `quickMoveStack` of the menu's
    /// class in 1.21.4.
    ///
    /// Keep in mind that this doesn't send any packets to the server, it just
    /// mutates this specific `Menu`.
    ///
    /// Returns the stack that was in the slot if vanilla would try the same
    /// click again (some of it moved), and [`ItemStack::Empty`] if nothing
    /// moved. Vanilla repeats the click while it gets the item that's still in
    /// the slot back.
    ///
    /// This doesn't check [`Self::may_pickup`], which vanilla does before it
    /// gets here.
    pub fn quick_move_stack(&mut self, slot_index: usize) -> ItemStack {
        // `slot.hasItem()`
        let Some(ItemStack::Present(item)) = self.slot(slot_index) else {
            return ItemStack::Empty;
        };
        if item.is_empty() {
            return ItemStack::Empty;
        }
        let item = item.clone();
        let Some(slot_location) = self.location_for_slot(slot_index) else {
            return ItemStack::Empty;
        };

        let player = self.player_slots_range();
        // Each arm is whether anything moved. The slots of a menu that aren't
        // the player's go into the player's inventory; `true` is for the ones
        // that vanilla fills from the end of the hotbar (results, and the
        // contents of chest-like menus).
        let moved = match slot_location {
            MenuLocation::Player(l) => match l {
                PlayerMenuLocation::CraftResult => {
                    self.move_item_stack_to(slot_index, Player::INVENTORY_SLOTS, true)
                }
                PlayerMenuLocation::Craft | PlayerMenuLocation::Armor => {
                    self.move_item_stack_to(slot_index, Player::INVENTORY_SLOTS, false)
                }
                PlayerMenuLocation::Inventory | PlayerMenuLocation::Offhand => {
                    let equipment_slot = player_equipment_slot_for(&item);
                    let armor_slot = PLAYER_ARMOR_SLOTS
                        .iter()
                        .find(|(_, slot)| *slot == equipment_slot)
                        .map(|(i, _)| *i);
                    if let Some(armor_slot) = armor_slot
                        && self.is_slot_empty(armor_slot)
                    {
                        // armor goes on if nothing is worn there
                        self.move_item_stack_to(slot_index, armor_slot..=armor_slot, false)
                    } else if equipment_slot == EquipmentSlot::Offhand
                        && self.is_slot_empty(Player::OFFHAND_SLOT)
                    {
                        // and a shield goes into an empty offhand
                        self.move_item_stack_to(
                            slot_index,
                            Player::OFFHAND_SLOT..=Player::OFFHAND_SLOT,
                            false,
                        )
                    } else if l == PlayerMenuLocation::Inventory {
                        self.toggle_hotbar(slot_index)
                    } else {
                        self.move_item_stack_to(slot_index, Player::INVENTORY_SLOTS, false)
                    }
                }
            },
            // Chest-like menus (ChestMenu, DispenserMenu, HopperMenu,
            // ShulkerBoxMenu, CrafterMenu) move the player inventory into the
            // contents without a hotbar fallback.
            MenuLocation::Generic9x1(l) => match l {
                Generic9x1MenuLocation::Contents => {
                    self.move_item_stack_to(slot_index, player, true)
                }
                Generic9x1MenuLocation::Player => {
                    self.move_item_stack_to(slot_index, Menu::GENERIC9X1_CONTENTS_SLOTS, false)
                }
            },
            MenuLocation::Generic9x2(l) => match l {
                Generic9x2MenuLocation::Contents => {
                    self.move_item_stack_to(slot_index, player, true)
                }
                Generic9x2MenuLocation::Player => {
                    self.move_item_stack_to(slot_index, Menu::GENERIC9X2_CONTENTS_SLOTS, false)
                }
            },
            MenuLocation::Generic9x3(l) => match l {
                Generic9x3MenuLocation::Contents => {
                    self.move_item_stack_to(slot_index, player, true)
                }
                Generic9x3MenuLocation::Player => {
                    self.move_item_stack_to(slot_index, Menu::GENERIC9X3_CONTENTS_SLOTS, false)
                }
            },
            MenuLocation::Generic9x4(l) => match l {
                Generic9x4MenuLocation::Contents => {
                    self.move_item_stack_to(slot_index, player, true)
                }
                Generic9x4MenuLocation::Player => {
                    self.move_item_stack_to(slot_index, Menu::GENERIC9X4_CONTENTS_SLOTS, false)
                }
            },
            MenuLocation::Generic9x5(l) => match l {
                Generic9x5MenuLocation::Contents => {
                    self.move_item_stack_to(slot_index, player, true)
                }
                Generic9x5MenuLocation::Player => {
                    self.move_item_stack_to(slot_index, Menu::GENERIC9X5_CONTENTS_SLOTS, false)
                }
            },
            MenuLocation::Generic9x6(l) => match l {
                Generic9x6MenuLocation::Contents => {
                    self.move_item_stack_to(slot_index, player, true)
                }
                Generic9x6MenuLocation::Player => {
                    self.move_item_stack_to(slot_index, Menu::GENERIC9X6_CONTENTS_SLOTS, false)
                }
            },
            MenuLocation::Generic3x3(l) => match l {
                Generic3x3MenuLocation::Contents => {
                    self.move_item_stack_to(slot_index, player, true)
                }
                Generic3x3MenuLocation::Player => {
                    self.move_item_stack_to(slot_index, Menu::GENERIC3X3_CONTENTS_SLOTS, false)
                }
            },
            MenuLocation::Crafter3x3(l) => match l {
                Crafter3x3MenuLocation::Contents => {
                    self.move_item_stack_to(slot_index, player, true)
                }
                Crafter3x3MenuLocation::Player => {
                    self.move_item_stack_to(slot_index, Menu::CRAFTER3X3_CONTENTS_SLOTS, false)
                }
                // the preview of the result can't be picked up
                Crafter3x3MenuLocation::Result => false,
            },
            // ItemCombinerMenu
            MenuLocation::Anvil(l) => match l {
                AnvilMenuLocation::Result => self.move_item_stack_to(slot_index, player, true),
                AnvilMenuLocation::First | AnvilMenuLocation::Second => {
                    self.move_item_stack_to(slot_index, player, false)
                }
                AnvilMenuLocation::Player => self.move_item_stack_to(
                    slot_index,
                    Menu::ANVIL_FIRST_SLOT..=Menu::ANVIL_SECOND_SLOT,
                    false,
                ),
            },
            MenuLocation::Beacon(l) => match l {
                BeaconMenuLocation::Payment => self.move_item_stack_to(slot_index, player, true),
                BeaconMenuLocation::Player => {
                    if self.is_slot_empty(Menu::BEACON_PAYMENT_SLOT)
                        && self.may_place(Menu::BEACON_PAYMENT_SLOT, &item)
                        && item.count == 1
                    {
                        self.move_item_stack_to(
                            slot_index,
                            Menu::BEACON_PAYMENT_SLOT..=Menu::BEACON_PAYMENT_SLOT,
                            false,
                        )
                    } else {
                        self.toggle_hotbar(slot_index)
                    }
                }
            },
            // AbstractFurnaceMenu: vanilla picks the ingredient or the fuel
            // slot by the recipes and the fuel values, which we don't have, so
            // the player's items try both
            MenuLocation::BlastFurnace(l) => match l {
                BlastFurnaceMenuLocation::Result => {
                    self.move_item_stack_to(slot_index, player, true)
                }
                BlastFurnaceMenuLocation::Ingredient | BlastFurnaceMenuLocation::Fuel => {
                    self.move_item_stack_to(slot_index, player, false)
                }
                BlastFurnaceMenuLocation::Player => self.move_item_stack_to(
                    slot_index,
                    Menu::BLAST_FURNACE_INGREDIENT_SLOT..=Menu::BLAST_FURNACE_FUEL_SLOT,
                    false,
                ),
            },
            MenuLocation::BrewingStand(l) => match l {
                BrewingStandMenuLocation::Player => {
                    let ingredient = Menu::BREWING_STAND_INGREDIENT_SLOT;
                    let fuel = Menu::BREWING_STAND_FUEL_SLOT;
                    if self.may_place(fuel, &item) {
                        // blaze powder fuels the stand before it's an
                        // ingredient. vanilla doesn't repeat the click after
                        // it moved into the fuel slot.
                        !self.move_item_stack_to(slot_index, fuel..=fuel, false)
                            && self.may_place(ingredient, &item)
                            && self.move_item_stack_to(slot_index, ingredient..=ingredient, false)
                    } else if self.may_place(ingredient, &item) {
                        self.move_item_stack_to(slot_index, ingredient..=ingredient, false)
                    } else if self.may_place(*Menu::BREWING_STAND_BOTTLES_SLOTS.start(), &item) {
                        self.move_item_stack_to(
                            slot_index,
                            Menu::BREWING_STAND_BOTTLES_SLOTS,
                            false,
                        )
                    } else {
                        self.toggle_hotbar(slot_index)
                    }
                }
                _ => self.move_item_stack_to(slot_index, player, true),
            },
            MenuLocation::Crafting(l) => match l {
                CraftingMenuLocation::Result => self.move_item_stack_to(slot_index, player, true),
                CraftingMenuLocation::Grid => self.move_item_stack_to(slot_index, player, false),
                // into the grid, and between the inventory and the hotbar
                // only when nothing fits in the grid
                CraftingMenuLocation::Player => {
                    self.move_item_stack_to(slot_index, Menu::CRAFTING_GRID_SLOTS, false)
                        || self.toggle_hotbar(slot_index)
                }
            },
            MenuLocation::Enchantment(l) => match l {
                EnchantmentMenuLocation::Item | EnchantmentMenuLocation::Lapis => {
                    self.move_item_stack_to(slot_index, player, true)
                }
                EnchantmentMenuLocation::Player => {
                    let lapis = Menu::ENCHANTMENT_LAPIS_SLOT;
                    if self.may_place(lapis, &item) {
                        self.move_item_stack_to(slot_index, lapis..=lapis, true)
                    } else {
                        // one item goes into the empty item slot
                        self.is_slot_empty(Menu::ENCHANTMENT_ITEM_SLOT)
                            && self.may_place(Menu::ENCHANTMENT_ITEM_SLOT, &item)
                            && self.move_one_item(slot_index, Menu::ENCHANTMENT_ITEM_SLOT)
                    }
                }
            },
            MenuLocation::Furnace(l) => match l {
                FurnaceMenuLocation::Result => self.move_item_stack_to(slot_index, player, true),
                FurnaceMenuLocation::Ingredient | FurnaceMenuLocation::Fuel => {
                    self.move_item_stack_to(slot_index, player, false)
                }
                FurnaceMenuLocation::Player => self.move_item_stack_to(
                    slot_index,
                    Menu::FURNACE_INGREDIENT_SLOT..=Menu::FURNACE_FUEL_SLOT,
                    false,
                ),
            },
            MenuLocation::Grindstone(l) => match l {
                GrindstoneMenuLocation::Result => self.move_item_stack_to(slot_index, player, true),
                GrindstoneMenuLocation::Input | GrindstoneMenuLocation::Additional => {
                    self.move_item_stack_to(slot_index, player, false)
                }
                GrindstoneMenuLocation::Player => {
                    if self.is_slot_empty(Menu::GRINDSTONE_INPUT_SLOT)
                        || self.is_slot_empty(Menu::GRINDSTONE_ADDITIONAL_SLOT)
                    {
                        self.move_item_stack_to(
                            slot_index,
                            Menu::GRINDSTONE_INPUT_SLOT..=Menu::GRINDSTONE_ADDITIONAL_SLOT,
                            false,
                        )
                    } else {
                        self.toggle_hotbar(slot_index)
                    }
                }
            },
            MenuLocation::Hopper(l) => match l {
                HopperMenuLocation::Contents => self.move_item_stack_to(slot_index, player, true),
                HopperMenuLocation::Player => {
                    self.move_item_stack_to(slot_index, Menu::HOPPER_CONTENTS_SLOTS, false)
                }
            },
            // LecternMenu.quickMoveStack does nothing
            MenuLocation::Lectern(LecternMenuLocation::Book) => false,
            // vanilla picks the banner, dye or pattern slot by the item's
            // class, which we don't have, so the player's items try them in
            // order
            MenuLocation::Loom(l) => match l {
                LoomMenuLocation::Result => self.move_item_stack_to(slot_index, player, true),
                LoomMenuLocation::Player => {
                    self.move_item_stack_to(
                        slot_index,
                        Menu::LOOM_BANNER_SLOT..=Menu::LOOM_PATTERN_SLOT,
                        false,
                    ) || self.toggle_hotbar(slot_index)
                }
                _ => self.move_item_stack_to(slot_index, player, false),
            },
            MenuLocation::Merchant(l) => match l {
                MerchantMenuLocation::Result => self.move_item_stack_to(slot_index, player, true),
                MerchantMenuLocation::Payments => {
                    self.move_item_stack_to(slot_index, player, false)
                }
                // never into the payment slots
                MerchantMenuLocation::Player => self.toggle_hotbar(slot_index),
            },
            MenuLocation::ShulkerBox(l) => match l {
                ShulkerBoxMenuLocation::Contents => {
                    self.move_item_stack_to(slot_index, player, true)
                }
                ShulkerBoxMenuLocation::Player => {
                    self.move_item_stack_to(slot_index, Menu::SHULKER_BOX_CONTENTS_SLOTS, false)
                }
            },
            // ItemCombinerMenu. vanilla only moves an item into the inputs if
            // a smithing recipe takes it (SmithingMenu.canMoveIntoInputSlots);
            // we don't have the recipes, so the player's items try them in
            // order
            MenuLocation::Smithing(l) => match l {
                SmithingMenuLocation::Result => self.move_item_stack_to(slot_index, player, true),
                SmithingMenuLocation::Player => {
                    self.move_item_stack_to(
                        slot_index,
                        Menu::SMITHING_TEMPLATE_SLOT..=Menu::SMITHING_ADDITIONAL_SLOT,
                        false,
                    ) || self.toggle_hotbar(slot_index)
                }
                _ => self.move_item_stack_to(slot_index, player, false),
            },
            MenuLocation::Smoker(l) => match l {
                SmokerMenuLocation::Result => self.move_item_stack_to(slot_index, player, true),
                SmokerMenuLocation::Ingredient | SmokerMenuLocation::Fuel => {
                    self.move_item_stack_to(slot_index, player, false)
                }
                SmokerMenuLocation::Player => self.move_item_stack_to(
                    slot_index,
                    Menu::SMOKER_INGREDIENT_SLOT..=Menu::SMOKER_FUEL_SLOT,
                    false,
                ),
            },
            MenuLocation::CartographyTable(l) => match l {
                CartographyTableMenuLocation::Result => {
                    self.move_item_stack_to(slot_index, player, true)
                }
                CartographyTableMenuLocation::Map | CartographyTableMenuLocation::Additional => {
                    self.move_item_stack_to(slot_index, player, false)
                }
                CartographyTableMenuLocation::Player => {
                    let map = Menu::CARTOGRAPHY_TABLE_MAP_SLOT;
                    let additional = Menu::CARTOGRAPHY_TABLE_ADDITIONAL_SLOT;
                    if self.may_place(map, &item) {
                        self.move_item_stack_to(slot_index, map..=map, false)
                    } else if self.may_place(additional, &item) {
                        self.move_item_stack_to(slot_index, additional..=additional, false)
                    } else {
                        self.toggle_hotbar(slot_index)
                    }
                }
            },
            // vanilla only moves an item into the input if a stonecutter
            // recipe takes it; we don't have the recipes
            MenuLocation::Stonecutter(l) => match l {
                StonecutterMenuLocation::Result => {
                    self.move_item_stack_to(slot_index, player, true)
                }
                StonecutterMenuLocation::Input => {
                    self.move_item_stack_to(slot_index, player, false)
                }
                StonecutterMenuLocation::Player => {
                    self.move_item_stack_to(
                        slot_index,
                        Menu::STONECUTTER_INPUT_SLOT..=Menu::STONECUTTER_INPUT_SLOT,
                        false,
                    ) || self.toggle_hotbar(slot_index)
                }
            },
        };

        if moved {
            ItemStack::Present(item)
        } else {
            ItemStack::Empty
        }
    }

    /// Whether the slot exists and has nothing in it.
    fn is_slot_empty(&self, slot_index: usize) -> bool {
        self.slot(slot_index).is_some_and(ItemStack::is_empty)
    }

    /// Move the item in a slot of the player's inventory to the hotbar, or the
    /// item in a hotbar slot to the rest of the inventory. Returns whether
    /// anything moved.
    fn toggle_hotbar(&mut self, slot_index: usize) -> bool {
        let target = if self.is_hotbar_slot(slot_index) {
            self.player_slots_without_hotbar_range()
        } else if self.player_slots_range().contains(&slot_index) {
            self.hotbar_slots_range()
        } else {
            return false;
        };
        self.move_item_stack_to(slot_index, target, false)
    }

    /// Move one item of a stack into an empty slot. Returns whether it moved.
    fn move_one_item(&mut self, item_slot_index: usize, target_slot_index: usize) -> bool {
        if !self.is_slot_empty(target_slot_index) {
            return false;
        }
        let Some(source) = self.slot_mut(item_slot_index) else {
            return false;
        };
        let one = source.split(1);
        if one.is_empty() {
            return false;
        }
        if let Some(target) = self.slot_mut(target_slot_index) {
            *target = one;
        }
        true
    }

    /// Whether the item can be put in the slot (1.21.4 `Slot.mayPlace`).
    ///
    /// The slots that vanilla checks against the recipes (furnace fuel, the
    /// smithing table, the stonecutter) accept every item here.
    pub fn may_place(&self, target_slot_index: usize, item: &ItemStackData) -> bool {
        match self.location_for_slot(target_slot_index) {
            Some(MenuLocation::Player(PlayerMenuLocation::Armor)) => {
                PLAYER_ARMOR_SLOTS.iter().any(|&(i, slot)| {
                    i == target_slot_index && slot == player_equipment_slot_for(item)
                })
            }
            Some(
                MenuLocation::Player(PlayerMenuLocation::CraftResult)
                | MenuLocation::Crafting(CraftingMenuLocation::Result)
                | MenuLocation::Crafter3x3(Crafter3x3MenuLocation::Result)
                | MenuLocation::Anvil(AnvilMenuLocation::Result)
                | MenuLocation::BlastFurnace(BlastFurnaceMenuLocation::Result)
                | MenuLocation::Furnace(FurnaceMenuLocation::Result)
                | MenuLocation::Smoker(SmokerMenuLocation::Result)
                | MenuLocation::Grindstone(GrindstoneMenuLocation::Result)
                | MenuLocation::Loom(LoomMenuLocation::Result)
                | MenuLocation::Merchant(MerchantMenuLocation::Result)
                | MenuLocation::Smithing(SmithingMenuLocation::Result)
                | MenuLocation::CartographyTable(CartographyTableMenuLocation::Result)
                | MenuLocation::Stonecutter(StonecutterMenuLocation::Result),
            ) => false,
            // CrafterSlot.mayPlace
            Some(MenuLocation::Crafter3x3(Crafter3x3MenuLocation::Contents)) => {
                !self.is_crafter_slot_disabled(target_slot_index)
            }
            // ShulkerBoxSlot.mayPlace
            Some(MenuLocation::ShulkerBox(ShulkerBoxMenuLocation::Contents)) => {
                can_fit_inside_container_items(item.kind)
            }
            Some(MenuLocation::Beacon(BeaconMenuLocation::Payment)) => {
                azalea_registry::tags::items::BEACON_PAYMENT_ITEMS.contains(&item.kind)
            }
            Some(MenuLocation::Enchantment(EnchantmentMenuLocation::Lapis)) => {
                item.kind == ItemKind::LapisLazuli
            }
            Some(MenuLocation::BrewingStand(BrewingStandMenuLocation::Bottles)) => matches!(
                item.kind,
                ItemKind::Potion
                    | ItemKind::SplashPotion
                    | ItemKind::LingeringPotion
                    | ItemKind::GlassBottle
            ),
            Some(MenuLocation::BrewingStand(BrewingStandMenuLocation::Ingredient)) => {
                is_brewing_ingredient(item.kind)
            }
            Some(MenuLocation::BrewingStand(BrewingStandMenuLocation::Fuel)) => {
                azalea_registry::tags::items::BREWING_FUEL.contains(&item.kind)
            }
            Some(MenuLocation::CartographyTable(CartographyTableMenuLocation::Map)) => {
                item.get_component::<MapId>().is_some()
            }
            Some(MenuLocation::CartographyTable(CartographyTableMenuLocation::Additional)) => {
                matches!(
                    item.kind,
                    ItemKind::Paper | ItemKind::Map | ItemKind::GlassPane
                )
            }
            Some(_) => true,
            None => false,
        }
    }

    /// Whether a drag (a [`QuickCraftClick`]) can put items in the slot.
    ///
    /// 1.21.4 `AbstractContainerMenu.canDragTo` is true for every slot of
    /// every menu that a server can open (only the creative mode item picker
    /// overrides it, and that's a client-side screen). What a drag can't reach
    /// is decided by [`Self::may_place`] (result slots, a disabled crafter
    /// slot, a beacon's payment) and [`Self::max_stack_size`] instead.
    pub fn can_drag_to(&self, _target_slot_index: usize) -> bool {
        true
    }

    /// Whether the item in the given slot could be clicked and picked up by
    /// the player (1.21.4 `Slot.mayPickup`).
    ///
    /// It's false for the result preview of a crafter, and for worn armor
    /// with Curse of Binding (any enchantment with the `prevent_armor_change`
    /// effect) unless the player is in creative mode.
    pub fn may_pickup(&self, source_slot_index: usize, player: &ClickingPlayer) -> bool {
        match self.location_for_slot(source_slot_index) {
            // NonInteractiveResultSlot
            Some(MenuLocation::Crafter3x3(Crafter3x3MenuLocation::Result)) => false,
            // ArmorSlot
            Some(MenuLocation::Player(PlayerMenuLocation::Armor)) => {
                player.creative
                    || !player.registries.is_some_and(|registries| {
                        self.slot(source_slot_index)
                            .and_then(ItemStack::as_present)
                            .is_some_and(|item| item.prevents_armor_change(registries))
                    })
            }
            Some(_) => true,
            None => false,
        }
    }

    /// Whether the slot of a crafter's grid is disabled, so that nothing can
    /// be put in it (1.21.4 `CrafterMenu.isSlotDisabled`). False for every
    /// other slot.
    pub fn is_crafter_slot_disabled(&self, slot_index: usize) -> bool {
        match self {
            Menu::Crafter3x3 { disabled_slots, .. } => {
                disabled_slots.get(slot_index).copied().unwrap_or(false)
            }
            _ => false,
        }
    }

    /// Set a value that the server keeps next to the slots of this menu, from
    /// a `ClientboundContainerSetData` packet (1.21.4
    /// `AbstractContainerMenu.setData`).
    ///
    /// The only values that change what a click does are a crafter's
    /// (`id` 0 to 8, where a `value` of 1 disables that slot of the grid);
    /// the others, like a furnace's progress, aren't kept.
    pub fn set_data(&mut self, id: u16, value: u16) {
        if let Menu::Crafter3x3 { disabled_slots, .. } = self
            && let Some(disabled) = disabled_slots.get_mut(id as usize)
        {
            *disabled = value == 1;
        }
    }

    /// Whether a double click ([`PickupAllClick`]) may collect items from the
    /// given slot.
    ///
    /// 1.21.4 `AbstractContainerMenu.canTakeItemForPickAll`: true by default,
    /// false for the result slot of the menus that override it
    /// (`InventoryMenu`, `CraftingMenu`, `SmithingMenu`,
    /// `CartographyTableMenu`, `StonecutterMenu`) and for every slot of
    /// `MerchantMenu`.
    pub fn can_take_item_for_pick_all(&self, source_slot_index: usize) -> bool {
        match self.location_for_slot(source_slot_index) {
            Some(
                MenuLocation::Player(PlayerMenuLocation::CraftResult)
                | MenuLocation::Crafting(CraftingMenuLocation::Result)
                | MenuLocation::Smithing(SmithingMenuLocation::Result)
                | MenuLocation::CartographyTable(CartographyTableMenuLocation::Result)
                | MenuLocation::Stonecutter(StonecutterMenuLocation::Result)
                | MenuLocation::Merchant(_),
            ) => false,
            Some(_) => true,
            None => false,
        }
    }

    /// Whether the item in the slot can be picked up and placed (1.21.4
    /// `Slot.allowModification`).
    pub fn allow_modification(&self, target_slot_index: usize, player: &ClickingPlayer) -> bool {
        self.may_pickup(target_slot_index, player)
            && self
                .slot(target_slot_index)
                .and_then(ItemStack::as_present)
                .is_some_and(|item| self.may_place(target_slot_index, item))
    }

    /// Get the maximum number of items that can be placed in this slot.
    pub fn max_stack_size(&self, target_slot_index: usize) -> i32 {
        match self.location_for_slot(target_slot_index) {
            Some(
                MenuLocation::Player(PlayerMenuLocation::Armor)
                | MenuLocation::Beacon(BeaconMenuLocation::Payment)
                | MenuLocation::Enchantment(EnchantmentMenuLocation::Item)
                | MenuLocation::BrewingStand(BrewingStandMenuLocation::Bottles),
            ) => 1,
            _ => 99,
        }
    }

    /// 1.21.4 `AbstractContainerMenu.moveItemStackTo`: first merge into stacks
    /// of the same item (up to the stack limit), then put the rest into the
    /// first empty slot. With `reverse`, slots are tried last to first (chests
    /// and similar menus move into the player inventory that way, so a shift
    /// click fills the hotbar from its end first).
    ///
    /// Returns whether anything moved.
    fn move_item_stack_to(
        &mut self,
        item_slot_index: usize,
        target_slot_indexes: RangeInclusive<usize>,
        reverse: bool,
    ) -> bool {
        // network-safe: callers (quick_move_stack) checked the slot exists
        let mut item = self.slot(item_slot_index).unwrap().clone();
        let start = *target_slot_indexes.start();
        let end = *target_slot_indexes.end();
        let len = end.saturating_add(1).saturating_sub(start);
        let at = |i: usize| if reverse { end - i } else { start + i };
        let mut moved = false;

        if item.stackable() {
            for idx in 0..len {
                let target = at(idx);
                let ItemStack::Present(src) = &mut item else {
                    break;
                };
                let Some(ItemStack::Present(dst)) = self.slot(target) else {
                    continue;
                };
                if !dst.is_same_item_and_components(src) {
                    continue;
                }
                // Slot.getMaxStackSize(stack)
                let limit = self.max_stack_size(target).min(dst.max_stack_size());
                // counts come from the server (any positive i32)
                let total = dst.count.saturating_add(src.count);
                let new_count = if total <= limit {
                    src.count = 0;
                    total
                } else if dst.count < limit {
                    src.count = src.count.saturating_sub(limit - dst.count);
                    limit
                } else {
                    continue;
                };
                if let Some(ItemStack::Present(dst)) = self.slot_mut(target) {
                    dst.count = new_count;
                }
                moved = true;
                item.update_empty();
            }
        }

        if let ItemStack::Present(src) = &mut item {
            for idx in 0..len {
                let target = at(idx);
                if self.slot(target).is_some_and(|s| s.is_empty()) && self.may_place(target, src) {
                    let limit = self.max_stack_size(target).min(src.max_stack_size());
                    let placed = src.split(i32::min(src.count, limit) as u32);
                    // network-safe: target was checked to exist in the if
                    *self.slot_mut(target).unwrap() = placed.into();
                    moved = true;
                    break;
                }
            }
            item.update_empty();
        }

        // network-safe: read from this index at the top
        *self.slot_mut(item_slot_index).unwrap() = item;
        moved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack(kind: ItemKind, count: i32) -> ItemStackData {
        ItemStackData::new(kind, count)
    }

    #[test]
    fn result_slots_never_accept_placement() {
        let stone = stack(ItemKind::Stone, 1);
        assert!(!Menu::Player(Player::default()).may_place(0, &stone));
        assert!(
            !Menu::from_kind(azalea_registry::builtin::MenuKind::Crafting)
                .may_place(Menu::CRAFTING_RESULT_SLOT, &stone)
        );
        assert!(
            !Menu::from_kind(azalea_registry::builtin::MenuKind::Furnace)
                .may_place(Menu::FURNACE_RESULT_SLOT, &stone)
        );
        assert!(
            !Menu::from_kind(azalea_registry::builtin::MenuKind::BlastFurnace)
                .may_place(Menu::BLAST_FURNACE_RESULT_SLOT, &stone)
        );
        assert!(
            !Menu::from_kind(azalea_registry::builtin::MenuKind::Smoker)
                .may_place(Menu::SMOKER_RESULT_SLOT, &stone)
        );
        assert!(Menu::Player(Player::default()).may_place(9, &stone));
        assert!(
            Menu::from_kind(azalea_registry::builtin::MenuKind::Furnace)
                .may_place(Menu::FURNACE_INGREDIENT_SLOT, &stone)
        );
    }

    #[test]
    fn pick_all_skips_result_slots_and_merchants() {
        use azalea_registry::builtin::MenuKind;

        let player = Menu::Player(Player::default());
        assert!(!player.can_take_item_for_pick_all(0));
        assert!(player.can_take_item_for_pick_all(1));
        assert!(player.can_take_item_for_pick_all(9));
        assert!(!player.can_take_item_for_pick_all(player.len()));

        let crafting = Menu::from_kind(MenuKind::Crafting);
        assert!(!crafting.can_take_item_for_pick_all(Menu::CRAFTING_RESULT_SLOT));
        assert!(crafting.can_take_item_for_pick_all(Menu::CRAFTING_RESULT_SLOT + 1));

        // vanilla's furnace doesn't override canTakeItemForPickAll
        let furnace = Menu::from_kind(MenuKind::Furnace);
        assert!(furnace.can_take_item_for_pick_all(Menu::FURNACE_RESULT_SLOT));

        let merchant = Menu::from_kind(MenuKind::Merchant);
        for slot in 0..merchant.len() {
            assert!(!merchant.can_take_item_for_pick_all(slot));
        }
    }

    #[test]
    fn armor_slots_only_accept_their_equipment_and_cap_at_one() {
        let player = Menu::Player(Player::default());
        assert!(player.may_place(5, &stack(ItemKind::IronHelmet, 1)));
        assert!(!player.may_place(5, &stack(ItemKind::IronChestplate, 1)));
        assert!(player.may_place(6, &stack(ItemKind::IronChestplate, 1)));
        assert!(player.may_place(7, &stack(ItemKind::IronLeggings, 1)));
        assert!(player.may_place(8, &stack(ItemKind::IronBoots, 1)));
        assert!(!player.may_place(8, &stack(ItemKind::Stone, 1)));
        for slot in 5..=8 {
            assert_eq!(player.max_stack_size(slot), 1);
        }
        assert_eq!(player.max_stack_size(9), 99);
    }

    #[test]
    fn restricted_input_slots_follow_vanilla() {
        let beacon = Menu::from_kind(azalea_registry::builtin::MenuKind::Beacon);
        assert!(beacon.may_place(Menu::BEACON_PAYMENT_SLOT, &stack(ItemKind::IronIngot, 1)));
        assert!(!beacon.may_place(Menu::BEACON_PAYMENT_SLOT, &stack(ItemKind::Stone, 1)));
        assert_eq!(beacon.max_stack_size(Menu::BEACON_PAYMENT_SLOT), 1);

        let enchantment = Menu::from_kind(azalea_registry::builtin::MenuKind::Enchantment);
        assert!(enchantment.may_place(
            Menu::ENCHANTMENT_LAPIS_SLOT,
            &stack(ItemKind::LapisLazuli, 1)
        ));
        assert!(!enchantment.may_place(Menu::ENCHANTMENT_LAPIS_SLOT, &stack(ItemKind::Stone, 1)));
        assert_eq!(enchantment.max_stack_size(Menu::ENCHANTMENT_ITEM_SLOT), 1);

        let brewing = Menu::from_kind(azalea_registry::builtin::MenuKind::BrewingStand);
        assert!(brewing.may_place(
            Menu::BREWING_STAND_FUEL_SLOT,
            &stack(ItemKind::BlazePowder, 1)
        ));
        assert!(!brewing.may_place(Menu::BREWING_STAND_FUEL_SLOT, &stack(ItemKind::Stone, 1)));
        let bottles = *Menu::BREWING_STAND_BOTTLES_SLOTS.start();
        assert!(brewing.may_place(bottles, &stack(ItemKind::Potion, 1)));
        assert!(!brewing.may_place(bottles, &stack(ItemKind::Stone, 1)));
        assert_eq!(brewing.max_stack_size(bottles), 1);
    }

    use azalea_registry::builtin::MenuKind;

    /// A menu with the given items in the given slots.
    fn menu_with(kind: MenuKind, items: &[(usize, ItemStack)]) -> Menu {
        let mut menu = Menu::from_kind(kind);
        fill(&mut menu, items);
        menu
    }

    fn fill(menu: &mut Menu, items: &[(usize, ItemStack)]) {
        for (i, item) in items {
            *menu.slot_mut(*i).unwrap() = item.clone();
        }
    }

    fn player_with(items: &[(usize, ItemStack)]) -> Menu {
        let mut menu = Menu::Player(Player::default());
        fill(&mut menu, items);
        menu
    }

    /// The slots that hold something, with what they hold.
    fn filled(menu: &Menu) -> Vec<(usize, ItemStack)> {
        menu.slots()
            .into_iter()
            .enumerate()
            .filter(|(_, item)| item.is_present())
            .collect()
    }

    // 1.21.4 LecternMenu: `addSlot(new Slot(lectern, 0, 0, 0))` and nothing
    // else, and quickMoveStack returns ItemStack.EMPTY
    #[test]
    fn a_lectern_has_the_book_slot_and_no_player_slots() {
        let book = ItemStack::new(ItemKind::WritableBook, 1);
        let mut lectern = menu_with(
            MenuKind::Lectern,
            &[(Menu::LECTERN_BOOK_SLOT, book.clone())],
        );
        assert_eq!(lectern.len(), 1);
        assert_eq!(lectern.slots(), vec![book.clone()]);
        assert_eq!(lectern.contents(), vec![book.clone()]);
        assert!(lectern.slot(1).is_none());
        assert!(lectern.location_for_slot(1).is_none());

        assert!(!lectern.has_player_inventory());
        for range in [
            lectern.player_slots_range(),
            lectern.hotbar_slots_range(),
            lectern.player_slots_without_hotbar_range(),
        ] {
            assert!(range.is_empty());
            // an empty range is still a range of the menu's slots
            assert!(lectern.slots()[range].is_empty());
        }
        for slot in 0..50 {
            assert!(!lectern.is_hotbar_slot(slot));
        }

        assert_eq!(lectern.quick_move_stack(0), ItemStack::Empty);
        assert_eq!(lectern.slots(), vec![book]);

        // every other menu shows the player's 36 slots
        assert!(Menu::Player(Player::default()).has_player_inventory());
        for kind in [MenuKind::Generic9x3, MenuKind::Crafter3x3, MenuKind::Anvil] {
            let menu = Menu::from_kind(kind);
            assert!(menu.has_player_inventory());
            assert_eq!(menu.player_slots_range().count(), 36);
            assert_eq!(menu.hotbar_slots_range().count(), 9);
        }
    }

    // 1.21.4 CrafterMenu.addSlots: 9 CrafterSlots, the player's 36 slots, then
    // a NonInteractiveResultSlot
    #[test]
    fn a_crafter_has_a_result_slot_after_the_player_slots() {
        let planks = ItemStack::new(ItemKind::OakPlanks, 4);
        let mut crafter = menu_with(
            MenuKind::Crafter3x3,
            &[(Menu::CRAFTER3X3_RESULT_SLOT, planks.clone())],
        );
        assert_eq!(crafter.len(), 46);
        assert_eq!(Menu::CRAFTER3X3_CONTENTS_SLOTS, 0..=8);
        assert_eq!(crafter.player_slots_range(), 9..=44);
        assert_eq!(crafter.hotbar_slots_range(), 36..=44);
        assert_eq!(Menu::CRAFTER3X3_RESULT_SLOT, 45);
        assert!(matches!(
            crafter.location_for_slot(45),
            Some(MenuLocation::Crafter3x3(Crafter3x3MenuLocation::Result))
        ));
        assert!(crafter.slot(46).is_none());

        // the result is a preview: nothing goes in and nothing comes out
        assert!(!crafter.may_place(45, &stack(ItemKind::OakPlanks, 1)));
        assert!(!crafter.may_pickup(45, &ClickingPlayer::default()));
        assert!(!crafter.allow_modification(45, &ClickingPlayer::default()));
        assert_eq!(crafter.quick_move_stack(45), ItemStack::Empty);
        assert_eq!(filled(&crafter), vec![(45, planks)]);
    }

    // 1.21.4 CrafterMenu.quickMoveStack: `moveItemStackTo(stack, 9, 45, true)`
    // out of the grid, `moveItemStackTo(stack, 0, 9, false)` into it and
    // nothing else; CrafterSlot.mayPlace refuses a disabled slot
    #[test]
    fn a_crafter_moves_between_the_grid_and_the_inventory_only() {
        let stone = ItemStack::new(ItemKind::Stone, 3);
        let mut crafter = menu_with(MenuKind::Crafter3x3, &[(4, stone.clone())]);
        assert_eq!(crafter.quick_move_stack(4), stone);
        assert_eq!(filled(&crafter), vec![(44, stone.clone())]);

        // slots 0 and 1 are disabled, so the stack goes to slot 2
        crafter.set_data(0, 1);
        crafter.set_data(1, 1);
        assert!(crafter.is_crafter_slot_disabled(0));
        assert!(!crafter.is_crafter_slot_disabled(2));
        assert!(!crafter.may_place(0, &stack(ItemKind::Stone, 1)));
        assert!(crafter.may_place(2, &stack(ItemKind::Stone, 1)));
        assert_eq!(crafter.quick_move_stack(44), stone);
        assert_eq!(filled(&crafter), vec![(2, stone.clone())]);

        // a value other than 1 enables the slot again, and the "triggered"
        // value (9) and the values of other menus aren't slots
        crafter.set_data(0, 0);
        crafter.set_data(9, 1);
        assert!(!crafter.is_crafter_slot_disabled(0));
        assert!(!crafter.is_crafter_slot_disabled(9));
        let mut furnace = Menu::from_kind(MenuKind::Furnace);
        furnace.set_data(0, 1);
        assert!(!furnace.is_crafter_slot_disabled(0));

        // with every slot of the grid disabled nothing moves: the inventory
        // doesn't fall back to the hotbar
        for slot in 0..9 {
            crafter.set_data(slot, 1);
        }
        let dirt = ItemStack::new(ItemKind::Dirt, 1);
        fill(&mut crafter, &[(9, dirt.clone())]);
        assert_eq!(crafter.quick_move_stack(9), ItemStack::Empty);
        assert_eq!(filled(&crafter), vec![(2, stone), (9, dirt)]);
    }

    // `moveItemStackTo(stack, start, end, true)` in InventoryMenu,
    // CraftingMenu, AbstractFurnaceMenu and MerchantMenu (and the other
    // menus with a result): the result goes to the end of the hotbar first
    #[test]
    fn result_slots_fill_the_player_inventory_from_the_end() {
        let result = ItemStack::new(ItemKind::IronIngot, 2);

        let mut player = player_with(&[(Player::CRAFT_RESULT_SLOT, result.clone())]);
        assert_eq!(player.quick_move_stack(Player::CRAFT_RESULT_SLOT), result);
        assert_eq!(filled(&player), vec![(44, result.clone())]);

        for (kind, result_slot) in [
            (MenuKind::Crafting, Menu::CRAFTING_RESULT_SLOT),
            (MenuKind::Furnace, Menu::FURNACE_RESULT_SLOT),
            (MenuKind::BlastFurnace, Menu::BLAST_FURNACE_RESULT_SLOT),
            (MenuKind::Smoker, Menu::SMOKER_RESULT_SLOT),
            (MenuKind::Merchant, Menu::MERCHANT_RESULT_SLOT),
            (MenuKind::Anvil, Menu::ANVIL_RESULT_SLOT),
            (MenuKind::Grindstone, Menu::GRINDSTONE_RESULT_SLOT),
            (MenuKind::Loom, Menu::LOOM_RESULT_SLOT),
            (MenuKind::Smithing, Menu::SMITHING_RESULT_SLOT),
            (
                MenuKind::CartographyTable,
                Menu::CARTOGRAPHY_TABLE_RESULT_SLOT,
            ),
            (MenuKind::Stonecutter, Menu::STONECUTTER_RESULT_SLOT),
        ] {
            let mut menu = menu_with(kind, &[(result_slot, result.clone())]);
            let last = *menu.player_slots_range().end();
            assert_eq!(menu.quick_move_stack(result_slot), result, "{kind:?}");
            assert_eq!(filled(&menu), vec![(last, result.clone())], "{kind:?}");
        }

        // the inputs go back first slot first
        let mut furnace = menu_with(
            MenuKind::Furnace,
            &[(Menu::FURNACE_INGREDIENT_SLOT, result.clone())],
        );
        furnace.quick_move_stack(Menu::FURNACE_INGREDIENT_SLOT);
        assert_eq!(filled(&furnace), vec![(3, result.clone())]);

        // and a result joins a stack of it before it takes an empty slot
        let mut crafting = menu_with(
            MenuKind::Crafting,
            &[
                (Menu::CRAFTING_RESULT_SLOT, result.clone()),
                (20, ItemStack::new(ItemKind::IronIngot, 10)),
            ],
        );
        crafting.quick_move_stack(Menu::CRAFTING_RESULT_SLOT);
        assert_eq!(
            filled(&crafting),
            vec![(20, ItemStack::new(ItemKind::IronIngot, 12))]
        );
    }

    // 1.21.4 CraftingMenu.quickMoveStack, slots 10..46:
    // `moveItemStackTo(stack, 1, 10, false)` first, and only when nothing
    // went into the grid 10..37 -> 37..46 or 37..46 -> 10..37
    #[test]
    fn a_crafting_table_moves_into_the_grid_before_it_toggles_the_hotbar() {
        let planks = ItemStack::new(ItemKind::OakPlanks, 8);
        let grid_start = *Menu::CRAFTING_GRID_SLOTS.start();

        let mut crafting = menu_with(MenuKind::Crafting, &[(10, planks.clone())]);
        assert_eq!(crafting.quick_move_stack(10), planks);
        assert_eq!(filled(&crafting), vec![(grid_start, planks.clone())]);

        // with the grid full of something else, the inventory and the hotbar
        // trade
        let cobble = ItemStack::new(ItemKind::Cobblestone, 64);
        let full_grid: Vec<_> = Menu::CRAFTING_GRID_SLOTS
            .map(|slot| (slot, cobble.clone()))
            .collect();
        let mut crafting = menu_with(MenuKind::Crafting, &full_grid);
        fill(&mut crafting, &[(10, planks.clone())]);
        assert_eq!(crafting.quick_move_stack(10), planks);
        assert_eq!(crafting.slot(10), Some(&ItemStack::Empty));
        assert_eq!(crafting.slot(37), Some(&planks));
        assert_eq!(crafting.quick_move_stack(37), planks);
        assert_eq!(crafting.slot(37), Some(&ItemStack::Empty));
        assert_eq!(crafting.slot(10), Some(&planks));

        // the grid goes back to the inventory first slot first
        let mut crafting = menu_with(MenuKind::Crafting, &[(grid_start, planks.clone())]);
        crafting.quick_move_stack(grid_start);
        assert_eq!(filled(&crafting), vec![(10, planks)]);
    }

    // 1.21.4 InventoryMenu.quickMoveStack: armor goes to its empty armor slot
    // (`8 - EquipmentSlot.getIndex()`), an offhand item to the empty offhand,
    // then 9..36 -> 36..45 and 36..45 -> 9..36
    #[test]
    fn the_inventory_equips_armor_and_the_offhand() {
        let helmet = ItemStack::new(ItemKind::IronHelmet, 1);
        let mut player = player_with(&[(9, helmet.clone())]);
        assert_eq!(player.quick_move_stack(9), helmet);
        assert_eq!(filled(&player), vec![(5, helmet.clone())]);

        for (kind, armor_slot) in [
            (ItemKind::DiamondChestplate, 6),
            (ItemKind::Elytra, 6),
            (ItemKind::GoldenLeggings, 7),
            (ItemKind::LeatherBoots, 8),
            (ItemKind::CarvedPumpkin, 5),
        ] {
            let item = ItemStack::new(kind, 1);
            // from the hotbar too
            let mut player = player_with(&[(40, item.clone())]);
            player.quick_move_stack(40);
            assert_eq!(filled(&player), vec![(armor_slot, item)], "{kind:?}");
        }

        // a second helmet goes to the hotbar, since one is worn
        fill(
            &mut player,
            &[(9, ItemStack::new(ItemKind::GoldenHelmet, 1))],
        );
        player.quick_move_stack(9);
        assert_eq!(
            filled(&player),
            vec![
                (5, helmet.clone()),
                (36, ItemStack::new(ItemKind::GoldenHelmet, 1))
            ]
        );
        // and back to the inventory from there
        player.quick_move_stack(36);
        assert_eq!(
            player.slot(9),
            Some(&ItemStack::new(ItemKind::GoldenHelmet, 1))
        );

        // taking armor off puts it in the inventory, first slot first
        let mut player = player_with(&[(5, helmet.clone())]);
        player.quick_move_stack(5);
        assert_eq!(filled(&player), vec![(9, helmet)]);

        let shield = ItemStack::new(ItemKind::Shield, 1);
        let mut player = player_with(&[(9, shield.clone())]);
        player.quick_move_stack(9);
        assert_eq!(
            filled(&player),
            vec![(Player::OFFHAND_SLOT, shield.clone())]
        );
        // with the offhand taken, a shield is like any other item
        fill(&mut player, &[(9, shield.clone())]);
        player.quick_move_stack(9);
        assert_eq!(
            filled(&player),
            vec![(36, shield.clone()), (Player::OFFHAND_SLOT, shield.clone())]
        );
        // and the offhand's item goes to the inventory
        let mut player = player_with(&[(Player::OFFHAND_SLOT, shield.clone())]);
        player.quick_move_stack(Player::OFFHAND_SLOT);
        assert_eq!(filled(&player), vec![(9, shield)]);

        // an item that isn't equipment only trades places
        let stone = ItemStack::new(ItemKind::Stone, 5);
        let mut player = player_with(&[(9, stone.clone())]);
        player.quick_move_stack(9);
        assert_eq!(filled(&player), vec![(36, stone)]);
    }

    // 1.21.4 BrewingStandMenu.quickMoveStack
    #[test]
    fn a_brewing_stand_takes_fuel_ingredients_and_bottles() {
        let fuel = Menu::BREWING_STAND_FUEL_SLOT;
        let ingredient = Menu::BREWING_STAND_INGREDIENT_SLOT;
        assert_eq!((ingredient, fuel), (3, 4));
        assert_eq!(Menu::BREWING_STAND_PLAYER_SLOTS, 5..=40);

        // blaze powder is fuel first. vanilla doesn't click again after a
        // move into the fuel slot, so nothing is returned.
        let powder = ItemStack::new(ItemKind::BlazePowder, 10);
        let mut stand = menu_with(MenuKind::BrewingStand, &[(5, powder.clone())]);
        assert_eq!(stand.quick_move_stack(5), ItemStack::Empty);
        assert_eq!(filled(&stand), vec![(fuel, powder.clone())]);

        // and an ingredient once the fuel slot is full
        let mut stand = menu_with(
            MenuKind::BrewingStand,
            &[
                (fuel, ItemStack::new(ItemKind::BlazePowder, 64)),
                (5, powder.clone()),
            ],
        );
        assert_eq!(stand.quick_move_stack(5), powder);
        assert_eq!(stand.slot(ingredient), Some(&powder));
        assert_eq!(stand.slot(5), Some(&ItemStack::Empty));

        let wart = ItemStack::new(ItemKind::NetherWart, 3);
        let mut stand = menu_with(MenuKind::BrewingStand, &[(40, wart.clone())]);
        stand.quick_move_stack(40);
        assert_eq!(filled(&stand), vec![(ingredient, wart)]);
        assert!(!stand.may_place(ingredient, &stack(ItemKind::Cobblestone, 1)));

        // one bottle a slot
        let bottles = ItemStack::new(ItemKind::GlassBottle, 5);
        let mut stand = menu_with(MenuKind::BrewingStand, &[(5, bottles)]);
        stand.quick_move_stack(5);
        assert_eq!(
            filled(&stand),
            vec![
                (0, ItemStack::new(ItemKind::GlassBottle, 1)),
                (5, ItemStack::new(ItemKind::GlassBottle, 4))
            ]
        );

        // anything else trades between the inventory and the hotbar
        let cobble = ItemStack::new(ItemKind::Cobblestone, 7);
        let mut stand = menu_with(MenuKind::BrewingStand, &[(5, cobble.clone())]);
        stand.quick_move_stack(5);
        assert_eq!(filled(&stand), vec![(32, cobble.clone())]);
        stand.quick_move_stack(32);
        assert_eq!(filled(&stand), vec![(5, cobble)]);

        // the stand's own slots, the fuel slot included, go to the end of
        // the hotbar
        for slot in 0..=fuel {
            let mut stand = menu_with(MenuKind::BrewingStand, &[(slot, powder.clone())]);
            assert_eq!(stand.quick_move_stack(slot), powder);
            assert_eq!(filled(&stand), vec![(40, powder.clone())]);
        }
    }

    // 1.21.4 ShulkerBoxSlot.mayPlace: `Item.canFitInsideContainerItems`, which
    // is false for the blocks that are a ShulkerBoxBlock
    #[test]
    fn shulker_boxes_do_not_go_in_shulker_boxes() {
        let mut shulker = Menu::from_kind(MenuKind::ShulkerBox);
        for kind in [
            ItemKind::ShulkerBox,
            ItemKind::RedShulkerBox,
            ItemKind::BlackShulkerBox,
        ] {
            assert!(!shulker.may_place(0, &stack(kind, 1)), "{kind:?}");
            // the player's slots of the menu take them
            assert!(shulker.may_place(27, &stack(kind, 1)), "{kind:?}");
        }
        assert!(shulker.may_place(0, &stack(ItemKind::Stone, 1)));
        assert!(shulker.may_place(0, &stack(ItemKind::Bundle, 1)));
        // a chest takes them
        assert!(
            Menu::from_kind(MenuKind::Generic9x3).may_place(0, &stack(ItemKind::ShulkerBox, 1))
        );

        // so a shift click leaves the box in the inventory
        let boxed = ItemStack::new(ItemKind::BlueShulkerBox, 1);
        fill(&mut shulker, &[(27, boxed.clone())]);
        assert_eq!(shulker.quick_move_stack(27), ItemStack::Empty);
        assert_eq!(filled(&shulker), vec![(27, boxed)]);
    }

    /// Registries with two enchantments: 0 has the `prevent_armor_change`
    /// effect (Curse of Binding in vanilla's data), 1 doesn't.
    fn registries_with_binding_curse() -> RegistryHolder {
        use azalea_registry::identifier::Identifier;
        use simdnbt::owned::NbtCompound;

        let effects = |effects: NbtCompound| {
            Some(NbtCompound::from_values(vec![(
                "effects".into(),
                effects.into(),
            )]))
        };
        let mut registries = RegistryHolder::default();
        registries.append(
            &Identifier::new("minecraft:enchantment"),
            &[
                (
                    Identifier::new("minecraft:binding_curse"),
                    effects(NbtCompound::from_values(vec![(
                        "minecraft:prevent_armor_change".into(),
                        NbtCompound::new().into(),
                    )])),
                ),
                (
                    Identifier::new("minecraft:unbreaking"),
                    effects(NbtCompound::new()),
                ),
            ],
        );
        registries
    }

    fn enchanted(kind: ItemKind, enchantment: u32) -> ItemStack {
        use azalea_registry::{DataRegistry, data::Enchantment};

        use crate::components::Enchantments;

        let mut enchantments = Enchantments::new();
        enchantments
            .levels
            .insert(Enchantment::new_raw(enchantment), 1);
        ItemStack::new(kind, 1).with_component(enchantments)
    }

    // 1.21.4 ArmorSlot.mayPickup: `!player.isCreative() &&
    // EnchantmentHelper.has(stack, PREVENT_ARMOR_CHANGE)` can't be picked up
    #[test]
    fn armor_with_curse_of_binding_stays_on() {
        let registries = registries_with_binding_curse();
        let survival = ClickingPlayer {
            registries: Some(&registries),
            ..Default::default()
        };
        let creative = ClickingPlayer {
            creative: true,
            ..survival
        };

        let cursed = enchanted(ItemKind::IronHelmet, 0);
        assert!(
            cursed
                .as_present()
                .unwrap()
                .prevents_armor_change(&registries)
        );
        let plain = enchanted(ItemKind::IronHelmet, 1);
        assert!(
            !plain
                .as_present()
                .unwrap()
                .prevents_armor_change(&registries)
        );
        // an enchantment that the server never defined is no curse
        let unknown = enchanted(ItemKind::IronHelmet, 7);
        assert!(
            !unknown
                .as_present()
                .unwrap()
                .prevents_armor_change(&registries)
        );

        let player = player_with(&[(5, cursed.clone()), (6, plain), (9, cursed)]);
        assert!(!player.may_pickup(5, &survival));
        assert!(!player.allow_modification(5, &survival));
        assert!(player.may_pickup(5, &creative));
        // without the registries nothing is known to be cursed
        assert!(player.may_pickup(5, &ClickingPlayer::default()));
        // other enchantments, empty armor slots and cursed items that aren't
        // worn can be picked up
        assert!(player.may_pickup(6, &survival));
        assert!(player.may_pickup(7, &survival));
        assert!(player.may_pickup(9, &survival));
        assert!(!player.may_pickup(player.len(), &survival));
    }

    // 1.21.4 BeaconMenu.quickMoveStack and MerchantMenu.quickMoveStack
    #[test]
    fn beacons_take_one_payment_and_merchants_take_none() {
        let emerald = ItemStack::new(ItemKind::Emerald, 1);
        let mut beacon = menu_with(MenuKind::Beacon, &[(1, emerald.clone())]);
        beacon.quick_move_stack(1);
        assert_eq!(
            filled(&beacon),
            vec![(Menu::BEACON_PAYMENT_SLOT, emerald.clone())]
        );
        // back to the end of the hotbar
        beacon.quick_move_stack(Menu::BEACON_PAYMENT_SLOT);
        assert_eq!(filled(&beacon), vec![(36, emerald)]);

        // only a stack of exactly one pays; more trade places
        let emeralds = ItemStack::new(ItemKind::Emerald, 2);
        let mut beacon = menu_with(MenuKind::Beacon, &[(1, emeralds.clone())]);
        beacon.quick_move_stack(1);
        assert_eq!(filled(&beacon), vec![(28, emeralds.clone())]);

        // a merchant's payment slots aren't a shift click's target
        let mut merchant = menu_with(MenuKind::Merchant, &[(3, emeralds.clone())]);
        merchant.quick_move_stack(3);
        assert_eq!(filled(&merchant), vec![(30, emeralds.clone())]);
        merchant.quick_move_stack(30);
        assert_eq!(filled(&merchant), vec![(3, emeralds)]);
    }

    // 1.21.4 EnchantmentMenu.quickMoveStack: lapis to its slot, and one of
    // anything else into the empty item slot
    #[test]
    fn an_enchanting_table_takes_one_item() {
        let books = ItemStack::new(ItemKind::Book, 5);
        let mut table = menu_with(MenuKind::Enchantment, &[(2, books.clone())]);
        assert_eq!(table.quick_move_stack(2), books);
        assert_eq!(
            filled(&table),
            vec![
                (
                    Menu::ENCHANTMENT_ITEM_SLOT,
                    ItemStack::new(ItemKind::Book, 1)
                ),
                (2, ItemStack::new(ItemKind::Book, 4))
            ]
        );
        // the item slot is taken now
        assert_eq!(table.quick_move_stack(2), ItemStack::Empty);

        let lapis = ItemStack::new(ItemKind::LapisLazuli, 20);
        fill(&mut table, &[(3, lapis.clone())]);
        table.quick_move_stack(3);
        assert_eq!(table.slot(Menu::ENCHANTMENT_LAPIS_SLOT), Some(&lapis));
        assert_eq!(table.slot(3), Some(&ItemStack::Empty));
    }

    // AbstractContainerMenu.canDragTo is `true` in every server menu
    #[test]
    fn every_slot_can_be_dragged_to() {
        for kind in [MenuKind::Beacon, MenuKind::Crafter3x3, MenuKind::Crafting] {
            let menu = Menu::from_kind(kind);
            for slot in 0..menu.len() {
                assert!(menu.can_drag_to(slot));
            }
        }
    }
}
