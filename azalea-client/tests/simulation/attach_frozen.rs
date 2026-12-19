//! A frozen local player doesn't move, fall, or send movement or input.
//! Walking requested while frozen does nothing. A server teleport still sets
//! its position. Once unfrozen, it moves again. The freeze is per player: the
//! other players of the app (a swarm) go on.

use std::sync::Arc;

use azalea_client::{
    StartWalkEvent, WalkDirection, packet::game::SendGamePacketEvent, test_utils::prelude::*,
};
use azalea_core::position::{BlockPos, ChunkPos, Vec3};
use azalea_entity::{Frozen, LookDirection, Position};
use azalea_protocol::{
    common::movements::{PositionMoveRotation, RelativeMovements},
    packets::{
        ConnectionProtocol, ProtocolPacket,
        game::{
            ClientboundBlockUpdate, ClientboundPlayerPosition, ClientboundSetChunkCacheCenter,
            ServerboundGamePacket,
        },
    },
};
use azalea_registry::builtin::BlockKind;
use bevy_ecs::{entity::Entity, observer::On};
use parking_lot::Mutex;

fn names(sent: &SentPackets) -> Vec<&'static str> {
    let mut out = Vec::new();
    while let Some(p) = sent.next() {
        out.push(ServerboundGamePacket::name(&p));
    }
    out
}

fn teleport(id: u32, pos: Vec3) -> ClientboundPlayerPosition {
    ClientboundPlayerPosition {
        id,
        change: PositionMoveRotation {
            pos,
            delta: Vec3::ZERO,
            look_direction: LookDirection::default(),
        },
        relative: RelativeMovements::all_absolute(),
    }
}

#[test]
fn frozen_player_neither_moves_nor_sends_movement() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let sent = SentPackets::new(&mut simulation);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    simulation.receive_packet(ClientboundSetChunkCacheCenter { x: 1, z: 23 });
    simulation.receive_packet(make_basic_empty_chunk(
        ChunkPos::new(1, 23),
        (384 + 64) / 16,
    ));
    simulation.receive_packet(ClientboundBlockUpdate {
        pos: BlockPos::new(31, 63, 370),
        block_state: BlockKind::Stone.into(),
    });
    simulation.receive_packet(teleport(1, Vec3::new(31.5, 64., 370.5)));
    simulation.tick();
    simulation.tick();

    let entity = simulation.entity;
    simulation.app.world_mut().entity_mut(entity).insert(Frozen);
    // in the air: unfrozen it would fall
    simulation.receive_packet(teleport(2, Vec3::new(31.5, 80., 370.5)));
    simulation.tick();
    sent.clear();
    simulation.write_message(StartWalkEvent {
        entity,
        direction: WalkDirection::Forward,
    });
    for _ in 0..10 {
        simulation.tick();
    }
    assert_eq!(
        *simulation.component::<Position>(),
        Vec3::new(31.5, 80., 370.5)
    );
    let n = names(&sent);
    for no in [
        "player_input",
        "move_player_pos",
        "move_player_pos_rot",
        "move_player_rot",
        "move_player_status_only",
        "player_command",
    ] {
        assert!(!n.contains(&no), "{no} sent while frozen: {n:?}");
    }

    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .remove::<Frozen>();
    for _ in 0..5 {
        simulation.tick();
    }
    assert!(
        simulation.component::<Position>().y < 80.,
        "falls once unfrozen"
    );
    let n = names(&sent);
    assert!(n.iter().any(|p| p.starts_with("move_player")), "{n:?}");
}

