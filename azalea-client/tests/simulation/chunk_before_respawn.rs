//! Packets are handled in order. Vanilla handles each on the main thread as
//! it comes. Chunk data and block updates that arrive before a `Respawn` (or
//! a play `Login`) apply to the old level, which then goes, and those after
//! it apply to the new one.
//!
//! Azalea queues chunks (`ReceiveChunkEvent`) and block updates
//! (`QueuedServerBlockUpdates`) for systems that run after every packet of
//! the frame. Before this fix, one that arrived before a world change in the
//! same frame was applied to the new world. Leaving the End 2 s after
//! arriving showed it: the End's 16-section chunks were decoded against the
//! overworld's 384 blocks and failed with `Chunk` decode errors.

use azalea_client::test_utils::prelude::*;
use azalea_core::{
    decode_errors::{decode_errors, reset_decode_errors},
    position::{BlockPos, ChunkPos},
};
use azalea_protocol::packets::{
    ConnectionProtocol,
    config::{ClientboundFinishConfiguration, ClientboundRegistryData},
    game::ClientboundBlockUpdate,
};
use azalea_registry::{
    DataRegistry, builtin::BlockKind, data::DimensionKind, identifier::Identifier,
};
use simdnbt::owned::{NbtCompound, NbtTag};

fn dimension(height: i32, min_y: i32) -> Option<NbtCompound> {
    Some(NbtCompound::from_values(vec![
        ("height".into(), NbtTag::Int(height)),
        ("logical_height".into(), NbtTag::Int(height)),
        ("min_y".into(), NbtTag::Int(min_y)),
    ]))
}

/// In game in `minecraft:the_end` (256 high); dimension type 1 is the
/// overworld (384 high).
fn in_the_end() -> Simulation {
    in_world(0, "minecraft:the_end")
}

/// In game in `name` of dimension type `kind` (0 the End, 1 the overworld).
fn in_world(kind: u32, name: &str) -> Simulation {
    let mut simulation = Simulation::new(ConnectionProtocol::Configuration);
    simulation.receive_packet(ClientboundRegistryData {
        registry_id: Identifier::new("minecraft:dimension_type"),
        entries: vec![
            (Identifier::new("minecraft:the_end"), dimension(256, 0)),
            (Identifier::new("minecraft:overworld"), dimension(384, -64)),
        ]
        .into_iter()
        .collect(),
    });
    simulation.tick();
    simulation.receive_packet(ClientboundFinishConfiguration);
    simulation.tick();
    simulation.receive_packet(make_basic_login_packet(
        DimensionKind::new_raw(kind),
        Identifier::new(name),
    ));
    simulation.tick();
    simulation
}

fn to_the_overworld() -> azalea_protocol::packets::game::ClientboundRespawn {
    let mut p = make_basic_respawn_packet(
        DimensionKind::new_raw(1),
        Identifier::new("minecraft:overworld"),
    );
    p.data_to_keep = 3;
    p
}

#[test]
fn chunk_before_a_respawn_stays_with_the_old_world() {
    let _lock = init();
    let mut simulation = in_the_end();
    reset_decode_errors();
    let old = ChunkPos::new(3, 0);
    let new = ChunkPos::new(0, 0);
    // one frame: an End chunk, the Respawn, an overworld chunk
    simulation.receive_packet(make_basic_empty_chunk(old, 256 / 16));
    simulation.receive_packet(to_the_overworld());
    simulation.receive_packet(make_basic_empty_chunk(new, (384 + 64) / 16));
    simulation.tick();
    simulation.tick();

    let errors = decode_errors();
    assert_eq!(errors.total(), 0, "{errors:?}");
    assert!(
        simulation.chunk(old).is_none(),
        "the End's chunk is not in the overworld"
    );
    assert!(
        simulation.chunk(new).is_some(),
        "the chunk after the Respawn is the overworld's"
    );
}

