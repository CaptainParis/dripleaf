use azalea_client::{
    inventory::SetSelectedHotbarSlotEvent, mining::StartMiningBlockEvent, test_utils::prelude::*,
};
use azalea_core::{
    direction::Direction,
    position::{BlockPos, ChunkPos, Vec3},
};
use azalea_entity::LookDirection;
use azalea_protocol::{
    common::movements::{PositionMoveRotation, RelativeMovements},
    packets::{
        ConnectionProtocol, Packet,
        game::{
            ClientboundBlockUpdate, ClientboundPlayerPosition, ServerboundPlayerAction,
            ServerboundSetCarriedItem, ServerboundSwing, s_interact::InteractionHand,
            s_player_action,
        },
    },
};
use azalea_registry::builtin::BlockKind;

#[test]
fn test_packet_order_set_carried_item() {
    let _lock = init();

    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let sent_packets = SentPackets::new(&mut simulation);
    simulation.receive_packet(default_login_packet());

    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    simulation.tick();

    let pos = BlockPos::new(0, 2, 0);
    simulation.receive_packet(ClientboundBlockUpdate {
        pos,
        block_state: BlockKind::Stone.into(),
    });
    simulation.receive_packet(ClientboundPlayerPosition {
        id: 1,
        change: PositionMoveRotation {
            pos: pos.up(1).center_bottom(),
            delta: Vec3::ZERO,
            look_direction: LookDirection::default(),
        },
        relative: RelativeMovements::all_absolute(),
    });
    simulation.tick();
    assert_eq!(
        simulation.get_block_state(pos),
        Some(BlockKind::Stone.into())
    );
    simulation.with_component_mut::<LookDirection>(|look| {
        // look down
        look.update_x_rot(90.);
    });

    simulation.tick();
    simulation.tick();
    simulation.tick();

    simulation.trigger(SetSelectedHotbarSlotEvent {
        entity: simulation.entity,
        slot: 1,
    });
    simulation.write_message(StartMiningBlockEvent {
        entity: simulation.entity,
        position: pos,
        force: false,
    });

    sent_packets.clear();
    simulation.tick();
    // 1.21.4 MultiPlayerGameMode.tick: the slot goes out at the start of the
    // tick, so the server knows the tool before the break that uses it starts
    sent_packets.expect("SetCarriedItem", |p| {
        p == &ServerboundSetCarriedItem { slot: 1 }.into_variant()
    });
    sent_packets.expect("ServerboundPlayerAction", |p| {
        p == &ServerboundPlayerAction {
            action: s_player_action::Action::StartDestroyBlock,
            pos,
            direction: Direction::Up,
            seq: 1,
        }
        .into_variant()
    });
    sent_packets.expect("Swing 1", |p| {
        p == &ServerboundSwing {
            hand: InteractionHand::MainHand,
        }
        .into_variant()
    });
    sent_packets.expect("Swing 2", |p| {
        p == &ServerboundSwing {
            hand: InteractionHand::MainHand,
        }
        .into_variant()
    });
    sent_packets.expect_tick_end();
    sent_packets.expect_empty();

    simulation.tick();

    sent_packets.expect("Swing", |p| {
        p == &ServerboundSwing {
            hand: InteractionHand::MainHand,
        }
        .into_variant()
    });
    sent_packets.expect_tick_end();
    sent_packets.expect_empty();
}

// 1.21.4 handleSetHeldSlot only sets `inventory.selected`. The slot that
// MultiPlayerGameMode last sent (`carriedIndex`) stays, so the next tick's
// `ensureHasSentCarriedItem` sends the server its own slot back. A vanilla
// client echoes, and so does this one.
#[test]
fn a_slot_set_by_the_server_is_echoed_like_vanilla() {
    use azalea_entity::inventory::Inventory;
    use azalea_protocol::packets::game::ClientboundSetHeldSlot;

    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let sent_packets = SentPackets::new(&mut simulation);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    simulation.tick();
    sent_packets.clear();

    simulation.receive_packet(ClientboundSetHeldSlot { slot: 3 });
    simulation.tick();
    assert_eq!(simulation.component::<Inventory>().selected_hotbar_slot, 3);
    sent_packets.expect("SetCarriedItem", |p| {
        p == &ServerboundSetCarriedItem { slot: 3 }.into_variant()
    });
    sent_packets.expect_tick_end();

    // the slot that the server already has: nothing to send
    simulation.receive_packet(ClientboundSetHeldSlot { slot: 3 });
    simulation.tick();
    sent_packets.expect_tick_end();
    sent_packets.expect_empty();

    // not a hotbar slot (Inventory.isHotbarSlot): ignored
    simulation.receive_packet(ClientboundSetHeldSlot { slot: 9 });
    simulation.tick();
    assert_eq!(simulation.component::<Inventory>().selected_hotbar_slot, 3);
    sent_packets.expect_tick_end();
    sent_packets.expect_empty();
}