#[test]
fn frozen_player_neither_mines_nor_attacks_nor_uses_items() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let sent = SentPackets::new(&mut simulation);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    simulation.receive_packet(ClientboundSetChunkCacheCenter { x: 1, z: 23 });
    simulation.receive_packet(make_basic_empty_chunk(
        ChunkPos::new(1, 23),
        (384 + 64) / 16,
    ));
    simulation.receive_packet(ClientboundBlockUpdate {
        pos: BlockPos::new(31, 63, 370),
        block_state: BlockKind::Stone.into(),
    });
    simulation.receive_packet(teleport(1, Vec3::new(31.5, 64., 370.5)));
    simulation.receive_packet(make_basic_add_entity(
        azalea_registry::builtin::EntityKind::Zombie,
        50,
        (32.5, 64., 370.5),
    ));
    simulation.tick();
    simulation.tick();
    let entity = simulation.entity;
    let target = simulation
        .app
        .world()
        .get::<azalea_entity::indexing::EntityIdIndex>(entity)
        .unwrap()
        .get_by_minecraft_entity(azalea_core::entity_id::MinecraftEntityId(50))
        .expect("zombie");
    simulation.app.world_mut().entity_mut(entity).insert(Frozen);
    sent.clear();
    simulation.write_message(azalea_client::mining::StartMiningBlockEvent {
        entity,
        position: BlockPos::new(31, 63, 370),
        force: true,
    });
    simulation.write_message(azalea_client::attack::AttackEvent { entity, target });
    simulation.write_message(azalea_client::interact::StartUseItemEvent {
        entity,
        hand: azalea_protocol::packets::game::s_interact::InteractionHand::MainHand,
        force_block: Some(BlockPos::new(31, 63, 370)),
    });
    for _ in 0..10 {
        simulation.tick();
    }
    let n = names(&sent);
    for no in [
        "player_action",
        "interact",
        "swing",
        "use_item",
        "use_item_on",
    ] {
        assert!(!n.contains(&no), "{no} sent while frozen: {n:?}");
    }
    assert_eq!(
        simulation.get_block_state(BlockPos::new(31, 63, 370)),
        Some(BlockKind::Stone.into()),
        "nothing mined"
    );
}

/// The names of the game packets `entity` sends from now on.
fn record_sent(simulation: &mut Simulation, entity: Entity) -> Arc<Mutex<Vec<&'static str>>> {
    let log = Arc::new(Mutex::new(Vec::new()));
    let l = log.clone();
    simulation
        .app
        .add_observer(move |sent: On<SendGamePacketEvent>| {
            if sent.sent_by == entity {
                l.lock().push(ServerboundGamePacket::name(&sent.packet));
            }
        });
    log
}

/// Two clients of one app, logged in and standing on the stone block at
/// (31, 63, 370).
fn two_clients() -> (Simulation, Entity, Entity) {
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let first = simulation.entity;
    let second = simulation.add_client(5678, "second");
    for e in [first, second] {
        simulation.receive_packet_for(e, default_login_packet());
    }
    simulation.tick();
    for e in [first, second] {
        simulation.receive_packet_for(e, ClientboundSetChunkCacheCenter { x: 1, z: 23 });
        simulation.receive_packet_for(
            e,
            make_basic_empty_chunk(ChunkPos::new(1, 23), (384 + 64) / 16),
        );
        simulation.receive_packet_for(
            e,
            ClientboundBlockUpdate {
                pos: BlockPos::new(31, 63, 370),
                block_state: BlockKind::Stone.into(),
            },
        );
        simulation.receive_packet_for(e, teleport(1, Vec3::new(31.5, 64., 370.5)));
    }
    simulation.tick();
    simulation.tick();
    (simulation, first, second)
}

