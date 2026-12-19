use azalea_client::{
    mining::{
        MineBlockPos, MineDelay, Mining, MiningQueued, StartMiningBlockEvent, StopMiningBlockEvent,
    },
    test_utils::prelude::*,
};
use azalea_core::position::{BlockPos, ChunkPos, Vec3};
use azalea_entity::LookDirection;
use azalea_inventory::ItemStack;
use azalea_protocol::{
    common::movements::{PositionMoveRotation, RelativeMovements},
    packets::{
        ConnectionProtocol,
        game::{
            ClientboundBlockUpdate, ClientboundContainerSetSlot, ClientboundPlayerPosition,
            ServerboundGamePacket, s_player_action::Action,
        },
    },
};
use azalea_registry::builtin::{BlockKind, ItemKind};

/// The block the player stands on, and looks down at.
const FLOOR: BlockPos = BlockPos::new(0, 2, 0);
/// Two blocks next to the floor that break in a few ticks by hand.
const LEAVES: [BlockPos; 2] = [BlockPos::new(1, 2, 0), BlockPos::new(2, 2, 0)];

fn simulation_on_a_floor() -> (Simulation, SentPackets) {
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let sent_packets = SentPackets::new(&mut simulation);
    simulation.receive_packet(default_login_packet());
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    simulation.tick();

    simulation.receive_packet(ClientboundBlockUpdate {
        pos: FLOOR,
        block_state: BlockKind::Stone.into(),
    });
    for pos in LEAVES {
        simulation.receive_packet(ClientboundBlockUpdate {
            pos,
            block_state: BlockKind::OakLeaves.into(),
        });
    }
    simulation.receive_packet(ClientboundPlayerPosition {
        id: 1,
        change: PositionMoveRotation {
            pos: FLOOR.up(1).center_bottom(),
            delta: Vec3::ZERO,
            look_direction: LookDirection::default(),
        },
        relative: RelativeMovements::all_absolute(),
    });
    simulation.tick();
    simulation.with_component_mut::<LookDirection>(|look| look.update_x_rot(90.));
    for _ in 0..3 {
        simulation.tick();
    }
    sent_packets.clear();
    (simulation, sent_packets)
}

/// Tick once, and return the block actions that were sent in it.
fn tick_for_actions(
    simulation: &mut Simulation,
    sent_packets: &SentPackets,
) -> Vec<(Action, BlockPos)> {
    simulation.tick();
    let mut actions = Vec::new();
    while let Some(packet) = sent_packets.next() {
        if let ServerboundGamePacket::PlayerAction(p) = packet {
            actions.push((p.action, p.pos));
        }
    }
    actions
}

fn start_mining(simulation: &mut Simulation, position: BlockPos, force: bool) {
    simulation.write_message(StartMiningBlockEvent {
        entity: simulation.entity,
        position,
        force,
    });
}

// 1.21.4 continueDestroyBlock: `destroyDelay = 5` after a block broke, and
// the 5 ticks that count it down break nothing. The next start is 6 ticks
// after the stop (the least that Grim's FastBreak accepts every time).
#[test]
fn the_next_block_starts_six_ticks_after_a_broken_one() {
    let _lock = init();
    let (mut simulation, sent_packets) = simulation_on_a_floor();

    start_mining(&mut simulation, LEAVES[0], true);
    let mut ticks = 0;
    loop {
        let actions = tick_for_actions(&mut simulation, &sent_packets);
        ticks += 1;
        assert!(ticks < 40, "the leaves never broke");
        if actions.contains(&(Action::StopDestroyBlock, LEAVES[0])) {
            break;
        }
    }
    assert_eq!(simulation.component::<MineDelay>().0, 5);
    // nothing is being mined now
    assert_eq!(simulation.component::<MineBlockPos>().0, None);
    assert!(!simulation.has_component::<Mining>());

    start_mining(&mut simulation, LEAVES[1], true);
    for tick in 1..=5 {
        let actions = tick_for_actions(&mut simulation, &sent_packets);
        assert_eq!(actions, [], "tick {tick} after the block broke");
        // the start waits, it isn't dropped
        assert!(simulation.has_component::<MiningQueued>());
    }
    assert_eq!(
        tick_for_actions(&mut simulation, &sent_packets),
        [(Action::StartDestroyBlock, LEAVES[1])]
    );
    assert!(simulation.has_component::<Mining>());
}

