use std::ops::RangeInclusive;

use azalea_buf::AzBuf;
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

impl Menu {
    /// Shift-click a slot in this menu.
    ///
    /// Keep in mind that this doesn't send any packets to the server, it just
    /// mutates this specific `Menu`.
    pub fn quick_move_stack(&mut self, slot_index: usize) -> ItemStack {
        let slot = self.slot(slot_index);
        if slot.is_none() {
            return ItemStack::Empty;
        };

        let slot_location = self
            .location_for_slot(slot_index)
            // network-safe: the slot index was checked two lines above
            .expect("we just checked to make sure the slot is Some above, so this shouldn't be able to error");
        // Chest-like menus (ChestMenu, DispenserMenu, HopperMenu,
        // ShulkerBoxMenu in 1.21.4) move contents into the player inventory
        // last slot first, and the player inventory into the contents without
        // a hotbar fallback.
        match slot_location {
            MenuLocation::Player(l) => match l {
                PlayerMenuLocation::CraftResult => {
                    self.try_move_item_to_slots(slot_index, Player::INVENTORY_SLOTS);
                }
                PlayerMenuLocation::Craft => {
                    self.try_move_item_to_slots(slot_index, Player::INVENTORY_SLOTS);
                }
                PlayerMenuLocation::Armor => {
                    self.try_move_item_to_slots(slot_index, Player::INVENTORY_SLOTS);
                }
                _ => {
                    // TODO: armor handling (see quickMoveStack in
                    // InventoryMenu.java)

                    // if slot.kind().is_armor() &&

                    // also offhand handling

                    if l == PlayerMenuLocation::Inventory {
                        // shift-clicking in hotbar moves to inventory, and vice
                        // versa
                        if Player::is_hotbar_slot(slot_index) {
                            self.try_move_item_to_slots(
                                slot_index,
                                Player::INVENTORY_WITHOUT_HOTBAR_SLOTS,
                            );
                        } else {
                            self.try_move_item_to_slots(slot_index, Player::HOTBAR_SLOTS);
                        }
                    } else {
                        self.try_move_item_to_slots(slot_index, self.player_slots_range());
                    }
                }
            },
            MenuLocation::Generic9x1(l) => match l {
                Generic9x1MenuLocation::Contents => {
                    self.move_item_stack_to(slot_index, self.player_slots_range(), true);
                }
                Generic9x1MenuLocation::Player => {
                    self.move_item_stack_to(slot_index, Menu::GENERIC9X1_CONTENTS_SLOTS, false);
                }
            },
            MenuLocation::Generic9x2(l) => match l {
                Generic9x2MenuLocation::Contents => {
                    self.move_item_stack_to(slot_index, self.player_slots_range(), true);
                }
                Generic9x2MenuLocation::Player => {
                    self.move_item_stack_to(slot_index, Menu::GENERIC9X2_CONTENTS_SLOTS, false);
                }
            },
            MenuLocation::Generic9x3(l) => match l {
                Generic9x3MenuLocation::Contents => {
                    self.move_item_stack_to(slot_index, self.player_slots_range(), true);
                }
                Generic9x3MenuLocation::Player => {
                    self.move_item_stack_to(slot_index, Menu::GENERIC9X3_CONTENTS_SLOTS, false);
                }
            },
            MenuLocation::Generic9x4(l) => match l {
                Generic9x4MenuLocation::Contents => {
                    self.move_item_stack_to(slot_index, self.player_slots_range(), true);
                }
                Generic9x4MenuLocation::Player => {
                    self.move_item_stack_to(slot_index, Menu::GENERIC9X4_CONTENTS_SLOTS, false);
                }
            },
            MenuLocation::Generic9x5(l) => match l {
                Generic9x5MenuLocation::Contents => {
                    self.move_item_stack_to(slot_index, self.player_slots_range(), true);
                }
                Generic9x5MenuLocation::Player => {
                    self.move_item_stack_to(slot_index, Menu::GENERIC9X5_CONTENTS_SLOTS, false);
                }
            },
            MenuLocation::Generic9x6(l) => match l {
                Generic9x6MenuLocation::Contents => {
                    self.move_item_stack_to(slot_index, self.player_slots_range(), true);
                }
                Generic9x6MenuLocation::Player => {
                    self.move_item_stack_to(slot_index, Menu::GENERIC9X6_CONTENTS_SLOTS, false);
                }
            },
            MenuLocation::Generic3x3(l) => match l {
                Generic3x3MenuLocation::Contents => {
                    self.move_item_stack_to(slot_index, self.player_slots_range(), true);
                }
                Generic3x3MenuLocation::Player => {
                    self.move_item_stack_to(slot_index, Menu::GENERIC3X3_CONTENTS_SLOTS, false);
                }
            },
            MenuLocation::Crafter3x3(l) => match l {
                Crafter3x3MenuLocation::Contents => {
                    self.try_move_item_to_slots(slot_index, self.player_slots_range());
                }
                Crafter3x3MenuLocation::Player => {
                    self.try_move_item_to_slots_or_toggle_hotbar(
                        slot_index,
                        Menu::GENERIC3X3_CONTENTS_SLOTS,
                    );
                }
            },
            MenuLocation::Anvil(l) => match l {
                AnvilMenuLocation::Player => {
                    self.try_move_item_to_slots_or_toggle_hotbar(
                        slot_index,
                        Menu::ANVIL_FIRST_SLOT..=Menu::ANVIL_SECOND_SLOT,
                    );
                }
                _ => {
                    self.try_move_item_to_slots(slot_index, self.player_slots_range());
                }
            },
            MenuLocation::Beacon(l) => match l {
                BeaconMenuLocation::Payment => {
                    self.try_move_item_to_slots(slot_index, self.player_slots_range());
                }
                BeaconMenuLocation::Player => {
                    self.try_move_item_to_slots(
                        slot_index,
                        Menu::BEACON_PAYMENT_SLOT..=Menu::BEACON_PAYMENT_SLOT,
                    );
                }
            },
            MenuLocation::BlastFurnace(l) => match l {
                BlastFurnaceMenuLocation::Player => {
                    self.try_move_item_to_slots(
                        slot_index,
                        Menu::BLAST_FURNACE_INGREDIENT_SLOT..=Menu::BLAST_FURNACE_FUEL_SLOT,
                    );
                }
                _ => {
                    self.try_move_item_to_slots(slot_index, self.player_slots_range());
                }
            },
            MenuLocation::BrewingStand(l) => match l {
                BrewingStandMenuLocation::Player => {
                    self.try_move_item_to_slots(
                        slot_index,
                        *Menu::BREWING_STAND_BOTTLES_SLOTS.start()
                            ..=Menu::BREWING_STAND_INGREDIENT_SLOT,
                    );
                }
                _ => {
                    self.try_move_item_to_slots(slot_index, self.player_slots_range());
                }
            },
            MenuLocation::Crafting(l) => match l {
                CraftingMenuLocation::Player => {
                    self.try_move_item_to_slots_or_toggle_hotbar(
                        slot_index,
                        Menu::CRAFTING_GRID_SLOTS,
                    );
                }
                _ => {
                    self.try_move_item_to_slots(slot_index, self.player_slots_range());
                }
            },
            MenuLocation::Enchantment(l) => match l {
                EnchantmentMenuLocation::Player => {
                    self.try_move_item_to_slots_or_toggle_hotbar(
                        slot_index,
                        Menu::ENCHANTMENT_ITEM_SLOT..=Menu::ENCHANTMENT_LAPIS_SLOT,
                    );
                }
                _ => {
                    self.try_move_item_to_slots(slot_index, self.player_slots_range());
                }
            },
            MenuLocation::Furnace(l) => match l {
                FurnaceMenuLocation::Player => {
                    self.try_move_item_to_slots(
                        slot_index,
                        Menu::FURNACE_INGREDIENT_SLOT..=Menu::FURNACE_FUEL_SLOT,
                    );
                }
                _ => {
                    self.try_move_item_to_slots(slot_index, self.player_slots_range());
                }
            },
            MenuLocation::Grindstone(l) => match l {
                GrindstoneMenuLocation::Player => {
                    self.try_move_item_to_slots_or_toggle_hotbar(
                        slot_index,
                        Menu::GRINDSTONE_INPUT_SLOT..=Menu::GRINDSTONE_ADDITIONAL_SLOT,
                    );
                }
                _ => {
                    self.try_move_item_to_slots(slot_index, self.player_slots_range());
                }
            },
            MenuLocation::Hopper(l) => match l {
                HopperMenuLocation::Player => {
                    self.move_item_stack_to(slot_index, Menu::HOPPER_CONTENTS_SLOTS, false);
                }
                _ => {
                    self.move_item_stack_to(slot_index, self.player_slots_range(), true);
                }
            },
            MenuLocation::Lectern(l) => match l {
                LecternMenuLocation::Player => {
                    self.try_move_item_to_slots_or_toggle_hotbar(
                        slot_index,
                        Menu::LECTERN_BOOK_SLOT..=Menu::LECTERN_BOOK_SLOT,
                    );
                }
                _ => {
                    self.try_move_item_to_slots(slot_index, self.player_slots_range());
                }
            },
            MenuLocation::Loom(l) => match l {
                LoomMenuLocation::Player => {
                    self.try_move_item_to_slots_or_toggle_hotbar(
                        slot_index,
                        Menu::LOOM_BANNER_SLOT..=Menu::LOOM_PATTERN_SLOT,
                    );
                }
                _ => {
                    self.try_move_item_to_slots(slot_index, self.player_slots_range());
                }
            },
            MenuLocation::Merchant(l) => match l {
                MerchantMenuLocation::Player => {
                    self.try_move_item_to_slots_or_toggle_hotbar(
                        slot_index,
                        Menu::MERCHANT_PAYMENTS_SLOTS,
                    );
                }
                _ => {
                    self.try_move_item_to_slots(slot_index, self.player_slots_range());
                }
            },
            MenuLocation::ShulkerBox(l) => match l {
                ShulkerBoxMenuLocation::Player => {
                    self.move_item_stack_to(slot_index, Menu::SHULKER_BOX_CONTENTS_SLOTS, false);
                }
                _ => {
                    self.move_item_stack_to(slot_index, self.player_slots_range(), true);
                }
            },
            MenuLocation::Smithing(l) => match l {
                SmithingMenuLocation::Player => {
                    self.try_move_item_to_slots_or_toggle_hotbar(
                        slot_index,
                        Menu::SMITHING_TEMPLATE_SLOT..=Menu::SMITHING_ADDITIONAL_SLOT,
                    );
                }
                _ => {
                    self.try_move_item_to_slots(slot_index, self.player_slots_range());
                }
            },
            MenuLocation::Smoker(l) => match l {
                SmokerMenuLocation::Player => {
                    self.try_move_item_to_slots(
                        slot_index,
                        Menu::SMOKER_INGREDIENT_SLOT..=Menu::SMOKER_FUEL_SLOT,
                    );
                }
                _ => {
                    self.try_move_item_to_slots(slot_index, self.player_slots_range());
                }
            },
            MenuLocation::CartographyTable(l) => match l {
                CartographyTableMenuLocation::Player => {
                    self.try_move_item_to_slots_or_toggle_hotbar(
                        slot_index,
                        Menu::CARTOGRAPHY_TABLE_MAP_SLOT..=Menu::CARTOGRAPHY_TABLE_ADDITIONAL_SLOT,
                    );
                }
                _ => {
                    self.try_move_item_to_slots(slot_index, self.player_slots_range());
                }
            },
            MenuLocation::Stonecutter(l) => match l {
                StonecutterMenuLocation::Player => {
                    self.try_move_item_to_slots_or_toggle_hotbar(
                        slot_index,
                        Menu::STONECUTTER_INPUT_SLOT..=Menu::STONECUTTER_INPUT_SLOT,
                    );
                }
                _ => {
                    self.try_move_item_to_slots(slot_index, self.player_slots_range());
                }
            },
        }

        ItemStack::Empty
    }

