//! What a client keeps about the world it is in must not outlive that world
//! for the client: the ids of its entities, its place in the world's entity
//! indexes, the entities it has loaded, and the maps keyed by the world's
//! chunk and block positions.
//!
//! Most of this only shows in a shared world (a swarm). A world that one
//! client held alone is dropped with everything in it, but a world that
//! other clients still hold keeps what the leaving client left in it, and
//! its entities are never despawned on the leaving client's account.

use std::sync::Arc;

use azalea_client::{
    attach_hooks::{KeepOwnState, ReplayEntityState},
    bad_packet::UnknownChunks,
    block_update::QueuedServerBlockUpdates,
    interact::BlockStatePredictionHandler,
    local_player::WorldHolder,
    packet::config::CarriedRegistries,
    test_utils::prelude::*,
};
use azalea_core::{
    attribute_modifier_operation::AttributeModifierOperation,
    entity_id::MinecraftEntityId,
    position::{BlockPos, ChunkPos, Vec3},
};
use azalea_entity::{
    EntityDataItem, EntityDataValue, EntityMetadataItems, LoadedBy, LookDirection,
    indexing::{EntityChunkPos, EntityIdIndex},
};
use azalea_inventory::components::AttributeModifier;
use azalea_protocol::{
    common::movements::{PositionMoveRotation, RelativeMovements},
    packets::{
        ConnectionProtocol,
        config::{ClientboundFinishConfiguration, ClientboundRegistryData},
        game::{
            ClientboundBlockUpdate, ClientboundLogin, ClientboundPlayerPosition,
            ClientboundRespawn, ClientboundSetEntityData, ClientboundSetPassengers,
            ClientboundStartConfiguration, ClientboundUpdateAttributes,
            c_update_attributes::AttributeSnapshot,
        },
    },
};
use azalea_registry::{
    DataRegistry,
    builtin::{Attribute, BlockKind, EntityKind},
    data::DimensionKind,
    identifier::Identifier,
};
use azalea_world::World;
use bevy_ecs::entity::Entity;
use parking_lot::RwLock;
use simdnbt::owned::{NbtCompound, NbtTag};

const OVERWORLD: &str = "minecraft:overworld";
const NETHER: &str = "minecraft:the_nether";
const SECTIONS: usize = (384 + 64) / 16;
const COW: i32 = 123;
/// The entity id of the second client's player. The first has 0.
const OTHER_PLAYER: i32 = 7;

/// 1.21.4 `ClientboundRespawnPacket.KEEP_ATTRIBUTE_MODIFIERS`
const KEEP_ATTRIBUTE_MODIFIERS: u8 = 0x01;
/// 1.21.4 `ClientboundRespawnPacket.KEEP_ENTITY_DATA`
const KEEP_ENTITY_DATA: u8 = 0x02;

fn respawn(dimension: &str, data_to_keep: u8) -> ClientboundRespawn {
    ClientboundRespawn {
        data_to_keep,
        ..make_basic_respawn_packet(DimensionKind::new_raw(0), Identifier::new(dimension))
    }
}

fn teleport(x: f64, z: f64) -> ClientboundPlayerPosition {
    ClientboundPlayerPosition {
        id: 1,
        change: PositionMoveRotation {
            pos: Vec3::new(x, 64., z),
            delta: Vec3::ZERO,
            look_direction: LookDirection::default(),
        },
        relative: RelativeMovements::all_absolute(),
    }
}