// 1.21.4 stopDestroyBlock sends the abort only `if (this.isDestroying)`
#[test]
fn a_second_stop_sends_no_second_abort() {
    let _lock = init();
    let (mut simulation, sent_packets) = simulation_on_a_floor();

    start_mining(&mut simulation, FLOOR, false);
    assert_eq!(
        tick_for_actions(&mut simulation, &sent_packets),
        [(Action::StartDestroyBlock, FLOOR)]
    );
    assert_eq!(simulation.component::<MineBlockPos>().0, Some(FLOOR));

    simulation.write_message(StopMiningBlockEvent {
        entity: simulation.entity,
    });
    assert_eq!(
        tick_for_actions(&mut simulation, &sent_packets),
        [(Action::AbortDestroyBlock, FLOOR)]
    );
    assert_eq!(simulation.component::<MineBlockPos>().0, None);
    assert!(!simulation.has_component::<Mining>());

    simulation.write_message(StopMiningBlockEvent {
        entity: simulation.entity,
    });
    assert_eq!(tick_for_actions(&mut simulation, &sent_packets), []);
}

// 1.21.4 Minecraft.continueAttack: with the button held and no block under
// the crosshair, `stopDestroyBlock` runs. The break used to end on this side
// without a word to the server.
#[test]
fn looking_away_from_the_block_aborts_the_break() {
    let _lock = init();
    let (mut simulation, sent_packets) = simulation_on_a_floor();

    start_mining(&mut simulation, FLOOR, false);
    assert_eq!(
        tick_for_actions(&mut simulation, &sent_packets),
        [(Action::StartDestroyBlock, FLOOR)]
    );

    // look at the sky
    simulation.with_component_mut::<LookDirection>(|look| look.update_x_rot(-90.));
    assert_eq!(
        tick_for_actions(&mut simulation, &sent_packets),
        [(Action::AbortDestroyBlock, FLOOR)]
    );
    assert!(!simulation.has_component::<Mining>());
    assert_eq!(tick_for_actions(&mut simulation, &sent_packets), []);
}

// 1.21.4 sameDestroyTarget compares the item in the hand too: another item
// starts the break over. The server works its own progress out from the item
// it sees, so a break that went on at the old item's speed could stop before
// the server's count was done (also for a block that was forced).
#[test]
fn another_item_in_the_hand_starts_the_break_over() {
    let _lock = init();
    let (mut simulation, sent_packets) = simulation_on_a_floor();

    start_mining(&mut simulation, FLOOR, true);
    assert_eq!(
        tick_for_actions(&mut simulation, &sent_packets),
        [(Action::StartDestroyBlock, FLOOR)]
    );
    assert_eq!(tick_for_actions(&mut simulation, &sent_packets), []);

    let give = |simulation: &mut Simulation, state_id, item_stack| {
        simulation.receive_packet(ClientboundContainerSetSlot {
            container_id: 0,
            state_id,
            slot: 36,
            item_stack,
        });
    };
    give(&mut simulation, 1, ItemStack::new(ItemKind::Stick, 2));
    // this tick sees the other item...
    assert_eq!(tick_for_actions(&mut simulation, &sent_packets), []);
    // ...and the next one starts over, as startDestroyBlock does
    assert_eq!(
        tick_for_actions(&mut simulation, &sent_packets),
        [
            (Action::AbortDestroyBlock, FLOOR),
            (Action::StartDestroyBlock, FLOOR)
        ]
    );

    // the count isn't part of the comparison (`isSameItemSameComponents`)
    give(&mut simulation, 2, ItemStack::new(ItemKind::Stick, 1));
    for _ in 0..3 {
        assert_eq!(tick_for_actions(&mut simulation, &sent_packets), []);
    }
    assert!(simulation.has_component::<Mining>());
}
