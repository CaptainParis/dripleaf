use std::{cmp, collections::HashSet};

use azalea_chat::FormattedText;
use azalea_core::registry_holder::RegistryHolder;
use azalea_inventory::{
    ItemStack, Menu,
    components::EquipmentSlot,
    item::{MaxStackSizeExt, bundle::bundle_contents},
    operations::{
        ClickOperation, ClickingPlayer, CloneClick, PickupAllClick, PickupClick, QuickCraftKind,
        QuickCraftStatus, QuickCraftStatusKind, QuickMoveClick, ThrowClick,
    },
};
use azalea_registry::builtin::ItemKind;

use crate::PlayerAbilities;

/// A local player's inventory and related data, including the container that
/// they may have opened.
#[cfg_attr(feature = "bevy_ecs", derive(bevy_ecs::component::Component))]
#[derive(Clone, Debug)]
pub struct Inventory {
    /// The player's inventory menu. This is guaranteed to be a `Menu::Player`.
    ///
    /// We keep it as a [`Menu`] since `Menu` has some useful functions that
    /// bare [`azalea_inventory::Player`] doesn't have.
    pub inventory_menu: Box<azalea_inventory::Menu>,

    /// The ID of the container that's currently open.
    ///
    /// Its value is not guaranteed to be anything specific, and it may change
    /// every time you open a container (unless it's 0, in which case it
    /// means that no container is open).
    pub id: i32,
    /// The current container menu that the player has open, or `None` if no
    /// container is open.
    pub container_menu: Option<Box<azalea_inventory::Menu>>,
    /// The custom name of the menu that's currently open.
    ///
    /// This can only be `Some` when `container_menu` is `Some`.
    pub container_menu_title: Option<Box<FormattedText>>,
    /// The item that is currently held by the cursor, or `Slot::Empty` if
    /// nothing is currently being held.
    ///
    /// This is different from [`Self::selected_hotbar_slot`], which is the
    /// item that's selected in the hotbar.
    pub carried: ItemStack,
    /// An identifier used by the server to track client inventory desyncs.
    ///
    /// This is the state id of the menu that's currently open; it's sent on
    /// every container click, and it's only ever updated when the server sends
    /// a new container update.
    pub state_id: u32,
    /// The state id of the player's inventory menu (container 0), which vanilla
    /// keeps separately from the open container's. It becomes
    /// [`Self::state_id`] again when the container is closed.
    pub inventory_menu_state_id: u32,

    pub quick_craft_status: QuickCraftStatusKind,
    pub quick_craft_kind: QuickCraftKind,
    /// A set of the indexes of the slots that have been right clicked in
    /// this "quick craft".
    pub quick_craft_slots: HashSet<u16>,

    /// The index of the item in the hotbar that's currently being held by the
    /// player. This must be in the range 0..=8.
    ///
    /// In a vanilla client this is changed by pressing the number keys or using
    /// the scroll wheel.
    pub selected_hotbar_slot: u8,

    /// The item that's picked in the tooltip of a bundle, which is the one
    /// that the next right click takes out of it. See
    /// [`Self::select_bundle_item`].
    pub selected_bundle_item: Option<SelectedBundleItem>,
}

/// An item picked in the tooltip of a bundle, see
/// [`Inventory::select_bundle_item`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SelectedBundleItem {
    /// The slot of the open menu that the bundle is in.
    pub slot: usize,
    /// The index of the picked item in the bundle's contents.
    pub index: usize,
}

/// The slots of the inventory menu that every other menu shows too: the main
/// inventory and the hotbar.
const PLAYER_SLOTS: std::ops::RangeInclusive<usize> = 9..=44;

impl Inventory {
    /// Sets slot `i` of the player's inventory menu (container 0). While
    /// another container is open, its player slots show the same items (vanilla
    /// shares the `Slot` objects between the two menus), so they're updated
    /// too.
    pub fn set_inventory_menu_slot(&mut self, i: usize, item: ItemStack) {
        if let Some(menu) = &mut self.container_menu
            && menu.has_player_inventory()
            && PLAYER_SLOTS.contains(&i)
        {
            let at = *menu.player_slots_range().start() + (i - PLAYER_SLOTS.start());
            if let Some(slot) = menu.slot_mut(at) {
                *slot = item.clone();
            }
        }
        if let Some(slot) = self.inventory_menu.slot_mut(i) {
            *slot = item;
        }
    }

    /// 1.21.4 `Inventory.setItem`: sets slot `i` of the player's inventory
    /// container, whose indexes are 0..=8 hotbar, 9..=35 the rest of the
    /// inventory, 36..=39 armor (feet, legs, chest, head) and 40 the offhand.
    /// Other indexes do nothing, as in vanilla.
    ///
    /// This is a different index space from the inventory menu's (see
    /// [`Self::set_inventory_menu_slot`]); returns the menu slot that was set.
    pub fn set_player_inventory_item(&mut self, i: u32, item: ItemStack) -> Option<usize> {
        let menu_slot = match i {
            0..=8 => 36 + i as usize,
            9..=35 => i as usize,
            36..=39 => 8 - (i as usize - 36),
            40 => 45,
            _ => return None,
        };
        self.set_inventory_menu_slot(menu_slot, item);
        Some(menu_slot)
    }

    /// Show the menu of a container that the server opened (1.21.4
    /// `MenuScreens.create`): a new menu with the player's items in its
    /// player slots, no state id from the server yet, and no drag going on.
    ///
    /// Vanilla's two menus share the player's slots. Here each has its own
    /// copy: this fills the container's, and
    /// [`Self::mirror_container_player_slots`] and
    /// [`Self::set_inventory_menu_slot`] keep the two the same afterwards.
    pub fn open_container(
        &mut self,
        id: i32,
        mut menu: azalea_inventory::Menu,
        title: FormattedText,
    ) {
        for (container_slot, inventory_slot) in menu.player_slots_range().zip(PLAYER_SLOTS) {
            if let (Some(to), Some(from)) = (
                menu.slot_mut(container_slot),
                self.inventory_menu.slot(inventory_slot),
            ) {
                *to = from.clone();
            }
        }
        self.id = id;
        self.container_menu = Some(Box::new(menu));
        self.container_menu_title = Some(Box::new(title));
        self.state_id = 0;
        self.selected_bundle_item = None;
        self.reset_quick_craft();
    }

    /// Go back to the inventory menu (1.21.4
    /// `LocalPlayer.clientSideCloseContainer`), with its own state id and no
    /// drag going on. The inventory menu already has the player's items as
    /// the container showed them, so nothing is copied here: a container
    /// that never got its content can't wipe the inventory.
    pub fn close_container(&mut self) {
        self.container_menu = None;
        self.container_menu_title = None;
        self.id = 0;
        self.state_id = self.inventory_menu_state_id;
        self.selected_bundle_item = None;
        self.reset_quick_craft();
    }

    /// Copy the player's 36 slots as the open container shows them into
    /// [`Self::inventory_menu`]. Call it after changing the open container's
    /// slots (a click, or content from the server). Does nothing when no
    /// container is open, or one without the player's slots (a lectern).
    pub fn mirror_container_player_slots(&mut self) {
        let Some(container) = &self.container_menu else {
            return;
        };
        for (container_slot, inventory_slot) in container.player_slots_range().zip(PLAYER_SLOTS) {
            if let (Some(from), Some(to)) = (
                container.slot(container_slot),
                self.inventory_menu.slot_mut(inventory_slot),
            ) && to != from
            {
                *to = from.clone();
            }
        }
    }

    /// Returns a reference to the currently active menu.
    ///
    /// If a container is open then it'll return [`Self::container_menu`],
    /// otherwise [`Self::inventory_menu`].
    ///
    /// Use [`Self::menu_mut`] if you need a mutable reference.
    pub fn menu(&self) -> &azalea_inventory::Menu {
        match &self.container_menu {
            Some(menu) => menu,
            _ => &self.inventory_menu,
        }
    }

    /// Returns a mutable reference to the currently active menu.
    ///
    /// If a container is open then it'll return [`Self::container_menu`],
    /// otherwise [`Self::inventory_menu`].
    ///
    /// Use [`Self::menu`] if you don't need a mutable reference.
    pub fn menu_mut(&mut self) -> &mut azalea_inventory::Menu {
        match &mut self.container_menu {
            Some(menu) => menu,
            _ => &mut self.inventory_menu,
        }
    }

    /// Modify the inventory as if the given operation was performed on it.
    ///
    /// This doesn't know the server's registries, so armor with Curse of
    /// Binding can be taken off here (the server puts it back). Use
    /// [`Self::simulate_click_with_registries`] if you have them.
    pub fn simulate_click(
        &mut self,
        operation: &ClickOperation,
        player_abilities: &PlayerAbilities,
    ) {
        self.simulate_click_as(operation, &clicking_player(player_abilities, None));
    }

    /// Like [`Self::simulate_click`], but with the registries that the server
    /// sent, which say which enchantments keep armor from being taken off
    /// (Curse of Binding).
    pub fn simulate_click_with_registries(
        &mut self,
        operation: &ClickOperation,
        player_abilities: &PlayerAbilities,
        registries: &RegistryHolder,
    ) {
        self.simulate_click_as(
            operation,
            &clicking_player(player_abilities, Some(registries)),
        );
    }

    /// Modify the inventory as if the given operation was performed on it by
    /// the given player, like 1.21.4's `AbstractContainerMenu.clicked`.
    ///
    /// A click in an open container that moved the player's own items shows
    /// in [`Self::inventory_menu`] too.
    pub fn simulate_click_as(&mut self, operation: &ClickOperation, player: &ClickingPlayer) {
        self.apply_click(operation, player);
        self.mirror_container_player_slots();
    }