/// Two clients in the overworld, as a swarm has them: one shared world. Both
/// see a cow, and the first sees the second's player. Returns the second
/// client.
fn two_clients_and_a_cow(simulation: &mut Simulation) -> Entity {
    let first = simulation.entity;
    let other = simulation.add_client(5678, "other");
    simulation.receive_packet(default_login_packet());
    simulation.receive_packet_for(
        other,
        ClientboundLogin {
            player_id: MinecraftEntityId(OTHER_PLAYER),
            ..default_login_packet()
        },
    );
    for client in [first, other] {
        simulation.receive_packet_for(
            client,
            make_basic_empty_chunk(ChunkPos::new(0, 0), SECTIONS),
        );
        simulation.receive_packet_for(
            client,
            make_basic_empty_chunk(ChunkPos::new(2, 2), SECTIONS),
        );
    }
    simulation.tick();
    for client in [first, other] {
        simulation.receive_packet_for(
            client,
            make_basic_add_entity(EntityKind::Cow, COW, (0.5, 64., 0.5)),
        );
    }
    // the first client sees the second's player (a world entity by its id)
    simulation.receive_packet(make_basic_add_entity(
        EntityKind::Player,
        OTHER_PLAYER,
        (1.5, 64., 1.5),
    ));
    // and stands in another chunk than the origin
    simulation.receive_packet(teleport(40.5, 40.5));
    simulation.tick();
    simulation.tick();
    other
}

fn world_of(simulation: &Simulation, client: Entity) -> Arc<RwLock<World>> {
    simulation
        .app
        .world()
        .get::<WorldHolder>(client)
        .expect("the client has a world")
        .shared
        .clone()
}

/// The chunks of `world` that list `entity`.
fn chunks_listing(world: &RwLock<World>, entity: Entity) -> Vec<ChunkPos> {
    let world = world.read();
    let mut chunks: Vec<_> = world
        .entities_by_chunk
        .iter()
        .filter(|(_, entities)| entities.contains(&entity))
        .map(|(chunk, _)| *chunk)
        .collect();
    chunks.sort_by_key(|c| (c.x, c.z));
    chunks
}

fn loaded_by(simulation: &Simulation, entity: Entity) -> Vec<Entity> {
    simulation
        .app
        .world()
        .get::<LoadedBy>(entity)
        .map(|l| l.to_vec())
        .expect("the entity has a LoadedBy")
}

fn entity_of(simulation: &Simulation, client: Entity, id: i32) -> Option<Entity> {
    simulation
        .app
        .world()
        .get::<EntityIdIndex>(client)?
        .get_by_minecraft_entity(MinecraftEntityId(id))
}

fn index_len(simulation: &Simulation, client: Entity) -> usize {
    simulation
        .app
        .world()
        .get::<EntityIdIndex>(client)
        .map_or(0, EntityIdIndex::len)
}

/// The world is filed consistently for `client`: listed once, under its
/// `EntityChunkPos`, and found by its id.
fn assert_filed_in_its_world(simulation: &Simulation, client: Entity) {
    let world = world_of(simulation, client);
    let chunk_pos = **simulation
        .app
        .world()
        .get::<EntityChunkPos>(client)
        .expect("the client has an EntityChunkPos");
    assert_eq!(chunks_listing(&world, client), [chunk_pos]);
    let id = *simulation
        .app
        .world()
        .get::<MinecraftEntityId>(client)
        .expect("the client has an entity id");
    assert_eq!(world.read().entity_by_id.get(&id), Some(&client));
}

/// The entity ids of a dimension belong to that dimension. The client's
/// index kept the entities that another client still held: they are never
/// despawned for the client that left, and the next dimension's entity with
/// the same id was then looked up as the old one.
#[test]
fn a_respawn_into_another_dimension_forgets_the_old_ones_entities() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let first = simulation.entity;
    let other = two_clients_and_a_cow(&mut simulation);
    let cow = entity_of(&simulation, first, COW).expect("the cow is indexed");
    assert_eq!(
        entity_of(&simulation, other, COW),
        Some(cow),
        "one shared cow"
    );
    assert_eq!(entity_of(&simulation, first, OTHER_PLAYER), Some(other));
    assert_eq!(index_len(&simulation, first), 3);
    assert!(loaded_by(&simulation, cow).contains(&first));
    assert!(loaded_by(&simulation, other).contains(&first));

    simulation.receive_packet(respawn(NETHER, 0));
    simulation.tick();

    // the cow lives on for the other client
    assert!(simulation.app.world().get_entity(cow).is_ok());
    assert_eq!(loaded_by(&simulation, cow), [other]);
    // the other client's player is an entity that this client had loaded too
    assert_eq!(loaded_by(&simulation, other), [other]);
    // the client keeps itself loaded, and knows only itself
    assert_eq!(loaded_by(&simulation, first), [first]);
    assert_eq!(index_len(&simulation, first), 1);
    assert_eq!(entity_of(&simulation, first, COW), None);
    assert_eq!(entity_of(&simulation, first, OTHER_PLAYER), None);
    assert_eq!(
        entity_of(&simulation, first, 0),
        Some(first),
        "its id is kept"
    );
    // the other client's view is untouched
    assert_eq!(entity_of(&simulation, other, COW), Some(cow));
}

