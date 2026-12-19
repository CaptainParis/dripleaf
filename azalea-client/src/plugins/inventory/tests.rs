//! The `ServerboundContainerClick` that a click sends. A vanilla server (and
//! an anti-cheat) runs the click itself and compares its slots with the ones
//! in the packet, so the changed slots, their order, the carried item and the
//! state id are pinned here for every type of click.

use azalea_buf::AzBuf;
use azalea_chat::FormattedText;
use azalea_entity::{PlayerAbilities, inventory::Inventory as Inv};
use azalea_inventory::{
    components::{CustomName, Damage, Enchantments, Lore},
    operations::{
        ClickOperation, CloneClick, PickupAllClick, PickupClick, QuickCraftClick, QuickCraftKind,
        QuickCraftStatus, QuickMoveClick, SwapClick, ThrowClick,
    },
};
use azalea_protocol::packets::{
    ConnectionProtocol,
    game::{
        ClientboundContainerSetContent, ClientboundOpenScreen, ServerboundContainerClick,
        ServerboundGamePacket,
    },
};
use azalea_registry::{
    DataRegistry,
    builtin::{ItemKind, MenuKind},
    data::Enchantment,
};

use super::*;
use crate::test_utils::prelude::*;

/// A sword with several components, some of them boxed in the patch.
fn sword() -> ItemStack {
    let mut enchantments = Enchantments::new();
    enchantments.levels.insert(Enchantment::new_raw(3), 5);
    enchantments.levels.insert(Enchantment::new_raw(9), 2);
    ItemStack::new(ItemKind::DiamondSword, 1)
        .with_component(Damage { amount: 12 })
        .with_component(enchantments)
        .with_component(CustomName {
            name: "Needle".into(),
        })
        .with_component(Lore {
            lines: vec!["sharp".into()],
        })
}

/// In the game, with items in the inventory: dirt (slot 9), the sword (10),
/// stone (12 and 13) and, in the hotbar, a totem (36) and more stone (37).
fn setup() -> (Simulation, SentPackets) {
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();

    let mut items = vec![ItemStack::Empty; 46];
    for (slot, item) in [
        (9, ItemStack::new(ItemKind::Dirt, 5)),
        (10, sword()),
        (12, ItemStack::new(ItemKind::Stone, 40)),
        (13, ItemStack::new(ItemKind::Stone, 30)),
        (36, ItemStack::new(ItemKind::TotemOfUndying, 1)),
        (37, ItemStack::new(ItemKind::Stone, 10)),
    ] {
        items[slot] = item;
    }
    simulation.receive_packet(ClientboundContainerSetContent {
        container_id: 0,
        state_id: 5,
        items,
        carried_item: ItemStack::Empty,
    });
    simulation.tick();
    let sent = SentPackets::new(&mut simulation);
    (simulation, sent)
}

fn encoded(packet: &ServerboundContainerClick) -> Vec<u8> {
    let mut buf = Vec::new();
    packet.azalea_write(&mut buf).unwrap();
    buf
}

/// The packet for a click, worked out the way the handler did before it
/// stopped copying the menu's slots into two `Vec`s: every slot before and
/// after the click, compared one by one.
fn reference_packet(
    inventory: &Inv,
    abilities: &PlayerAbilities,
    operation: &ClickOperation,
) -> ServerboundContainerClick {
    let mut inventory = inventory.clone();
    let old_slots = inventory.menu().slots();
    inventory.simulate_click(operation, abilities);
    let new_slots = inventory.menu().slots();

    let mut changed_slots = IndexMap::new();
    for (slot_index, (old_slot, new_slot)) in old_slots.iter().zip(&new_slots).enumerate() {
        if old_slot != new_slot {
            changed_slots.insert(slot_index as u16, new_slot.clone());
        }
    }
    ServerboundContainerClick {
        container_id: inventory.id,
        state_id: inventory.state_id,
        slot_num: operation.slot_num().map(|n| n as i16).unwrap_or(-999),
        button_num: operation.button_num(),
        click_type: operation.click_type(),
        changed_slots,
        carried_item: inventory.carried.clone(),
    }
}