    fn apply_click(&mut self, operation: &ClickOperation, player: &ClickingPlayer) {
        // the selection is for the click that follows it (see
        // select_bundle_item)
        let selected_bundle_item = self.selected_bundle_item.take();

        if let ClickOperation::QuickCraft(quick_craft) = operation {
            let last_quick_craft_status = self.quick_craft_status.clone();
            self.quick_craft_status = quick_craft.status.clone().into();

            // no carried item, reset
            if self.carried.is_empty() {
                return self.reset_quick_craft();
            }
            // if we were starting or ending, or now we aren't ending and the
            // status changed, reset
            if (last_quick_craft_status == QuickCraftStatusKind::Start
                || last_quick_craft_status == QuickCraftStatusKind::End
                || self.quick_craft_status != QuickCraftStatusKind::End)
                && (self.quick_craft_status != last_quick_craft_status)
            {
                return self.reset_quick_craft();
            }
            if self.quick_craft_status == QuickCraftStatusKind::Start {
                self.quick_craft_kind = quick_craft.kind.clone();
                if matches!(
                    self.quick_craft_kind,
                    QuickCraftKind::Left | QuickCraftKind::Right
                ) || (self.quick_craft_kind == QuickCraftKind::Middle
                    && player.has_infinite_materials)
                {
                    self.quick_craft_status = QuickCraftStatusKind::Add;
                    self.quick_craft_slots.clear();
                } else {
                    self.reset_quick_craft();
                }
                return;
            }
            if let QuickCraftStatus::Add { slot } = quick_craft.status {
                let slot_item = self.menu().slot(slot as usize);
                if let Some(slot_item) = slot_item
                    && let ItemStack::Present(carried) = &self.carried
                    && can_item_quick_replace(slot_item, &self.carried, true)
                    && self.menu().may_place(slot as usize, carried)
                    && (self.quick_craft_kind == QuickCraftKind::Middle
                        || carried.count > self.quick_craft_slots.len() as i32)
                    && self.menu().can_drag_to(slot as usize)
                {
                    self.quick_craft_slots.insert(slot);
                }
                return;
            }
            if self.quick_craft_status == QuickCraftStatusKind::End {
                if !self.quick_craft_slots.is_empty() {
                    if self.quick_craft_slots.len() == 1
                        && let Some(&slot) = self.quick_craft_slots.iter().next()
                    {
                        let kind = self.quick_craft_kind.clone();
                        self.reset_quick_craft();
                        match kind {
                            QuickCraftKind::Left => self.simulate_click_as(
                                &PickupClick::Left { slot: Some(slot) }.into(),
                                player,
                            ),
                            QuickCraftKind::Right => self.simulate_click_as(
                                &PickupClick::Right { slot: Some(slot) }.into(),
                                player,
                            ),
                            QuickCraftKind::Middle => {}
                        }
                        return;
                    }

                    let ItemStack::Present(mut carried) = self.carried.clone() else {
                        return self.reset_quick_craft();
                    };

                    let mut carried_count = carried.count;
                    let slot_ids: Vec<u16> = self.quick_craft_slots.iter().copied().collect();
                    for &slot_id in &slot_ids {
                        let slot = slot_id as usize;
                        let Some(slot_item) = self.menu().slot(slot).cloned() else {
                            continue;
                        };
                        if !can_item_quick_replace(&slot_item, &self.carried, true)
                            || !self.menu().may_place(slot, &carried)
                            || !(self.quick_craft_kind == QuickCraftKind::Middle
                                || self.carried.count() >= slot_ids.len() as i32)
                            || !self.menu().can_drag_to(slot)
                        {
                            continue;
                        }
                        let slot_item_count = slot_item.count();
                        let place_count = match self.quick_craft_kind {
                            QuickCraftKind::Left => carried
                                .count
                                .checked_div(slot_ids.len() as i32)
                                .unwrap_or(carried.count),
                            QuickCraftKind::Right => 1,
                            QuickCraftKind::Middle => carried.max_stack_size(),
                        };
                        let limit =
                            cmp::min(carried.max_stack_size(), self.menu().max_stack_size(slot));
                        let new_count =
                            cmp::min(place_count.saturating_add(slot_item_count), limit);
                        carried_count =
                            carried_count.saturating_sub(new_count.saturating_sub(slot_item_count));
                        let mut placed = carried.clone();
                        placed.count = new_count;
                        if let Some(target) = self.menu_mut().slot_mut(slot) {
                            *target = ItemStack::from(placed);
                        }
                    }
                    carried.count = carried_count;
                    self.carried = ItemStack::from(carried);
                }
                return self.reset_quick_craft();
            } else {
                return self.reset_quick_craft();
            }
        }
        // the quick craft status should always be in start if we're not in
        // quick craft mode
        if self.quick_craft_status != QuickCraftStatusKind::Start {
            return self.reset_quick_craft();
        }

        match operation {
            // left clicking outside inventory
            ClickOperation::Pickup(PickupClick::Left { slot: None } | PickupClick::LeftOutside)
                if self.carried.is_present() =>
            {
                // vanilla has `player.drop`s but they're only used
                // server-side
                // they're included as comments here in case you want to adapt
                // this for a server implementation

                // player.drop(self.carried, true);
                self.carried = ItemStack::Empty;
            }
            ClickOperation::Pickup(
                PickupClick::Right { slot: None } | PickupClick::RightOutside,
            ) if self.carried.is_present() => {
                let _item = self.carried.split(1);
                // player.drop(item, true);
            }
            &ClickOperation::Pickup(
                // lol
                ref pickup @ (PickupClick::Left { slot: Some(slot) }
                | PickupClick::Right { slot: Some(slot) }),
            ) => {
                let slot = slot as usize;
                let is_left_click = matches!(pickup, PickupClick::Left { .. });

                let selected = selected_bundle_item
                    .filter(|selected| selected.slot == slot)
                    .map(|selected| selected.index);
                if self.try_bundle_click(slot, is_left_click, selected, player) {
                    return;
                }

                let Some(slot_item) = self.menu().slot(slot) else {
                    return;
                };

                match slot_item {
                    ItemStack::Empty => {
                        if self.carried.is_present() {
                            let place_count = if is_left_click {
                                self.carried.count()
                            } else {
                                1
                            };
                            self.carried =
                                self.safe_insert(slot, self.carried.clone(), place_count);
                        }
                    }
                    ItemStack::Present(_) => {
                        if !self.menu().may_pickup(slot, player) {
                            return;
                        }
                        if let ItemStack::Present(carried) = self.carried.clone() {
                            let slot_is_same_item_as_carried = slot_item
                                .as_present()
                                .is_some_and(|s| carried.is_same_item_and_components(s));

                            if self.menu().may_place(slot, &carried) {
                                if slot_is_same_item_as_carried {
                                    let place_count = if is_left_click { carried.count } else { 1 };
                                    self.carried =
                                        self.safe_insert(slot, self.carried.clone(), place_count);
                                } else if carried.count
                                    <= self
                                        .menu()
                                        .max_stack_size(slot)
                                        .min(carried.max_stack_size())
                                {
                                    // swap slot_item and carried
                                    self.carried = slot_item.clone();
                                    // network-safe: slot was checked at the top
                                    let slot_item = self.menu_mut().slot_mut(slot).unwrap();
                                    *slot_item = carried.into();
                                }
                            } else if slot_is_same_item_as_carried
                                && let Some(removed) = self.try_remove(
                                    slot,
                                    slot_item.count(),
                                    carried.max_stack_size() - carried.count,
                                    player,
                                )
                            {
                                // network-safe: carried is present (the
                                // if let above); counts saturate
                                let carried = self.carried.as_present_mut().unwrap();
                                carried.count = carried.count.saturating_add(removed.count());
                                // slot.onTake(player, removed);
                            }
                        } else {
                            let pickup_count = if is_left_click {
                                slot_item.count()
                            } else {
                                (slot_item.count() + 1) / 2
                            };
                            if let Some(new_slot_item) =
                                self.try_remove(slot, pickup_count, i32::MAX, player)
                            {
                                self.carried = new_slot_item;
                                // slot.onTake(player, newSlot);
                            }
                        }
                    }
                }
            }
            &ClickOperation::QuickMove(
                QuickMoveClick::Left { slot } | QuickMoveClick::Right { slot },
            ) => {
                // in vanilla it also tests if QuickMove has a slot index of
                // -999 but i don't think that's ever possible so it's not
                // covered here
                let slot = slot as usize;
                if !self.menu().may_pickup(slot, player) {
                    return;
                }
                // vanilla clicks again while the click moved something and
                // the same item is still in the slot (a stack can go to the
                // crafting grid first and then to the hotbar). Every click
                // that moves something fills a slot, so the number of slots
                // bounds this.
                for _ in 0..=self.menu().len() {
                    let moved = self.menu_mut().quick_move_stack(slot);
                    if moved.is_empty()
                        || self.menu().slot(slot).map(ItemStack::kind) != Some(moved.kind())
                    {
                        break;
                    }
                }
            }
            ClickOperation::Swap(s) => {
                // 1.21.4 AbstractContainerMenu.doClick, SWAP: the button is a
                // player inventory index (hotbar 0..9, or 40 for the offhand),
                // swapped with the clicked menu slot
                let slot_index = s.source_slot as usize;
                let button = s.target_slot as usize;
                if !(button < 9 || button == 40) {
                    return;
                }
                // where inventory index `button` is: in the open menu, or only
                // in the inventory menu (the offhand while a container is open,
                // and the hotbar while a lectern is)
                let (in_open_menu, inventory_slot_index) = if button == 40 {
                    (self.id == 0, azalea_inventory::Player::OFFHAND_SLOT)
                } else if self.menu().has_player_inventory() {
                    (true, *self.menu().hotbar_slots_range().start() + button)
                } else {
                    (
                        false,
                        *azalea_inventory::Player::HOTBAR_SLOTS.start() + button,
                    )
                };
                let Some(slot_item) = self.menu().slot(slot_index).cloned() else {
                    return;
                };
                let inventory_item = if in_open_menu {
                    self.menu().slot(inventory_slot_index).cloned()
                } else {
                    self.inventory_menu.slot(inventory_slot_index).cloned()
                };
                let Some(inventory_item) = inventory_item else {
                    return;
                };
                if inventory_item.is_empty() && slot_item.is_empty() {
                    return;
                }

                let (new_inventory_item, new_slot_item) = if inventory_item.is_empty() {
                    if !self.menu().may_pickup(slot_index, player) {
                        return;
                    }
                    (slot_item, ItemStack::Empty)
                } else if slot_item.is_empty() {
                    let ItemStack::Present(item) = &inventory_item else {
                        return;
                    };
                    if !self.menu().may_place(slot_index, item) {
                        return;
                    }
                    let max = self
                        .menu()
                        .max_stack_size(slot_index)
                        .min(item.max_stack_size());
                    let mut rest = inventory_item.clone();
                    if item.count > max {
                        let placed = rest.split(max.max(0) as u32);
                        (rest, placed)
                    } else {
                        (ItemStack::Empty, rest)
                    }
                } else {
                    let ItemStack::Present(item) = &inventory_item else {
                        return;
                    };
                    if !self.menu().may_pickup(slot_index, player)
                        || !self.menu().may_place(slot_index, item)
                    {
                        return;
                    }
                    let max = self
                        .menu()
                        .max_stack_size(slot_index)
                        .min(item.max_stack_size());
                    if item.count > max {
                        // vanilla puts the slot's item back into the
                        // inventory (or drops it); the server's answer
                        // corrects us if this differs
                        let mut rest = inventory_item.clone();
                        let placed = rest.split(max.max(0) as u32);
                        (rest, placed)
                    } else {
                        (slot_item, inventory_item)
                    }
                };

                if let Some(slot) = self.menu_mut().slot_mut(slot_index) {
                    *slot = new_slot_item;
                }
                let target = if in_open_menu {
                    self.menu_mut().slot_mut(inventory_slot_index)
                } else {
                    self.inventory_menu.slot_mut(inventory_slot_index)
                };
                if let Some(target) = target {
                    *target = new_inventory_item;
                }
            }
            ClickOperation::Clone(CloneClick { slot }) => {
                if !player.has_infinite_materials || self.carried.is_present() {
                    return;
                }
                let Some(source_slot) = self.menu().slot(*slot as usize) else {
                    return;
                };
                let ItemStack::Present(source_item) = source_slot else {
                    return;
                };
                let mut new_carried = source_item.clone();
                new_carried.count = new_carried.max_stack_size();
                self.carried = ItemStack::Present(new_carried);
            }
            ClickOperation::Throw(c) => {
                if self.carried.is_present() {
                    return;
                }

                let (ThrowClick::Single { slot: slot_index }
                | ThrowClick::All { slot: slot_index }) = c;
                let slot_index = *slot_index as usize;

                let Some(slot_item) = self.menu().slot(slot_index) else {
                    return;
                };
                let dropping_count = match c {
                    ThrowClick::Single { .. } => 1,
                    ThrowClick::All { .. } => slot_item.count(),
                };

                // 1.21.4 doClick, THROW: slot.safeTake(count, MAX_VALUE). It
                // checks mayPickup and leaves the slot `Empty` when the last
                // item goes; a `Present` with a count of 0 must never stay
                // behind.
                let _dropping = self.try_remove(slot_index, dropping_count, i32::MAX, player);
                // player.drop(dropping, true);
            }
            ClickOperation::PickupAll(PickupAllClick {
                slot: source_slot_index,
                reversed,
            }) => {
                let source_slot_index = *source_slot_index as usize;

                let Some(source_slot) = self.menu().slot(source_slot_index) else {
                    return;
                };

                if self.carried.is_empty()
                    || (source_slot.is_present()
                        && self.menu().may_pickup(source_slot_index, player))
                {
                    return;
                }

                for round in 0..2 {
                    let len = self.menu().len();
                    for idx in 0..len {
                        let i = if *reversed { len - 1 - idx } else { idx };

                        // the carried stack grows as slots are collected, so
                        // the room left is read again for every slot
                        let ItemStack::Present(carried) = &self.carried else {
                            return;
                        };
                        let room = carried.max_stack_size().saturating_sub(carried.count);
                        if room <= 0 {
                            return;
                        }

                        let Some(checking_slot) = self.menu().slot(i) else {
                            continue;
                        };
                        let ItemStack::Present(checking_item) = checking_slot else {
                            continue;
                        };
                        if checking_item.is_empty()
                            || !can_item_quick_replace(checking_slot, &self.carried, true)
                            || !self.menu().may_pickup(i, player)
                            || !self.menu().can_take_item_for_pick_all(i)
                            // the first round leaves full stacks alone
                            || (round == 0
                                && checking_item.count == checking_item.max_stack_size())
                        {
                            continue;
                        }

                        // slot.safeTake(count, room): takes at most `room`
                        let checking_count = checking_item.count;
                        if let Some(taken) = self.try_remove(i, checking_count, room, player)
                            && let ItemStack::Present(carried) = &mut self.carried
                        {
                            carried.count = carried.count.saturating_add(taken.count());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn reset_quick_craft(&mut self) {
        self.quick_craft_status = QuickCraftStatusKind::Start;
        self.quick_craft_slots.clear();
    }

    /// Get the item in the player's hotbar that is currently being held in
    /// their main hand.
    pub fn held_item(&self) -> &ItemStack {
        self.get_equipment(EquipmentSlot::Mainhand)
            // selected_hotbar_slot is at most 8 (set_held_slot checks it) and
            // the menu that's used has 9 hotbar slots, but the field is
            // public, so a slot that doesn't exist holds nothing
            .unwrap_or(&ItemStack::Empty)
    }

    /// Pick an item in the tooltip of the bundle in `slot` of the open menu,
    /// like a `ServerboundBundleItemSelected` packet does (1.21.4
    /// `AbstractContainerMenu.setSelectedBundleItemIndex`). The next right
    /// click that takes an item out of that bundle takes this one instead of
    /// the first. `None`, an index that isn't in the bundle, or the index
    /// that's already picked clear the selection.
    ///
    /// Vanilla keeps the selection on the bundle itself. Here it's kept for
    /// the next click only, which is how the vanilla client uses it (it picks
    /// the item under the mouse and unpicks it when the mouse leaves).
    pub fn select_bundle_item(&mut self, slot: usize, index: Option<usize>) {
        let previous = self
            .selected_bundle_item
            .take()
            .filter(|selected| selected.slot == slot)
            .map(|selected| selected.index);
        let Some(index) = index.filter(|&index| Some(index) != previous) else {
            return;
        };
        let in_bundle = self
            .menu()
            .slot(slot)
            .and_then(ItemStack::as_present)
            .and_then(bundle_contents)
            .is_some_and(|contents| index < contents.items.len());
        if in_bundle {
            self.selected_bundle_item = Some(SelectedBundleItem { slot, index });
        }
    }

    /// 1.21.4 `AbstractContainerMenu.tryItemClickBehaviourOverride`: what
    /// bundles do instead of a normal left or right click, when one is clicked
    /// or is on the cursor. Returns whether the click was a bundle's.
    ///
    /// A left click puts the clicked stack into the carried bundle, or the
    /// carried stack into the clicked bundle. A right click takes a stack out
    /// of the carried bundle into an empty slot, or out of the clicked bundle
    /// (the `selected` one, else the first) onto an empty cursor.
    fn try_bundle_click(
        &mut self,
        slot: usize,
        is_left_click: bool,
        selected: Option<usize>,
        player: &ClickingPlayer,
    ) -> bool {
        let Some(slot_item) = self.menu().slot(slot).cloned() else {
            return false;
        };

        // BundleItem.overrideStackedOnOther: the carried bundle on the slot
        if let Some(mut contents) = self.carried.as_present().and_then(bundle_contents) {
            let handled = match (&slot_item, is_left_click) {
                (ItemStack::Present(item), true) if !item.is_empty() => {
                    // BundleContents.Mutable.tryTransfer
                    let room = contents.max_amount_to_add(item);
                    if let Some(mut taken) = self.try_remove(slot, item.count, room, player) {
                        contents.try_insert(&mut taken);
                    }
                    true
                }
                (slot_item, false) if slot_item.is_empty() => {
                    if let Some(removed) = contents.remove_one(None) {
                        let count = removed.count();
                        // what the slot doesn't take goes back in the bundle
                        let mut rest = self.safe_insert(slot, removed, count);
                        contents.try_insert(&mut rest);
                    }
                    true
                }
                _ => false,
            };
            if handled {
                if let Some(bundle) = self.carried.as_present_mut() {
                    bundle.set_component(contents);
                }
                return true;
            }
        }

        // BundleItem.overrideOtherStackedOnMe: the cursor on the clicked bundle
        let Some(mut contents) = slot_item.as_present().and_then(bundle_contents) else {
            return false;
        };
        // a left click with an empty cursor picks the bundle up, and a right
        // click with a stack swaps as usual
        if is_left_click == self.carried.is_empty() {
            return false;
        }
        if self.menu().allow_modification(slot, player) {
            if is_left_click {
                contents.try_insert(&mut self.carried);
            } else if let Some(removed) = contents.remove_one(selected) {
                self.carried = removed;
            }
        }
        if let Some(bundle) = self
            .menu_mut()
            .slot_mut(slot)
            .and_then(ItemStack::as_present_mut)
        {
            bundle.set_component(contents);
        }
        true
    }

    fn safe_insert(&mut self, slot: usize, src_item: ItemStack, take_count: i32) -> ItemStack {
        let ItemStack::Present(mut src_item) = src_item else {
            return src_item;
        };
        if !self.menu().may_place(slot, &src_item) {
            return src_item.into();
        }
        let slot_max_stack_size = self.menu().max_stack_size(slot);
        let Some(slot_item) = self.menu_mut().slot_mut(slot) else {
            return src_item.into();
        };

        let take_count = cmp::min(
            cmp::min(take_count, src_item.count),
            cmp::min(src_item.max_stack_size(), slot_max_stack_size) - slot_item.count(),
        );
        if take_count <= 0 {
            return src_item.into();
        }
        let take_count = take_count as u32;

        if slot_item.is_empty() {
            *slot_item = src_item.split(take_count).into();
        } else if let ItemStack::Present(slot_item) = slot_item
            && slot_item.is_same_item_and_components(&src_item)
        {
            src_item.count = src_item.count.saturating_sub(take_count as i32);
            slot_item.count = slot_item.count.saturating_add(take_count as i32);
        }

        src_item.into()
    }

    /// 1.21.4 `Slot.tryRemove`
    fn try_remove(
        &mut self,
        slot: usize,
        count: i32,
        limit: i32,
        player: &ClickingPlayer,
    ) -> Option<ItemStack> {
        if !self.menu().may_pickup(slot, player) {
            return None;
        }
        let mut slot_item = self.menu().slot(slot)?.clone();
        if !self.menu().allow_modification(slot, player) && limit < slot_item.count() {
            return None;
        }

        let count = count.min(limit);
        if count <= 0 {
            return None;
        }
        // 1.21.4 Slot.tryRemove -> Slot.remove -> Container.removeItem splits
        // the stack in the slot, so the slot keeps what's left (a partial
        // pickup, like a right click on a stack, takes half and leaves half).
        let removed = slot_item.split(count as u32);
        slot_item.update_empty();
        // network-safe: read from this index above
        *self.menu_mut().slot_mut(slot).unwrap() = slot_item;

        Some(removed)
    }

    /// Get the item at the given equipment slot, or `None` if the inventory
    /// can't contain that slot.
    pub fn get_equipment(&self, equipment_slot: EquipmentSlot) -> Option<&ItemStack> {
        let player = self.inventory_menu.as_player();
        let item = match equipment_slot {
            EquipmentSlot::Mainhand => {
                // a menu without the player's slots (a lectern) doesn't show
                // the hotbar, which is still in the inventory menu
                let menu = Some(self.menu())
                    .filter(|menu| menu.has_player_inventory())
                    .unwrap_or(&self.inventory_menu);
                let main_hand_slot_idx =
                    *menu.hotbar_slots_range().start() + self.selected_hotbar_slot as usize;
                menu.slot(main_hand_slot_idx)?
            }
            EquipmentSlot::Offhand => &player.offhand,
            EquipmentSlot::Feet => &player.armor[3], // network-safe: fixed array
            EquipmentSlot::Legs => &player.armor[2], // network-safe: fixed array
            EquipmentSlot::Chest => &player.armor[1], // network-safe: fixed array
            EquipmentSlot::Head => &player.armor[0], // network-safe: fixed array
            EquipmentSlot::Body => {
                // TODO: when riding entities is implemented, mount/horse
                // inventories should be implemented too. note that horse
                // inventories aren't a normal menu (they're not in MenuKind),
                // maybe they should be a separate field in `Inventory`?
                return None;
            }
        };
        Some(item)
    }

    pub fn has_leather_boots(&self) -> bool {
        self.get_equipment(EquipmentSlot::Feet)
            .is_some_and(|stack| stack.kind() == ItemKind::LeatherBoots)
    }
}

/// The player that vanilla passes to a click, from what we know about ours.
///
/// The game mode isn't here, so the `instabuild` ability stands in for
/// creative mode (the server sets them together).
fn clicking_player<'a>(
    player_abilities: &PlayerAbilities,
    registries: Option<&'a RegistryHolder>,
) -> ClickingPlayer<'a> {
    ClickingPlayer {
        creative: player_abilities.instant_break,
        has_infinite_materials: player_abilities.instant_break,
        registries,
    }
}

fn can_item_quick_replace(
    target_slot: &ItemStack,
    item: &ItemStack,
    ignore_item_count: bool,
) -> bool {
    if target_slot.is_empty() {
        return true;
    }
    let ItemStack::Present(target_slot) = target_slot else {
        return false;
    };
    let ItemStack::Present(item) = item else {
        return false;
    };

    if !item.is_same_item_and_components(target_slot) {
        return false;
    }
    let count = target_slot
        .count
        .saturating_add(if ignore_item_count { 0 } else { item.count });
    count <= item.max_stack_size()
}

impl Default for Inventory {
    fn default() -> Self {
        Inventory {
            inventory_menu: Box::new(Menu::Player(azalea_inventory::Player::default())),
            id: 0,
            container_menu: None,
            container_menu_title: None,
            carried: ItemStack::Empty,
            state_id: 0,
            inventory_menu_state_id: 0,
            quick_craft_status: QuickCraftStatusKind::Start,
            quick_craft_kind: QuickCraftKind::Middle,
            quick_craft_slots: HashSet::new(),
            selected_hotbar_slot: 0,
            selected_bundle_item: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use azalea_inventory::{
        SlotList,
        components::{BundleContents, MaxStackSize},
        operations::{QuickCraftClick, SwapClick},
    };
    use azalea_registry::builtin::{ItemKind, MenuKind};

    use super::*;

    /// The menus and the title live behind boxes (upstream 6d7adbc3): every
    /// client's component held two inline `Menu`s of 1,440 bytes, sized by
    /// the largest variant, though the container menu is `None` most of the
    /// time (3,064 bytes in all; 104 boxed).
    #[test]
    fn inventory_keeps_its_menus_boxed() {
        let size = size_of::<Inventory>();
        assert!(
            size <= 192,
            "Inventory is {size} bytes (Menu is {})",
            size_of::<Menu>()
        );
    }

    #[test]
    fn test_simulate_shift_click_in_crafting_table() {
        let spruce_planks = ItemStack::new(ItemKind::SprucePlanks, 4);

        let mut inventory = Inventory {
            inventory_menu: Box::new(Menu::Player(azalea_inventory::Player::default())),
            id: 1,
            container_menu: Some(Box::new(Menu::Crafting {
                result: spruce_planks.clone(),
                // simulate_click won't delete the items from here
                grid: SlotList::default(),
                player: SlotList::default(),
            })),
            container_menu_title: None,
            carried: ItemStack::Empty,
            state_id: 0,
            inventory_menu_state_id: 0,
            quick_craft_status: QuickCraftStatusKind::Start,
            quick_craft_kind: QuickCraftKind::Middle,
            quick_craft_slots: HashSet::new(),
            selected_hotbar_slot: 0,
            selected_bundle_item: None,
        };

        inventory.simulate_click(
            &ClickOperation::QuickMove(QuickMoveClick::Left { slot: 0 }),
            &PlayerAbilities::default(),
        );

        // 1.21.4 CraftingMenu.quickMoveStack: the result goes to the player's
        // slots last slot first (moveItemStackTo(stack, 10, 46, true)), so it
        // lands at the end of the hotbar
        let new_slots = inventory.menu().slots();
        assert_eq!(&new_slots[0], &ItemStack::Empty);
        assert_eq!(
            &new_slots[*Menu::CRAFTING_PLAYER_SLOTS.end()],
            &spruce_planks
        );
        assert_eq!(
            &new_slots[*Menu::CRAFTING_PLAYER_SLOTS.start()],
            &ItemStack::Empty
        );
    }

    fn with_shulker(contents: &[(usize, ItemStack)], player: &[(usize, ItemStack)]) -> Inventory {
        let items: Vec<_> = contents.iter().chain(player.iter()).cloned().collect();
        with_menu(MenuKind::ShulkerBox, &items)
    }

    /// An inventory with a container of the given kind open, and the given
    /// items in the slots of its menu.
    fn with_menu(kind: MenuKind, items: &[(usize, ItemStack)]) -> Inventory {
        let mut menu = Menu::from_kind(kind);
        for (i, item) in items {
            *menu.slot_mut(*i).unwrap() = item.clone();
        }
        Inventory {
            id: 1,
            container_menu: Some(Box::new(menu)),
            ..Inventory::default()
        }
    }

    fn click(inventory: &mut Inventory, operation: impl Into<ClickOperation>) {
        inventory.simulate_click(&operation.into(), &PlayerAbilities::default());
    }

    fn left(slot: u16) -> PickupClick {
        PickupClick::Left { slot: Some(slot) }
    }

    fn right(slot: u16) -> PickupClick {
        PickupClick::Right { slot: Some(slot) }
    }

    fn bundle_with(items: &[ItemStack]) -> ItemStack {
        ItemStack::new(ItemKind::Bundle, 1).with_component(BundleContents {
            items: items.to_vec(),
        })
    }

    fn bundled(item: &ItemStack) -> Vec<ItemStack> {
        item.get_component::<BundleContents>()
            .map(|contents| contents.items.clone())
            .unwrap_or_default()
    }

    // 1.21.4 doClick, QUICK_MOVE: quickMoveStack is called again while it
    // returns the item that's still in the slot. CraftingMenu moves into the
    // grid on the first call and to the hotbar on the second.
    #[test]
    fn test_shift_click_repeats_while_the_stack_moves() {
        let mut items: Vec<_> = Menu::CRAFTING_GRID_SLOTS
            .map(|slot| (slot, ItemStack::new(ItemKind::Cobblestone, 64)))
            .collect();
        items[0].1 = ItemStack::new(ItemKind::OakPlanks, 63);
        items.push((10, ItemStack::new(ItemKind::OakPlanks, 10)));
        let mut inventory = with_menu(MenuKind::Crafting, &items);

        click(&mut inventory, QuickMoveClick::Left { slot: 10 });
        let slots = inventory.menu().slots();
        assert_eq!(slots[1], ItemStack::new(ItemKind::OakPlanks, 64));
        assert_eq!(slots[10], ItemStack::Empty);
        assert_eq!(slots[37], ItemStack::new(ItemKind::OakPlanks, 9));

        // BrewingStandMenu: a bottle a slot, one call each
        let mut inventory = with_menu(
            MenuKind::BrewingStand,
            &[(5, ItemStack::new(ItemKind::GlassBottle, 5))],
        );
        click(&mut inventory, QuickMoveClick::Left { slot: 5 });
        let slots = inventory.menu().slots();
        for bottle in &slots[0..3] {
            assert_eq!(*bottle, ItemStack::new(ItemKind::GlassBottle, 1));
        }
        assert_eq!(slots[5], ItemStack::new(ItemKind::GlassBottle, 2));
    }

    // 1.21.4 BundleItem.overrideStackedOnOther: a left click with a bundle on
    // a stack takes what fits of it, a right click on an empty slot puts the
    // first stack of the bundle there
    #[test]
    fn test_carried_bundle_takes_from_and_gives_to_slots() {
        let mut inventory = with_shulker(&[(0, ItemStack::new(ItemKind::Stone, 10))], &[]);
        inventory.carried = ItemStack::new(ItemKind::Bundle, 1);

        click(&mut inventory, left(0));
        assert_eq!(inventory.menu().slot(0), Some(&ItemStack::Empty));
        assert_eq!(inventory.carried.kind(), ItemKind::Bundle);
        assert_eq!(
            bundled(&inventory.carried),
            vec![ItemStack::new(ItemKind::Stone, 10)]
        );

        // a right click on a stack is no bundle click (the two swap)
        *inventory.menu_mut().slot_mut(1).unwrap() = ItemStack::new(ItemKind::Dirt, 1);
        click(&mut inventory, right(1));
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::Dirt, 1));
        click(&mut inventory, right(1));
        assert_eq!(inventory.carried.kind(), ItemKind::Bundle);
        // and neither is a left click on an empty slot (the bundle is put
        // down)
        click(&mut inventory, left(2));
        assert_eq!(inventory.carried, ItemStack::Empty);
        click(&mut inventory, left(2));

        click(&mut inventory, right(3));
        assert_eq!(
            inventory.menu().slot(3),
            Some(&ItemStack::new(ItemKind::Stone, 10))
        );
        // an emptied bundle is the same item as a new one
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::Bundle, 1));
        // with nothing in it, a right click on an empty slot still isn't a
        // normal click
        click(&mut inventory, right(4));
        assert_eq!(inventory.menu().slot(4), Some(&ItemStack::Empty));
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::Bundle, 1));
    }

