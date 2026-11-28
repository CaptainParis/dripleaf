//! `InLoadedChunk`, `LastBoundingBox` and `UpdatesReceived` arrive after an
//! entity spawns (and `InLoadedChunk` comes and goes): they're sparse-set
//! components, so that moves the entity to another archetype but never to
//! another table, and `UpdatesReceived` is updated in place. The relative
//! update rule (`should_apply_entity_update`) stays as it was, for every
//! packet handler that uses it.

use azalea_client::{
    local_player::WorldHolder, packet::relative_updates::UpdatesReceived, test_utils::prelude::*,
};
use azalea_core::{
    delta::{PositionDelta8, QuantizedVelocity},
    entity_id::MinecraftEntityId,
    position::{ChunkPos, Vec3},
};
use azalea_entity::{
    EntityDataItem, EntityDataValue, EntityMetadataItems, InLoadedChunk, MobEffectData, Position,
    indexing::EntityIdIndex,
};
use azalea_physics::collision::entity_collisions::LastBoundingBox;
use azalea_protocol::{
    common::movements::{PositionMoveRotation, RelativeMovements},
    packets::{
        ConnectionProtocol,
        game::{
            ClientboundEntityPositionSync, ClientboundMoveEntityPos, ClientboundMoveEntityPosRot,
            ClientboundMoveEntityRot, ClientboundRemoveMobEffect, ClientboundSetEntityData,
            ClientboundSetEntityMotion, ClientboundTeleportEntity,
            c_move_entity_pos_rot::CompactLookDirection,
        },
    },
};
use azalea_registry::builtin::{EntityKind, MobEffect};
use bevy_ecs::{
    component::{Component, StorageType},
    entity::Entity,
    lifecycle::RemovedComponents,
    prelude::*,
    query::Added,
    storage::TableId,
};

const COW: i32 = 123;

fn world_with_cow() -> (Simulation, Entity) {
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    simulation.tick();
    simulation.receive_packet(make_basic_add_entity(EntityKind::Cow, COW, (0.5, 64., 0.5)));
    simulation.tick();
    let cow = cow(&mut simulation);
    (simulation, cow)
}

fn cow(simulation: &mut Simulation) -> Entity {
    simulation.query_self::<&EntityIdIndex, _>(|index| {
        index
            .get_by_minecraft_entity(MinecraftEntityId(COW))
            .expect("the cow is indexed")
    })
}

fn table(simulation: &Simulation, entity: Entity) -> TableId {
    simulation
        .app
        .world()
        .entities()
        .get_spawned(entity)
        .expect("the entity exists")
        .table_id
}

fn updates_received(simulation: &Simulation, entity: Entity) -> Option<u32> {
    simulation
        .app
        .world()
        .get::<UpdatesReceived>(entity)
        .map(|u| **u)
}

fn teleport_cow(simulation: &mut Simulation, pos: Vec3) {
    simulation.receive_packet(ClientboundTeleportEntity {
        id: MinecraftEntityId(COW),
        change: PositionMoveRotation {
            pos,
            delta: Vec3::ZERO,
            look_direction: Default::default(),
        },
        relative: RelativeMovements::default(),
        on_ground: true,
    });
}

#[test]
fn m1_components_are_sparse() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let world = simulation.app.world_mut();
    fn storage<T: Component>(world: &mut World) -> StorageType {
        let id = world.register_component::<T>();
        world.components().get_info(id).unwrap().storage_type()
    }
    assert_eq!(storage::<InLoadedChunk>(world), StorageType::SparseSet);
    assert_eq!(storage::<LastBoundingBox>(world), StorageType::SparseSet);
    assert_eq!(storage::<UpdatesReceived>(world), StorageType::SparseSet);
}

#[derive(Resource, Default)]
struct LoadedChunkEvents {
    added: usize,
    removed: usize,
}

fn count_loaded_chunk_events(
    added: Query<(), Added<InLoadedChunk>>,
    mut removed: RemovedComponents<InLoadedChunk>,
    mut counts: ResMut<LoadedChunkEvents>,
    cow: Res<CowEntity>,
) {
    if added.get(cow.0).is_ok() {
        counts.added += 1;
    }
    counts.removed += removed.read().filter(|e| *e == cow.0).count();
}

#[derive(Resource)]
struct CowEntity(Entity);

#[test]
fn in_loaded_chunk_toggle_keeps_table() {
    let _lock = init();
    let (mut simulation, cow) = world_with_cow();
    simulation.app.insert_resource(CowEntity(cow));
    simulation.app.init_resource::<LoadedChunkEvents>();
    simulation
        .app
        .add_systems(bevy_app::Update, count_loaded_chunk_events);

    // The counter's first run sees the insert at spawn as added, so start
    // counting after it.
    simulation.update();
    *simulation
        .app
        .world_mut()
        .resource_mut::<LoadedChunkEvents>() = LoadedChunkEvents::default();

    let world = simulation.app.world();
    assert!(world.get::<InLoadedChunk>(cow).is_some());
    assert!(world.get::<LastBoundingBox>(cow).is_some());
    let start = table(&simulation, cow);

    // Remove LastBoundingBox and insert it again, as on its first insert
    // after spawn. The entity stays in the same table.
    let aabb = simulation
        .app
        .world()
        .get::<LastBoundingBox>(cow)
        .unwrap()
        .0;
    simulation
        .app
        .world_mut()
        .entity_mut(cow)
        .remove::<LastBoundingBox>();
    assert_eq!(table(&simulation, cow), start, "LastBoundingBox removed");
    simulation
        .app
        .world_mut()
        .entity_mut(cow)
        .insert(LastBoundingBox(aabb));
    assert_eq!(table(&simulation, cow), start, "LastBoundingBox inserted");

    // out of the loaded chunk, then back, twice
    for round in 1..=2 {
        teleport_cow(&mut simulation, Vec3::new(100.5, 64., 0.5));
        simulation.tick();
        simulation.tick();
        assert!(simulation.app.world().get::<InLoadedChunk>(cow).is_none());
        assert_eq!(table(&simulation, cow), start, "round {round}, left");

        teleport_cow(&mut simulation, Vec3::new(0.5, 64., 0.5));
        simulation.tick();
        simulation.tick();
        assert!(simulation.app.world().get::<InLoadedChunk>(cow).is_some());
        assert_eq!(table(&simulation, cow), start, "round {round}, back");

        let counts = simulation.app.world().resource::<LoadedChunkEvents>();
        assert_eq!((counts.added, counts.removed), (round, round));
    }
    // the teleports were relative updates: UpdatesReceived is there too
    assert!(updates_received(&simulation, cow).is_some());
    assert_eq!(table(&simulation, cow), start);
}

