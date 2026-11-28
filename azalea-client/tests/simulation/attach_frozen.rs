//! A frozen local player doesn't move, fall, or send movement or input.
//! Walking requested while frozen does nothing. A server teleport still sets
//! its position. Once unfrozen, it moves again.

use azalea_client::{StartWalkEvent, WalkDirection, test_utils::prelude::*};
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