#[test]
fn block_update_before_a_respawn_stays_with_the_old_world() {
    let _lock = init();
    let mut simulation = in_the_end();
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), 256 / 16));
    simulation.tick();
    let pos = BlockPos::new(1, 2, 3);
    // one frame: a block update for the End, the Respawn, the overworld's
    // chunk at the same position
    simulation.receive_packet(ClientboundBlockUpdate {
        pos,
        block_state: BlockKind::Tnt.into(),
    });
    simulation.receive_packet(to_the_overworld());
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    simulation.tick();
    simulation.tick();
    assert_eq!(
        simulation.get_block_state(pos),
        Some(BlockKind::Air.into()),
        "the End's block update is not applied to the overworld"
    );
}

/// The block at `pos` in a chunk the test holds (it stays loaded in the
/// shared world while held).
fn block_in(
    chunk: &std::sync::Arc<parking_lot::RwLock<azalea_world::Chunk>>,
    pos: BlockPos,
    min_y: i32,
) -> Option<azalea_block::BlockState> {
    chunk
        .read()
        .get_block_state(&azalea_core::position::ChunkBlockPos::from(&pos), min_y)
}

// a Respawn into the same dimension keeps the level
// (vanilla handleRespawn), so a block update before it still applies
#[test]
fn same_dimension_respawn_keeps_block_updates() {
    let _lock = init();
    let mut simulation = in_the_end();
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), 256 / 16));
    simulation.tick();
    let chunk = simulation.chunk(ChunkPos::new(0, 0)).expect("loaded");
    let pos = BlockPos::new(1, 2, 3);
    simulation.receive_packet(ClientboundBlockUpdate {
        pos,
        block_state: BlockKind::Tnt.into(),
    });
    simulation.receive_packet(make_basic_respawn_packet(
        DimensionKind::new_raw(0),
        Identifier::new("minecraft:the_end"),
    ));
    simulation.tick();
    assert_eq!(block_in(&chunk, pos, 0), Some(BlockKind::Tnt.into()));
}

// a Respawn whose dimension type isn't in the registries is dropped without a
// world change: block updates before it still apply
#[test]
fn respawn_with_an_unknown_dimension_type_keeps_block_updates() {
    let _lock = init_expecting_errors();
    let mut simulation = in_the_end();
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), 256 / 16));
    simulation.tick();
    let chunk = simulation.chunk(ChunkPos::new(0, 0)).expect("loaded");
    let pos = BlockPos::new(1, 2, 3);
    simulation.receive_packet(ClientboundBlockUpdate {
        pos,
        block_state: BlockKind::Tnt.into(),
    });
    simulation.receive_packet(make_basic_respawn_packet(
        DimensionKind::new_raw(7),
        Identifier::new("minecraft:overworld"),
    ));
    simulation.tick();
    assert_eq!(block_in(&chunk, pos, 0), Some(BlockKind::Tnt.into()));
}

// a play Login into another world (configuration re-entry) is a world change:
// the old world's block updates stay with it
#[test]
fn block_update_before_a_login_stays_with_the_old_world() {
    let _lock = init();
    let mut simulation = in_the_end();
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), 256 / 16));
    simulation.tick();
    let pos = BlockPos::new(1, 2, 3);
    simulation.receive_packet(ClientboundBlockUpdate {
        pos,
        block_state: BlockKind::Tnt.into(),
    });
    simulation.receive_packet(make_basic_login_packet(
        DimensionKind::new_raw(1),
        Identifier::new("minecraft:overworld"),
    ));
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    simulation.tick();
    simulation.tick();
    assert_eq!(simulation.get_block_state(pos), Some(BlockKind::Air.into()));
}

