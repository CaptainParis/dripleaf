mod components;
pub mod effect_events;
pub mod indexing;

use std::{collections::HashSet, sync::Arc};

use azalea_block::{
    BlockState,
    fluid_state::{FluidKind, FluidState},
    properties,
};
use azalea_core::{
    entity_id::MinecraftEntityId,
    game_type::GameMode,
    position::{BlockPos, ChunkBlockPos, ChunkPos},
    tick::GameTick,
};
use azalea_registry::{builtin::BlockKind, tags};
use azalea_world::{Chunk, ChunkStorage, World, WorldName, Worlds};
use bevy_app::{App, Plugin, PostUpdate, Update};
use bevy_ecs::prelude::*;
pub use components::*;
use derive_more::{Deref, DerefMut};
use indexing::EntityUuidIndex;
use parking_lot::{ArcRwLockReadGuard, RawRwLock, RwLock};
use tracing::debug;

use crate::{
    FluidOnEyes, LookDirection, Physics, Pose, Position,
    dimensions::{EntityDimensions, calculate_dimensions},
    inventory::Inventory,
    metadata::{self, Health, Player},
    plugin::effect_events::{handle_add_effect, handle_remove_effects},
};

/// A Bevy [`SystemSet`] for various types of entity updates.
#[derive(Clone, Debug, Eq, Hash, PartialEq, SystemSet)]
pub enum EntityUpdateSystems {
    /// Create search indexes for entities.
    Index,
    /// Remove despawned entities from search indexes.
    Deindex,
}

/// A Bevy [`SystemSet`] for post travel update for dimension and boundingbox
#[derive(Clone, Debug, Eq, Hash, PartialEq, SystemSet)]
pub struct EntityGeometryUpdateSystems;

/// Plugin handling some basic entity functionality.
pub struct EntityPlugin;
impl Plugin for EntityPlugin {
    fn build(&self, app: &mut App) {
        // entities get added pre-update
        // added to indexes during update (done by this plugin)
        // modified during update
        // despawned post-update (done by this plugin)
        app.add_systems(
            PostUpdate,
            indexing::remove_despawned_entities_from_indexes.in_set(EntityUpdateSystems::Deindex),
        )
        .add_systems(
            Update,
            (
                (
                    indexing::update_entity_chunk_positions,
                    indexing::insert_entity_chunk_position,
                )
                    .chain()
                    .in_set(EntityUpdateSystems::Index),
                (
                    debug_new_entity,
                    add_dead,
                    clamp_look_direction,
                    update_on_climbable,
                    (update_dimensions, update_bounding_box).chain(),
                    update_crouching,
                ),
            ),
        )
        .add_systems(
            GameTick,
            (
                update_in_loaded_chunk,
                update_fluid_on_eyes,
                (update_dimensions, update_bounding_box)
                    .chain()
                    .in_set(EntityGeometryUpdateSystems),
            ),
        )
        .add_observer(handle_add_effect)
        .add_observer(handle_remove_effects)
        .init_resource::<EntityUuidIndex>();
    }
}

fn debug_new_entity(query: Query<(Entity, Option<&LocalEntity>), Added<MinecraftEntityId>>) {
    for (entity, local) in query.iter() {
        if local.is_some() {
            debug!("new local entity: {:?}", entity);
        } else {
            debug!("new entity: {:?}", entity);
        }
    }
}

/// System that adds the [`Dead`] marker component if an entity's health is set
/// to 0 (or less than 0).
///
/// This will be present if an entity is doing the death animation.
///
/// Entities that are dead cannot be revived.
pub fn add_dead(mut commands: Commands, query: Query<(Entity, &Health), Changed<Health>>) {
    for (entity, health) in query.iter() {
        if **health <= 0.0 {
            commands.entity(entity).insert(Dead);
        }
    }
}