/// The old world, which the other client keeps alive, listed the player in
/// the chunk where it left, and under its id, for as long as it lived. The
/// new world didn't know the player's id.
#[test]
fn a_respawn_moves_the_player_between_the_worlds_indexes() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let first = simulation.entity;
    let other = two_clients_and_a_cow(&mut simulation);
    let overworld = world_of(&simulation, first);
    assert!(Arc::ptr_eq(&overworld, &world_of(&simulation, other)));
    assert_eq!(chunks_listing(&overworld, first), [ChunkPos::new(2, 2)]);
    assert_filed_in_its_world(&simulation, first);

    simulation.receive_packet(respawn(NETHER, 0));
    simulation.update();

    let nether = world_of(&simulation, first);
    assert!(!Arc::ptr_eq(&overworld, &nether));
    assert_eq!(chunks_listing(&overworld, first), []);
    assert_ne!(
        overworld.read().entity_by_id.get(&MinecraftEntityId(0)),
        Some(&first)
    );
    // the other client is where it was
    assert_filed_in_its_world(&simulation, other);
    // in the new world right away, before the server says where
    assert_filed_in_its_world(&simulation, first);

    // and it follows the position the server then sets
    simulation.receive_packet(teleport(-20.5, 5.5));
    simulation.tick();
    assert_eq!(chunks_listing(&nether, first), [ChunkPos::new(-2, 0)]);
    assert_filed_in_its_world(&simulation, first);
}

/// A respawn into the same dimension (a death) put the player's
/// `EntityChunkPos` back at the origin without taking the player out of the
/// chunk it died in, so every death in a new chunk left an entry behind.
#[test]
fn a_respawn_into_the_same_dimension_leaves_no_entry_where_the_player_was() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let first = simulation.entity;
    let _other = two_clients_and_a_cow(&mut simulation);
    let overworld = world_of(&simulation, first);

    for (x, z) in [(100.5, 100.5), (-200.5, 8.5), (8.5, 300.5)] {
        simulation.receive_packet(teleport(x, z));
        simulation.tick();
        assert_filed_in_its_world(&simulation, first);

        simulation.receive_packet(respawn(OVERWORLD, 0));
        simulation.update();
        assert!(Arc::ptr_eq(&overworld, &world_of(&simulation, first)));
        assert_filed_in_its_world(&simulation, first);
    }
    assert_eq!(
        overworld.read().entity_by_id.get(&MinecraftEntityId(0)),
        Some(&first)
    );
}

/// A client that leaves goes through every entity of the app. It must write
/// (and so mark as changed) only the `LoadedBy` it was in: every changed one
/// is looked at by the despawn system, under its world's lock.
#[test]
fn a_respawn_marks_only_the_entities_it_had_loaded() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let other = two_clients_and_a_cow(&mut simulation);
    // a pig that only the other client sees
    simulation.receive_packet_for(
        other,
        make_basic_add_entity(EntityKind::Pig, 321, (3.5, 64., 3.5)),
    );
    simulation.tick();
    simulation.tick();
    let pig = entity_of(&simulation, other, 321).expect("the pig is indexed");
    let cow = entity_of(&simulation, other, COW).expect("the cow is indexed");
    let changed = |simulation: &Simulation, entity: Entity| {
        simulation
            .app
            .world()
            .entity(entity)
            .get_change_ticks::<LoadedBy>()
            .expect("the entity has a LoadedBy")
            .changed
    };
    let (pig_before, cow_before) = (changed(&simulation, pig), changed(&simulation, cow));

    simulation.receive_packet(respawn(NETHER, 0));
    simulation.tick();

    assert_eq!(changed(&simulation, pig), pig_before, "never loaded by it");
    assert_ne!(changed(&simulation, cow), cow_before);
    assert_eq!(loaded_by(&simulation, pig), [other]);
}

