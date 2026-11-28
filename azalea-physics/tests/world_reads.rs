//! `update_fluid_on_eyes` and `update_in_loaded_chunk` keep the last world and
//! chunk they looked up during a run, and `FluidOnEyes` is written only when
//! it changes. These tests check the cases such a cache could get wrong:
//!
//! - entities of different worlds one after another
//! - the same chunk position in two worlds
//! - a missing world in the middle of a run
//! - an unloaded chunk or a changed block
//! - a world replaced by another of the same name

use std::sync::Arc;

use azalea_block::{BlockState, fluid_state::FluidKind};
use azalea_core::{
    position::{BlockPos, ChunkPos, Vec3},
    registry_holder::RegistryHolder,
};
use azalea_entity::{
    FluidOnEyes, InLoadedChunk, Pose, Position, dimensions::calculate_dimensions,
    metadata::AbstractLiving,
};
use azalea_registry::builtin::{BlockKind, EntityKind};
use azalea_world::{Chunk, World, WorldName, Worlds};
use bevy_app::{App, TaskPoolPlugin};
use bevy_ecs::{
    entity::Entity,
    schedule::{IntoScheduleConfigs, Schedule, SingleThreadedExecutor},
    world::World as Ecs,
};
use parking_lot::RwLock;

/// The GameTick order of the two systems (`azalea_entity`'s plugin).
fn schedule() -> Schedule {
    let mut s = Schedule::default();
    s.set_executor(SingleThreadedExecutor::new());
    s.add_systems(
        (
            azalea_entity::update_in_loaded_chunk,
            azalea_entity::update_fluid_on_eyes,
        )
            .chain(),
    );
    s
}

/// A world named `name` with the chunks `chunks` loaded; the returned `Arc`s
/// keep them (a chunk leaves a world when its last strong reference drops).
fn world(
    ecs: &mut Ecs,
    name: &str,
    chunks: &[ChunkPos],
) -> (Arc<RwLock<World>>, Vec<Arc<RwLock<Chunk>>>) {
    let world = ecs.resource_mut::<Worlds>().get_or_insert(
        WorldName::new(name),
        384,
        -64,
        &RegistryHolder::default(),
    );
    let keep = chunks
        .iter()
        .map(|p| world.write().chunks.upsert(*p, Chunk::default()))
        .collect();
    (world, keep)
}

fn water() -> BlockState {
    BlockKind::Water.into()
}

/// A cow at `pos` in the world `name`: its eyes are 1.3 above its feet, so a
/// cow standing at y = 64 has its eyes in the block at y = 65.
fn cow(ecs: &mut Ecs, name: &str, pos: Vec3, fluid: FluidKind) -> Entity {
    ecs.spawn((
        Position::new(pos),
        calculate_dimensions(EntityKind::Cow, Pose::Standing),
        WorldName::new(name),
        FluidOnEyes::new(fluid),
        AbstractLiving,
    ))
    .id()
}

fn fluid(ecs: &Ecs, e: Entity) -> FluidKind {
    **ecs.get::<FluidOnEyes>(e).unwrap()
}

fn loaded(ecs: &Ecs, e: Entity) -> bool {
    ecs.get::<InLoadedChunk>(e).is_some()
}

fn new_ecs() -> Ecs {
    // With Bevy's multi_threaded feature, parallel queries need the task pools.
    App::new().add_plugins(TaskPoolPlugin::default());
    let mut ecs = Ecs::new();
    ecs.init_resource::<Worlds>();
    ecs
}

#[test]
fn a_still_entity_in_water_marks_its_fluid_unchanged() {
    let mut ecs = new_ecs();
    let mut s = schedule();
    let (w, _keep) = world(&mut ecs, "minecraft:overworld", &[ChunkPos::new(0, 0)]);
    w.read()
        .chunks
        .set_block_state(BlockPos::new(0, 65, 0), water());
    let e = cow(
        &mut ecs,
        "minecraft:overworld",
        Vec3::new(0.5, 64., 0.5),
        FluidKind::Empty,
    );
    s.run(&mut ecs);
    assert_eq!(
        fluid(&ecs, e),
        FluidKind::Water,
        "the first tick: the fluid computed"
    );
    let ticks = ecs
        .entity(e)
        .get_change_ticks::<FluidOnEyes>()
        .unwrap()
        .changed;
    for _ in 0..5 {
        ecs.clear_trackers();
        s.run(&mut ecs);
    }
    assert_eq!(fluid(&ecs, e), FluidKind::Water);
    assert_eq!(
        ecs.entity(e)
            .get_change_ticks::<FluidOnEyes>()
            .unwrap()
            .changed,
        ticks,
        "a still entity's FluidOnEyes written with the same value"
    );
}