/// Reads worlds and chunks for one run of a system.
///
/// It keeps the last world and chunk it looked up. Most entities are in one
/// world and a few chunks, so this saves a lookup and a lock per entity.
///
/// Don't keep it across runs: a world or chunk can be replaced or unloaded
/// between them.
///
/// It holds a read guard on its world. Its owner must not lock that world
/// again on the same thread, because a waiting writer would cause a
/// deadlock. Read the world through this type instead. No `GameTick` system
/// takes a write lock on a world.
#[derive(Default)]
struct WorldReads {
    /// The last world asked for: its name and its read guard, or `None` if
    /// there is no such world.
    world: Option<(WorldName, Option<ArcRwLockReadGuard<RawRwLock, World>>)>,
    /// The last chunk asked for in that world, or `None` if it isn't loaded.
    chunk: Option<(ChunkPos, Option<Arc<RwLock<Chunk>>>)>,
}

impl WorldReads {
    /// Select the world `name`. Returns false if no client holds it.
    fn select(&mut self, worlds: &Worlds, name: &WorldName) -> bool {
        if self.world.as_ref().is_none_or(|(n, _)| n != name) {
            // drop the old guard and chunk before taking the next guard
            self.chunk = None;
            self.world = None;
            self.world = Some((name.clone(), worlds.get(name).map(|w| w.read_arc())));
        }
        self.world.as_ref().is_some_and(|(_, w)| w.is_some())
    }

    /// The chunk at `pos` in the selected world, if it's loaded.
    fn chunk(&mut self, pos: ChunkPos) -> Option<&Arc<RwLock<Chunk>>> {
        let world = self.world.as_ref()?.1.as_ref()?;
        if self.chunk.as_ref().is_none_or(|(p, _)| *p != pos) {
            self.chunk = Some((pos, world.chunks.get(&pos)));
        }
        self.chunk.as_ref()?.1.as_ref()
    }

    /// The block at `pos` in the selected world, as
    /// `ChunkStorage::get_block_state` gives it.
    fn block_state(&mut self, pos: BlockPos) -> Option<BlockState> {
        let min_y = self.world.as_ref()?.1.as_ref()?.chunks.min_y();
        let chunk = self.chunk(ChunkPos::from(pos))?;
        chunk
            .read()
            .get_block_state(&ChunkBlockPos::from(pos), min_y)
    }
}

/// Update the fluid at each living entity's eyes.
///
/// Only a value that changes is written, so `FluidOnEyes` isn't marked
/// changed on every living entity every tick.
pub fn update_fluid_on_eyes(
    mut query: Query<
        (&mut FluidOnEyes, &Position, &EntityDimensions, &WorldName),
        With<metadata::AbstractLiving>,
    >,
    worlds: Res<Worlds>,
) {
    query.par_iter_mut().for_each_init(
        WorldReads::default,
        |reads, (mut fluid_on_eyes, position, dimensions, world_name)| {
            if !reads.select(&worlds, world_name) {
                return;
            }

            let adjusted_eye_y = position.y + (dimensions.eye_height as f64) - 0.1111111119389534;
            let eye_block_pos = BlockPos::from(position.with_y(adjusted_eye_y));
            let fluid_at_eye = reads
                .block_state(eye_block_pos)
                .map(FluidState::from)
                .unwrap_or_default();
            let fluid_cutoff_y = (eye_block_pos.y as f32 + fluid_at_eye.height()) as f64;
            let fluid = if fluid_cutoff_y > adjusted_eye_y {
                fluid_at_eye.kind
            } else {
                FluidKind::Empty
            };
            if **fluid_on_eyes != fluid {
                **fluid_on_eyes = fluid;
            }
        },
    );
}

#[allow(clippy::type_complexity)]
pub fn update_on_climbable(
    mut query: Query<
        (
            &mut OnClimbable,
            &Position,
            &WorldName,
            &GameMode,
            Option<&Inventory>,
        ),
        With<LocalEntity>,
    >,
    worlds: Res<Worlds>,
) {
    for (mut on_climbable, position, world_name, &game_mode, inventory) in query.iter_mut() {
        if game_mode == GameMode::Spectator {
            continue;
        }

        let Some(world) = worlds.get(world_name) else {
            continue;
        };

        let world = world.read();

        **on_climbable = on_climbable_at(
            &world,
            BlockPos::from(position),
            inventory.is_some_and(Inventory::has_leather_boots),
        );
    }
}