// vanilla handleLogin always builds a new ClientLevel. Here a Login into a
// dimension of the same name (a proxy's server switch, configuration
// re-entry) gets the same shared world, because worlds are kept by name. The
// world tag alone would then keep the old server's block updates for chunks
// other bots of the swarm still hold.
#[test]
fn same_name_login_drops_block_updates() {
    let _lock = init();
    let mut simulation = in_the_end();
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), 256 / 16));
    simulation.tick();
    // held, as another bot in the same shared world would hold it
    let chunk = simulation.chunk(ChunkPos::new(0, 0)).expect("loaded");
    let pos = BlockPos::new(1, 2, 3);
    simulation.receive_packet(ClientboundBlockUpdate {
        pos,
        block_state: BlockKind::Tnt.into(),
    });
    simulation.receive_packet(make_basic_login_packet(
        DimensionKind::new_raw(0),
        Identifier::new("minecraft:the_end"),
    ));
    simulation.tick();
    simulation.tick();
    assert_eq!(
        block_in(&chunk, pos, 0),
        Some(BlockKind::Air.into()),
        "the old server's block update is not applied after a Login"
    );
}

/// In the overworld with chunk 0 0 loaded, then in the End: the overworld's
/// world and chunk held by the test (as other bots of a swarm would hold
/// them), so a Respawn back gets the same shared world and chunk.
fn overworld_held_then_the_end() -> (
    Simulation,
    std::sync::Arc<parking_lot::RwLock<azalea_world::World>>,
    std::sync::Arc<parking_lot::RwLock<azalea_world::Chunk>>,
) {
    let mut simulation = in_world(1, "minecraft:overworld");
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    simulation.tick();
    let world = simulation
        .component::<azalea_client::local_player::WorldHolder>()
        .shared
        .clone();
    let chunk = simulation.chunk(ChunkPos::new(0, 0)).expect("loaded");
    simulation.receive_packet(make_basic_respawn_packet(
        DimensionKind::new_raw(0),
        Identifier::new("minecraft:the_end"),
    ));
    simulation.tick();
    (simulation, world, chunk)
}

// no chunk packet after the Respawn (which would drop
// the queue for its own chunk anyway), so only the world tag keeps the End's
// update off the overworld chunk
#[test]
fn end_block_update_does_not_reach_a_held_overworld_chunk() {
    let _lock = init();
    let (mut simulation, world, chunk) = overworld_held_then_the_end();
    let pos = BlockPos::new(1, 2, 3);
    simulation.receive_packet(ClientboundBlockUpdate {
        pos,
        block_state: BlockKind::Tnt.into(),
    });
    simulation.receive_packet(to_the_overworld());
    simulation.tick();
    simulation.tick();
    assert!(std::sync::Arc::ptr_eq(
        &world,
        &simulation
            .component::<azalea_client::local_player::WorldHolder>()
            .shared
    ));
    assert_eq!(block_in(&chunk, pos, -64), Some(BlockKind::Air.into()));
}

// a chunk packet drops the queued updates for its chunk into the prediction
// handler (vanilla's setServerVerifiedBlockState on the old chunk). Updates
// queued in a world the client has left must not go there, or the next ack
// would put the End's block into the overworld.
#[test]
fn chunk_after_a_respawn_keeps_old_world_updates_out_of_predictions() {
    use azalea_client::interact::BlockStatePredictionHandler;
    use azalea_protocol::packets::game::ClientboundBlockChangedAck;
    let _lock = init();
    let (mut simulation, _world, chunk) = overworld_held_then_the_end();
    let pos = BlockPos::new(1, 2, 3);
    let seq = {
        let mut seq = 0;
        simulation.with_component_mut::<BlockStatePredictionHandler>(|h| {
            seq = h.start_predicting();
            h.retain_known_server_state(pos, BlockKind::Air.into(), Default::default());
        });
        seq
    };
    simulation.receive_packet(ClientboundBlockUpdate {
        pos,
        block_state: BlockKind::Tnt.into(),
    });
    simulation.receive_packet(to_the_overworld());
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    simulation.tick();
    simulation.receive_packet(ClientboundBlockChangedAck { seq });
    simulation.tick();
    assert_eq!(simulation.get_block_state(pos), Some(BlockKind::Air.into()));
    drop(chunk);
}
