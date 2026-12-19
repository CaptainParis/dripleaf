use azalea_chat::FormattedText;
use azalea_client::{
    inventory::{ContainerClickEvent, SetSelectedHotbarSlotEvent},
    test_utils::prelude::*,
};
use azalea_core::position::ChunkPos;
use azalea_entity::inventory::Inventory;
use azalea_inventory::{
    ItemStack, Menu,
    operations::{ClickOperation, QuickCraftKind, QuickCraftStatusKind, QuickMoveClick},
};
use azalea_protocol::packets::{
    ConnectionProtocol,
    game::{
        ClientboundContainerClose, ClientboundContainerSetContent, ClientboundContainerSetData,
        ClientboundContainerSetSlot, ClientboundOpenScreen, ClientboundSetChunkCacheCenter,
    },
};
use azalea_registry::builtin::{ItemKind, MenuKind};

#[test]
fn test_close_open_container() {
    let _lock = init();

    let mut simulation = Simulation::new(ConnectionProtocol::Game);

    simulation.receive_packet(default_login_packet());
    simulation.tick();
    // receive a chunk so the player is "loaded" now
    simulation.receive_packet(ClientboundSetChunkCacheCenter { x: 1, z: 23 });
    simulation.receive_packet(make_basic_empty_chunk(
        ChunkPos::new(1, 23),
        (384 + 64) / 16,
    ));
    simulation.tick();

    // ensure no container is open
    simulation.with_component(|inventory: &Inventory| {
        assert!(inventory.container_menu.is_none());
        assert_eq!(inventory.id, 0);
    });

    // open a container
    simulation.receive_packet(ClientboundOpenScreen {
        container_id: 1,
        menu_type: MenuKind::Generic9x3,
        title: FormattedText::default(),
    });
    simulation.tick();

    simulation.with_component(|inventory: &Inventory| {
        assert!(inventory.container_menu.is_some());
        assert_eq!(inventory.id, 1);
    });

    // close and open
    simulation.receive_packet(ClientboundContainerClose { container_id: 1 });
    simulation.receive_packet(ClientboundOpenScreen {
        container_id: 2,
        menu_type: MenuKind::Generic9x3,
        title: FormattedText::default(),
    });
    simulation.tick();
    simulation.with_component(|inventory: &Inventory| {
        // ensure that the new container was opened
        assert!(inventory.container_menu.is_some());
        assert_eq!(inventory.id, 2);
    });

    // close with the wrong container id should still close
    simulation.receive_packet(ClientboundContainerClose { container_id: 123 });
    simulation.tick();
    simulation.with_component(|inventory: &Inventory| {
        assert!(inventory.container_menu.is_none());
        assert_eq!(inventory.id, 0);
    });
}

/// A simulation that's in the game, with dirt in the first slot of the main
/// inventory (menu slot 9) and a stone sword in the first hotbar slot (36).
fn simulation_with_items() -> Simulation {
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();

    let mut items = vec![ItemStack::Empty; 46];
    items[9] = ItemStack::new(ItemKind::Dirt, 32);
    items[36] = ItemStack::new(ItemKind::StoneSword, 1);
    simulation.receive_packet(ClientboundContainerSetContent {
        container_id: 0,
        state_id: 7,
        items,
        carried_item: ItemStack::Empty,
    });
    simulation.tick();
    simulation
}

fn open(simulation: &mut Simulation, container_id: i32, menu_type: MenuKind) {
    simulation.receive_packet(ClientboundOpenScreen {
        container_id,
        menu_type,
        title: FormattedText::default(),
    });
    simulation.tick();
}

fn close(simulation: &mut Simulation) {
    simulation.receive_packet(ClientboundContainerClose { container_id: 0 });
    simulation.tick();
}

fn assert_has_the_items(inventory: &Inventory) {
    let menu = &inventory.inventory_menu;
    assert_eq!(menu.slot(9), Some(&ItemStack::new(ItemKind::Dirt, 32)));
    assert_eq!(
        menu.slot(36),
        Some(&ItemStack::new(ItemKind::StoneSword, 1))
    );
}