/// `LivingEntity.onClimbable` for an entity whose feet are in `block_pos`.
pub fn on_climbable_at(world: &World, block_pos: BlockPos, leather_boots: bool) -> bool {
    let block_at_feet = world.get_block_state(block_pos).unwrap_or_default();
    let registry_block_at_feet = block_at_feet.as_block_kind();

    tags::blocks::CLIMBABLE.contains(&registry_block_at_feet)
        || (leather_boots && registry_block_at_feet == BlockKind::PowderSnow)
        || (tags::blocks::TRAPDOORS.contains(&registry_block_at_feet)
            && is_trapdoor_usable_as_ladder(block_at_feet, block_pos, world))
}

#[expect(clippy::needless_bool, reason = "Kept for future improvements")]
fn is_trapdoor_usable_as_ladder(
    block_state: BlockState,
    block_pos: BlockPos,
    world: &azalea_world::World,
) -> bool {
    // trapdoor must be open
    if !block_state
        .property::<properties::Open>()
        .unwrap_or_default()
    {
        return false;
    }

    // block below must be a ladder
    let block_below = world.get_block_state(block_pos.down(1)).unwrap_or_default();
    let registry_block_below = block_below.as_block_kind();
    if registry_block_below != BlockKind::Ladder {
        return false;
    }
    // and the ladder must be facing the same direction as the trapdoor
    let ladder_facing = block_below
        .property::<properties::FacingCardinal>()
        // network-safe: every block state of this kind has the property
        .expect("ladder block must have facing property");
    let trapdoor_facing = block_state
        .property::<properties::FacingCardinal>()
        // network-safe: every block state of this kind has the property
        .expect("trapdoor block must have facing property");
    if ladder_facing != trapdoor_facing {
        return false;
    }

    true
}

/// A component that lists all the local player entities that have this entity
/// loaded.
///
/// If this is empty, the entity will be removed from the ECS.
#[derive(Clone, Component, Deref, DerefMut)]
pub struct LoadedBy(pub HashSet<Entity>);

/// Clamp every entity's pitch to -90..=90. Writes only a direction that
/// changes (a NaN compares unequal, so it's written as before), so
/// `LookDirection` isn't marked changed on every entity every frame.
/// It only looks at directions written since its last run, including those
/// of new entities.
pub fn clamp_look_direction(mut query: Query<&mut LookDirection, Changed<LookDirection>>) {
    for mut look_direction in &mut query {
        let clamped = look_direction.clamped();
        if *look_direction != clamped {
            *look_direction = clamped;
        }
    }
}

/// Sets the position of the entity.
///
/// This doesn't update the cache in azalea-world, and should only be used
/// within azalea-world.
///
/// # Safety
///
/// Cached position in the world must be updated.
#[allow(clippy::type_complexity)]
pub fn update_bounding_box(
    mut query: Query<
        (&mut Physics, &Position, &EntityDimensions),
        Or<(Changed<Position>, Changed<EntityDimensions>)>,
    >,
) {
    for (mut physics, position, dimensions) in query.iter_mut() {
        let bounding_box = dimensions.make_bounding_box(**position);
        physics.bounding_box = bounding_box;
    }
}

#[allow(clippy::type_complexity)]
pub fn update_dimensions(
    mut query: Query<
        (&mut EntityDimensions, &EntityKindComponent, &Pose),
        Or<(Changed<EntityKindComponent>, Changed<Pose>)>,
    >,
) {
    for (mut dimensions, kind, pose) in query.iter_mut() {
        *dimensions = calculate_dimensions(**kind, *pose);
    }
}