/// Click, and return the packet that was sent for it. It's checked against
/// [`reference_packet`], as a value and as bytes.
fn click(
    simulation: &mut Simulation,
    sent: &SentPackets,
    operation: impl Into<ClickOperation>,
) -> ServerboundContainerClick {
    let operation = operation.into();
    let inventory = simulation.component::<Inv>();
    let abilities = simulation
        .get_component::<PlayerAbilities>()
        .unwrap_or_default();
    let expected = reference_packet(&inventory, &abilities, &operation);

    sent.clear();
    simulation.trigger(ContainerClickEvent::new(
        simulation.entity,
        inventory.id,
        operation.clone(),
    ));
    simulation.tick();
    let mut clicks = Vec::new();
    while let Some(packet) = sent.next() {
        if let ServerboundGamePacket::ContainerClick(click) = packet {
            clicks.push(*click);
        }
    }
    assert_eq!(clicks.len(), 1, "{operation:?} sent {clicks:?}");
    let click = clicks.remove(0);

    assert_eq!(click, expected, "{operation:?}");
    // the order of the changed slots is part of what's sent
    assert_eq!(
        click.changed_slots.keys().collect::<Vec<_>>(),
        expected.changed_slots.keys().collect::<Vec<_>>(),
        "{operation:?}"
    );
    assert_eq!(encoded(&click), encoded(&expected), "{operation:?}");
    click
}

fn changed(click: &ServerboundContainerClick) -> Vec<(u16, ItemStack)> {
    click
        .changed_slots
        .iter()
        .map(|(&slot, item)| (slot, item.clone()))
        .collect()
}