// A lectern's menu has one slot and none of the player's. Closing one used to
// take 36 player slots out of it, and that panicked.
#[test]
fn a_lectern_opens_and_closes_without_touching_the_inventory() {
    let _lock = init();
    let mut simulation = simulation_with_items();

    open(&mut simulation, 3, MenuKind::Lectern);
    simulation.with_component(|inventory: &Inventory| {
        assert_eq!(inventory.id, 3);
        assert_eq!(inventory.menu().len(), 1);
        assert_has_the_items(inventory);
        // the sword is still in the hand while the book is open
        assert_eq!(
            inventory.held_item(),
            &ItemStack::new(ItemKind::StoneSword, 1)
        );
    });

    close(&mut simulation);
    simulation.with_component(|inventory: &Inventory| {
        assert_eq!(inventory.id, 0);
        assert!(inventory.container_menu.is_none());
        assert_has_the_items(inventory);
    });
}

// 1.21.4 MenuScreens.create builds the menu around the player's Inventory, so
// its player slots have the items before the server sends any content. The
// menu here has its own copy of them. Closing used to copy the container's
// (empty, when the content never came) player slots over the inventory.
#[test]
fn a_container_shows_the_players_items_and_closing_one_keeps_them() {
    let _lock = init();
    let mut simulation = simulation_with_items();

    open(&mut simulation, 1, MenuKind::Generic9x3);
    simulation.with_component(|inventory: &Inventory| {
        let menu = inventory.menu();
        let first_player_slot = *menu.player_slots_range().start();
        assert_eq!(
            menu.slot(first_player_slot),
            Some(&ItemStack::new(ItemKind::Dirt, 32))
        );
        assert_eq!(
            menu.slot(first_player_slot + 27),
            Some(&ItemStack::new(ItemKind::StoneSword, 1))
        );
        assert_eq!(
            inventory.held_item(),
            &ItemStack::new(ItemKind::StoneSword, 1)
        );
    });

    // no content from the server before the close
    close(&mut simulation);
    simulation.with_component(assert_has_the_items);
}

// 1.21.4: a new menu starts at state id 0 with no drag going on, and the
// inventory menu has its own state id, which is the one that counts again
// after the close.
#[test]
fn opening_and_closing_resets_the_state_id_and_the_drag() {
    let _lock = init();
    let mut simulation = simulation_with_items();
    let drag_is_reset = |inventory: &Inventory| {
        assert_eq!(inventory.quick_craft_status, QuickCraftStatusKind::Start);
        assert!(inventory.quick_craft_slots.is_empty());
    };
    let start_a_drag = |inventory: &mut Inventory| {
        inventory.quick_craft_status = QuickCraftStatusKind::Add;
        inventory.quick_craft_kind = QuickCraftKind::Left;
        inventory.quick_craft_slots.insert(12);
    };

    simulation.with_component(|inventory: &Inventory| assert_eq!(inventory.state_id, 7));
    simulation.with_component_mut(start_a_drag);

    open(&mut simulation, 1, MenuKind::Generic9x3);
    simulation.with_component(|inventory: &Inventory| {
        assert_eq!(inventory.state_id, 0);
        drag_is_reset(inventory);
    });

    simulation.receive_packet(ClientboundContainerSetSlot {
        container_id: 1,
        state_id: 31,
        slot: 0,
        item_stack: ItemStack::new(ItemKind::Apple, 1),
    });
    simulation.tick();
    simulation.with_component(|inventory: &Inventory| assert_eq!(inventory.state_id, 31));
    simulation.with_component_mut(start_a_drag);

    close(&mut simulation);
    simulation.with_component(|inventory: &Inventory| {
        assert_eq!(inventory.state_id, 7);
        drag_is_reset(inventory);
    });
}

