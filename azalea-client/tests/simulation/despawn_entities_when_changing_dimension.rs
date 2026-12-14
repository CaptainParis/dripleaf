use azalea_client::test_utils::prelude::*;
use azalea_core::{entity_id::MinecraftEntityId, position::ChunkPos};
use azalea_entity::{indexing::EntityIdIndex, metadata::Cow};
use azalea_protocol::packets::{
    ConnectionProtocol,
    config::{ClientboundFinishConfiguration, ClientboundRegistryData},
};
use azalea_registry::{
    DataRegistry, builtin::EntityKind, data::DimensionKind, identifier::Identifier,
};
use bevy_ecs::query::With;
use simdnbt::owned::{NbtCompound, NbtTag};

#[test]
fn test_despawn_entities_when_changing_dimension() {
    let _lock = init();

    let mut simulation = Simulation::new(ConnectionProtocol::Configuration);
    simulation.receive_packet(ClientboundRegistryData {
        registry_id: Identifier::new("minecraft:dimension_type"),
        entries: vec![
            (
                Identifier::new("minecraft:overworld"),
                Some(NbtCompound::from_values(vec![
                    ("height".into(), NbtTag::Int(384)),
                    ("logical_height".into(), NbtTag::Int(384)),
                    ("min_y".into(), NbtTag::Int(-64)),
                ])),
            ),
            (
                Identifier::new("minecraft:nether"),
                Some(NbtCompound::from_values(vec![
                    ("height".into(), NbtTag::Int(256)),
                    ("logical_height".into(), NbtTag::Int(256)),
                    ("min_y".into(), NbtTag::Int(0)),
                ])),
            ),
        ]
        .into_iter()
        .collect(),
    });
    simulation.tick();
    simulation.receive_packet(ClientboundFinishConfiguration);
    simulation.tick();

    //
    // OVERWORLD
    //

    simulation.receive_packet(make_basic_login_packet(
        DimensionKind::new_raw(0), // overworld
        Identifier::new("azalea:a"),
    ));
    simulation.tick();

    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    simulation.tick();
    // spawn a cow
    simulation.receive_packet(make_basic_add_entity(EntityKind::Cow, 123, (0.5, 64., 0.5)));
    simulation.tick();
    // make sure it's spawned
    let mut cow_query = simulation.app.world_mut().query_filtered::<(), With<Cow>>();
    let cow_iter = cow_query.iter(simulation.app.world());
    assert_eq!(cow_iter.count(), 1, "cow should be spawned");

    //
    // NETHER
    //

    simulation.receive_packet(make_basic_respawn_packet(
        DimensionKind::new_raw(1), // nether
        Identifier::new("azalea:b"),
    ));
    simulation.tick();

    // cow should be completely deleted from the ecs
    let cow_iter = cow_query.iter(simulation.app.world());
    assert_eq!(
        cow_iter.count(),
        0,
        "cow should be despawned after switching dimensions"
    );
    // The client's id index forgets it too. Otherwise every entity of a world
    // left behind stays in the index, and the index grows with every
    // dimension change.
    simulation.with_component(|index: &EntityIdIndex| {
        assert!(
            !index.contains_minecraft_entity(MinecraftEntityId(123)),
            "the cow's id should leave the client's EntityIdIndex"
        );
        assert_eq!(
            index.len(),
            1,
            "only the client's own player should be left"
        );
    });
}

/// An entity that keeps its id across the change (another player or a swarm
/// bot teleporting along), added in the same tick as the respawn: despawning
/// the old world's entity must not take the new one's id out of the index.
#[test]
fn test_entity_keeping_its_id_across_a_dimension_change() {
    let _lock = init();

    let mut simulation = Simulation::new(ConnectionProtocol::Configuration);
    simulation.receive_packet(ClientboundRegistryData {
        registry_id: Identifier::new("minecraft:dimension_type"),
        entries: vec![
            (
                Identifier::new("minecraft:overworld"),
                Some(NbtCompound::from_values(vec![
                    ("height".into(), NbtTag::Int(384)),
                    ("logical_height".into(), NbtTag::Int(384)),
                    ("min_y".into(), NbtTag::Int(-64)),
                ])),
            ),
            (
                Identifier::new("minecraft:nether"),
                Some(NbtCompound::from_values(vec![
                    ("height".into(), NbtTag::Int(256)),
                    ("logical_height".into(), NbtTag::Int(256)),
                    ("min_y".into(), NbtTag::Int(0)),
                ])),
            ),
        ]
        .into_iter()
        .collect(),
    });
    simulation.tick();
    simulation.receive_packet(ClientboundFinishConfiguration);
    simulation.tick();

    simulation.receive_packet(make_basic_login_packet(
        DimensionKind::new_raw(0), // overworld
        Identifier::new("azalea:a"),
    ));
    simulation.tick();
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    simulation.tick();
    simulation.receive_packet(make_basic_add_entity(EntityKind::Cow, 123, (0.5, 64., 0.5)));
    simulation.tick();
    let mut old = None;
    simulation.with_component(|index: &EntityIdIndex| {
        old = index.get_by_minecraft_entity(MinecraftEntityId(123));
    });
    assert!(old.is_some(), "cow should be in the index");

    // the respawn and the cow in the new world, in one tick
    simulation.receive_packet(make_basic_respawn_packet(
        DimensionKind::new_raw(1), // nether
        Identifier::new("azalea:b"),
    ));
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), 256 / 16));
    simulation.receive_packet(make_basic_add_entity(EntityKind::Cow, 123, (0.5, 64., 0.5)));
    simulation.tick();
    simulation.tick();

    let mut new = None;
    simulation.with_component(|index: &EntityIdIndex| {
        new = index.get_by_minecraft_entity(MinecraftEntityId(123));
    });
    let new = new.expect("the new world's cow should keep its id in the client's EntityIdIndex");
    assert_ne!(
        Some(new),
        old,
        "the index should point at the new world's cow"
    );
    assert!(
        simulation.app.world().get_entity(new).is_ok(),
        "the indexed cow should be alive"
    );
}
