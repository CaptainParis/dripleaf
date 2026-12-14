//! Lazy replay storage in the client:
//! - the client's own state, kept under `KeepOwnState`
//! - chunks linked from a shared world
//! - per-world storage counts, epochs, and the clear when storage goes off
//! - interned tab list sessions

use std::sync::Arc;

use azalea_buf::AzBuf;
use azalea_client::{
    attach_hooks::{
        CountedIn, KeepOwnState, KeepSignBlockEntities, ReplayEntityState, ReplayStorage,
        ReplayTabExtras, reconcile_one,
    },
    local_player::WorldHolder,
    test_utils::prelude::*,
};
use azalea_core::{
    entity_id::MinecraftEntityId,
    position::{BlockPos, ChunkBlockPos, ChunkPos},
};
use azalea_entity::{
    EntityDataItem, EntityDataValue, EntityMetadataItems, indexing::EntityIdIndex,
};
use azalea_protocol::packets::{
    ConnectionProtocol,
    config::{ClientboundFinishConfiguration, ClientboundRegistryData},
    game::{
        ClientboundBlockEntityData, ClientboundLevelChunkWithLight, ClientboundSetEntityData,
        ClientboundSetEntityLink, ClientboundSetPassengers, ClientboundStartConfiguration,
        ClientboundUpdateAttributes, c_level_chunk_with_light::BlockEntity,
        c_update_attributes::AttributeSnapshot,
    },
};
use azalea_registry::{
    DataRegistry,
    builtin::{Attribute, BlockEntityKind, EntityKind},
    data::DimensionKind,
    identifier::Identifier,
};
use azalea_world::{ReplayCounts, World};
use parking_lot::RwLock;
use simdnbt::owned::{BaseNbt, Nbt, NbtCompound, NbtTag};

const SECTIONS: usize = (384 + 64) / 16;
const CHUNK: ChunkPos = ChunkPos { x: 0, z: 0 };
/// The player id in `default_login_packet`.
const OWN: i32 = 0;
const MOB: i32 = 77;

fn login() -> Simulation {
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    simulation
}

fn insert(simulation: &mut Simulation, bundle: impl bevy_ecs::bundle::Bundle) {
    let entity = simulation.entity;
    simulation.app.world_mut().entity_mut(entity).insert(bundle);
}

fn state_of(simulation: &Simulation, id: i32) -> Option<ReplayEntityState> {
    let e = simulation
        .app
        .world()
        .get::<EntityIdIndex>(simulation.entity)?
        .get_by_minecraft_entity(MinecraftEntityId(id))?;
    simulation.app.world().get::<ReplayEntityState>(e).cloned()
}

fn metadata(id: i32, index: u8, v: f32) -> ClientboundSetEntityData {
    ClientboundSetEntityData {
        id: MinecraftEntityId(id),
        packed_items: EntityMetadataItems(vec![EntityDataItem {
            index,
            value: EntityDataValue::Float(v),
        }]),
    }
}

fn attributes(id: i32, base: f64) -> ClientboundUpdateAttributes {
    ClientboundUpdateAttributes {
        entity_id: MinecraftEntityId(id),
        values: vec![AttributeSnapshot {
            attribute: Attribute::MaxHealth,
            base,
            modifiers: vec![],
        }],
    }
}

/// State packets for the client's own entity and for other entities.
fn feed_entities(simulation: &mut Simulation) {
    simulation.receive_packet(make_basic_add_entity(
        EntityKind::Zombie,
        MOB,
        (1.5, 70., 1.5),
    ));
    simulation.tick();
    for id in [OWN, MOB] {
        // health (living entity index 9)
        simulation.receive_packet(metadata(id, 9, 15.));
        simulation.receive_packet(attributes(id, 24.));
        simulation.receive_packet(ClientboundSetPassengers {
            vehicle: MinecraftEntityId(id),
            passengers: vec![MinecraftEntityId(5)],
        });
        simulation.receive_packet(ClientboundSetEntityLink {
            source_id: MinecraftEntityId(id),
            dest_id: MinecraftEntityId(9),
        });
    }
    simulation.tick();
}

#[test]
fn keep_own_state_alone_keeps_only_the_own_entity() {
    let _lock = init();
    let mut simulation = login();
    insert(&mut simulation, KeepOwnState);
    simulation.receive_packet(make_basic_empty_chunk(CHUNK, SECTIONS));
    simulation.tick();
    feed_entities(&mut simulation);

    let own = state_of(&simulation, OWN).expect("own state kept under KeepOwnState");
    assert_eq!(own.metadata.get(&9), Some(&EntityDataValue::Float(15.)));
    assert_eq!(own.attributes.len(), 1);
    assert_eq!(own.attributes[0].base, 24.);
    assert_eq!(own.passengers, vec![MinecraftEntityId(5)]);
    assert_eq!(own.leash_holder, Some(MinecraftEntityId(9)));
    // it is the client's own entity
    assert!(simulation.has_component::<ReplayEntityState>());

    // other entities, chunks and the tab list: nothing
    assert!(state_of(&simulation, MOB).is_none(), "other entity copied");
    assert!(
        simulation
            .chunk(CHUNK)
            .unwrap()
            .read()
            .block_entities
            .is_empty()
    );
    assert!(!simulation.has_component::<ReplayTabExtras>());
}

#[test]
fn without_markers_the_own_entity_keeps_nothing() {
    let _lock = init();
    let mut simulation = login();
    feed_entities(&mut simulation);
    assert!(state_of(&simulation, OWN).is_none());
    assert!(state_of(&simulation, MOB).is_none());
}

type SharedWorld = Arc<RwLock<World>>;

const SIGN: BlockPos = BlockPos { x: 3, y: 70, z: 5 };
const CHEST: BlockPos = BlockPos { x: 9, y: 70, z: 9 };

