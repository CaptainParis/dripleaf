mod components;
pub mod effect_events;
pub mod indexing;

use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};

use azalea_block::{
    BlockState,
    fluid_state::{FluidKind, FluidState},
    properties,
};
use azalea_core::{
    entity_id::MinecraftEntityId,
    game_type::GameMode,
    position::{BlockPos, ChunkBlockPos, ChunkPos, Vec3},
    tick::GameTick,
};
use azalea_registry::{builtin::BlockKind, tags};
use azalea_world::{Chunk, ChunkStorage, World, WorldName, Worlds};
use bevy_app::{App, Plugin, PostUpdate, Update};
use bevy_ecs::prelude::*;
pub use components::*;
use indexing::EntityUuidIndex;
use parking_lot::{ArcRwLockReadGuard, RawRwLock, RwLock};
use smallvec::SmallVec;
use tracing::debug;

use crate::{
    FluidOnEyes, LookDirection, Physics, Pose, Position,
    dimensions::{EntityDimensions, calculate_dimensions},
    metadata::{Health, Player},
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
#[allow(clippy::type_complexity)]
pub fn add_dead(
    mut commands: Commands,
    query: Query<(Entity, &Health), (Changed<Health>, Without<Dead>)>,
) {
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
type WorldGuard = (Weak<RwLock<World>>, ArcRwLockReadGuard<RawRwLock, World>);

#[derive(Default)]
struct WorldReads {
    /// The last world asked for: its name, a weak handle (so identity outlives
    /// drops), and its read guard, or `None` if there is no such world.
    world: Option<(WorldName, Option<WorldGuard>)>,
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
            self.world = Some((
                name.clone(),
                worlds.get(name).map(|w| (Arc::downgrade(&w), w.read_arc())),
            ));
        }
        self.world.as_ref().is_some_and(|(_, w)| w.is_some())
    }

    fn world_key(&self) -> Option<(&Weak<RwLock<World>>, u64)> {
        let (weak, world) = self.world.as_ref()?.1.as_ref()?;
        Some((weak, world.chunks.block_writes()))
    }

    /// The chunk at `pos` in the selected world, if it's loaded.
    fn chunk(&mut self, pos: ChunkPos) -> Option<&Arc<RwLock<Chunk>>> {
        let (_, world) = self.world.as_ref()?.1.as_ref()?;
        if self.chunk.as_ref().is_none_or(|(p, _)| *p != pos) {
            self.chunk = Some((pos, world.chunks.get(&pos)));
        }
        self.chunk.as_ref()?.1.as_ref()
    }

    /// The block at `pos` in the selected world, as
    /// `ChunkStorage::get_block_state` gives it.
    fn block_state(&mut self, pos: BlockPos) -> Option<BlockState> {
        let min_y = self.world.as_ref()?.1.as_ref()?.1.chunks.min_y();
        let chunk = self.chunk(ChunkPos::from(pos))?;
        chunk
            .read()
            .get_block_state(&ChunkBlockPos::from(pos), min_y)
    }
}

#[doc(hidden)]
pub struct FluidOnEyesCacheEntry {
    pos: [u64; 3],
    eye_height: u32,
    world: Weak<RwLock<World>>,
    block_writes: u64,
}