#[test]
fn updates_received_in_place() {
    let _lock = init();
    let (mut simulation, cow) = world_with_cow();
    assert_eq!(updates_received(&simulation, cow), None);
    let start = simulation.app.world().get::<Position>(cow).unwrap().x;

    for n in 1..=3u32 {
        simulation.receive_packet(ClientboundMoveEntityPos {
            entity_id: MinecraftEntityId(COW),
            delta: PositionDelta8 {
                xa: 4096,
                ya: 0,
                za: 0,
            },
            on_ground: true,
        });
        simulation.tick();
        assert_eq!(updates_received(&simulation, cow), Some(n));
        let x = simulation.app.world().get::<Position>(cow).unwrap().x;
        assert!((x - (start + n as f64)).abs() < 1e-9, "move {n}: x {x}");
    }

    // a client whose own count is out of step with the entity's (as a
    // second client of a shared world that already applied this update)
    // doesn't apply it
    simulation.query_self::<&WorldHolder, _>(|holder| {
        holder
            .partial
            .write()
            .entity_infos
            .updates_received
            .insert(MinecraftEntityId(COW), 7);
    });
    simulation.receive_packet(ClientboundMoveEntityPos {
        entity_id: MinecraftEntityId(COW),
        delta: PositionDelta8 {
            xa: 4096,
            ya: 0,
            za: 0,
        },
        on_ground: true,
    });
    simulation.tick();
    assert_eq!(updates_received(&simulation, cow), Some(3));
    let x = simulation.app.world().get::<Position>(cow).unwrap().x;
    assert!(
        (x - (start + 3.)).abs() < 1e-9,
        "rejected move applied: x {x}"
    );
}

/// Every handler that takes `EntityUpdateQuery` builds its `SystemState`
/// (an access conflict would panic there) and counts its update: the first
/// one inserts `UpdatesReceived(1)`, each later one raises it by one.
#[test]
fn every_entity_update_caller_builds() {
    let _lock = init();
    let (mut simulation, cow) = world_with_cow();
    let id = MinecraftEntityId(COW);
    let delta = PositionDelta8 {
        xa: 0,
        ya: 0,
        za: 0,
    };
    let look_direction = CompactLookDirection { y_rot: 0, x_rot: 0 };

    let mut expected = 0;
    let mut step = |simulation: &mut Simulation, name: &str| {
        simulation.tick();
        expected += 1;
        assert_eq!(updates_received(simulation, cow), Some(expected), "{name}");
    };

    simulation.receive_packet(ClientboundSetEntityMotion {
        id,
        delta: QuantizedVelocity::default(),
    });
    step(&mut simulation, "set_entity_motion");
    simulation.receive_packet(ClientboundMoveEntityPos {
        entity_id: id,
        delta,
        on_ground: true,
    });
    step(&mut simulation, "move_entity_pos");
    simulation.receive_packet(ClientboundMoveEntityPosRot {
        entity_id: id,
        delta,
        look_direction,
        on_ground: true,
    });
    step(&mut simulation, "move_entity_pos_rot");
    simulation.receive_packet(ClientboundMoveEntityRot {
        entity_id: id,
        look_direction,
        on_ground: true,
    });
    step(&mut simulation, "move_entity_rot");
    simulation.receive_packet(azalea_protocol::packets::game::ClientboundUpdateMobEffect {
        entity_id: id,
        mob_effect: MobEffect::Speed,
        data: MobEffectData {
            amplifier: 0,
            duration: 200,
            ..Default::default()
        },
    });
    step(&mut simulation, "update_mob_effect");
    simulation.receive_packet(ClientboundRemoveMobEffect {
        entity_id: id,
        effect: MobEffect::Speed,
    });
    step(&mut simulation, "remove_mob_effect");
    simulation.receive_packet(ClientboundEntityPositionSync {
        id,
        values: PositionMoveRotation {
            pos: Vec3::new(0.5, 64., 0.5),
            delta: Vec3::ZERO,
            look_direction: Default::default(),
        },
        on_ground: true,
    });
    step(&mut simulation, "entity_position_sync");
    // RelativeEntityUpdate, queued by these two
    teleport_cow(&mut simulation, Vec3::new(0.5, 64., 0.5));
    step(&mut simulation, "teleport_entity");
    simulation.receive_packet(ClientboundSetEntityData {
        id,
        packed_items: EntityMetadataItems(vec![EntityDataItem {
            index: 0,
            value: EntityDataValue::Byte(0),
        }]),
    });
    step(&mut simulation, "set_entity_data");
}