fn world_of(simulation: &Simulation, entity: bevy_ecs::entity::Entity) -> SharedWorld {
    simulation
        .app
        .world()
        .get::<WorldHolder>(entity)
        .unwrap()
        .shared
        .clone()
}

fn counts(w: &SharedWorld) -> (u32, u32) {
    let ReplayCounts {
        sign_keepers,
        storage_clients,
        ..
    } = w.read().replay;
    (sign_keepers, storage_clients)
}

fn tick_n(simulation: &mut Simulation, n: usize) {
    for _ in 0..n {
        simulation.tick();
    }
}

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

/// Chunk 0, 0 with a sign and a chest.
fn chunk_with(sign: &str) -> ClientboundLevelChunkWithLight {
    let mut c = make_basic_empty_chunk(CHUNK, SECTIONS);
    c.chunk_data.block_entities = vec![
        entry(SIGN, BlockEntityKind::Sign, sign),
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

/// The NBT stored at `pos` in the chunk of the world that `entity` is in.
fn stored_in(w: &SharedWorld, pos: BlockPos) -> Option<Vec<u8>> {
    let chunk = w.read().chunks.get(&ChunkPos::from(pos))?;
    let chunk = chunk.read();
    chunk
        .block_entities
        .get(&ChunkBlockPos::from(pos))
        .map(|e| e.nbt.to_vec())
}

fn nether_login() -> azalea_protocol::packets::game::ClientboundLogin {
    make_basic_login_packet(
        DimensionKind::new_raw(0),
        Identifier::new("minecraft:the_nether"),
    )
}

fn has<T: bevy_ecs::component::Component>(simulation: &Simulation) -> bool {
    simulation.has_component::<T>()
}

#[test]
fn counts_follow_markers_and_disconnect() {
    let _lock = init();
    let underflows = azalea_client::attach_hooks::replay_count_underflow_total();
    let mut simulation = login();
    let w = world_of(&simulation, simulation.entity);
    assert_eq!(counts(&w), (0, 0));
    insert(
        &mut simulation,
        (
            ReplayStorage,
            KeepSignBlockEntities,
            KeepOwnState,
            azalea_client::attach_hooks::KeepTabSessions,
        ),
    );
    simulation.tick();
    assert_eq!(counts(&w), (1, 1), "the catch-all counted the markers");
    // a marker removed (storage off): the catch-all subtracts
    let entity = simulation.entity;
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .remove::<ReplayStorage>();
    simulation.tick();
    assert_eq!(counts(&w), (1, 0));
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(ReplayStorage);
    simulation.tick();
    assert_eq!(counts(&w), (1, 1));

    // disconnect: counted nowhere, while the entity and its keep markers stay
    simulation.disconnect();
    tick_n(&mut simulation, 2);
    assert_eq!(
        counts(&w),
        (0, 0),
        "a disconnected client is counted nowhere"
    );
    assert!(has::<KeepSignBlockEntities>(&simulation));
    assert!(has::<KeepOwnState>(&simulation));
    assert!(has::<azalea_client::attach_hooks::KeepTabSessions>(
        &simulation
    ));
    assert!(
        has::<CountedIn>(&simulation),
        "CountedIn outlives a disconnect"
    );
    assert!(!has::<ReplayStorage>(&simulation), "the lazy marker goes");
    assert!(simulation.app.world().get_entity(entity).is_ok());

    // reconnect into another world: one count there, none in the old one
    simulation.reconnect();
    simulation.receive_packet(nether_login());
    simulation.tick();
    let nether = world_of(&simulation, entity);
    assert!(!Arc::ptr_eq(&nether, &w));
    assert_eq!(counts(&nether), (1, 0), "the sign keeper counted again");
    assert_eq!(counts(&w), (0, 0));
    let c = simulation.app.world().get::<CountedIn>(entity).unwrap();
    assert!(Arc::ptr_eq(&c.world().unwrap(), &nether));
    assert_eq!(
        azalea_client::attach_hooks::replay_count_underflow_total(),
        underflows
    );
}

#[test]
fn counts_follow_a_transfer_and_a_respawn() {
    let _lock = init();
    let underflows = azalea_client::attach_hooks::replay_count_underflow_total();
    let mut simulation = login();
    let entity = simulation.entity;
    insert(&mut simulation, (ReplayStorage, KeepSignBlockEntities));
    simulation.tick();
    let old = world_of(&simulation, entity);
    assert_eq!(counts(&old), (1, 1));

    // a transfer: StartConfiguration's reset() swaps in an empty world
    simulation.receive_packet(ClientboundStartConfiguration);
    simulation.tick();
    let empty = world_of(&simulation, entity);
    assert!(!Arc::ptr_eq(&empty, &old));
    assert_eq!(counts(&old), (0, 0), "the old world -1");
    assert_eq!(counts(&empty), (1, 1), "the empty world +1");
    // then the new backend's configuration and Login
    simulation.receive_packet(ClientboundRegistryData {
        registry_id: Identifier::new("minecraft:dimension_type"),
        entries: vec![(
            Identifier::new("minecraft:overworld"),
            Some(NbtCompound::from_values(vec![
                ("height".into(), NbtTag::Int(384)),
                ("logical_height".into(), NbtTag::Int(384)),
                ("min_y".into(), NbtTag::Int(-64)),
            ])),
        )]
        .into_iter()
        .collect(),
    });
    simulation.receive_packet(ClientboundFinishConfiguration);
    simulation.tick();
    simulation.receive_packet(nether_login());
    simulation.tick();
    let nether = world_of(&simulation, entity);
    assert_eq!(counts(&empty), (0, 0));
    assert_eq!(counts(&nether), (1, 1));
    assert_eq!(counts(&old), (0, 0));

    // a respawn into another world moves the counts
    simulation.receive_packet(make_basic_respawn_packet(
        DimensionKind::new_raw(0),
        Identifier::new("minecraft:the_end"),
    ));
    simulation.tick();
    let end = world_of(&simulation, entity);
    assert!(!Arc::ptr_eq(&end, &nether));
    assert_eq!(counts(&nether), (0, 0));
    assert_eq!(counts(&end), (1, 1));

    // despawn of the client entity: the remove hook subtracts
    simulation.app.world_mut().despawn(entity);
    assert_eq!(counts(&end), (0, 0));
    assert_eq!(
        azalea_client::attach_hooks::replay_count_underflow_total(),
        underflows
    );
}

#[test]
fn login_then_chunk_and_data_in_one_batch_are_stored() {
    let _lock = init();
    let mut simulation = login();
    insert(&mut simulation, ReplayStorage);
    simulation.tick();
    // the nether has no storage client before the Login; the Login, a chunk
    // and a block entity update come in one read batch
    simulation.receive_packet(nether_login());
    simulation.receive_packet(chunk_with("a"));
    simulation.receive_packet(data(SIGN, BlockEntityKind::Sign, "b"));
    simulation.tick();
    let nether = world_of(&simulation, simulation.entity);
    assert_eq!(counts(&nether), (0, 1));
    assert_eq!(stored_in(&nether, SIGN), Some(nbt_bytes(&text_nbt("b"))));
    assert_eq!(
        stored_in(&nether, CHEST),
        Some(nbt_bytes(&text_nbt("chest")))
    );

    // the same for a Respawn into another world
    simulation.receive_packet(make_basic_respawn_packet(
        DimensionKind::new_raw(0),
        Identifier::new("minecraft:the_end"),
    ));
    simulation.receive_packet(chunk_with("c"));
    simulation.receive_packet(data(SIGN, BlockEntityKind::Sign, "d"));
    simulation.tick();
    let end = world_of(&simulation, simulation.entity);
    assert_eq!(stored_in(&end, SIGN), Some(nbt_bytes(&text_nbt("d"))));
}

#[test]
fn attach_start_then_chunk_and_data_in_the_next_batch_are_stored() {
    let _lock = init();
    let mut simulation = login();
    // attach start: the proxy inserts the marker and reconciles at once
    insert(&mut simulation, ReplayStorage);
    let entity = simulation.entity;
    reconcile_one(simulation.app.world_mut(), entity);
    simulation.receive_packet(chunk_with("a"));
    simulation.receive_packet(data(SIGN, BlockEntityKind::Sign, "b"));
    simulation.tick();
    let w = world_of(&simulation, entity);
    assert_eq!(stored_in(&w, SIGN), Some(nbt_bytes(&text_nbt("b"))));
}

#[test]
fn a_client_without_markers_reparsing_a_shared_chunk_keeps_its_entries() {
    let _lock = init();
    let mut simulation = login();
    let a = simulation.entity;
    let b = simulation.add_client(5678, "other");
    simulation.receive_packet_for(b, default_login_packet());
    simulation.tick();
    let w = world_of(&simulation, a);
    assert!(
        Arc::ptr_eq(&w, &world_of(&simulation, b)),
        "one shared world"
    );
    insert(&mut simulation, ReplayStorage);
    simulation.tick();
    simulation.receive_packet(chunk_with("a"));
    simulation.tick();
    assert_eq!(stored_in(&w, SIGN), Some(nbt_bytes(&text_nbt("a"))));
    // b gets it (linked from the shared world), then gets it again: a full
    // re-parse that replaces the chunk whole
    simulation.receive_packet_for(b, chunk_with("a"));
    simulation.tick();
    simulation.receive_packet_for(b, chunk_with("a"));
    simulation.tick();
    assert_eq!(stored_in(&w, SIGN), Some(nbt_bytes(&text_nbt("a"))));
    assert_eq!(stored_in(&w, CHEST), Some(nbt_bytes(&text_nbt("chest"))));
    // and a block entity update b receives is stored for the world too
    simulation.receive_packet_for(b, data(SIGN, BlockEntityKind::Sign, "b"));
    simulation.tick();
    assert_eq!(stored_in(&w, SIGN), Some(nbt_bytes(&text_nbt("b"))));
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "below 0")]
fn a_subtraction_below_zero_trips_the_debug_assert() {
    let mut c = 0;
    azalea_client::attach_hooks::sub_count(&mut c);
}

#[test]
fn a_subtraction_below_zero_saturates_and_counts_in_release() {
    let _lock = init();
    let before = azalea_client::attach_hooks::replay_count_underflow_total();
    let mut c = 0;
    assert!(azalea_client::attach_hooks::sub_count_saturating(&mut c));
    assert_eq!(c, 0);
    assert_eq!(
        azalea_client::attach_hooks::replay_count_underflow_total(),
        before + 1
    );
    let mut c = 2;
    assert!(!azalea_client::attach_hooks::sub_count_saturating(&mut c));
    assert_eq!(c, 1);
}

fn known(w: &SharedWorld) -> Option<bool> {
    let chunk = w.read().chunks.get(&CHUNK)?;
    let known = chunk.read().block_entities.known();
    Some(known)
}

#[test]
fn a_shared_chunk_parsed_without_storage_gets_its_entries_from_the_next_link() {
    let _lock = init();
    let mut simulation = login();
    let a = simulation.entity;
    let b = simulation.add_client(5678, "other");
    simulation.receive_packet_for(b, default_login_packet());
    simulation.tick();
    let w = world_of(&simulation, a);
    // a (no storage) parses first: nothing stored
    simulation.receive_packet(chunk_with("a"));
    simulation.tick();
    assert_eq!(stored_in(&w, SIGN), None);
    assert_eq!(known(&w), Some(false));
    // b turns storage on and receives the chunk: linked from the shared
    // world without a parse, and its block entities are stored
    simulation
        .app
        .world_mut()
        .entity_mut(b)
        .insert(ReplayStorage);
    simulation.tick();
    simulation.receive_packet_for(b, chunk_with("a"));
    simulation.tick();
    assert_eq!(stored_in(&w, SIGN), Some(nbt_bytes(&text_nbt("a"))));
    assert_eq!(stored_in(&w, CHEST), Some(nbt_bytes(&text_nbt("chest"))));
    assert_eq!(known(&w), Some(true));
    // the next link of a known set doesn't store it again
    let c = simulation.add_client(9999, "third");
    simulation.receive_packet_for(c, default_login_packet());
    simulation.tick();
    simulation.receive_packet_for(c, chunk_with("changed"));
    simulation.tick();
    assert_eq!(stored_in(&w, SIGN), Some(nbt_bytes(&text_nbt("a"))));
    // a full parse makes the set known; clear makes it unknown
    simulation.receive_packet_for(b, chunk_with("again"));
    simulation.tick();
    assert_eq!(stored_in(&w, SIGN), Some(nbt_bytes(&text_nbt("again"))));
    assert_eq!(known(&w), Some(true));
    w.read()
        .chunks
        .get(&CHUNK)
        .unwrap()
        .write()
        .block_entities
        .clear();
    assert_eq!(known(&w), Some(false));
}

fn epoch(w: &SharedWorld) -> u64 {
    w.read().replay.storage_epoch
}

fn chunk_at(x: i32) -> ClientboundLevelChunkWithLight {
    let pos = ChunkPos::new(x, 0);
    let mut c = make_basic_empty_chunk(pos, SECTIONS);
    c.chunk_data.block_entities = vec![entry(
        BlockPos::new(x * 16 + 3, 70, 5),
        BlockEntityKind::Chest,
        "chest",
    )];
    c
}

fn set_len(w: &SharedWorld, x: i32) -> usize {
    w.read()
        .chunks
        .get(&ChunkPos::new(x, 0))
        .map(|c| c.read().block_entities.len())
        .unwrap_or(0)
}

fn set_budget(simulation: &mut Simulation, budget: std::time::Duration) {
    simulation
        .with_resource_mut::<azalea_client::attach_hooks::ReplayClears>(|mut c| c.budget = budget);
}

fn remove<T: bevy_ecs::component::Component>(simulation: &mut Simulation, entity: Entity) {
    simulation.app.world_mut().entity_mut(entity).remove::<T>();
}

use bevy_ecs::entity::Entity;

/// A storage client with chunks 0 to 3 stored, a mob's state and its own
/// state (KeepOwnState).
fn stored_world() -> (Simulation, SharedWorld) {
    let mut simulation = login();
    insert(&mut simulation, (ReplayStorage, KeepOwnState));
    simulation.tick();
    for x in 0..4 {
        simulation.receive_packet(chunk_at(x));
    }
    simulation.tick();
    feed_entities(&mut simulation);
    let w = world_of(&simulation, simulation.entity);
    for x in 0..4 {
        assert_eq!(set_len(&w, x), 1);
    }
    assert!(state_of(&simulation, MOB).is_some());
    assert!(state_of(&simulation, OWN).is_some());
    (simulation, w)
}

#[test]
fn storage_off_clears_in_slices_started_by_the_count_reaching_zero() {
    let _lock = init();
    let (mut simulation, w) = stored_world();
    let e0 = epoch(&w);
    assert!(e0 > 0, "the first storage client raised the epoch");
    // one entry per run
    set_budget(&mut simulation, std::time::Duration::ZERO);
    let entity = simulation.entity;
    remove::<ReplayStorage>(&mut simulation, entity);
    simulation.tick();
    assert_eq!(counts(&w), (0, 0));
    assert_eq!(epoch(&w), e0, "the epoch rises only from 0 to above 0");
    let left = (0..4).filter(|x| set_len(&w, *x) > 0).count();
    assert!(left >= 2, "not all in one run: {left} sets left");
    for _ in 0..20 {
        simulation.tick();
    }
    assert_eq!((0..4).filter(|x| set_len(&w, *x) > 0).count(), 0);
    assert!(!known(&w).unwrap());
    assert!(
        state_of(&simulation, MOB).is_none(),
        "other entity state removed"
    );
    let own = state_of(&simulation, OWN).expect("own state survives the clear");
    assert_eq!(own.attributes.len(), 1);
    simulation
        .with_resource::<azalea_client::attach_hooks::ReplayClears>(|c| assert_eq!(c.pending(), 0));
}

#[test]
fn a_second_storage_client_keeps_the_world_from_clearing() {
    let _lock = init();
    let (mut simulation, w) = stored_world();
    let b = simulation.add_client(5678, "other");
    simulation.receive_packet_for(b, default_login_packet());
    simulation
        .app
        .world_mut()
        .entity_mut(b)
        .insert(ReplayStorage);
    simulation.tick();
    assert_eq!(counts(&w), (0, 2));
    let entity = simulation.entity;
    remove::<ReplayStorage>(&mut simulation, entity);
    for _ in 0..5 {
        simulation.tick();
    }
    assert_eq!(counts(&w), (0, 1));
    assert_eq!((0..4).filter(|x| set_len(&w, *x) > 0).count(), 4);
    assert!(state_of(&simulation, MOB).is_some());
}

#[test]
fn a_new_storage_client_during_a_clear_keeps_what_its_epoch_stores() {
    let _lock = init();
    let (mut simulation, w) = stored_world();
    let e0 = epoch(&w);
    set_budget(&mut simulation, std::time::Duration::ZERO);
    let entity = simulation.entity;
    remove::<ReplayStorage>(&mut simulation, entity);
    simulation.tick();
    let left: Vec<i32> = (0..4).filter(|x| set_len(&w, *x) > 0).collect();
    assert!(left.len() >= 2, "{left:?}");
    // a new attach mid-clear inserts the marker and reconciles
    insert(&mut simulation, ReplayStorage);
    reconcile_one(simulation.app.world_mut(), entity);
    assert_eq!(epoch(&w), e0 + 1);
    // an old set not cleared yet is not current: not known under the new epoch
    let old = *left.last().unwrap();
    {
        let c = w.read().chunks.get(&ChunkPos::new(old, 0)).unwrap();
        let c = c.read();
        assert!(!c.block_entities.known_at(epoch(&w)));
        assert!(c.block_entities.known_at(e0));
    }
    let mob = state_of(&simulation, MOB);
    if let Some(s) = &mob {
        assert!(!s.current(epoch(&w)), "an old entity state is not current");
    }
    // the new epoch stores one of the not yet cleared chunks again
    simulation.receive_packet(chunk_at(old));
    for _ in 0..20 {
        simulation.tick();
    }
    assert_eq!(set_len(&w, old), 1, "stored under the new epoch: kept");
    {
        let c = w.read().chunks.get(&ChunkPos::new(old, 0)).unwrap();
        assert!(c.read().block_entities.known_at(e0 + 1));
    }
    for x in (0..4).filter(|x| *x != old) {
        assert_eq!(set_len(&w, x), 0, "old-epoch set {x} cleared");
    }
    assert!(
        state_of(&simulation, MOB).is_none(),
        "old entity state cleared"
    );
}

#[test]
fn block_entity_data_into_a_stale_set_resets_it_first() {
    let _lock = init();
    let mut simulation = login();
    let entity = simulation.entity;
    insert(&mut simulation, ReplayStorage);
    simulation.tick();
    simulation.receive_packet(chunk_with("a"));
    simulation.tick();
    let w = world_of(&simulation, entity);
    let e0 = epoch(&w);
    assert_eq!(known(&w), Some(true));
    // off and on again before the clear ran: the set is stale
    remove::<ReplayStorage>(&mut simulation, entity);
    reconcile_one(simulation.app.world_mut(), entity);
    insert(&mut simulation, ReplayStorage);
    reconcile_one(simulation.app.world_mut(), entity);
    assert_eq!(epoch(&w), e0 + 1);
    simulation.receive_packet(data(SIGN, BlockEntityKind::Sign, "b"));
    simulation.tick();
    for _ in 0..5 {
        simulation.tick();
    }
    let c = w.read().chunks.get(&CHUNK).unwrap();
    let c = c.read();
    assert!(!c.block_entities.known(), "one update doesn't make a set");
    assert_eq!(c.block_entities.epoch(), e0 + 1);
    assert_eq!(c.block_entities.len(), 1, "only the update");
    drop(c);
    assert_eq!(stored_in(&w, SIGN), Some(nbt_bytes(&text_nbt("b"))));
    assert_eq!(stored_in(&w, CHEST), None);
}

#[test]
fn own_state_stored_before_an_attach_is_used_after_it_raises_the_epoch() {
    let _lock = init();
    let mut simulation = login();
    let entity = simulation.entity;
    insert(&mut simulation, KeepOwnState);
    simulation.tick();
    feed_entities(&mut simulation);
    let w = world_of(&simulation, entity);
    let own = state_of(&simulation, OWN).unwrap();
    assert_eq!(own.epoch, None, "own state carries no epoch");
    // starting an attach raises the epoch
    insert(&mut simulation, ReplayStorage);
    reconcile_one(simulation.app.world_mut(), entity);
    assert!(epoch(&w) > 0);
    let own = state_of(&simulation, OWN).unwrap();
    assert!(own.current(epoch(&w)));
    assert_eq!(own.metadata.get(&9), Some(&EntityDataValue::Float(15.)));
    // a later own update merges into it, no reset
    simulation.receive_packet(attributes(OWN, 30.));
    simulation.tick();
    let own = state_of(&simulation, OWN).unwrap();
    assert_eq!(own.metadata.get(&9), Some(&EntityDataValue::Float(15.)));
    assert_eq!(own.attributes[0].base, 30.);
    assert_eq!(own.epoch, None);
}

mod e5 {
    use azalea_auth::game_profile::GameProfile;
    use azalea_client::attach_hooks::{
        KeepTabSessions, ReplayStorage, ReplayTabExtras, tab_session_interner_full_total,
        tab_session_interner_live,
    };
    use azalea_protocol::packets::game::{
        ClientboundPlayerInfoRemove, ClientboundPlayerInfoUpdate,
        c_player_info_update::{ActionEnumSet, PlayerInfoEntry},
        s_chat_session_update::{ProfilePublicKeyData, RemoteChatSessionData},
    };
    use uuid::Uuid;

    use super::*;

    const P1: Uuid = Uuid::from_u128(0xa1);
    const P2: Uuid = Uuid::from_u128(0xa2);

    fn session(id: u128, key: u8) -> RemoteChatSessionData {
        RemoteChatSessionData {
            session_id: Uuid::from_u128(id),
            profile_public_key: ProfilePublicKeyData {
                expires_at: 1,
                key: vec![key; 294],
                key_signature: vec![7; 512],
            },
        }
    }

    fn add(players: &[(Uuid, RemoteChatSessionData)]) -> ClientboundPlayerInfoUpdate {
        ClientboundPlayerInfoUpdate {
            actions: ActionEnumSet {
                add_player: true,
                initialize_chat: true,
                update_game_mode: true,
                update_listed: true,
                update_latency: true,
                update_display_name: false,
                update_list_order: true,
                update_hat: true,
            },
            entries: players
                .iter()
                .map(|(uuid, s)| PlayerInfoEntry {
                    profile: GameProfile::new(*uuid, format!("p{}", uuid.as_u128())),
                    chat_session: Some(s.clone()),
                    listed: true,
                    list_order: 3,
                    update_hat: true,
                    ..Default::default()
                })
                .collect(),
        }
    }

    fn session_of(
        simulation: &Simulation,
        entity: Entity,
        player: Uuid,
    ) -> Option<Arc<RemoteChatSessionData>> {
        simulation
            .app
            .world()
            .get::<ReplayTabExtras>(entity)?
            .0
            .get(&player)?
            .chat_session
            .clone()
    }

    #[test]
    fn tab_sessions_are_kept_under_keep_tab_sessions_and_interned() {
        let _lock = init();
        let mut simulation = login();
        let a = simulation.entity;
        let b = simulation.add_client(5678, "other");
        simulation.receive_packet_for(b, default_login_packet());
        simulation.tick();
        for e in [a, b] {
            simulation
                .app
                .world_mut()
                .entity_mut(e)
                .insert(KeepTabSessions);
        }
        let live = tab_session_interner_live();
        let s1 = session(1, 1);
        let s2 = session(2, 2);
        let packet = add(&[(P1, s1.clone()), (P2, s2.clone())]);
        simulation.receive_packet(packet.clone());
        simulation.receive_packet_for(b, packet);
        simulation.tick();

        // kept without ReplayStorage
        assert!(!simulation.has_component::<ReplayStorage>());
        let a1 = session_of(&simulation, a, P1).expect("a keeps p1's session");
        let b1 = session_of(&simulation, b, P1).expect("b keeps p1's session");
        let a2 = session_of(&simulation, a, P2).unwrap();
        let b2 = session_of(&simulation, b, P2).unwrap();
        assert_eq!(*a1, s1);
        assert_eq!(*a2, s2);
        // the same session: one allocation for both bots
        assert!(Arc::ptr_eq(&a1, &b1));
        assert!(Arc::ptr_eq(&a2, &b2));
        // different sessions stay separate
        assert!(!Arc::ptr_eq(&a1, &a2));
        assert_eq!(tab_session_interner_live(), live + 2);
        let x = &simulation.app.world().get::<ReplayTabExtras>(a).unwrap().0[&P1];
        assert!(x.listed && x.show_hat && x.list_order == 3);

        // the last drop frees: one bot drops p1, then the other (checked by
        // the session's own refcount, not by the interner, which sweeps)
        let p1_weak = Arc::downgrade(&a1);
        drop((a1, b1, a2, b2));
        let remove = ClientboundPlayerInfoRemove {
            profile_ids: vec![P1],
        };
        simulation.receive_packet(remove.clone());
        simulation.tick();
        assert!(p1_weak.upgrade().is_some(), "b still holds p1's");
        simulation.receive_packet_for(b, remove);
        simulation.tick();
        assert!(p1_weak.upgrade().is_none(), "p1's freed at the last drop");
        assert_eq!(tab_session_interner_live(), live + 1);
    }

    #[test]
    fn without_keep_tab_sessions_nothing_is_kept() {
        let _lock = init();
        let mut simulation = login();
        insert(&mut simulation, ReplayStorage);
        simulation.tick();
        simulation.receive_packet(add(&[(P1, session(1, 1))]));
        simulation.tick();
        assert!(!simulation.has_component::<ReplayTabExtras>());
    }

    #[test]
    fn past_the_cap_a_session_is_kept_per_bot_and_counted() {
        let _lock = init();
        let mut simulation = login();
        insert(&mut simulation, KeepTabSessions);
        let full = tab_session_interner_full_total();
        let live = tab_session_interner_live();
        azalea_client::attach_hooks::set_tab_session_interner_cap(live, usize::MAX);
        simulation.receive_packet(add(&[(P1, session(3, 3))]));
        simulation.tick();
        azalea_client::attach_hooks::set_tab_session_interner_cap(
            azalea_client::attach_hooks::TAB_SESSION_INTERNER_ENTRIES,
            azalea_client::attach_hooks::TAB_SESSION_INTERNER_BYTES,
        );
        let s = session_of(&simulation, simulation.entity, P1).expect("kept per bot");
        assert_eq!(*s, session(3, 3));
        assert_eq!(tab_session_interner_full_total(), full + 1);
        assert_eq!(tab_session_interner_live(), live, "not interned");
    }
}

/// Applying queued block entity data must not take the world read lock again
/// while `handle_block_update_event` holds it. `parking_lot` locks are
/// task-fair, so a writer parked between the two reads would deadlock the bot
/// thread. Here the writer gives up after 300 ms, so a nested read shows up as
/// writer timeouts.
#[test]
fn applying_block_entity_data_takes_the_world_lock_once() {
    use std::{
        sync::atomic::{AtomicBool, AtomicU32, Ordering},
        time::Duration,
    };
    let _lock = init();
    let mut simulation = login();
    insert(&mut simulation, ReplayStorage);
    simulation.tick();
    simulation.receive_packet(chunk_with("a"));
    simulation.tick();
    let w = world_of(&simulation, simulation.entity);
    let stop = Arc::new(AtomicBool::new(false));
    let timeouts = Arc::new(AtomicU32::new(0));
    let writer = {
        let (w, stop, timeouts) = (w.clone(), stop.clone(), timeouts.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match w.try_write_for(Duration::from_millis(300)) {
                    Some(g) => drop(g),
                    None => {
                        timeouts.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        })
    };
    for i in 0..100 {
        for j in 0..20 {
            simulation.receive_packet(azalea_protocol::packets::game::ClientboundBlockUpdate {
                pos: BlockPos::new(j % 16, 70, 2),
                block_state: azalea_registry::builtin::BlockKind::OakSign.into(),
            });
            simulation.receive_packet(data(
                BlockPos::new(j % 16, 70, 2),
                BlockEntityKind::Sign,
                &format!("{i}"),
            ));
        }
        simulation.tick();
        if timeouts.load(Ordering::Relaxed) > 0 {
            break;
        }
    }
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();
    assert_eq!(
        timeouts.load(Ordering::Relaxed),
        0,
        "a writer waited behind a nested read of the world lock"
    );
}

/// A marker added in the same world changes only its own count. Storage stays
/// on, with no clear and no new epoch.
#[test]
fn adding_the_sign_marker_while_storage_is_on_keeps_the_epoch() {
    let _lock = init();
    let mut simulation = login();
    let entity = simulation.entity;
    insert(&mut simulation, ReplayStorage);
    reconcile_one(simulation.app.world_mut(), entity);
    simulation.receive_packet(chunk_with("a"));
    simulation.tick();
    let w = world_of(&simulation, entity);
    let e0 = epoch(&w);
    insert(&mut simulation, KeepSignBlockEntities);
    reconcile_one(simulation.app.world_mut(), entity);
    assert_eq!(counts(&w), (1, 1));
    assert_eq!(epoch(&w), e0, "the epoch didn't move");
    simulation.with_resource::<azalea_client::attach_hooks::ReplayClears>(|c| {
        assert_eq!(c.pending(), 0, "no clear started")
    });
    simulation.tick();
    assert!(known(&w).unwrap(), "the live set is still current");
    assert_eq!(stored_in(&w, CHEST), Some(nbt_bytes(&text_nbt("chest"))));
    // and removing it again
    let underflows = azalea_client::attach_hooks::replay_count_underflow_total();
    remove::<KeepSignBlockEntities>(&mut simulation, entity);
    reconcile_one(simulation.app.world_mut(), entity);
    assert_eq!(counts(&w), (0, 1));
    assert_eq!(epoch(&w), e0);
    simulation
        .with_resource::<azalea_client::attach_hooks::ReplayClears>(|c| assert_eq!(c.pending(), 0));
    assert_eq!(
        azalea_client::attach_hooks::replay_count_underflow_total(),
        underflows
    );
}

/// A full interner doesn't sweep its whole index on every insert, which would
/// be quadratic under the process mutex. Dead entries are still removed.
#[test]
fn a_full_interner_sweeps_rarely_and_dead_entries_go() {
    use azalea_client::attach_hooks::{
        TAB_SESSION_INTERNER_BYTES, TAB_SESSION_INTERNER_ENTRIES, intern_tab_session,
        set_tab_session_interner_cap, tab_session_interner_full_total, tab_session_interner_live,
        tab_session_interner_sweeps,
    };
    use azalea_protocol::packets::game::s_chat_session_update::{
        ProfilePublicKeyData, RemoteChatSessionData,
    };
    let _lock = init();
    let session = |i: u128| RemoteChatSessionData {
        session_id: uuid::Uuid::from_u128(0x5e55_0000 + i),
        profile_public_key: ProfilePublicKeyData {
            expires_at: 1,
            key: vec![1; 32],
            key_signature: vec![2; 32],
        },
    };
    let live = tab_session_interner_live();
    set_tab_session_interner_cap(live + 100, usize::MAX);
    let sweeps = tab_session_interner_sweeps();
    let full = tab_session_interner_full_total();
    // 5 000 live sessions: 100 interned, the rest kept per bot
    let held: Vec<_> = (0..5000).map(|i| intern_tab_session(&session(i))).collect();
    let swept = tab_session_interner_sweeps() - sweeps;
    assert!(swept <= 8, "{swept} full sweeps for 5 000 inserts");
    assert_eq!(tab_session_interner_full_total() - full, 4900);
    // all of them dropped: the next inserts find room again (dead entries
    // swept in amortized time), without a sweep per insert
    drop(held);
    let again: Vec<_> = (5000..7000)
        .map(|i| intern_tab_session(&session(i)))
        .collect();
    let interned = again
        .iter()
        .enumerate()
        .filter(|(i, a)| Arc::ptr_eq(a, &intern_tab_session(&session(5000 + *i as u128))))
        .count();
    assert!(
        interned >= 100,
        "only {interned} interned after the old ones died"
    );
    assert!(tab_session_interner_sweeps() - sweeps <= 16);
    drop(again);
    set_tab_session_interner_cap(TAB_SESSION_INTERNER_ENTRIES, TAB_SESSION_INTERNER_BYTES);
}

/// The release twin of the debug assert: below 0 saturates and counts.
#[cfg(not(debug_assertions))]
#[test]
fn a_subtraction_below_zero_saturates_and_counts_without_the_debug_assert() {
    let _lock = init();
    let before = azalea_client::attach_hooks::replay_count_underflow_total();
    let mut c = 0;
    azalea_client::attach_hooks::sub_count(&mut c);
    assert_eq!(c, 0);
    assert_eq!(
        azalea_client::attach_hooks::replay_count_underflow_total(),
        before + 1
    );
}

/// A world's count taken off by hand, then the client disconnects: the real
/// path subtracts a second time.
fn forced_double_subtraction() -> (Simulation, SharedWorld) {
    let mut simulation = login();
    insert(&mut simulation, ReplayStorage);
    simulation.tick();
    let w = world_of(&simulation, simulation.entity);
    assert_eq!(counts(&w), (0, 1));
    w.write().replay.storage_clients = 0;
    simulation.disconnect();
    simulation.tick();
    simulation.tick();
    (simulation, w)
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "below 0")]
fn a_forced_double_subtraction_trips_the_debug_assert() {
    let _lock = init();
    forced_double_subtraction();
}

#[cfg(not(debug_assertions))]
#[test]
fn a_forced_double_subtraction_saturates_and_counts_in_release() {
    let _lock = init();
    let before = azalea_client::attach_hooks::replay_count_underflow_total();
    let (_simulation, w) = forced_double_subtraction();
    assert_eq!(counts(&w), (0, 0));
    assert_eq!(
        azalea_client::attach_hooks::replay_count_underflow_total(),
        before + 1
    );
}

/// If storage goes off twice in one world before the clear runs, one job is
/// left, with the later epoch.
#[test]
fn a_world_has_at_most_one_pending_clear() {
    let _lock = init();
    let (mut simulation, w) = stored_world();
    let entity = simulation.entity;
    for _ in 0..2 {
        remove::<ReplayStorage>(&mut simulation, entity);
        reconcile_one(simulation.app.world_mut(), entity);
        insert(&mut simulation, ReplayStorage);
        reconcile_one(simulation.app.world_mut(), entity);
    }
    remove::<ReplayStorage>(&mut simulation, entity);
    reconcile_one(simulation.app.world_mut(), entity);
    simulation.with_resource::<azalea_client::attach_hooks::ReplayClears>(|c| {
        assert_eq!(c.pending(), 1, "one job per world")
    });
    simulation.tick();
    assert_eq!((0..4).filter(|x| set_len(&w, *x) > 0).count(), 0);
}

/// The own state of every bot survives a clear. Two bots share the world: the
/// storage bot and one other.
#[test]
fn every_bots_own_state_survives_a_clear() {
    let _lock = init();
    let (mut simulation, w) = stored_world();
    let a = simulation.entity;
    let b = simulation.add_client(5678, "other");
    simulation.receive_packet_for(
        b,
        azalea_protocol::packets::game::ClientboundLogin {
            player_id: MinecraftEntityId(1),
            ..default_login_packet()
        },
    );
    simulation
        .app
        .world_mut()
        .entity_mut(b)
        .insert(KeepOwnState);
    simulation.tick();
    assert!(Arc::ptr_eq(&w, &world_of(&simulation, b)));
    simulation.receive_packet_for(b, metadata(1, 9, 11.));
    simulation.receive_packet_for(b, attributes(1, 21.));
    simulation.tick();
    let b_state = |s: &Simulation| s.app.world().get::<ReplayEntityState>(b).cloned();
    assert!(b_state(&simulation).is_some());
    assert!(state_of(&simulation, MOB).is_some());
    remove::<ReplayStorage>(&mut simulation, a);
    for _ in 0..10 {
        simulation.tick();
    }
    assert!(state_of(&simulation, MOB).is_none(), "other entity cleared");
    let own_a = state_of(&simulation, OWN).expect("the storage bot's own state");
    assert_eq!(own_a.attributes[0].base, 24.);
    let own_b = b_state(&simulation).expect("the other bot's own state");
    assert_eq!(own_b.attributes[0].base, 21.);
    assert_eq!(own_b.metadata.get(&9), Some(&EntityDataValue::Float(11.)));
}

/// A `CountedIn` inserted from outside over an existing one first gives back
/// the counts of the old one (`on_replace`), so storage still reaches 0
/// later.
#[test]
fn a_counted_in_replaced_from_outside_keeps_the_counts_right() {
    let _lock = init();
    let mut simulation = login();
    let entity = simulation.entity;
    insert(&mut simulation, ReplayStorage);
    simulation.tick();
    let w = world_of(&simulation, entity);
    assert_eq!(counts(&w), (0, 1));
    insert(&mut simulation, CountedIn::default());
    assert_eq!(
        counts(&w),
        (0, 0),
        "the replaced CountedIn gave its count back"
    );
    simulation.tick();
    assert_eq!(counts(&w), (0, 1), "counted again by the catch-all");
    remove::<ReplayStorage>(&mut simulation, entity);
    simulation.tick();
    assert_eq!(counts(&w), (0, 0), "storage reaches 0");
}

/// Storage going off and on faster than one clear doesn't keep restarting
/// the clear. The old sets are still cleared, and the job ends once the churn
/// stops.
#[test]
fn churn_faster_than_a_clear_doesnt_stall_it() {
    let _lock = init();
    let (mut simulation, w) = stored_world();
    let entity = simulation.entity;
    set_budget(&mut simulation, std::time::Duration::ZERO);
    for _ in 0..30 {
        remove::<ReplayStorage>(&mut simulation, entity);
        reconcile_one(simulation.app.world_mut(), entity);
        insert(&mut simulation, ReplayStorage);
        reconcile_one(simulation.app.world_mut(), entity);
        simulation.tick();
    }
    assert_eq!(
        (0..4).filter(|x| set_len(&w, *x) > 0).count(),
        0,
        "the old sets were cleared during the churn"
    );
    assert!(state_of(&simulation, MOB).is_none());
    remove::<ReplayStorage>(&mut simulation, entity);
    for _ in 0..40 {
        simulation.tick();
    }
    simulation.with_resource::<azalea_client::attach_hooks::ReplayClears>(|c| {
        assert_eq!(c.pending(), 0, "the job ended")
    });
}

/// When a lookup drops dead entries from their bucket, the interner counts
/// drop at once. A full interner of dead sessions then accepts the next
/// one.
#[test]
fn dead_entries_dropped_from_a_bucket_free_their_room() {
    use azalea_client::attach_hooks::{
        TAB_SESSION_INTERNER_BYTES, TAB_SESSION_INTERNER_ENTRIES, intern_tab_session,
        set_tab_session_interner_cap, tab_session_interner_full_total, tab_session_interner_live,
    };
    use azalea_protocol::packets::game::s_chat_session_update::{
        ProfilePublicKeyData, RemoteChatSessionData,
    };
    let _lock = init();
    let session = |i: u128| RemoteChatSessionData {
        session_id: uuid::Uuid::from_u128(0xdead_0000 + i),
        profile_public_key: ProfilePublicKeyData {
            expires_at: 1,
            key: vec![3; 32],
            key_signature: vec![4; 32],
        },
    };
    let live = tab_session_interner_live();
    set_tab_session_interner_cap(live + 2, usize::MAX);
    let full = tab_session_interner_full_total();
    let a = intern_tab_session(&session(1));
    let b = intern_tab_session(&session(2));
    drop((a, b));
    // the same session again: its bucket drops the dead entry, which frees
    // its room
    let a = intern_tab_session(&session(1));
    let again = intern_tab_session(&session(1));
    set_tab_session_interner_cap(TAB_SESSION_INTERNER_ENTRIES, TAB_SESSION_INTERNER_BYTES);
    assert!(Arc::ptr_eq(&a, &again), "interned, not refused");
    assert_eq!(tab_session_interner_full_total(), full);
}