#[test]
fn each_entity_gets_the_answer_of_its_own_world_and_chunk() {
    let mut ecs = new_ecs();
    let mut s = schedule();
    let (o, _ko) = world(&mut ecs, "minecraft:overworld", &[ChunkPos::new(0, 0)]);
    let (_n, _kn) = world(
        &mut ecs,
        "minecraft:the_nether",
        &[ChunkPos::new(0, 0), ChunkPos::new(1, 0)],
    );
    o.read()
        .chunks
        .set_block_state(BlockPos::new(0, 65, 0), water());
    // spawned interleaved, so one run switches worlds, and chunks, between
    // neighbours
    let wet = cow(
        &mut ecs,
        "minecraft:overworld",
        Vec3::new(0.5, 64., 0.5),
        FluidKind::Empty,
    );
    // the same world, the next neighbour in an unloaded chunk whose block at
    // the same place in the chunk would be the water: one run changes chunks
    // inside one world
    let beside = cow(
        &mut ecs,
        "minecraft:overworld",
        Vec3::new(80.5, 64., 0.5),
        FluidKind::Empty,
    );
    // the same chunk position and block in another world: dry
    let dry = cow(
        &mut ecs,
        "minecraft:the_nether",
        Vec3::new(0.5, 64., 0.5),
        FluidKind::Lava,
    );
    // the overworld again, a chunk it has not loaded
    let out = cow(
        &mut ecs,
        "minecraft:overworld",
        Vec3::new(80.5, 64., 0.5),
        FluidKind::Empty,
    );
    // a world nobody holds: the marker goes, the fluid is left as it was
    let gone = cow(
        &mut ecs,
        "minecraft:gone",
        Vec3::new(0.5, 64., 0.5),
        FluidKind::Lava,
    );
    ecs.entity_mut(gone).insert(InLoadedChunk);
    // the nether's other chunk, then the overworld's loaded chunk once more
    // (after the miss)
    let east = cow(
        &mut ecs,
        "minecraft:the_nether",
        Vec3::new(16.5, 64., 0.5),
        FluidKind::Empty,
    );
    let wet2 = cow(
        &mut ecs,
        "minecraft:overworld",
        Vec3::new(0.5, 64., 0.5),
        FluidKind::Empty,
    );
    // the overworld's loaded chunk, eyes a block above the water
    let above = cow(
        &mut ecs,
        "minecraft:overworld",
        Vec3::new(0.5, 65., 0.5),
        FluidKind::Water,
    );
    s.run(&mut ecs);
    for (e, l, f, what) in [
        (wet, true, FluidKind::Water, "wet"),
        (beside, false, FluidKind::Empty, "beside"),
        (dry, true, FluidKind::Empty, "dry"),
        (out, false, FluidKind::Empty, "out"),
        (gone, false, FluidKind::Lava, "gone"),
        (east, true, FluidKind::Empty, "east"),
        (wet2, true, FluidKind::Water, "wet2"),
        (above, true, FluidKind::Empty, "above"),
    ] {
        assert_eq!(loaded(&ecs, e), l, "{what}: InLoadedChunk");
        assert_eq!(fluid(&ecs, e), f, "{what}: FluidOnEyes");
    }
}

#[test]
fn a_change_in_the_world_is_seen_on_the_next_tick() {
    let mut ecs = new_ecs();
    let mut s = schedule();
    let (o, mut keep) = world(&mut ecs, "minecraft:overworld", &[ChunkPos::new(0, 0)]);
    o.read()
        .chunks
        .set_block_state(BlockPos::new(0, 65, 0), water());
    let e = cow(
        &mut ecs,
        "minecraft:overworld",
        Vec3::new(0.5, 64., 0.5),
        FluidKind::Empty,
    );
    s.run(&mut ecs);
    assert!(loaded(&ecs, e));
    assert_eq!(fluid(&ecs, e), FluidKind::Water);

    // a block written under a still entity
    o.read()
        .chunks
        .set_block_state(BlockPos::new(0, 65, 0), BlockKind::Air.into());
    s.run(&mut ecs);
    assert_eq!(fluid(&ecs, e), FluidKind::Empty, "the water taken away");

    // the chunk unloaded (its last strong reference dropped) under a still
    // entity
    keep.clear();
    s.run(&mut ecs);
    assert!(!loaded(&ecs, e), "the chunk unloaded");

    // the world replaced under the same name, with the chunk loaded and water
    // at the eyes
    drop(o);
    ecs.resource_mut::<Worlds>().prune();
    let (o2, _keep2) = world(&mut ecs, "minecraft:overworld", &[ChunkPos::new(0, 0)]);
    o2.read()
        .chunks
        .set_block_state(BlockPos::new(0, 65, 0), water());
    s.run(&mut ecs);
    assert!(loaded(&ecs, e), "the new world's chunk");
    assert_eq!(fluid(&ecs, e), FluidKind::Water, "the new world's water");

    // the world gone: the marker removed, the fluid left
    drop(o2);
    ecs.resource_mut::<Worlds>().prune();
    s.run(&mut ecs);
    assert!(!loaded(&ecs, e), "the world gone");
    assert_eq!(fluid(&ecs, e), FluidKind::Water);
}
