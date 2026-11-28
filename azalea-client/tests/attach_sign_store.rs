//! Sign-type block entities (sign, hanging sign, banner, skull) are always
//! kept under `KeepSignBlockEntities`. The world's sign keepers decide this,
//! under a process-wide byte cap.
//!
//! This is its own test binary because the byte counter is process-wide.
//! Each test here holds the test lock.

use std::sync::Arc;

use azalea_buf::AzBuf;
use azalea_client::{
    attach_hooks::{KeepSignBlockEntities, ReplayStorage, reconcile_one},
    local_player::WorldHolder,
    test_utils::prelude::*,
};
use azalea_core::position::{BlockPos, ChunkBlockPos, ChunkPos};
use azalea_protocol::packets::{
    ConnectionProtocol,
    game::{
        ClientboundBlockEntityData, ClientboundBlockUpdate, ClientboundForgetLevelChunk,
        ClientboundLevelChunkWithLight, c_level_chunk_with_light::BlockEntity,
    },
};
use azalea_registry::builtin::{BlockEntityKind, BlockKind};
use azalea_world::{
    World,
    chunk::block_entities::{
        ChunkBlockEntities, replay_sign_store_overflowed, set_sign_store_cap, sign_store_bytes,
    },
};
use bevy_ecs::entity::Entity;
use parking_lot::RwLock;
use simdnbt::owned::{BaseNbt, Nbt, NbtCompound, NbtTag};

const SECTIONS: usize = (384 + 64) / 16;
const CHUNK: ChunkPos = ChunkPos { x: 0, z: 0 };
const SIGN: BlockPos = BlockPos { x: 3, y: 70, z: 5 };
const BANNER: BlockPos = BlockPos { x: 4, y: 70, z: 5 };
const CHEST: BlockPos = BlockPos { x: 9, y: 70, z: 9 };

type SharedWorld = Arc<RwLock<World>>;

fn text_nbt(text: &str) -> Nbt {
    Nbt::Some(BaseNbt::new(
        "",
        NbtCompound::from_values(vec![("text".into(), NbtTag::String(text.into()))]),
    ))
}

fn nbt_bytes(n: &Nbt) -> Vec<u8> {
    let mut v = Vec::new();
    n.azalea_write(&mut v).unwrap();
    v
}

fn entry(pos: BlockPos, kind: BlockEntityKind, text: &str) -> BlockEntity {
    BlockEntity {
        packed_xz: (((pos.x & 15) as u8) << 4) | (pos.z & 15) as u8,
        y: pos.y as u16,
        kind,
        data: text_nbt(text),
    }
}

/// Chunk 0, 0 with a sign, a banner and a chest.
fn chunk_with(sign: &str) -> ClientboundLevelChunkWithLight {
    let mut c = make_basic_empty_chunk(CHUNK, SECTIONS);
    c.chunk_data.block_entities = vec![
        entry(SIGN, BlockEntityKind::Sign, sign),
        entry(BANNER, BlockEntityKind::Banner, "banner"),
        entry(CHEST, BlockEntityKind::Chest, "chest"),
    ];
    c
}

fn data(pos: BlockPos, kind: BlockEntityKind, text: &str) -> ClientboundBlockEntityData {
    ClientboundBlockEntityData {
        pos,
        block_entity_type: kind,
        tag: text_nbt(text),
    }
}

fn login() -> Simulation {
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    simulation
}

fn world_of(simulation: &Simulation, entity: Entity) -> SharedWorld {
    simulation
        .app
        .world()
        .get::<WorldHolder>(entity)
        .unwrap()
        .shared
        .clone()
}

fn stored_in(w: &SharedWorld, pos: BlockPos) -> Option<Vec<u8>> {
    let chunk = w.read().chunks.get(&ChunkPos::from(pos))?;
    let chunk = chunk.read();
    chunk
        .block_entities
        .get(&ChunkBlockPos::from(pos))
        .map(|e| e.nbt.to_vec())
}

fn signs_known(w: &SharedWorld) -> bool {
    let chunk = w.read().chunks.get(&CHUNK).unwrap();
    chunk.read().block_entities.signs_known()
}

fn sign_len(text: &str) -> usize {
    nbt_bytes(&text_nbt(text)).len()
}

fn keeper() -> (Simulation, SharedWorld) {
    let mut simulation = login();
    let entity = simulation.entity;
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(KeepSignBlockEntities);
    reconcile_one(simulation.app.world_mut(), entity);
    let w = world_of(&simulation, entity);
    (simulation, w)
}