/// A `StartConfiguration` drops the level (1.21.4 `clearClientLevel`), and a
/// disconnect ends everything: either way the world that other clients keep
/// must not go on listing the player, and no entity is loaded by it.
#[test]
fn leaving_the_game_takes_the_player_out_of_a_shared_world() {
    let _lock = init();
    for disconnect in [false, true] {
        let mut simulation = Simulation::new(ConnectionProtocol::Game);
        let first = simulation.entity;
        let other = two_clients_and_a_cow(&mut simulation);
        let overworld = world_of(&simulation, first);
        let cow = entity_of(&simulation, first, COW).expect("the cow is indexed");

        if disconnect {
            simulation.disconnect();
        } else {
            simulation.receive_packet(ClientboundStartConfiguration);
        }
        simulation.tick();
        simulation.tick();

        assert_eq!(chunks_listing(&overworld, first), [], "{disconnect}");
        assert_ne!(
            overworld.read().entity_by_id.get(&MinecraftEntityId(0)),
            Some(&first)
        );
        assert_eq!(loaded_by(&simulation, cow), [other]);
        assert_eq!(loaded_by(&simulation, other), [other]);
        assert_filed_in_its_world(&simulation, other);
    }
}

/// Block predictions and unknown chunks are keyed by positions in the level
/// that a respawn drops here, whatever the dimension. The prediction
/// sequence goes on in the same dimension, as vanilla's does. A block update
/// from before the respawn is the old level's: it is applied if the level is
/// kept, and never to another one.
#[test]
fn a_respawn_forgets_what_was_kept_by_position() {
    let _lock = init();
    let (stone, air) = (BlockKind::Stone.into(), BlockKind::Air.into());
    for (dimension, sequence_after, updated_block) in [(OVERWORLD, 2, stone), (NETHER, 0, air)] {
        let mut simulation = Simulation::new(ConnectionProtocol::Game);
        let first = simulation.entity;
        let _other = two_clients_and_a_cow(&mut simulation);
        // a chunk that the other client holds too
        let held_chunk = simulation.chunk(ChunkPos::new(0, 0)).expect("loaded");
        let predicted = BlockPos::new(1, 64, 1);
        simulation.with_component_mut::<BlockStatePredictionHandler>(|predictions| {
            predictions.start_predicting();
            predictions.start_predicting();
            predictions.retain_known_server_state(predicted, BlockKind::Stone.into(), Vec3::ZERO);
        });
        let mut unknown = UnknownChunks::default();
        unknown.chunks.insert(ChunkPos::new(9, 9));
        simulation.app.world_mut().entity_mut(first).insert(unknown);

        // a block update and then the respawn, in one read
        let updated = BlockPos::new(2, 64, 2);
        simulation.receive_packet(ClientboundBlockUpdate {
            pos: updated,
            block_state: BlockKind::Stone.into(),
        });
        simulation.receive_packet(respawn(dimension, 0));
        simulation.tick();

        let predictions = simulation.component::<BlockStatePredictionHandler>();
        assert_eq!(predictions.pending_predictions(), 0, "{dimension}");
        assert_eq!(predictions.seq(), sequence_after, "{dimension}");
        assert!(!simulation.has_component::<UnknownChunks>(), "{dimension}");
        // the chunk is the old level's, which the other client is still in
        let held = held_chunk.read();
        assert_eq!(
            held.get_block_state(&updated.into(), -64),
            Some(updated_block),
            "{dimension}"
        );
        drop(held);
        assert_eq!(
            simulation
                .component::<QueuedServerBlockUpdates>()
                .list
                .len(),
            0,
            "{dimension}: nothing stays queued"
        );
    }
}

fn own_state(simulation: &Simulation) -> ReplayEntityState {
    simulation
        .get_component::<ReplayEntityState>()
        .expect("the own state is kept")
}