#[test]
fn click_packets_in_the_inventory() {
    let _lock = init();
    let (mut simulation, sent) = setup();
    let stone = |count| ItemStack::new(ItemKind::Stone, count);
    let dirt = |count| ItemStack::new(ItemKind::Dirt, count);

    // left click: pick the dirt up
    let c = click(&mut simulation, &sent, PickupClick::Left { slot: Some(9) });
    assert_eq!(changed(&c), [(9, ItemStack::Empty)]);
    assert_eq!(c.carried_item, dirt(5));
    assert_eq!((c.container_id, c.state_id, c.slot_num), (0, 5, 9));
    // container id, state id, slot, button, click type, one changed slot
    // (slot 9, an empty stack), then the carried dirt: count 5, the item id,
    // and a patch without components
    let mut expected = vec![0, 5, 0, 9, 0, 0, 1, 0, 9, 0, 5];
    ItemKind::Dirt.azalea_write(&mut expected).unwrap();
    expected.extend([0, 0]);
    assert_eq!(encoded(&c), expected);

    // right click: put one down
    let c = click(
        &mut simulation,
        &sent,
        PickupClick::Right { slot: Some(11) },
    );
    assert_eq!(changed(&c), [(11, dirt(1))]);
    assert_eq!(c.carried_item, dirt(4));

    // a click outside drops what's carried; no slot changes
    let c = click(&mut simulation, &sent, PickupClick::LeftOutside);
    assert_eq!(changed(&c), []);
    assert_eq!(c.carried_item, ItemStack::Empty);
    assert_eq!(c.slot_num, -999);
    assert_eq!(encoded(&c), [0, 5, 0xfc, 0x19, 0, 0, 0, 0]);

    // shift-click: the sword goes to the hotbar with its components
    let c = click(&mut simulation, &sent, QuickMoveClick::Left { slot: 10 });
    assert_eq!(changed(&c), [(10, ItemStack::Empty), (38, sword())]);
    assert_eq!(c.carried_item, ItemStack::Empty);
    let mut expected = vec![0, 5, 0, 10, 0, 1, 2, 0, 10, 0, 0, 38];
    sword().azalea_write(&mut expected).unwrap();
    expected.push(0);
    assert_eq!(encoded(&c), expected);

    // number key 1 over the stone of slot 12: swapped with the totem
    let c = click(
        &mut simulation,
        &sent,
        SwapClick {
            source_slot: 12,
            target_slot: 0,
        },
    );
    assert_eq!(
        changed(&c),
        [
            (12, ItemStack::new(ItemKind::TotemOfUndying, 1)),
            (36, stone(40))
        ]
    );

    // Q: one stone thrown out of slot 13
    let c = click(&mut simulation, &sent, ThrowClick::Single { slot: 13 });
    assert_eq!(changed(&c), [(13, stone(29))]);
    // ctrl+Q: the rest
    let c = click(&mut simulation, &sent, ThrowClick::All { slot: 13 });
    assert_eq!(changed(&c), [(13, ItemStack::Empty)]);

    // a drag of the stone of slot 37 over three slots
    let c = click(&mut simulation, &sent, PickupClick::Left { slot: Some(37) });
    assert_eq!(c.carried_item, stone(10));
    let drag = |status| {
        ClickOperation::QuickCraft(QuickCraftClick {
            kind: QuickCraftKind::Left,
            status,
        })
    };
    let c = click(&mut simulation, &sent, drag(QuickCraftStatus::Start));
    assert_eq!(changed(&c), []);
    for slot in [20, 14, 15] {
        let c = click(&mut simulation, &sent, drag(QuickCraftStatus::Add { slot }));
        assert_eq!(changed(&c), []);
    }
    let c = click(&mut simulation, &sent, drag(QuickCraftStatus::End));
    // in the order of the slots, not of the drag
    assert_eq!(
        changed(&c),
        [(14, stone(3)), (15, stone(3)), (20, stone(3))]
    );
    assert_eq!(c.carried_item, stone(1));

    // double click: the carried stone collects the rest
    let double_click = PickupAllClick {
        slot: 37,
        reversed: false,
    };
    let c = click(&mut simulation, &sent, double_click);
    assert_eq!(
        changed(&c),
        [
            (14, ItemStack::Empty),
            (15, ItemStack::Empty),
            (20, ItemStack::Empty),
            (36, ItemStack::Empty)
        ]
    );
    assert_eq!(c.carried_item, stone(50));

    // a middle click does nothing in survival, and is still sent
    let c = click(&mut simulation, &sent, CloneClick { slot: 38 });
    assert_eq!(changed(&c), []);
    assert_eq!(c.carried_item, stone(50));
}

#[test]
fn click_packets_in_a_container() {
    let _lock = init();
    let (mut simulation, sent) = setup();
    simulation.receive_packet(ClientboundOpenScreen {
        container_id: 3,
        menu_type: MenuKind::Generic9x3,
        title: FormattedText::default(),
    });
    simulation.tick();
    let mut items = simulation.component::<Inv>().menu().slots();
    items[4] = ItemStack::new(ItemKind::Dirt, 60);
    simulation.receive_packet(ClientboundContainerSetContent {
        container_id: 3,
        state_id: 8,
        items,
        carried_item: ItemStack::Empty,
    });
    simulation.tick();

    // the sword is in the player's second slot, which is slot 28 here
    let c = click(&mut simulation, &sent, QuickMoveClick::Left { slot: 28 });
    assert_eq!(changed(&c), [(0, sword()), (28, ItemStack::Empty)]);
    assert_eq!((c.container_id, c.state_id), (3, 8));
    let mut expected = vec![3, 8, 0, 28, 0, 1, 2, 0, 0];
    sword().azalea_write(&mut expected).unwrap();
    expected.extend([0, 28, 0, 0]);
    assert_eq!(encoded(&c), expected);

    // the chest's dirt joins the player's dirt, and the rest goes to the
    // last of the player's slots (a chest fills them from the end)
    let c = click(&mut simulation, &sent, QuickMoveClick::Left { slot: 4 });
    assert_eq!(
        changed(&c),
        [
            (4, ItemStack::Empty),
            (27, ItemStack::new(ItemKind::Dirt, 64)),
            (62, ItemStack::new(ItemKind::Dirt, 1))
        ]
    );
}