/// The freeze used to be a run condition of the whole app: with one player
/// frozen (a human attached to one bot of a swarm), no player of the app
/// moved, fell or sent its position.
#[test]
fn a_frozen_player_does_not_freeze_the_other_players() {
    let _lock = init();
    let (mut simulation, frozen, other) = two_clients();
    let frozen_sent = record_sent(&mut simulation, frozen);
    let other_sent = record_sent(&mut simulation, other);

    simulation.app.world_mut().entity_mut(frozen).insert(Frozen);
    // both in the air
    for e in [frozen, other] {
        simulation.receive_packet_for(e, teleport(2, Vec3::new(31.5, 80., 370.5)));
    }
    simulation.tick();
    frozen_sent.lock().clear();
    other_sent.lock().clear();
    for entity in [frozen, other] {
        simulation.write_message(StartWalkEvent {
            entity,
            direction: WalkDirection::Forward,
        });
    }
    for _ in 0..10 {
        simulation.tick();
    }

    let world = simulation.app.world();
    assert_eq!(
        **world.get::<Position>(frozen).unwrap(),
        Vec3::new(31.5, 80., 370.5),
        "the frozen player stays"
    );
    let other_pos = **world.get::<Position>(other).unwrap();
    assert!(other_pos.y < 80., "the other player falls: {other_pos:?}");
    assert!(
        other_pos.x != 31.5 || other_pos.z != 370.5,
        "the other player walks: {other_pos:?}"
    );

    let n = frozen_sent.lock().clone();
    for no in [
        "player_input",
        "move_player_pos",
        "move_player_pos_rot",
        "move_player_rot",
        "move_player_status_only",
        "player_command",
    ] {
        assert!(!n.contains(&no), "{no} sent by the frozen player: {n:?}");
    }
    let n = other_sent.lock().clone();
    assert!(n.contains(&"player_input"), "{n:?}");
    assert!(n.iter().any(|p| p.starts_with("move_player")), "{n:?}");

    // the forward model follows the same rule
    assert!(azalea_client::predict::capture(world, frozen).is_none());
    assert!(azalea_client::predict::capture(world, other).is_some());
}

/// Mining, attacks and item use of the other players go on too.
#[test]
fn the_other_players_mine_attack_and_use_items_while_one_is_frozen() {
    let _lock = init();
    let (mut simulation, frozen, other) = two_clients();
    for e in [frozen, other] {
        simulation.receive_packet_for(
            e,
            make_basic_add_entity(
                azalea_registry::builtin::EntityKind::Zombie,
                50,
                (32.5, 64., 370.5),
            ),
        );
    }
    simulation.tick();
    simulation.tick();
    let target = |simulation: &Simulation, e: Entity| {
        simulation
            .app
            .world()
            .get::<azalea_entity::indexing::EntityIdIndex>(e)
            .unwrap()
            .get_by_minecraft_entity(azalea_core::entity_id::MinecraftEntityId(50))
            .expect("zombie")
    };
    let frozen_sent = record_sent(&mut simulation, frozen);
    let other_sent = record_sent(&mut simulation, other);
    simulation.app.world_mut().entity_mut(frozen).insert(Frozen);

    // one request per tick, as a bot would act
    for entity in [frozen, other] {
        let target = target(&simulation, entity);
        simulation.write_message(azalea_client::attack::AttackEvent { entity, target });
    }
    simulation.tick();
    simulation.tick();
    for entity in [frozen, other] {
        simulation.write_message(azalea_client::interact::StartUseItemEvent {
            entity,
            hand: azalea_protocol::packets::game::s_interact::InteractionHand::MainHand,
            force_block: Some(BlockPos::new(31, 63, 370)),
        });
    }
    simulation.tick();
    simulation.tick();
    for entity in [frozen, other] {
        simulation.write_message(azalea_client::mining::StartMiningBlockEvent {
            entity,
            position: BlockPos::new(31, 63, 370),
            force: true,
        });
    }
    for _ in 0..5 {
        simulation.tick();
    }

    let n = frozen_sent.lock().clone();
    for no in [
        "player_action",
        "interact",
        "swing",
        "use_item",
        "use_item_on",
    ] {
        assert!(!n.contains(&no), "{no} sent by the frozen player: {n:?}");
    }
    let n = other_sent.lock().clone();
    for yes in ["interact", "swing", "use_item_on", "player_action"] {
        assert!(
            n.contains(&yes),
            "{yes} not sent by the other player: {n:?}"
        );
    }
}