/// Update the fluid at each local entity's eyes.
///
/// Only a value that changes is written, so `FluidOnEyes` isn't marked
/// changed on every local entity every tick.
pub fn update_fluid_on_eyes(
    mut query: Query<
        (
            Entity,
            &mut FluidOnEyes,
            &Position,
            &EntityDimensions,
            &WorldName,
        ),
        With<LocalEntity>,
    >,
    worlds: Res<Worlds>,
    mut cache: Local<HashMap<Entity, FluidOnEyesCacheEntry>>,
) {
    let mut reads = WorldReads::default();
    let mut seen = 0usize;
    for (entity, mut fluid_on_eyes, position, dimensions, world_name) in &mut query {
        seen += 1;
        if !reads.select(&worlds, world_name) {
            cache.remove(&entity);
            continue;
        }
        let Some((world_weak, block_writes)) = reads.world_key() else {
            cache.remove(&entity);
            continue;
        };
        let pos_bits = [
            position.x.to_bits(),
            position.y.to_bits(),
            position.z.to_bits(),
        ];
        let eye_bits = dimensions.eye_height.to_bits();
        if let Some(prev) = cache.get(&entity)
            && prev.pos == pos_bits
            && prev.eye_height == eye_bits
            && prev.block_writes == block_writes
            && prev.world.ptr_eq(world_weak)
        {
            continue;
        }
        let world_weak = world_weak.clone();

        let fluid = fluid_at_eyes(
            |pos| reads.block_state(pos),
            **position,
            dimensions.eye_height,
        );
        if **fluid_on_eyes != fluid {
            **fluid_on_eyes = fluid;
        }
        cache.insert(
            entity,
            FluidOnEyesCacheEntry {
                pos: pos_bits,
                eye_height: eye_bits,
                world: world_weak,
                block_writes,
            },
        );
    }
    if cache.len() > seen.saturating_mul(2).max(64) {
        cache.retain(|&e, _| query.contains(e));
    }
}

/// The fluid that the eyes of an entity at `position` are in (1.21.4
/// `Entity.updateFluidOnEyes`): the fluid of the block at eye height, if its
/// surface is above the eyes. A fluid under more of the same fluid fills its
/// block.
pub fn fluid_at_eyes(
    mut block_at: impl FnMut(BlockPos) -> Option<BlockState>,
    position: Vec3,
    eye_height: f32,
) -> FluidKind {
    let eye_y = position.y + eye_height as f64;
    let eye_block_pos = BlockPos::from(position.with_y(eye_y));
    let fluid_at_eye = block_at(eye_block_pos)
        .map(FluidState::from)
        .unwrap_or_default();
    if fluid_at_eye.is_empty() {
        return FluidKind::Empty;
    }
    let above = block_at(eye_block_pos.up(1))
        .map(FluidState::from)
        .unwrap_or_default();
    let fluid_surface_y = (eye_block_pos.y as f32 + fluid_at_eye.height_below(&above)) as f64;
    if fluid_surface_y > eye_y {
        fluid_at_eye.kind
    } else {
        FluidKind::Empty
    }
}

#[doc(hidden)]
pub struct ClimbableCacheEntry {
    block_pos: BlockPos,
    world: Weak<RwLock<World>>,
    block_writes: u64,
}

#[allow(clippy::type_complexity)]
pub fn update_on_climbable(
    mut query: Query<
        (Entity, &mut OnClimbable, &Position, &WorldName, &GameMode),
        With<LocalEntity>,
    >,
    worlds: Res<Worlds>,
    mut cache: Local<HashMap<Entity, ClimbableCacheEntry>>,
) {
    let mut seen = 0usize;
    for (entity, mut on_climbable, position, world_name, &game_mode) in query.iter_mut() {
        seen += 1;
        if game_mode == GameMode::Spectator {
            cache.remove(&entity);
            continue;
        }

        let Some(world_arc) = worlds.get(world_name) else {
            cache.remove(&entity);
            continue;
        };

        let world_weak = Arc::downgrade(&world_arc);
        let world = world_arc.read();
        let block_pos = BlockPos::from(position);
        let block_writes = world.chunks.block_writes();
        if let Some(prev) = cache.get(&entity)
            && prev.block_pos == block_pos
            && prev.block_writes == block_writes
            && prev.world.ptr_eq(&world_weak)
        {
            continue;
        }

        let new_on_climbable = on_climbable_at(&world, block_pos);
        if **on_climbable != new_on_climbable {
            **on_climbable = new_on_climbable;
        }
        cache.insert(
            entity,
            ClimbableCacheEntry {
                block_pos,
                world: world_weak,
                block_writes,
            },
        );
    }
    if cache.len() > seen.saturating_mul(2).max(64) {
        cache.retain(|&e, _| query.contains(e));
    }
}