#[allow(clippy::type_complexity)]
pub fn update_crouching(
    query: Query<(&mut Crouching, &Pose), (Without<LocalEntity>, With<Player>)>,
) {
    for (mut crouching, pose) in query {
        let new_crouching = *pose == Pose::Crouching;
        // avoid triggering change detection
        if **crouching != new_crouching {
            **crouching = new_crouching;
        }
    }
}

/// Marks an entity that's in a loaded chunk. This is updated at the beginning
/// of every tick.
///
/// Internally, this is only used for player physics. Not to be confused with
/// the somewhat similarly named [`LoadedBy`].
///
/// Sparse-set storage: entities gain and lose it as they cross loaded and
/// unloaded chunks, and with table storage each toggle would move the whole
/// entity to another table (and leave a new table behind for every
/// combination of components).
#[derive(Clone, Component, Copy, Debug)]
#[component(storage = "SparseSet")]
pub struct InLoadedChunk;

/// Update the [`InLoadedChunk`] component for all entities in the world.
pub fn update_in_loaded_chunk(
    mut commands: bevy_ecs::system::Commands,
    query: Query<(Entity, &WorldName, &Position, Option<&InLoadedChunk>)>,
    worlds: Res<Worlds>,
) {
    let mut reads = WorldReads::default();
    for (entity, world_name, position, last_in_loaded_chunk) in &query {
        let player_chunk_pos = ChunkPos::from(position);
        if !reads.select(&worlds, world_name) {
            commands.entity(entity).remove::<InLoadedChunk>();
            continue;
        }

        let in_loaded_chunk = reads.chunk(player_chunk_pos).is_some();
        if in_loaded_chunk {
            if last_in_loaded_chunk.is_none() {
                commands.entity(entity).insert(InLoadedChunk);
            }
        } else {
            if last_in_loaded_chunk.is_some() {
                commands.entity(entity).remove::<InLoadedChunk>();
            }
        }
    }
}

/// Get the position of the block below the entity, but a little lower.
pub fn on_pos_legacy(chunk_storage: &ChunkStorage, position: Position) -> BlockPos {
    on_pos(0.2, chunk_storage, position)
}

// int x = Mth.floor(this.position.x);
// int y = Mth.floor(this.position.y - (double)var1);
// int z = Mth.floor(this.position.z);
// BlockPos var5 = new BlockPos(x, y, z);
// if (this.level.getBlockState(var5).isAir()) {
//    BlockPos var6 = var5.below();
//    BlockState var7 = this.level.getBlockState(var6);
//    if (var7.is(BlockTags.FENCES) || var7.is(BlockTags.WALLS) ||
// var7.getBlock() instanceof FenceGateBlock) {       return var6;
//    }
// }
// return var5;
pub fn on_pos(offset: f32, chunk_storage: &ChunkStorage, pos: Position) -> BlockPos {
    let x = pos.x.floor() as i32;
    let y = (pos.y - offset as f64).floor() as i32;
    let z = pos.z.floor() as i32;
    let pos = BlockPos { x, y, z };

    // TODO: check if block below is a fence, wall, or fence gate
    let block_pos = pos.down(1);
    let block_state = chunk_storage.get_block_state(block_pos);
    if block_state == Some(BlockState::AIR) {
        let block_pos_below = block_pos.down(1);
        let block_state_below = chunk_storage.get_block_state(block_pos_below);
        if let Some(_block_state_below) = block_state_below {
            // if block_state_below.is_fence()
            //     || block_state_below.is_wall()
            //     || block_state_below.is_fence_gate()
            // {
            //     return block_pos_below;
            // }
        }
    }

    pos
}

#[cfg(test)]
mod tests {
    use azalea_block::{
        blocks::{Ladder, OakTrapdoor},
        properties::{FacingCardinal, TopBottom},
    };
    use azalea_core::position::{BlockPos, ChunkPos};
    use azalea_registry::builtin::BlockKind;
    use azalea_world::{Chunk, ChunkStorage, PartialWorld, World};

    use super::is_trapdoor_usable_as_ladder;