/// The attach replay state of the client's own entity is what an attaching
/// client is told about the player. A respawn makes a new player (1.21.4
/// `handleRespawn`): its entity data and attribute modifiers are the old
/// one's only if the packet says so, and it rides and carries nothing.
#[test]
fn a_respawn_keeps_of_the_own_replay_state_what_vanilla_keeps() {
    let _lock = init();
    for data_to_keep in [0, KEEP_ENTITY_DATA, KEEP_ATTRIBUTE_MODIFIERS] {
        let mut simulation = Simulation::new(ConnectionProtocol::Game);
        let first = simulation.entity;
        simulation
            .app
            .world_mut()
            .entity_mut(first)
            .insert(KeepOwnState);
        simulation.receive_packet(default_login_packet());
        simulation.tick();
        simulation.receive_packet(ClientboundSetEntityData {
            id: MinecraftEntityId(0),
            packed_items: EntityMetadataItems(vec![EntityDataItem {
                index: 9,
                value: EntityDataValue::Float(15.),
            }]),
        });
        simulation.receive_packet(ClientboundUpdateAttributes {
            entity_id: MinecraftEntityId(0),
            values: vec![AttributeSnapshot {
                attribute: Attribute::MaxHealth,
                base: 24.,
                modifiers: vec![AttributeModifier {
                    id: Identifier::new("test:more_health"),
                    amount: 4.,
                    operation: AttributeModifierOperation::AddValue,
                }],
            }],
        });
        simulation.receive_packet(ClientboundSetPassengers {
            vehicle: MinecraftEntityId(0),
            passengers: vec![MinecraftEntityId(5)],
        });
        simulation.tick();
        let before = own_state(&simulation);
        assert_eq!(before.metadata.len(), 1);
        assert_eq!(before.attributes[0].modifiers.len(), 1);
        assert_eq!(before.passengers, [MinecraftEntityId(5)]);

        simulation.receive_packet(respawn(OVERWORLD, data_to_keep));
        simulation.tick();

        let after = own_state(&simulation);
        assert_eq!(
            after.metadata.len(),
            usize::from(data_to_keep & KEEP_ENTITY_DATA != 0),
            "{data_to_keep}"
        );
        // the base values always carry over (`assignBaseValues`)
        assert_eq!(after.attributes.len(), 1);
        assert_eq!(after.attributes[0].base, 24.);
        assert_eq!(
            after.attributes[0].modifiers.len(),
            usize::from(data_to_keep & KEEP_ATTRIBUTE_MODIFIERS != 0),
            "{data_to_keep}"
        );
        assert!(after.passengers.is_empty());

        // a configuration ends the player: the next Login's is new
        simulation.receive_packet(ClientboundStartConfiguration);
        simulation.tick();
        assert!(!simulation.has_component::<ReplayEntityState>());
    }
}

fn dimension_types(names: &[&str]) -> ClientboundRegistryData {
    ClientboundRegistryData {
        registry_id: Identifier::new("minecraft:dimension_type"),
        entries: names
            .iter()
            .map(|name| {
                (
                    Identifier::new(*name),
                    Some(NbtCompound::from_values(vec![
                        ("height".into(), NbtTag::Int(384)),
                        ("logical_height".into(), NbtTag::Int(384)),
                        ("min_y".into(), NbtTag::Int(-64)),
                    ])),
                )
            })
            .collect(),
    }
}

fn untyped_registry(id: &str, entry: &str) -> ClientboundRegistryData {
    ClientboundRegistryData {
        registry_id: Identifier::new(id),
        entries: vec![(Identifier::new(entry), Some(NbtCompound::new()))],
    }
}

/// The registry names the client has, sorted, and its dimension types in
/// protocol id order.
fn registries_of(simulation: &Simulation) -> (Vec<String>, Vec<String>) {
    let world = world_of(simulation, simulation.entity);
    let world = world.read();
    let mut extra: Vec<_> = world
        .registries
        .extra
        .keys()
        .map(|k| k.to_string())
        .collect();
    extra.sort();
    let dimension_types = world
        .registries
        .dimension_type
        .map
        .keys()
        .map(|k| k.to_string())
        .collect();
    (extra, dimension_types)
}