#[test]
fn with_only_the_marker_sign_kinds_are_kept_and_counted() {
    let _lock = init();
    let start = sign_store_bytes();
    let (mut simulation, w) = keeper();
    simulation.receive_packet(chunk_with("hello"));
    simulation.tick();
    assert_eq!(stored_in(&w, SIGN), Some(nbt_bytes(&text_nbt("hello"))));
    assert_eq!(stored_in(&w, BANNER), Some(nbt_bytes(&text_nbt("banner"))));
    assert_eq!(stored_in(&w, CHEST), None, "a chest is not a sign kind");
    assert!(signs_known(&w));
    assert_eq!(
        sign_store_bytes(),
        start + sign_len("hello") + sign_len("banner")
    );

    // Block entity data updates the sign's text. A chest's data is not kept.
    simulation.receive_packet(data(SIGN, BlockEntityKind::Sign, "changed"));
    simulation.receive_packet(data(CHEST, BlockEntityKind::Chest, "x"));
    simulation.tick();
    assert_eq!(stored_in(&w, SIGN), Some(nbt_bytes(&text_nbt("changed"))));
    assert_eq!(stored_in(&w, CHEST), None);
    assert_eq!(
        sign_store_bytes(),
        start + sign_len("changed") + sign_len("banner")
    );

    // a block change to stone removes the entry
    simulation.receive_packet(ClientboundBlockUpdate {
        pos: SIGN,
        block_state: BlockKind::Stone.into(),
    });
    simulation.tick();
    assert_eq!(stored_in(&w, SIGN), None);
    assert_eq!(sign_store_bytes(), start + sign_len("banner"));

    // Dropping the chunk removes its entries and the counter comes back.
    simulation.receive_packet(ClientboundForgetLevelChunk { pos: CHUNK });
    simulation.tick();
    assert!(w.read().chunks.get(&CHUNK).is_none());
    assert_eq!(sign_store_bytes(), start);
}

#[test]
fn a_sign_placed_and_written_in_one_batch_is_stored_once() {
    let _lock = init();
    let start = sign_store_bytes();
    let (mut simulation, w) = keeper();
    simulation.receive_packet(make_basic_empty_chunk(CHUNK, SECTIONS));
    simulation.tick();
    // The queued path: the block, then its data, in one batch.
    simulation.receive_packet(ClientboundBlockUpdate {
        pos: SIGN,
        block_state: BlockKind::OakSign.into(),
    });
    simulation.receive_packet(data(SIGN, BlockEntityKind::Sign, "placed"));
    simulation.tick();
    assert_eq!(stored_in(&w, SIGN), Some(nbt_bytes(&text_nbt("placed"))));
    assert_eq!(sign_store_bytes(), start + sign_len("placed"));
    simulation.receive_packet(ClientboundForgetLevelChunk { pos: CHUNK });
    simulation.tick();
    assert_eq!(sign_store_bytes(), start);
}

#[test]
fn the_cap_refuses_and_counts() {
    let _lock = init();
    let start = sign_store_bytes();
    let overflowed = replay_sign_store_overflowed();
    let (mut simulation, w) = keeper();
    // room for the sign, not the banner
    set_sign_store_cap(start + sign_len("hello"));
    simulation.receive_packet(chunk_with("hello"));
    simulation.tick();
    set_sign_store_cap(azalea_world::chunk::block_entities::SIGN_STORE_BYTES);
    assert_eq!(stored_in(&w, SIGN), Some(nbt_bytes(&text_nbt("hello"))));
    assert_eq!(stored_in(&w, BANNER), None, "over the cap: not stored");
    assert_eq!(replay_sign_store_overflowed(), overflowed + 1);
    assert_eq!(sign_store_bytes(), start + sign_len("hello"));
    simulation.receive_packet(ClientboundForgetLevelChunk { pos: CHUNK });
    simulation.tick();
    assert_eq!(sign_store_bytes(), start);
}

#[test]
fn a_shared_chunk_parsed_without_the_marker_gets_its_signs_from_the_next_keeper() {
    let _lock = init();
    let start = sign_store_bytes();
    let mut simulation = login();
    let a = simulation.entity;
    let b = simulation.add_client(5678, "other");
    simulation.receive_packet_for(b, default_login_packet());
    simulation.tick();
    let w = world_of(&simulation, a);
    // a (no marker) parses first
    simulation.receive_packet(chunk_with("hello"));
    simulation.tick();
    assert_eq!(stored_in(&w, SIGN), None);
    assert!(!signs_known(&w));
    // b keeps signs and is linked to the chunk without a parse
    simulation
        .app
        .world_mut()
        .entity_mut(b)
        .insert(KeepSignBlockEntities);
    simulation.tick();
    simulation.receive_packet_for(b, chunk_with("hello"));
    simulation.tick();
    assert_eq!(stored_in(&w, SIGN), Some(nbt_bytes(&text_nbt("hello"))));
    assert_eq!(stored_in(&w, BANNER), Some(nbt_bytes(&text_nbt("banner"))));
    assert_eq!(stored_in(&w, CHEST), None);
    assert!(signs_known(&w));
    let with_signs = sign_store_bytes();
    assert_eq!(with_signs, start + sign_len("hello") + sign_len("banner"));

    // a (no marker) re-parses the shared chunk. That is a whole replacement,
    // rebuilt from the world's counts, so the counter is unchanged.
    simulation.receive_packet(chunk_with("hello"));
    simulation.tick();
    assert_eq!(stored_in(&w, SIGN), Some(nbt_bytes(&text_nbt("hello"))));
    assert_eq!(sign_store_bytes(), with_signs);

    for e in [a, b] {
        simulation.receive_packet_for(e, ClientboundForgetLevelChunk { pos: CHUNK });
    }
    simulation.tick();
    assert_eq!(sign_store_bytes(), start);
}