// What happens to the player's slots of an open container (a click, a slot or
// the whole content from the server) is in the inventory menu right away, and
// so it's still there after the close.
#[test]
fn the_inventory_follows_the_players_slots_of_an_open_container() {
    let _lock = init();
    let mut simulation = simulation_with_items();
    open(&mut simulation, 1, MenuKind::Generic9x3);

    // shift-click the dirt into the chest
    simulation.trigger(ContainerClickEvent::new(
        simulation.entity,
        1,
        ClickOperation::QuickMove(QuickMoveClick::Left { slot: 27 }),
    ));
    simulation.tick();
    simulation.with_component(|inventory: &Inventory| {
        assert_eq!(
            inventory.menu().slot(0),
            Some(&ItemStack::new(ItemKind::Dirt, 32))
        );
        assert_eq!(inventory.inventory_menu.slot(9), Some(&ItemStack::Empty));
    });

    // the server puts an apple into the player's second slot through the
    // chest's menu
    simulation.receive_packet(ClientboundContainerSetSlot {
        container_id: 1,
        state_id: 2,
        slot: 28,
        item_stack: ItemStack::new(ItemKind::Apple, 3),
    });
    simulation.tick();
    simulation.with_component(|inventory: &Inventory| {
        assert_eq!(
            inventory.inventory_menu.slot(10),
            Some(&ItemStack::new(ItemKind::Apple, 3))
        );
    });

    // and then sends the whole menu
    let mut items = vec![ItemStack::Empty; 63];
    items[29] = ItemStack::new(ItemKind::Bread, 5);
    simulation.receive_packet(ClientboundContainerSetContent {
        container_id: 1,
        state_id: 3,
        items,
        carried_item: ItemStack::Empty,
    });
    simulation.tick();

    close(&mut simulation);
    simulation.with_component(|inventory: &Inventory| {
        let menu = &inventory.inventory_menu;
        assert_eq!(menu.slot(9), Some(&ItemStack::Empty));
        assert_eq!(menu.slot(10), Some(&ItemStack::Empty));
        assert_eq!(menu.slot(11), Some(&ItemStack::new(ItemKind::Bread, 5)));
        assert_eq!(menu.slot(36), Some(&ItemStack::Empty));
    });
}

// 1.21.4 handleContainerSetSlot knows container 0 and the open container. The
// ids -1 and -2 meant the cursor and the player's inventory before 1.21.2,
// which has SetCursorItem and SetPlayerInventory for them, and a vanilla
// client now does nothing with them.
#[test]
fn a_slot_for_container_minus_one_or_minus_two_changes_nothing() {
    let _lock = init();
    let mut simulation = simulation_with_items();
    let before = simulation.component::<Inventory>();

    for container_id in [-1, -2] {
        simulation.receive_packet(ClientboundContainerSetSlot {
            container_id,
            state_id: 99,
            slot: 9,
            item_stack: ItemStack::new(ItemKind::Diamond, 64),
        });
    }
    simulation.tick();

    let after = simulation.component::<Inventory>();
    assert_eq!(after.carried, before.carried);
    assert_eq!(after.inventory_menu.slots(), before.inventory_menu.slots());
    assert_eq!(after.state_id, before.state_id);
}

// 1.21.4 handleContainerSetData → CrafterMenu's data slots: a disabled slot
// takes no items from a click.
#[test]
fn container_data_reaches_the_open_menu() {
    let _lock = init();
    let mut simulation = simulation_with_items();
    open(&mut simulation, 4, MenuKind::Crafter3x3);

    // for another container: nothing
    simulation.receive_packet(ClientboundContainerSetData {
        container_id: 5,
        id: 2,
        value: 1,
    });
    simulation.tick();
    simulation.with_component(|inventory: &Inventory| {
        assert!(!inventory.menu().is_crafter_slot_disabled(2));
    });

    simulation.receive_packet(ClientboundContainerSetData {
        container_id: 4,
        id: 2,
        value: 1,
    });
    simulation.tick();
    simulation.with_component(|inventory: &Inventory| {
        assert!(inventory.menu().is_crafter_slot_disabled(2));
        assert!(matches!(inventory.menu(), Menu::Crafter3x3 { .. }));
    });
}

// ServerGamePacketListenerImpl.handleSetCarriedItem keeps its own slot when a
// client sends one outside 0..=8, so one never becomes the selected slot here.
#[test]
fn a_hotbar_slot_past_the_hotbar_is_not_selected() {
    let _lock = init_expecting_errors();
    let mut simulation = simulation_with_items();

    simulation.trigger(SetSelectedHotbarSlotEvent {
        entity: simulation.entity,
        slot: 4,
    });
    simulation.tick();
    assert_eq!(simulation.component::<Inventory>().selected_hotbar_slot, 4);

    simulation.trigger(SetSelectedHotbarSlotEvent {
        entity: simulation.entity,
        slot: 9,
    });
    simulation.tick();
    assert_eq!(simulation.component::<Inventory>().selected_hotbar_slot, 4);
}