    fn try_move_item_to_slots_or_toggle_hotbar(
        &mut self,
        slot_index: usize,
        target_slot_indexes: RangeInclusive<usize>,
    ) {
        if !self.try_move_item_to_slots(slot_index, target_slot_indexes) {
            self.try_move_item_to_slots(
                slot_index,
                if self.is_hotbar_slot(slot_index) {
                    self.player_slots_without_hotbar_range()
                } else {
                    self.hotbar_slots_range()
                },
            );
        }
    }

    pub fn may_place(&self, target_slot_index: usize, item: &ItemStackData) -> bool {
        match self.location_for_slot(target_slot_index) {
            Some(MenuLocation::Player(PlayerMenuLocation::Armor)) => {
                let equipment_slot = match target_slot_index {
                    5 => EquipmentSlot::Head,
                    6 => EquipmentSlot::Chest,
                    7 => EquipmentSlot::Legs,
                    8 => EquipmentSlot::Feet,
                    _ => return false,
                };
                item.get_component::<Equippable>()
                    .is_some_and(|equippable| equippable.slot == equipment_slot)
            }
            Some(
                MenuLocation::Player(PlayerMenuLocation::CraftResult)
                | MenuLocation::Crafting(CraftingMenuLocation::Result)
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
            Some(MenuLocation::Beacon(BeaconMenuLocation::Payment)) => matches!(
                item.kind,
                ItemKind::IronIngot
                    | ItemKind::GoldIngot
                    | ItemKind::Emerald
                    | ItemKind::Diamond
                    | ItemKind::NetheriteIngot
            ),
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
            Some(MenuLocation::BrewingStand(BrewingStandMenuLocation::Fuel)) => {
                item.kind == ItemKind::BlazePowder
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

    pub fn can_drag_to(&self, _target_slot_index: usize) -> bool {
        true
    }

    /// Whether the item in the given slot could be clicked and picked up.
    ///
    /// TODO: right now this always returns true
    pub fn may_pickup(&self, _source_slot_index: usize) -> bool {
        true
    }

    /// Whether the item in the slot can be picked up and placed.
    pub fn allow_modification(&self, target_slot_index: usize) -> bool {
        if !self.may_pickup(target_slot_index) {
            return false;
        }
        // network-safe: callers (try_remove) checked the slot exists
        let item = self.slot(target_slot_index).unwrap();
        // the default here probably doesn't matter since we should only be
        // calling this if we already checked that the slot isn't empty
        item.as_present()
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

    /// Try moving an item to a set of slots in this menu, first to last.
    ///
    /// Returns whether the source slot is now empty.
    fn try_move_item_to_slots(
        &mut self,
        item_slot_index: usize,
        target_slot_indexes: RangeInclusive<usize>,
    ) -> bool {
        self.move_item_stack_to(item_slot_index, target_slot_indexes, false);
        self.slot(item_slot_index).is_none_or(|s| s.is_empty())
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
}