/// A 1.21.4 client builds its registries from what a configuration sends
/// (`RegistryDataCollector.collectGameRegistries`). The registries of the
/// server before a reconfiguration were kept under the new ones: a registry
/// that only the old server had stayed for good, and a registry both had
/// kept the old entries that the new one didn't replace.
#[test]
fn a_reconfiguration_that_sends_registries_starts_from_none() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Configuration);
    simulation.receive_packet(dimension_types(&["a:old_0", "a:old_1", "a:old_2"]));
    simulation.receive_packet(untyped_registry("old:only_here", "old:entry"));
    simulation.receive_packet(ClientboundFinishConfiguration);
    simulation.tick();
    simulation.receive_packet(make_basic_login_packet(
        DimensionKind::new_raw(0),
        Identifier::new("old:world"),
    ));
    simulation.tick();
    assert_eq!(
        registries_of(&simulation),
        (
            vec!["old:only_here".to_owned()],
            vec![
                "a:old_0".to_owned(),
                "a:old_1".to_owned(),
                "a:old_2".to_owned()
            ]
        )
    );

    simulation.receive_packet(ClientboundStartConfiguration);
    simulation.tick();
    // the old registries are there until the configuration sends its own
    assert!(simulation.has_component::<CarriedRegistries>());
    assert_eq!(registries_of(&simulation).0, ["old:only_here"]);

    simulation.receive_packet(dimension_types(&["b:new_0"]));
    simulation.receive_packet(untyped_registry("new:registry", "new:entry"));
    simulation.tick();
    assert!(!simulation.has_component::<CarriedRegistries>());
    assert_eq!(
        registries_of(&simulation),
        (vec!["new:registry".to_owned()], vec!["b:new_0".to_owned()])
    );

    simulation.receive_packet(ClientboundFinishConfiguration);
    simulation.tick();
    simulation.receive_packet(make_basic_login_packet(
        DimensionKind::new_raw(0),
        Identifier::new("new:world"),
    ));
    simulation.tick();
    assert_eq!(
        registries_of(&simulation),
        (vec!["new:registry".to_owned()], vec!["b:new_0".to_owned()])
    );
}

/// A configuration that sends no registry keeps those of the session before
/// it, as vanilla does.
#[test]
fn a_reconfiguration_without_registries_keeps_the_old_ones() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let before = registries_of(&simulation);
    assert_eq!(before.1, [OVERWORLD]);

    simulation.receive_packet(ClientboundStartConfiguration);
    simulation.receive_packet(ClientboundFinishConfiguration);
    simulation.tick();
    assert!(!simulation.has_component::<CarriedRegistries>());
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    assert_eq!(registries_of(&simulation), before);
}

/// The registries are the same for every world of a server and every client
/// in it. They are shared, not copied for each world a client enters or
/// each client that joins a world.
#[test]
fn the_worlds_and_clients_of_a_server_share_one_copy_of_the_registries() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let first = simulation.entity;
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let overworld = world_of(&simulation, first);
    let registries = Arc::clone(&overworld.read().registries);

    // a second client got the same registries in its own configuration.
    // Its Login into the world leaves the world's as they are, though the
    // nether (below) and this test share them by then.
    let other = simulation.add_client(5678, "other");
    simulation.receive_packet_for(
        other,
        ClientboundLogin {
            player_id: MinecraftEntityId(OTHER_PLAYER),
            ..default_login_packet()
        },
    );
    simulation.tick();
    assert!(Arc::ptr_eq(&world_of(&simulation, other), &overworld));
    assert!(Arc::ptr_eq(&overworld.read().registries, &registries));

    simulation.receive_packet(respawn(NETHER, 0));
    simulation.tick();
    let nether = world_of(&simulation, first);
    assert!(Arc::ptr_eq(&nether.read().registries, &registries));
    assert!(Arc::ptr_eq(&overworld.read().registries, &registries));

    simulation.receive_packet(ClientboundStartConfiguration);
    simulation.tick();
    let in_configuration = world_of(&simulation, first);
    assert!(Arc::ptr_eq(
        &in_configuration.read().registries,
        &registries
    ));
}
