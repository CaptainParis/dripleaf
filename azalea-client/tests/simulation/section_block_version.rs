//! A section's block version. Every packet path that writes a block moves the
//! version of the section it writes, including the bot's own predicted break
//! and the rollback from its ack. A chunk loaded again never reuses a version
//! that a section of the old chunk had, so a planner that compares versions
//! never misses a change.

use std::collections::HashSet;

use azalea_client::{mining::StartMiningBlockEvent, test_utils::prelude::*};
use azalea_core::position::{BlockPos, ChunkPos, ChunkSectionBlockPos, ChunkSectionPos};
use azalea_protocol::packets::{
    ConnectionProtocol,
    game::{
        ClientboundBlockChangedAck, ClientboundBlockUpdate, ClientboundSectionBlocksUpdate,
        c_section_blocks_update::BlockStateWithPosition,
    },
};
use azalea_registry::builtin::BlockKind;

fn version(sim: &Simulation, pos: BlockPos) -> u64 {
    let chunk = sim.chunk(ChunkPos::from(pos)).expect("the chunk");
    let c = chunk.read();
    // the login's dimension starts at y = -64
    c.sections[((pos.y + 64) / 16) as usize].block_version()
}

#[test]
fn every_block_write_path_moves_the_section_version() {
    let _lock = init();
    let mut sim = Simulation::new(ConnectionProtocol::Game);
    sim.receive_packet(default_login_packet());
    sim.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    sim.tick();

    let pos = BlockPos::new(1, 2, 3);
    let mut seen = vec![version(&sim, pos)];
    let mut moved = |sim: &Simulation, what: &str| {
        let v = version(sim, pos);
        assert_ne!(Some(&v), seen.last(), "{what}: the version did not move");
        seen.push(v);
    };

    sim.receive_packet(ClientboundBlockUpdate {
        pos,
        block_state: BlockKind::Tnt.into(),
    });
    sim.tick();
    moved(&sim, "block update");

    sim.receive_packet(ClientboundSectionBlocksUpdate {
        section_pos: ChunkSectionPos::new(0, 0, 0),
        states: vec![BlockStateWithPosition {
            pos: ChunkSectionBlockPos::new(5, 2, 3),
            state: BlockKind::Stone.into(),
        }],
    });
    sim.tick();
    moved(&sim, "section blocks update");

    // the bot's own predicted break (tnt breaks at once), then the ack with
    // no block from the server: rolled back to tnt
    sim.write_message(StartMiningBlockEvent {
        entity: sim.entity,
        position: pos,
        force: true,
    });
    sim.tick();
    assert_eq!(sim.get_block_state(pos), Some(BlockKind::Air.into()));
    moved(&sim, "predicted break");
    sim.receive_packet(ClientboundBlockChangedAck { seq: 1 });
    sim.tick();
    assert_eq!(sim.get_block_state(pos), Some(BlockKind::Tnt.into()));
    moved(&sim, "ack rollback");
}

#[test]
fn a_chunk_loaded_again_never_repeats_an_old_version() {
    let _lock = init();
    let mut sim = Simulation::new(ConnectionProtocol::Game);
    sim.receive_packet(default_login_packet());
    sim.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    sim.tick();
    let pos = BlockPos::new(1, 2, 3);
    let mut seen = HashSet::new();
    assert!(seen.insert(version(&sim, pos)));
    for i in 0..20 {
        sim.receive_packet(ClientboundBlockUpdate {
            pos,
            block_state: if i % 2 == 0 {
                BlockKind::Stone.into()
            } else {
                BlockKind::Air.into()
            },
        });
        sim.tick();
        assert!(seen.insert(version(&sim, pos)));
    }
    // the same chunk again, as a server resends it
    sim.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    sim.tick();
    let v = version(&sim, pos);
    assert!(
        seen.insert(v),
        "a reloaded section took an old version {v:#x}"
    );
}

#[test]
fn a_chunk_forgotten_then_sent_again_never_repeats_an_old_version() {
    use azalea_protocol::packets::game::ClientboundForgetLevelChunk;
    let _lock = init();
    let mut sim = Simulation::new(ConnectionProtocol::Game);
    sim.receive_packet(default_login_packet());
    sim.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    sim.tick();
    let pos = BlockPos::new(1, 2, 3);
    sim.receive_packet(ClientboundBlockUpdate {
        pos,
        block_state: BlockKind::Stone.into(),
    });
    sim.tick();
    let before = version(&sim, pos);
    sim.receive_packet(ClientboundForgetLevelChunk {
        pos: ChunkPos::new(0, 0),
    });
    sim.tick();
    sim.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    sim.tick();
    let after = version(&sim, pos);
    assert_ne!(
        after, before,
        "the resent chunk's section took the old version"
    );
}