#[test]
fn storage_off_leaves_sign_entries() {
    let _lock = init();
    let start = sign_store_bytes();
    let (mut simulation, w) = keeper();
    let entity = simulation.entity;
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(ReplayStorage);
    reconcile_one(simulation.app.world_mut(), entity);
    simulation.receive_packet(chunk_with("hello"));
    simulation.tick();
    assert_eq!(stored_in(&w, CHEST), Some(nbt_bytes(&text_nbt("chest"))));
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .remove::<ReplayStorage>();
    for _ in 0..10 {
        simulation.tick();
    }
    assert_eq!(stored_in(&w, CHEST), None, "the lazy entry cleared");
    assert_eq!(stored_in(&w, SIGN), Some(nbt_bytes(&text_nbt("hello"))));
    assert_eq!(stored_in(&w, BANNER), Some(nbt_bytes(&text_nbt("banner"))));
    assert_eq!(
        sign_store_bytes(),
        start + sign_len("hello") + sign_len("banner")
    );
    // A stale-epoch reset (storage on again, an update into the old set)
    // keeps them too.
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(ReplayStorage);
    reconcile_one(simulation.app.world_mut(), entity);
    simulation.receive_packet(data(CHEST, BlockEntityKind::Chest, "new"));
    simulation.tick();
    assert_eq!(stored_in(&w, SIGN), Some(nbt_bytes(&text_nbt("hello"))));
    simulation.receive_packet(ClientboundForgetLevelChunk { pos: CHUNK });
    simulation.tick();
    assert_eq!(sign_store_bytes(), start);
}

#[test]
fn a_clone_dropped_with_its_original_brings_the_counter_back() {
    let _lock = init();
    let start = sign_store_bytes();
    let mut a = ChunkBlockEntities::default();
    assert!(a.set(
        ChunkBlockPos::from(SIGN),
        BlockEntityKind::Sign,
        vec![1; 100].into()
    ));
    assert!(a.set(
        ChunkBlockPos::from(CHEST),
        BlockEntityKind::Chest,
        vec![1; 300].into()
    ));
    assert_eq!(
        sign_store_bytes(),
        start + 100,
        "non-sign entries don't count"
    );
    let b = a.clone();
    assert_eq!(sign_store_bytes(), start + 200);
    // replacing the sign entry moves the counter by the difference
    a.set(
        ChunkBlockPos::from(SIGN),
        BlockEntityKind::Sign,
        vec![1; 40].into(),
    );
    assert_eq!(sign_store_bytes(), start + 140);
    a.remove(&ChunkBlockPos::from(CHEST));
    assert_eq!(sign_store_bytes(), start + 140);
    drop(a);
    drop(b);
    assert_eq!(sign_store_bytes(), start);
}

/// Signs known under an old sign epoch are refilled when keepers come back.
/// An update that nobody kept in between must not leave the old text.
#[test]
fn signs_known_before_the_keepers_left_are_refilled_when_they_return() {
    let _lock = init();
    let start = sign_store_bytes();
    let mut simulation = login();
    let a = simulation.entity;
    let b = simulation.add_client(5678, "other");
    simulation.receive_packet_for(b, default_login_packet());
    simulation
        .app
        .world_mut()
        .entity_mut(a)
        .insert(KeepSignBlockEntities);
    simulation.tick();
    let w = world_of(&simulation, a);
    simulation.receive_packet(chunk_with("hello"));
    simulation.tick();
    simulation.receive_packet_for(b, chunk_with("hello"));
    simulation.tick();
    assert_eq!(stored_in(&w, SIGN), Some(nbt_bytes(&text_nbt("hello"))));
    // The keeper leaves. b (no marker) gets a text update that nobody keeps.
    simulation.disconnect();
    simulation.tick();
    simulation.tick();
    simulation.receive_packet_for(b, data(SIGN, BlockEntityKind::Sign, "new"));
    simulation.tick();
    assert_eq!(stored_in(&w, SIGN), Some(nbt_bytes(&text_nbt("hello"))));
    // the keeper comes back into the same world and is linked to b's chunk
    simulation.reconnect();
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    assert!(Arc::ptr_eq(&w, &world_of(&simulation, a)), "the same world");
    let mut fresh = chunk_with("new");
    fresh.chunk_data.block_entities.truncate(1);
    simulation.receive_packet(fresh);
    simulation.tick();
    assert_eq!(
        stored_in(&w, SIGN),
        Some(nbt_bytes(&text_nbt("new"))),
        "the stale text was kept"
    );
    assert_eq!(
        stored_in(&w, BANNER),
        None,
        "the packet's sign set replaced it"
    );
    for e in [a, b] {
        simulation.receive_packet_for(e, ClientboundForgetLevelChunk { pos: CHUNK });
    }
    simulation.tick();
    assert_eq!(sign_store_bytes(), start);
}