/// `LivingEntity.onClimbable` for an entity whose feet are in `block_pos`.
pub fn on_climbable_at(world: &World, block_pos: BlockPos) -> bool {
    let block_at_feet = world.get_block_state(block_pos).unwrap_or_default();
    let registry_block_at_feet = block_at_feet.as_block_kind();

    tags::blocks::CLIMBABLE.contains(&registry_block_at_feet)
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
///
/// It is a set. Nearly every entity is loaded by one client, or by the few
/// of a swarm that stand near it, so two fit without a heap allocation.
#[derive(Clone, Component, Debug, Default, Eq, PartialEq)]
pub struct LoadedBy(SmallVec<[Entity; 2]>);

impl LoadedBy {
    /// An entity that only `player` has loaded.
    pub fn new(player: Entity) -> Self {
        Self(smallvec::smallvec![player])
    }

    /// Add `player`. Returns whether it was new.
    pub fn insert(&mut self, player: Entity) -> bool {
        if self.0.contains(&player) {
            return false;
        }
        self.0.push(player);
        true
    }

    /// Take `player` out. Returns whether it was there.
    ///
    /// On a `Mut<LoadedBy>` this marks the component as changed even when
    /// the player wasn't there; use [`Self::remove_from`] for that.
    pub fn remove(&mut self, player: &Entity) -> bool {
        let Some(index) = self.0.iter().position(|e| e == player) else {
            return false;
        };
        // network-safe: `index` is a position `iter()` just returned
        self.0.swap_remove(index);
        true
    }

    /// Take `player` out of a component borrowed from the ECS. Returns
    /// whether it was there.
    ///
    /// The component is marked as changed only if it was: every changed
    /// `LoadedBy` is looked at by
    /// [`remove_despawned_entities_from_indexes`](indexing::remove_despawned_entities_from_indexes),
    /// which takes a world lock for it, and a client that leaves a world
    /// goes through every entity of the app.
    pub fn remove_from(loaded_by: &mut Mut<Self>, player: Entity) -> bool {
        // read first: `contains` goes through `Deref`, which doesn't mark
        loaded_by.contains(&player) && loaded_by.remove(&player)
    }
}

impl std::ops::Deref for LoadedBy {
    type Target = [Entity];

    fn deref(&self) -> &[Entity] {
        &self.0
    }
}

impl FromIterator<Entity> for LoadedBy {
    fn from_iter<T: IntoIterator<Item = Entity>>(iter: T) -> Self {
        let mut loaded_by = Self::default();
        for player in iter {
            loaded_by.insert(player);
        }
        loaded_by
    }
}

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

/// Set [`Crouching`] of the other players from their [`Pose`].
///
/// Only the players whose pose changed are looked at (and those whose
/// `Crouching` was written, which puts a value that is out of step right
/// again): a still crowd costs nothing.
#[allow(clippy::type_complexity)]
pub fn update_crouching(
    query: Query<
        (&mut Crouching, &Pose),
        (
            Without<LocalEntity>,
            With<Player>,
            Or<(Changed<Pose>, Changed<Crouching>)>,
        ),
    >,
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
            if last_in_loaded_chunk.is_some() {
                commands.entity(entity).remove::<InLoadedChunk>();
            }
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
pub fn on_pos(offset: f32, _chunk_storage: &ChunkStorage, pos: Position) -> BlockPos {
    let x = pos.x.floor() as i32;
    let y = (pos.y - offset as f64).floor() as i32;
    let z = pos.z.floor() as i32;
    let pos = BlockPos { x, y, z };

    // TODO: check if block below is a fence, wall, or fence gate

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

    use super::{LoadedBy, is_trapdoor_usable_as_ladder};

    /// The crouching flag of another player follows its pose, and a player
    /// whose pose didn't change isn't written to.
    #[test]
    fn crouching_follows_a_changed_pose_only() {
        use bevy_ecs::prelude::*;

        use super::update_crouching;
        use crate::{Crouching, Pose, metadata::Player};

        let mut ecs = bevy_ecs::world::World::new();
        let player = ecs
            .spawn((Player, Pose::Standing, Crouching::default()))
            .id();
        let mut schedule = Schedule::default();
        schedule.add_systems(update_crouching);
        let crouching = |ecs: &bevy_ecs::world::World| **ecs.get::<Crouching>(player).unwrap();
        let written = |ecs: &bevy_ecs::world::World| {
            let ticks = ecs.entity(player).get_change_ticks::<Crouching>().unwrap();
            ticks.changed
        };

        schedule.run(&mut ecs);
        assert!(!crouching(&ecs));
        let spawned = written(&ecs);

        *ecs.get_mut::<Pose>(player).unwrap() = Pose::Crouching;
        schedule.run(&mut ecs);
        assert!(crouching(&ecs));
        let crouched = written(&ecs);
        assert_ne!(crouched, spawned);

        // nothing changes: nothing is written
        for _ in 0..3 {
            schedule.run(&mut ecs);
        }
        assert_eq!(written(&ecs), crouched);
        assert!(crouching(&ecs));

        // a flag that something else set out of step is put right
        ecs.entity_mut(player).insert(Crouching::default());
        schedule.run(&mut ecs);
        assert!(crouching(&ecs));

        *ecs.get_mut::<Pose>(player).unwrap() = Pose::Standing;
        schedule.run(&mut ecs);
        assert!(!crouching(&ecs));
    }

    #[test]
    fn loaded_by_is_a_set_that_fits_two_clients_inline() {
        use bevy_ecs::entity::Entity;

        let [a, b, c] = [1, 2, 3].map(|i| Entity::from_raw_u32(i).unwrap());
        let mut loaded_by = LoadedBy::new(a);
        assert!(!loaded_by.insert(a), "added twice");
        assert!(loaded_by.insert(b));
        assert!(!loaded_by.0.spilled());
        assert!(loaded_by.insert(c));
        assert_eq!(loaded_by.len(), 3);
        assert!(loaded_by.remove(&a));
        assert!(!loaded_by.remove(&a), "removed twice");
        assert!(loaded_by.contains(&b) && loaded_by.contains(&c));
        assert_eq!([a, b, a].into_iter().collect::<LoadedBy>().len(), 2);
    }

    /// Every changed `LoadedBy` is looked at by the despawn system. A client
    /// that leaves goes through every entity of the app, and must mark only
    /// those it had loaded.
    #[test]
    fn remove_from_marks_only_what_it_changes() {
        use bevy_ecs::prelude::*;

        let mut ecs = bevy_ecs::world::World::new();
        let [player, other] = [ecs.spawn_empty().id(), ecs.spawn_empty().id()];
        let loaded = ecs.spawn(LoadedBy::new(player)).id();
        let not_loaded = ecs.spawn(LoadedBy::new(other)).id();

        // a system that only sees what changed since it last ran
        let changed =
            ecs.register_system(|query: Query<Entity, Changed<LoadedBy>>| -> Vec<Entity> {
                query.iter().collect()
            });
        let changed = move |ecs: &mut bevy_ecs::world::World| {
            let mut entities = ecs.run_system(changed).unwrap();
            entities.sort();
            entities
        };
        let mut both = [loaded, not_loaded];
        both.sort();
        assert_eq!(changed(&mut ecs), both, "both are new");

        let mut query = ecs.query::<&mut LoadedBy>();
        let mut removed = 0;
        for mut loaded_by in query.iter_mut(&mut ecs) {
            removed += usize::from(LoadedBy::remove_from(&mut loaded_by, player));
        }
        assert_eq!(removed, 1);
        assert_eq!(changed(&mut ecs), [loaded]);
        assert!(ecs.get::<LoadedBy>(loaded).unwrap().is_empty());
        assert_eq!(&**ecs.get::<LoadedBy>(not_loaded).unwrap(), [other]);
    }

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