    #[test]
    fn test_is_trapdoor_useable_as_ladder() {
        let mut partial_world = PartialWorld::default();
        let mut chunks = ChunkStorage::default();
        partial_world.chunks.set(
            &ChunkPos { x: 0, z: 0 },
            Some(Chunk::default()),
            &mut chunks,
        );
        partial_world.chunks.set_block_state(
            BlockPos::new(0, 0, 0),
            BlockKind::Stone.into(),
            &chunks,
        );

        let ladder = Ladder {
            facing: FacingCardinal::East,
            waterlogged: false,
        };
        partial_world
            .chunks
            .set_block_state(BlockPos::new(0, 0, 0), ladder.into(), &chunks);

        let trapdoor = OakTrapdoor {
            facing: FacingCardinal::East,
            half: TopBottom::Bottom,
            open: true,
            powered: false,
            waterlogged: false,
        };
        partial_world
            .chunks
            .set_block_state(BlockPos::new(0, 1, 0), trapdoor.into(), &chunks);

        let world = World::from(chunks);
        let trapdoor_matches_ladder = is_trapdoor_usable_as_ladder(
            world
                .get_block_state(BlockPos::new(0, 1, 0))
                .unwrap_or_default(),
            BlockPos::new(0, 1, 0),
            &world,
        );

        assert!(trapdoor_matches_ladder);
    }

    #[test]
    fn clamp_look_direction_marks_changed_only_when_clamping() {
        use bevy_ecs::{schedule::Schedule, world::World as Ecs};

        use crate::LookDirection;

        let mut ecs = Ecs::new();
        let inside = ecs.spawn(LookDirection::new(10., 30.)).id();
        let above = ecs.spawn(LookDirection::from((10., 120.))).id();
        let nan = ecs.spawn(LookDirection::new(10., f32::NAN)).id();
        let mut schedule = Schedule::default();
        schedule.add_systems(super::clamp_look_direction);
        // the spawn counts as a change: start after it
        schedule.run(&mut ecs);
        ecs.clear_trackers();

        let before = |ecs: &Ecs, e: bevy_ecs::entity::Entity| {
            ecs.entity(e)
                .get_change_ticks::<LookDirection>()
                .unwrap()
                .changed
        };
        let ticks = [inside, above, nan].map(|e| before(&ecs, e));
        *ecs.get_mut::<LookDirection>(above).unwrap() = LookDirection::from((10., 120.));
        let above_written = before(&ecs, above);
        ecs.clear_trackers();
        schedule.run(&mut ecs);

        // in range: not written again
        assert_eq!(before(&ecs, inside), ticks[0]);
        assert_eq!(
            *ecs.get::<LookDirection>(inside).unwrap(),
            LookDirection::new(10., 30.)
        );
        // out of range: clamped and marked changed
        assert_ne!(before(&ecs, above), above_written);
        assert_eq!(ecs.get::<LookDirection>(above).unwrap().x_rot(), 90.);
        // a NaN that wasn't written since the last run isn't looked at, so
        // it isn't marked changed again
        assert_eq!(before(&ecs, nan), ticks[2]);
        assert!(ecs.get::<LookDirection>(nan).unwrap().x_rot().is_nan());

        // a written NaN compares unequal to its clamp, so it's written again
        // (with the same NaN), but only on the next run
        *ecs.get_mut::<LookDirection>(nan).unwrap() = LookDirection::new(10., f32::NAN);
        let nan_written = before(&ecs, nan);
        ecs.clear_trackers();
        schedule.run(&mut ecs);
        assert_ne!(before(&ecs, nan), nan_written);
        assert!(ecs.get::<LookDirection>(nan).unwrap().x_rot().is_nan());
        let nan_clamped = before(&ecs, nan);
        ecs.clear_trackers();
        schedule.run(&mut ecs);
        assert_eq!(
            before(&ecs, nan),
            nan_clamped,
            "a NaN look rewritten every run"
        );
    }
}