    // BundleContents.Mutable.tryTransfer: only what fits leaves the slot, and
    // an item that can't be in a bundle stays
    #[test]
    fn test_carried_bundle_takes_only_what_fits() {
        let mut inventory = with_shulker(
            &[(0, ItemStack::new(ItemKind::Stone, 10))],
            &[(27, ItemStack::new(ItemKind::RedShulkerBox, 1))],
        );
        inventory.carried = bundle_with(&[ItemStack::new(ItemKind::Stone, 60)]);

        click(&mut inventory, left(0));
        assert_eq!(
            inventory.menu().slot(0),
            Some(&ItemStack::new(ItemKind::Stone, 6))
        );
        assert_eq!(
            bundled(&inventory.carried),
            vec![ItemStack::new(ItemKind::Stone, 64)]
        );

        // full: nothing moves, and the click isn't a swap either
        click(&mut inventory, left(0));
        assert_eq!(
            inventory.menu().slot(0),
            Some(&ItemStack::new(ItemKind::Stone, 6))
        );
        assert_eq!(inventory.carried.kind(), ItemKind::Bundle);

        inventory.carried = ItemStack::new(ItemKind::Bundle, 1);
        click(&mut inventory, left(27));
        assert_eq!(
            inventory.menu().slot(27),
            Some(&ItemStack::new(ItemKind::RedShulkerBox, 1))
        );
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::Bundle, 1));

        // a slot that doesn't take the stack keeps the bundle whole (a
        // shulker box's slots take no shulker boxes)
        inventory.carried = bundle_with(&[ItemStack::new(ItemKind::RedShulkerBox, 1)]);
        click(&mut inventory, right(1));
        assert_eq!(inventory.menu().slot(1), Some(&ItemStack::Empty));
        assert_eq!(inventory.carried.kind(), ItemKind::Bundle);
    }

    // 1.21.4 BundleItem.overrideOtherStackedOnMe: a left click with a stack on
    // a bundle puts what fits in it, a right click with an empty cursor takes
    // a stack out of it
    #[test]
    fn test_clicked_bundle_takes_and_gives_the_cursor_stack() {
        let mut inventory = with_shulker(&[(0, ItemStack::new(ItemKind::Bundle, 1))], &[]);

        inventory.carried = ItemStack::new(ItemKind::Dirt, 20);
        click(&mut inventory, left(0));
        assert_eq!(inventory.carried, ItemStack::Empty);
        inventory.carried = ItemStack::new(ItemKind::Stone, 64);
        click(&mut inventory, left(0));
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::Stone, 20));
        let slot = inventory.menu().slot(0).unwrap().clone();
        assert_eq!(slot.kind(), ItemKind::Bundle);
        // the newest stack is first
        assert_eq!(
            bundled(&slot),
            vec![
                ItemStack::new(ItemKind::Stone, 44),
                ItemStack::new(ItemKind::Dirt, 20)
            ]
        );

        // a right click with a stack isn't a bundle click
        click(&mut inventory, right(0));
        assert_eq!(inventory.carried.kind(), ItemKind::Bundle);
        click(&mut inventory, right(0));
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::Stone, 20));
        inventory.carried = ItemStack::Empty;

        click(&mut inventory, right(0));
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::Stone, 44));
        inventory.carried = ItemStack::Empty;
        click(&mut inventory, right(0));
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::Dirt, 20));
        assert_eq!(
            inventory.menu().slot(0),
            Some(&ItemStack::new(ItemKind::Bundle, 1))
        );

        // a left click with an empty cursor picks the bundle up
        inventory.carried = ItemStack::Empty;
        click(&mut inventory, left(0));
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::Bundle, 1));
        assert_eq!(inventory.menu().slot(0), Some(&ItemStack::Empty));
    }

    // AbstractContainerMenu.setSelectedBundleItemIndex and
    // BundleContents.Mutable.removeOne
    #[test]
    fn test_selected_bundle_item_is_the_one_taken_out() {
        let dirt = ItemStack::new(ItemKind::Dirt, 8);
        let stone = ItemStack::new(ItemKind::Stone, 8);
        let sand = ItemStack::new(ItemKind::Sand, 8);
        let bundle = bundle_with(&[dirt.clone(), stone.clone(), sand.clone()]);
        let mut inventory = with_shulker(&[(0, bundle), (1, dirt.clone())], &[]);

        inventory.select_bundle_item(0, Some(1));
        assert_eq!(
            inventory.selected_bundle_item,
            Some(SelectedBundleItem { slot: 0, index: 1 })
        );
        click(&mut inventory, right(0));
        assert_eq!(inventory.carried, stone);
        assert_eq!(inventory.selected_bundle_item, None);
        assert_eq!(
            bundled(inventory.menu().slot(0).unwrap()),
            vec![dirt.clone(), sand.clone()]
        );

        // picking the same index again, an index past the end, no index, or
        // a slot without a bundle is no selection
        inventory.select_bundle_item(0, Some(1));
        inventory.select_bundle_item(0, Some(1));
        assert_eq!(inventory.selected_bundle_item, None);
        inventory.select_bundle_item(0, Some(2));
        assert_eq!(inventory.selected_bundle_item, None);
        inventory.select_bundle_item(1, Some(0));
        assert_eq!(inventory.selected_bundle_item, None);
        inventory.select_bundle_item(500, Some(0));
        assert_eq!(inventory.selected_bundle_item, None);
        inventory.select_bundle_item(0, Some(1));
        inventory.select_bundle_item(0, None);
        assert_eq!(inventory.selected_bundle_item, None);

        // the selection is for the next click, whatever it is
        inventory.select_bundle_item(0, Some(1));
        inventory.carried = ItemStack::Empty;
        click(&mut inventory, left(5));
        assert_eq!(inventory.selected_bundle_item, None);
        click(&mut inventory, right(0));
        assert_eq!(inventory.carried, dirt);
    }

    /// Registries where enchantment 0 has the `prevent_armor_change` effect
    /// (Curse of Binding in vanilla's data).
    fn registries_with_binding_curse() -> RegistryHolder {
        use azalea_registry::identifier::Identifier;
        use simdnbt::owned::NbtCompound;

        let mut registries = RegistryHolder::default();
        registries.append(
            &Identifier::new("minecraft:enchantment"),
            &[(
                Identifier::new("minecraft:binding_curse"),
                Some(NbtCompound::from_values(vec![(
                    "effects".into(),
                    NbtCompound::from_values(vec![(
                        "minecraft:prevent_armor_change".into(),
                        NbtCompound::new().into(),
                    )])
                    .into(),
                )])),
            )],
        );
        registries
    }

    // 1.21.4 ArmorSlot.mayPickup: worn armor with Curse of Binding stays on
    // unless the player is in creative mode
    #[test]
    fn test_cursed_armor_cannot_be_taken_off() {
        use azalea_inventory::components::Enchantments;
        use azalea_registry::{DataRegistry, data::Enchantment};

        let registries = registries_with_binding_curse();
        let mut enchantments = Enchantments::new();
        enchantments.levels.insert(Enchantment::new_raw(0), 1);
        let cursed = ItemStack::new(ItemKind::IronHelmet, 1).with_component(enchantments);
        let worn = || {
            let mut inventory = Inventory::default();
            *inventory.menu_mut().slot_mut(5).unwrap() = cursed.clone();
            inventory
        };
        let survival = PlayerAbilities::default();
        let creative = PlayerAbilities {
            instant_break: true,
            ..Default::default()
        };

        let clicks: [ClickOperation; 5] = [
            left(5).into(),
            right(5).into(),
            QuickMoveClick::Left { slot: 5 }.into(),
            SwapClick {
                source_slot: 5,
                target_slot: 0,
            }
            .into(),
            ThrowClick::All { slot: 5 }.into(),
        ];
        for operation in &clicks {
            let mut inventory = worn();
            inventory.simulate_click_with_registries(operation, &survival, &registries);
            assert_eq!(inventory.menu().slot(5), Some(&cursed), "{operation:?}");
            assert_eq!(inventory.carried, ItemStack::Empty, "{operation:?}");

            // a creative player takes it off
            let mut inventory = worn();
            inventory.simulate_click_with_registries(operation, &creative, &registries);
            assert_eq!(
                inventory.menu().slot(5),
                Some(&ItemStack::Empty),
                "{operation:?}"
            );

            // and so does a click that doesn't know the enchantments
            let mut inventory = worn();
            inventory.simulate_click(operation, &survival);
            assert_eq!(
                inventory.menu().slot(5),
                Some(&ItemStack::Empty),
                "{operation:?}"
            );
        }

        // a double click doesn't collect it either
        let mut inventory = worn();
        inventory.carried = cursed.clone().with_component(MaxStackSize { count: 64 });
        *inventory.menu_mut().slot_mut(5).unwrap() = inventory.carried.clone();
        inventory.simulate_click_with_registries(
            &PickupAllClick {
                slot: 20,
                reversed: false,
            }
            .into(),
            &survival,
            &registries,
        );
        assert_eq!(inventory.carried.count(), 1);
        assert!(inventory.menu().slot(5).unwrap().is_present());

        // putting cursed armor on is allowed
        let mut inventory = Inventory {
            carried: cursed.clone(),
            ..Inventory::default()
        };
        inventory.simulate_click_with_registries(&left(5).into(), &survival, &registries);
        assert_eq!(inventory.menu().slot(5), Some(&cursed));
    }

    // 1.21.4 LecternMenu has no player slots: the hotbar and the held item are
    // the inventory menu's
    #[test]
    fn test_lectern_keeps_the_player_inventory_in_the_inventory_menu() {
        let sword = ItemStack::new(ItemKind::IronSword, 1);
        let book = ItemStack::new(ItemKind::WritableBook, 1);
        let mut inventory = with_menu(MenuKind::Lectern, &[(0, book.clone())]);
        inventory.selected_hotbar_slot = 2;
        inventory.set_inventory_menu_slot(38, sword.clone());

        // the open menu is untouched by an update of the inventory
        assert_eq!(inventory.menu().slots(), vec![book.clone()]);
        assert_eq!(inventory.inventory_menu.slot(38), Some(&sword));
        assert_eq!(inventory.held_item(), &sword);
        assert_eq!(
            inventory.get_equipment(EquipmentSlot::Mainhand),
            Some(&sword)
        );

        // the number keys swap with the hotbar of the inventory menu
        click(
            &mut inventory,
            SwapClick {
                source_slot: 0,
                target_slot: 2,
            },
        );
        assert_eq!(inventory.menu().slots(), vec![sword]);
        assert_eq!(inventory.inventory_menu.slot(38), Some(&book));
        assert_eq!(inventory.held_item(), &book);

        // a shift click on the book does nothing
        click(&mut inventory, QuickMoveClick::Left { slot: 0 });
        assert_eq!(inventory.menu().slots().len(), 1);
        assert!(inventory.menu().slot(0).unwrap().is_present());

        // with a menu that has the player's slots, the held item is the
        // menu's
        let mut inventory = with_shulker(&[], &[(54 + 2, ItemStack::new(ItemKind::Stick, 1))]);
        inventory.selected_hotbar_slot = 2;
        assert_eq!(inventory.held_item(), &ItemStack::new(ItemKind::Stick, 1));
        // a hotbar slot that doesn't exist holds nothing
        inventory.selected_hotbar_slot = 200;
        assert_eq!(inventory.held_item(), &ItemStack::Empty);
    }

    // doClick, QUICK_CRAFT: `slot.mayPlace(carried)` and
    // `slot.getMaxStackSize(carried)` decide what a drag can do (canDragTo is
    // always true): nothing in a disabled crafter slot or a result, one
    // payment item in a beacon
    #[test]
    fn test_drag_skips_slots_that_refuse_the_item() {
        let mut inventory = with_menu(MenuKind::Crafter3x3, &[]);
        inventory.menu_mut().set_data(1, 1);
        inventory.carried = ItemStack::new(ItemKind::Stone, 9);
        quick_craft_drag(
            &mut inventory,
            QuickCraftKind::Left,
            &[0, 1, Menu::CRAFTER3X3_RESULT_SLOT as u16, 9],
            &PlayerAbilities::default(),
        );
        let slots = inventory.menu().slots();
        // 9 stone over the 2 slots that took part
        assert_eq!(slots[0], ItemStack::new(ItemKind::Stone, 4));
        assert_eq!(slots[1], ItemStack::Empty);
        assert_eq!(slots[Menu::CRAFTER3X3_RESULT_SLOT], ItemStack::Empty);
        assert_eq!(slots[9], ItemStack::new(ItemKind::Stone, 4));
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::Stone, 1));

        let mut inventory = with_menu(MenuKind::Beacon, &[]);
        inventory.carried = ItemStack::new(ItemKind::Emerald, 10);
        quick_craft_drag(
            &mut inventory,
            QuickCraftKind::Left,
            &[Menu::BEACON_PAYMENT_SLOT as u16, 1],
            &PlayerAbilities::default(),
        );
        let slots = inventory.menu().slots();
        assert_eq!(
            slots[Menu::BEACON_PAYMENT_SLOT],
            ItemStack::new(ItemKind::Emerald, 1)
        );
        assert_eq!(slots[1], ItemStack::new(ItemKind::Emerald, 5));
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::Emerald, 4));

        let mut inventory = with_menu(MenuKind::Beacon, &[]);
        inventory.carried = ItemStack::new(ItemKind::Stone, 10);
        quick_craft_drag(
            &mut inventory,
            QuickCraftKind::Left,
            &[Menu::BEACON_PAYMENT_SLOT as u16, 1, 2],
            &PlayerAbilities::default(),
        );
        let slots = inventory.menu().slots();
        assert_eq!(slots[Menu::BEACON_PAYMENT_SLOT], ItemStack::Empty);
        assert_eq!(slots[1], ItemStack::new(ItemKind::Stone, 5));
        assert_eq!(slots[2], ItemStack::new(ItemKind::Stone, 5));
    }

    // 1.21.4 NonInteractiveResultSlot: the preview of a crafter's result can't
    // be clicked out of it
    #[test]
    fn test_crafter_result_cannot_be_taken() {
        let planks = ItemStack::new(ItemKind::OakPlanks, 4);
        let result = Menu::CRAFTER3X3_RESULT_SLOT as u16;
        let clicks: [ClickOperation; 5] = [
            left(result).into(),
            right(result).into(),
            QuickMoveClick::Left { slot: result }.into(),
            SwapClick {
                source_slot: result,
                target_slot: 0,
            }
            .into(),
            ThrowClick::All { slot: result }.into(),
        ];
        for operation in clicks {
            let mut inventory = with_menu(MenuKind::Crafter3x3, &[(45, planks.clone())]);
            click(&mut inventory, operation.clone());
            assert_eq!(inventory.menu().slot(45), Some(&planks), "{operation:?}");
            assert_eq!(inventory.carried, ItemStack::Empty, "{operation:?}");
            assert_eq!(inventory.menu().slot(9), Some(&ItemStack::Empty));
        }

        // and a double click doesn't collect it
        let mut inventory = with_menu(MenuKind::Crafter3x3, &[(45, planks.clone())]);
        inventory.carried = ItemStack::new(ItemKind::OakPlanks, 1);
        click(
            &mut inventory,
            PickupAllClick {
                slot: 20,
                reversed: false,
            },
        );
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::OakPlanks, 1));
        assert_eq!(inventory.menu().slot(45), Some(&planks));
    }

    // 1.21.4 Slot.tryRemove: a right click takes half and leaves the rest
    #[test]
    fn test_right_click_picks_up_half() {
        let mut inventory = with_shulker(&[(0, ItemStack::new(ItemKind::Cobblestone, 10))], &[]);
        inventory.simulate_click(
            &ClickOperation::Pickup(PickupClick::Right { slot: Some(0) }),
            &PlayerAbilities::default(),
        );
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::Cobblestone, 5));
        assert_eq!(
            inventory.menu().slot(0),
            Some(&ItemStack::new(ItemKind::Cobblestone, 5))
        );
    }

    // 1.21.4 ShulkerBoxMenu.quickMoveStack: contents go to the player inventory
    // last slot first (the end of the hotbar)
    #[test]
    fn test_shift_click_from_shulker_fills_hotbar_end_first() {
        let mut inventory = with_shulker(&[(0, ItemStack::new(ItemKind::Elytra, 1))], &[]);
        inventory.simulate_click(
            &ClickOperation::QuickMove(QuickMoveClick::Left { slot: 0 }),
            &PlayerAbilities::default(),
        );
        let slots = inventory.menu().slots();
        assert_eq!(slots[0], ItemStack::Empty);
        assert_eq!(slots[62], ItemStack::new(ItemKind::Elytra, 1));
    }

    // AbstractContainerMenu.moveItemStackTo merges into a partial stack
    #[test]
    fn test_shift_click_into_shulker_merges() {
        let mut inventory = with_shulker(
            &[(5, ItemStack::new(ItemKind::Obsidian, 1))],
            &[(62, ItemStack::new(ItemKind::Obsidian, 31))],
        );
        inventory.simulate_click(
            &ClickOperation::QuickMove(QuickMoveClick::Left { slot: 62 }),
            &PlayerAbilities::default(),
        );
        let slots = inventory.menu().slots();
        assert_eq!(slots[5], ItemStack::new(ItemKind::Obsidian, 32));
        assert_eq!(slots[62], ItemStack::Empty);
        assert_eq!(slots[0], ItemStack::Empty);
    }

    // 1.21.4 doClick SWAP: the button is a player inventory index (40 is the
    // offhand), swapped with the clicked slot; nothing is duplicated
    #[test]
    fn test_quick_craft_middle_end_distributes() {
        use azalea_inventory::operations::QuickCraftClick;

        let mut inventory = with_shulker(
            &[
                (0, ItemStack::new(ItemKind::Stone, 5)),
                (1, ItemStack::new(ItemKind::Stone, 5)),
            ],
            &[],
        );
        inventory.carried = ItemStack::new(ItemKind::Stone, 10);
        let abilities = PlayerAbilities {
            instant_break: true,
            ..PlayerAbilities::default()
        };
        for status in [
            QuickCraftStatus::Start,
            QuickCraftStatus::Add { slot: 0 },
            QuickCraftStatus::Add { slot: 1 },
            QuickCraftStatus::End,
        ] {
            inventory.simulate_click(
                &ClickOperation::QuickCraft(QuickCraftClick {
                    kind: QuickCraftKind::Middle,
                    status,
                }),
                &abilities,
            );
        }
        let slots = inventory.menu().slots();
        assert_eq!(slots[0], ItemStack::new(ItemKind::Stone, 64));
        assert_eq!(slots[1], ItemStack::new(ItemKind::Stone, 64));
        assert_eq!(inventory.quick_craft_status, QuickCraftStatusKind::Start);
    }

    fn quick_craft_drag(
        inventory: &mut Inventory,
        kind: QuickCraftKind,
        slots: &[u16],
        abilities: &PlayerAbilities,
    ) {
        let mut statuses = vec![QuickCraftStatus::Start];
        statuses.extend(
            slots
                .iter()
                .map(|slot| QuickCraftStatus::Add { slot: *slot }),
        );
        statuses.push(QuickCraftStatus::End);
        for status in statuses {
            inventory.simulate_click(
                &ClickOperation::QuickCraft(QuickCraftClick {
                    kind: kind.clone(),
                    status,
                }),
                abilities,
            );
        }
    }

    #[test]
    fn test_quick_craft_left_drag_over_empty_slots() {
        let mut inventory = with_shulker(&[], &[]);
        inventory.carried = ItemStack::new(ItemKind::Stone, 11);
        quick_craft_drag(
            &mut inventory,
            QuickCraftKind::Left,
            &[0, 1],
            &PlayerAbilities::default(),
        );
        let slots = inventory.menu().slots();
        assert_eq!(slots[0], ItemStack::new(ItemKind::Stone, 5));
        assert_eq!(slots[1], ItemStack::new(ItemKind::Stone, 5));
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::Stone, 1));
        assert_eq!(inventory.quick_craft_status, QuickCraftStatusKind::Start);
    }

    #[test]
    fn test_quick_craft_right_drag_over_empty_slots() {
        let mut inventory = with_shulker(&[], &[]);
        inventory.carried = ItemStack::new(ItemKind::Stone, 3);
        quick_craft_drag(
            &mut inventory,
            QuickCraftKind::Right,
            &[0, 1, 2],
            &PlayerAbilities::default(),
        );
        let slots = inventory.menu().slots();
        assert_eq!(slots[0], ItemStack::new(ItemKind::Stone, 1));
        assert_eq!(slots[1], ItemStack::new(ItemKind::Stone, 1));
        assert_eq!(slots[2], ItemStack::new(ItemKind::Stone, 1));
        assert_eq!(inventory.carried, ItemStack::Empty);
        assert_eq!(inventory.quick_craft_status, QuickCraftStatusKind::Start);
    }

    #[test]
    fn test_quick_craft_single_slot_drag() {
        let mut inventory = with_shulker(&[], &[]);
        inventory.carried = ItemStack::new(ItemKind::Stone, 10);
        quick_craft_drag(
            &mut inventory,
            QuickCraftKind::Right,
            &[0],
            &PlayerAbilities::default(),
        );
        assert_eq!(
            inventory.menu().slot(0),
            Some(&ItemStack::new(ItemKind::Stone, 1))
        );
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::Stone, 9));

        let mut inventory = with_shulker(&[], &[]);
        inventory.carried = ItemStack::new(ItemKind::Stone, 10);
        quick_craft_drag(
            &mut inventory,
            QuickCraftKind::Left,
            &[0],
            &PlayerAbilities::default(),
        );
        assert_eq!(
            inventory.menu().slot(0),
            Some(&ItemStack::new(ItemKind::Stone, 10))
        );
        assert_eq!(inventory.carried, ItemStack::Empty);

        let mut inventory = with_shulker(&[], &[]);
        inventory.carried = ItemStack::new(ItemKind::Stone, 10);
        let abilities = PlayerAbilities {
            instant_break: true,
            ..PlayerAbilities::default()
        };
        quick_craft_drag(&mut inventory, QuickCraftKind::Middle, &[0], &abilities);
        assert_eq!(inventory.menu().slot(0), Some(&ItemStack::Empty));
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::Stone, 10));
    }

    #[test]
    fn test_quick_craft_drag_skips_different_item_slot() {
        let mut inventory = with_shulker(&[(1, ItemStack::new(ItemKind::Dirt, 3))], &[]);
        inventory.carried = ItemStack::new(ItemKind::Stone, 10);
        quick_craft_drag(
            &mut inventory,
            QuickCraftKind::Left,
            &[0, 1, 2],
            &PlayerAbilities::default(),
        );
        let slots = inventory.menu().slots();
        assert_eq!(slots[0], ItemStack::new(ItemKind::Stone, 5));
        assert_eq!(slots[1], ItemStack::new(ItemKind::Dirt, 3));
        assert_eq!(slots[2], ItemStack::new(ItemKind::Stone, 5));
        assert_eq!(inventory.carried, ItemStack::Empty);
        assert_eq!(inventory.quick_craft_status, QuickCraftStatusKind::Start);
    }

    #[test]
    fn test_swap_to_offhand_in_inventory_menu() {
        let mut inventory = Inventory::default();
        *inventory.inventory_menu.slot_mut(20).unwrap() =
            ItemStack::new(ItemKind::TotemOfUndying, 1);
        *inventory.inventory_menu.slot_mut(45).unwrap() = ItemStack::new(ItemKind::Dirt, 3);
        inventory.simulate_click(
            &ClickOperation::Swap(SwapClick {
                source_slot: 20,
                target_slot: 40,
            }),
            &PlayerAbilities::default(),
        );
        let slots = inventory.menu().slots();
        assert_eq!(slots[45], ItemStack::new(ItemKind::TotemOfUndying, 1));
        assert_eq!(slots[20], ItemStack::new(ItemKind::Dirt, 3));

        // into an empty hotbar slot: moved, not copied
        inventory.simulate_click(
            &ClickOperation::Swap(SwapClick {
                source_slot: 45,
                target_slot: 2,
            }),
            &PlayerAbilities::default(),
        );
        let slots = inventory.menu().slots();
        assert_eq!(slots[38], ItemStack::new(ItemKind::TotemOfUndying, 1));
        assert_eq!(slots[45], ItemStack::Empty);

        // a button that isn't a hotbar index or the offhand does nothing
        let before = inventory.menu().slots();
        inventory.simulate_click(
            &ClickOperation::Swap(SwapClick {
                source_slot: 20,
                target_slot: 12,
            }),
            &PlayerAbilities::default(),
        );
        assert_eq!(inventory.menu().slots(), before);
    }

    #[test]
    fn test_swap_with_container_open() {
        let mut inventory = with_shulker(
            &[(3, ItemStack::new(ItemKind::TotemOfUndying, 1))],
            // hotbar 0 of the shulker menu
            &[(54, ItemStack::new(ItemKind::Stone, 64))],
        );
        inventory.simulate_click(
            &ClickOperation::Swap(SwapClick {
                source_slot: 3,
                target_slot: 0,
            }),
            &PlayerAbilities::default(),
        );
        let slots = inventory.menu().slots();
        assert_eq!(slots[3], ItemStack::new(ItemKind::Stone, 64));
        assert_eq!(slots[54], ItemStack::new(ItemKind::TotemOfUndying, 1));
        // the offhand isn't in the shulker menu: it's the inventory menu's
        inventory.simulate_click(
            &ClickOperation::Swap(SwapClick {
                source_slot: 54,
                target_slot: 40,
            }),
            &PlayerAbilities::default(),
        );
        assert_eq!(inventory.menu().slots()[54], ItemStack::Empty);
        assert_eq!(
            inventory.inventory_menu.slots()[45],
            ItemStack::new(ItemKind::TotemOfUndying, 1)
        );
    }

    // 1.21.4 Inventory.setItem (ClientboundSetPlayerInventory): items 0..36
    // (hotbar first), armor 36..40 (feet first), offhand 40
    #[test]
    fn test_set_player_inventory_item_slots() {
        let mut inventory = Inventory::default();
        let cases = [
            (0, 36),
            (8, 44),
            (9, 9),
            (35, 35),
            (36, 8),
            (39, 5),
            (40, 45),
        ];
        for (i, (index, menu_slot)) in cases.into_iter().enumerate() {
            let item = ItemStack::new(ItemKind::Stone, i as i32 + 1);
            assert_eq!(
                inventory.set_player_inventory_item(index, item.clone()),
                Some(menu_slot)
            );
            assert_eq!(inventory.inventory_menu.slot(menu_slot), Some(&item));
        }
        let player = inventory.inventory_menu.as_player();
        assert_eq!(player.armor[3], ItemStack::new(ItemKind::Stone, 5), "feet");
        assert_eq!(player.armor[0], ItemStack::new(ItemKind::Stone, 6), "head");
        assert_eq!(player.offhand, ItemStack::new(ItemKind::Stone, 7));
        // past the offhand: nothing, as in vanilla
        let before = inventory.inventory_menu.slots();
        assert_eq!(
            inventory.set_player_inventory_item(41, ItemStack::new(ItemKind::Dirt, 1)),
            None
        );
        assert_eq!(inventory.inventory_menu.slots(), before);
    }

    // the open container's player slots show the same items
    #[test]
    fn test_set_player_inventory_item_with_container_open() {
        let mut inventory = with_shulker(&[], &[]);
        inventory.set_player_inventory_item(0, ItemStack::new(ItemKind::Elytra, 1));
        // shulker: 27 contents, then 27 inventory, then 9 hotbar
        assert_eq!(
            inventory.menu().slot(54),
            Some(&ItemStack::new(ItemKind::Elytra, 1))
        );
        assert_eq!(
            inventory.inventory_menu.slot(36),
            Some(&ItemStack::new(ItemKind::Elytra, 1))
        );
    }

    #[test]
    fn test_pickup_respects_stack_component_max() {
        use azalea_inventory::components::MaxStackSize;

        let mut inventory = with_shulker(&[], &[]);
        inventory.carried =
            ItemStack::new(ItemKind::Stone, 64).with_component(MaxStackSize { count: 16 });
        inventory.simulate_click(
            &ClickOperation::Pickup(PickupClick::Left { slot: Some(0) }),
            &PlayerAbilities::default(),
        );
        assert_eq!(
            inventory.menu().slot(0),
            Some(&ItemStack::new(ItemKind::Stone, 16).with_component(MaxStackSize { count: 16 }))
        );
        assert_eq!(
            inventory.carried,
            ItemStack::new(ItemKind::Stone, 48).with_component(MaxStackSize { count: 16 })
        );
    }

    #[test]
    fn test_pickup_into_result_slot_is_rejected() {
        let mut inventory = Inventory {
            id: 1,
            container_menu: Some(Box::new(Menu::from_kind(
                azalea_registry::builtin::MenuKind::Crafting,
            ))),
            ..Inventory::default()
        };
        inventory.carried = ItemStack::new(ItemKind::Stone, 4);
        inventory.simulate_click(
            &ClickOperation::Pickup(PickupClick::Left { slot: Some(0) }),
            &PlayerAbilities::default(),
        );
        assert_eq!(inventory.menu().slot(0), Some(&ItemStack::Empty));
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::Stone, 4));
    }

    #[test]
    fn test_pickup_into_armor_slots() {
        let mut inventory = Inventory {
            carried: ItemStack::new(ItemKind::IronHelmet, 1),
            ..Inventory::default()
        };
        inventory.simulate_click(
            &ClickOperation::Pickup(PickupClick::Left { slot: Some(5) }),
            &PlayerAbilities::default(),
        );
        assert_eq!(
            inventory.menu().slot(5),
            Some(&ItemStack::new(ItemKind::IronHelmet, 1))
        );
        assert_eq!(inventory.carried, ItemStack::Empty);

        inventory.carried = ItemStack::new(ItemKind::Stone, 1);
        inventory.simulate_click(
            &ClickOperation::Pickup(PickupClick::Left { slot: Some(6) }),
            &PlayerAbilities::default(),
        );
        assert_eq!(inventory.menu().slot(6), Some(&ItemStack::Empty));
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::Stone, 1));

        inventory.carried = ItemStack::new(ItemKind::IronHelmet, 1);
        inventory.simulate_click(
            &ClickOperation::Pickup(PickupClick::Left { slot: Some(8) }),
            &PlayerAbilities::default(),
        );
        assert_eq!(inventory.menu().slot(8), Some(&ItemStack::Empty));
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::IronHelmet, 1));
    }

    /// Throwing the last item of a stack leaves `ItemStack::Empty`. It used
    /// to leave a `Present` with a count of 0, which was then written into
    /// the click packet with its kind and components and got the client
    /// kicked.
    #[test]
    fn test_throw_last_item_leaves_empty_slot() {
        use azalea_buf::AzBuf;

        for click in [ThrowClick::Single { slot: 0 }, ThrowClick::All { slot: 1 }] {
            let mut inventory = with_shulker(
                &[
                    (0, ItemStack::new(ItemKind::Cobblestone, 1)),
                    (1, ItemStack::new(ItemKind::Cobblestone, 37)),
                ],
                &[],
            );
            let slot = click.clone().into();
            inventory.simulate_click(&slot, &PlayerAbilities::default());
            let slot_index = slot.slot_num().unwrap() as usize;
            let thrown_from = inventory.menu().slot(slot_index).unwrap();
            assert!(
                matches!(thrown_from, ItemStack::Empty),
                "{click:?} left {thrown_from:?}"
            );
            let mut buf = Vec::new();
            thrown_from.azalea_write(&mut buf).unwrap();
            assert_eq!(buf, [0]);
        }
    }

    #[test]
    fn test_throw_single_takes_one_and_needs_empty_cursor() {
        let mut inventory = with_shulker(&[(0, ItemStack::new(ItemKind::Cobblestone, 3))], &[]);
        inventory.simulate_click(
            &ThrowClick::Single { slot: 0 }.into(),
            &PlayerAbilities::default(),
        );
        assert_eq!(
            inventory.menu().slot(0),
            Some(&ItemStack::new(ItemKind::Cobblestone, 2))
        );

        // nothing is thrown while the cursor holds an item
        inventory.carried = ItemStack::new(ItemKind::Dirt, 1);
        inventory.simulate_click(
            &ThrowClick::All { slot: 0 }.into(),
            &PlayerAbilities::default(),
        );
        assert_eq!(
            inventory.menu().slot(0),
            Some(&ItemStack::new(ItemKind::Cobblestone, 2))
        );

        // an out-of-range slot is ignored
        inventory.carried = ItemStack::Empty;
        inventory.simulate_click(
            &ThrowClick::All { slot: 9999 }.into(),
            &PlayerAbilities::default(),
        );
    }

    /// 1.21.4 doClick, PICKUP_ALL: the cursor stack never grows past its max
    /// stack size, and what doesn't fit stays in the slot.
    #[test]
    fn test_pickup_all_stops_at_max_stack_size() {
        let mut inventory = with_shulker(
            &[
                (1, ItemStack::new(ItemKind::Cobblestone, 10)),
                (2, ItemStack::new(ItemKind::Dirt, 5)),
                (3, ItemStack::new(ItemKind::Cobblestone, 10)),
                (4, ItemStack::new(ItemKind::Cobblestone, 64)),
            ],
            &[],
        );
        inventory.carried = ItemStack::new(ItemKind::Cobblestone, 50);
        inventory.simulate_click(
            &PickupAllClick {
                slot: 0,
                reversed: false,
            }
            .into(),
            &PlayerAbilities::default(),
        );
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::Cobblestone, 64));
        assert!(matches!(inventory.menu().slot(1), Some(ItemStack::Empty)));
        assert_eq!(
            inventory.menu().slot(2),
            Some(&ItemStack::new(ItemKind::Dirt, 5))
        );
        assert_eq!(
            inventory.menu().slot(3),
            Some(&ItemStack::new(ItemKind::Cobblestone, 6))
        );
        assert_eq!(
            inventory.menu().slot(4),
            Some(&ItemStack::new(ItemKind::Cobblestone, 64))
        );
    }

    /// The first pass skips full stacks, the second takes from them.
    #[test]
    fn test_pickup_all_takes_full_stacks_in_second_pass() {
        let mut inventory = with_shulker(
            &[
                (1, ItemStack::new(ItemKind::Cobblestone, 64)),
                (5, ItemStack::new(ItemKind::Cobblestone, 3)),
            ],
            &[],
        );
        inventory.carried = ItemStack::new(ItemKind::Cobblestone, 1);
        inventory.simulate_click(
            &PickupAllClick {
                slot: 0,
                reversed: false,
            }
            .into(),
            &PlayerAbilities::default(),
        );
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::Cobblestone, 64));
        assert!(matches!(inventory.menu().slot(5), Some(ItemStack::Empty)));
        assert_eq!(
            inventory.menu().slot(1),
            Some(&ItemStack::new(ItemKind::Cobblestone, 4))
        );
    }

    #[test]
    fn test_pickup_all_skips_crafting_result() {
        let planks = ItemStack::new(ItemKind::SprucePlanks, 4);
        let mut menu = Menu::Crafting {
            result: planks.clone(),
            grid: SlotList::default(),
            player: SlotList::default(),
        };
        let player_slot = *Menu::CRAFTING_PLAYER_SLOTS.start();
        *menu.slot_mut(player_slot).unwrap() = ItemStack::new(ItemKind::SprucePlanks, 2);
        let mut inventory = Inventory {
            id: 1,
            container_menu: Some(Box::new(menu)),
            carried: ItemStack::new(ItemKind::SprucePlanks, 1),
            ..Inventory::default()
        };
        inventory.simulate_click(
            &PickupAllClick {
                slot: 1,
                reversed: false,
            }
            .into(),
            &PlayerAbilities::default(),
        );
        assert_eq!(inventory.carried, ItemStack::new(ItemKind::SprucePlanks, 3));
        assert_eq!(
            inventory.menu().slot(Menu::CRAFTING_RESULT_SLOT),
            Some(&planks)
        );
        assert!(matches!(
            inventory.menu().slot(player_slot),
            Some(ItemStack::Empty)
        ));
    }

    #[test]
    fn test_outside_clicks_drop_the_cursor_stack() {
        for (left, right) in [
            (
                PickupClick::Left { slot: None },
                PickupClick::Right { slot: None },
            ),
            (PickupClick::LeftOutside, PickupClick::RightOutside),
        ] {
            let mut inventory = with_shulker(&[], &[]);
            inventory.carried = ItemStack::new(ItemKind::Cobblestone, 2);
            inventory.simulate_click(&right.clone().into(), &PlayerAbilities::default());
            assert_eq!(
                inventory.carried,
                ItemStack::new(ItemKind::Cobblestone, 1),
                "{right:?}"
            );
            inventory.simulate_click(&right.clone().into(), &PlayerAbilities::default());
            assert!(matches!(inventory.carried, ItemStack::Empty), "{right:?}");

            inventory.carried = ItemStack::new(ItemKind::Cobblestone, 40);
            inventory.simulate_click(&left.clone().into(), &PlayerAbilities::default());
            assert!(matches!(inventory.carried, ItemStack::Empty), "{left:?}");
        }
    }
}
