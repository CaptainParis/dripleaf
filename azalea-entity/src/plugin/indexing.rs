//! Stuff related to entity indexes and keeping track of entities in the world.

use std::{
    collections::{HashMap, HashSet},
    fmt::{self, Debug},
};

use azalea_core::{entity_id::MinecraftEntityId, position::ChunkPos};
use azalea_world::{World, WorldName, Worlds};
use bevy_ecs::prelude::*;
use derive_more::{Deref, DerefMut};
use nohash_hasher::IntMap;
use parking_lot::{ArcRwLockWriteGuard, RawRwLock};
use rustc_hash::FxHashMap;
use tracing::{debug, trace, warn};
use uuid::Uuid;

use super::LoadedBy;
use crate::{EntityUuid, LocalEntity, Position};

#[derive(Default, Resource)]
pub struct EntityUuidIndex {
    /// An index of entities by their UUIDs
    entity_by_uuid: HashMap<Uuid, Entity>,
}
impl EntityUuidIndex {
    pub fn new() -> Self {
        Self {
            entity_by_uuid: HashMap::default(),
        }
    }

    pub fn get(&self, uuid: &Uuid) -> Option<Entity> {
        self.entity_by_uuid.get(uuid).copied()
    }

    pub fn contains_key(&self, uuid: &Uuid) -> bool {
        self.entity_by_uuid.contains_key(uuid)
    }

    pub fn insert(&mut self, uuid: Uuid, entity: Entity) {
        self.entity_by_uuid.insert(uuid, entity);
    }

    pub fn remove(&mut self, uuid: &Uuid) -> Option<Entity> {
        // network-safe: HashMap::remove by key, not an index
        self.entity_by_uuid.remove(uuid)
    }

    /// Remove `uuid` only while it still points to `entity`, and return
    /// whether it did. A despawning entity must not take the entry of a new
    /// entity that got its UUID in the meantime (a player that left and
    /// joined again, or one that kept its UUID across a dimension change).
    pub fn remove_if_points_to(&mut self, uuid: &Uuid, entity: Entity) -> bool {
        if self.entity_by_uuid.get(uuid) != Some(&entity) {
            return false;
        }
        // network-safe: HashMap::remove by key, not an index
        self.entity_by_uuid.remove(uuid);
        true
    }
}

/// An index of Minecraft entity IDs to Azalea ECS entities.
///
/// This is a `Component` so local players can keep track of entity IDs
/// independently from the world.
///
/// If you need a per-world instead of per-client version of this, you can
/// use [`World::entity_by_id`].
#[derive(Component, Default)]
pub struct EntityIdIndex {
    /// An index of entities by their MinecraftEntityId
    entity_by_id: IntMap<MinecraftEntityId, Entity>,
    id_by_entity: FxHashMap<Entity, MinecraftEntityId>,
    /// Ids the client's entity cap dropped, most recent last (at most
    /// [`CAPPED_IDS`]): later packets about them aren't unknown entities.
    capped: std::collections::VecDeque<(MinecraftEntityId, u64)>,
    capped_gens: IntMap<MinecraftEntityId, u64>,
    capped_seq: u64,
}

/// How many entity-cap-dropped ids an index remembers.
pub const CAPPED_IDS: usize = 4096;

/// The capacity an [`EntityIdIndex`] may keep through
/// [`EntityIdIndex::retain_only`]. A larger map is replaced by a new one.
const KEPT_INDEX_CAPACITY: usize = 64;

impl EntityIdIndex {
    pub fn get_by_minecraft_entity(&self, id: MinecraftEntityId) -> Option<Entity> {
        self.entity_by_id.get(&id).copied()
    }
    pub fn get_by_ecs_entity(&self, entity: Entity) -> Option<MinecraftEntityId> {
        self.id_by_entity.get(&entity).copied()
    }

    pub fn contains_minecraft_entity(&self, id: MinecraftEntityId) -> bool {
        self.entity_by_id.contains_key(&id)
    }
    pub fn contains_ecs_entity(&self, id: Entity) -> bool {
        self.id_by_entity.contains_key(&id)
    }

    /// How many entities the client knows (its own player included).
    pub fn len(&self) -> usize {
        self.entity_by_id.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entity_by_id.is_empty()
    }
    /// Every (id, entity) the client knows.
    pub fn iter(&self) -> impl Iterator<Item = (MinecraftEntityId, Entity)> + '_ {
        self.entity_by_id.iter().map(|(id, e)| (*id, *e))
    }

    /// Forget every entity but `own` (the client's own player), and the ids
    /// the entity cap dropped.
    ///
    /// For a client that leaves its world (a `Respawn`): the ids belong to
    /// the world that is left, and the next world gives them to other
    /// entities. An entity that another client still holds is never
    /// despawned on this client's account, so nothing else would take its
    /// entry out. The maps don't keep the capacity of a crowded world.
    pub fn retain_only(&mut self, own: Entity) {
        let own_id = self.id_by_entity.get(&own).copied();
        if self.entity_by_id.capacity() > KEPT_INDEX_CAPACITY {
            self.entity_by_id = IntMap::default();
        } else {
            self.entity_by_id.clear();
        }
        if self.id_by_entity.capacity() > KEPT_INDEX_CAPACITY {
            self.id_by_entity = FxHashMap::default();
        } else {
            self.id_by_entity.clear();
        }
        if let Some(own_id) = own_id {
            self.entity_by_id.insert(own_id, own);
            self.id_by_entity.insert(own, own_id);
        }
        // `capped_seq` goes on: it only has to differ between two drops
        self.capped = Default::default();
        self.capped_gens = IntMap::default();
    }

    /// Remember that the entity cap dropped `id` (bounded, oldest first out).
    pub fn mark_capped(&mut self, id: MinecraftEntityId) {
        if self.capped.len() >= CAPPED_IDS
            && let Some((evicted, evicted_gen)) = self.capped.pop_front()
            && self.capped_gens.get(&evicted) == Some(&evicted_gen)
        {
            self.capped_gens.remove(&evicted);
        }
        self.capped_seq = self.capped_seq.wrapping_add(1);
        self.capped.push_back((id, self.capped_seq));
        self.capped_gens.insert(id, self.capped_seq);
    }

    /// Whether the entity cap dropped `id` (and it wasn't added again).
    pub fn was_capped(&self, id: MinecraftEntityId) -> bool {
        self.capped_gens.contains_key(&id)
    }

    /// The decode error kind for a packet about `id` that isn't in the
    /// index: `CappedEntity` if our entity cap dropped it, else
    /// `UnknownEntity`.
    pub fn unknown_kind(
        &self,
        id: MinecraftEntityId,
    ) -> azalea_core::decode_errors::DecodeErrorKind {
        use azalea_core::decode_errors::DecodeErrorKind;
        if self.was_capped(id) {
            DecodeErrorKind::CappedEntity
        } else {
            DecodeErrorKind::UnknownEntity
        }
    }

    pub fn insert(&mut self, id: MinecraftEntityId, entity: Entity) {
        // added again by the server: not capped anymore (its entries in
        // `capped` are stale and are ignored when they are evicted)
        self.capped_gens.remove(&id);
        // keep the maps one to one (upstream 7bdfa625): an id given to a new
        // entity drops the old entity's reverse entry, and an entity under a
        // new id drops its old id
        if let Some(previous) = self.entity_by_id.insert(id, entity)
            && previous != entity
        {
            self.id_by_entity.remove(&previous);
        }
        if let Some(previous) = self.id_by_entity.insert(entity, id)
            && previous != id
        {
            self.entity_by_id.remove(&previous);
        }
        trace!("Inserted {id} -> {entity:?} into a client's EntityIdIndex");
    }

    pub fn remove_by_minecraft_entity(&mut self, id: MinecraftEntityId) -> Option<Entity> {
        if let Some(entity) = self.entity_by_id.remove(&id) {
            trace!(
                "Removed {id} -> {entity:?} from a client's EntityIdIndex (using EntityIdIndex::remove)"
            );
            self.id_by_entity.remove(&entity);
            Some(entity)
        } else {
            trace!(
                "Failed to remove {id} from a client's EntityIdIndex (using EntityIdIndex::remove)"
            );
            None
        }
    }

    pub fn remove_by_ecs_entity(&mut self, entity: Entity) -> Option<MinecraftEntityId> {
        if let Some(id) = self.id_by_entity.remove(&entity) {
            trace!(
                "Removed {id} -> {entity:?} from a client's EntityIdIndex (using EntityIdIndex::remove_by_ecs_entity)."
            );
            // only if the id still points at this entity: the server may
            // have given it to a new entity already (one that kept its id
            // across a dimension change, added before this one despawned)
            if self.entity_by_id.get(&id) == Some(&entity) {
                self.entity_by_id.remove(&id);
            }
            Some(id)
        } else {
            // this is expected to happen when despawning entities if it was
            // already despawned for another reason (like because the client
            // received a remove_entities packet, or if we're in a shared world
            // where entity ids are different for each client)
            trace!(
                "Failed to remove {entity:?} from a client's EntityIdIndex (using EntityIdIndex::remove_by_ecs_entity). This may be expected behavior."
            );
            None
        }
    }
}

impl Debug for EntityUuidIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EntityUuidIndex").finish()
    }
}

/// The chunk position that an entity is currently in.
#[derive(Component, Debug, Deref, DerefMut)]
pub struct EntityChunkPos(pub ChunkPos);

/// The write lock of the world that the entities of one system run are
/// filed in.
///
/// It keeps the lock of the last world asked for. The entities of a run are
/// in one world, or a few with the entities of each mostly in a row, so a
/// run takes a lock per world and not one per entity.
///
/// Don't keep it across runs, and take no other lock while it is alive: it
/// holds its world's write lock.
#[derive(Default)]
struct WorldWrites {
    /// The last world asked for: its name and its write guard, or `None` if
    /// there is no such world.
    world: Option<(WorldName, Option<ArcRwLockWriteGuard<RawRwLock, World>>)>,
}

impl WorldWrites {
    /// The world `name`, locked, or `None` if no client holds it.
    fn select(&mut self, worlds: &Worlds, name: &WorldName) -> Option<&mut World> {
        if self.world.as_ref().is_none_or(|(n, _)| n != name) {
            // the old guard is dropped before the next lock is taken
            self.world = None;
            self.world = Some((name.clone(), worlds.get(name).map(|w| w.write_arc())));
        }
        self.world.as_mut()?.1.as_deref_mut()
    }
}

/// Update the chunk position indexes in [`World::entities_by_chunk`].
///
/// [`World::entities_by_chunk`]: azalea_world::World::entities_by_chunk
pub fn update_entity_chunk_positions(
    mut query: Query<(Entity, &Position, &WorldName, &mut EntityChunkPos), Changed<Position>>,
    worlds: Res<Worlds>,
) {
    let mut writes = WorldWrites::default();
    for (entity, pos, world_name, mut entity_chunk_pos) in query.iter_mut() {
        let old_chunk = **entity_chunk_pos;
        let new_chunk = ChunkPos::from(*pos);
        if old_chunk != new_chunk {
            **entity_chunk_pos = new_chunk;

            let Some(world) = writes.select(&worlds, world_name) else {
                continue;
            };

            // move the entity from the old chunk to the new one; a chunk
            // with no entities left has no entry (the index stays bounded
            // by the chunks that have entities)
            world.remove_entity_from_chunk(old_chunk, entity);
            world.insert_entity_in_chunk(new_chunk, entity);
            trace!("Entity {entity:?} moved from {old_chunk:?} to {new_chunk:?}");
        }
    }
}

/// Insert new entities into [`World::entities_by_chunk`].
pub fn insert_entity_chunk_position(
    query: Query<(Entity, &Position, &WorldName), Added<EntityChunkPos>>,
    worlds: Res<Worlds>,
) {
    let mut writes = WorldWrites::default();
    for (entity, pos, world_name) in query.iter() {
        let Some(world) = writes.select(&worlds, world_name) else {
            // entity must've been despawned already
            continue;
        };

        world.insert_entity_in_chunk(ChunkPos::from(*pos), entity);
    }
}

/// Take a despawning `entity` out of the UUID index. An entry that a newer
/// entity with the same UUID took over stays (and isn't worth a warning);
/// a missing entry is.
fn remove_from_uuid_index(index: &mut EntityUuidIndex, uuid: &Uuid, entity: Entity) {
    if index.remove_if_points_to(uuid, entity) {
        return;
    }
    if index.contains_key(uuid) {
        debug!("The uuid index entry of despawned entity {entity:?} belongs to a newer entity.");
    } else {
        warn!("Tried to remove entity {entity:?} from the uuid index but it was not there.");
    }
}

/// Despawn entities that aren't being loaded by anything.
#[allow(clippy::type_complexity)]
pub fn remove_despawned_entities_from_indexes(
    mut commands: Commands,
    mut entity_uuid_index: ResMut<EntityUuidIndex>,
    worlds: Res<Worlds>,
    query: Query<
        (
            Entity,
            &EntityUuid,
            &MinecraftEntityId,
            &Position,
            Option<&EntityChunkPos>,
            &WorldName,
            &LoadedBy,
        ),
        (Changed<LoadedBy>, Without<LocalEntity>),
    >,
    mut entity_id_index_query: Query<&mut EntityIdIndex>,
) {
    for (entity, uuid, minecraft_id, position, entity_chunk_pos, world_name, loaded_by) in &query {
        let Some(world_lock) = worlds.get(world_name) else {
            // the world isn't even loaded by us, so we can safely delete the
            // entity
            debug!("Despawned entity {entity:?} because it's in a world that isn't loaded anymore");
            remove_from_uuid_index(&mut entity_uuid_index, uuid, entity);
            // and from every client's EntityIdIndex (the world's own index
            // went with it)
            for mut entity_id_index in entity_id_index_query.iter_mut() {
                entity_id_index.remove_by_ecs_entity(entity);
            }
            // and now remove the entity from the ecs
            commands.entity(entity).despawn();

            continue;
        };

        if !loaded_by.is_empty() {
            continue;
        }

        let mut world = world_lock.write();

        // remove the entity from the chunk index. It is filed under its
        // `EntityChunkPos`, which follows `Position` only once
        // `update_entity_chunk_positions` has run: an entity that crossed a
        // chunk border in this same update is still under its old chunk.
        let chunk = entity_chunk_pos.map_or_else(|| ChunkPos::from(position), |c| **c);
        if !world.remove_entity_from_chunk(chunk, entity) {
            let found_in_other_chunks = remove_from_every_chunk(&mut world, entity);
            if found_in_other_chunks.is_empty() {
                warn!(
                    "Tried to remove entity {entity:?} from chunk {chunk:?} but the entity was not there or in any other chunks."
                );
            } else {
                warn!(
                    "Tried to remove entity {entity:?} from chunk {chunk:?} but the entity was not there. Found in and removed from other chunk(s): {found_in_other_chunks:?}"
                );
            }
        }

        // remove it from the uuid index
        remove_from_uuid_index(&mut entity_uuid_index, uuid, entity);
        // and from the world's id index, unless the id was given to another
        // entity since
        if world.entity_by_id.get(minecraft_id) == Some(&entity) {
            // network-safe: HashMap::remove by key, not an index
            world.entity_by_id.remove(minecraft_id);
        } else {
            debug!(
                "Tried to remove entity {entity:?} from the per-world entity id index but it was not there. This may be expected if you're in a shared world."
            );
        }

        // remove it from every client's EntityIdIndex
        for mut entity_id_index in entity_id_index_query.iter_mut() {
            entity_id_index.remove_by_ecs_entity(entity);
        }

        // and now remove the entity from the ecs
        commands.entity(entity).despawn();
        debug!("Despawned entity {entity:?} because it was not loaded by anything.");
    }
}

/// Take `entity` out of whichever chunks list it (it should have been in one
/// we knew). Returns those chunks.
fn remove_from_every_chunk(world: &mut World, entity: Entity) -> HashSet<ChunkPos> {
    let mut found = HashSet::new();
    for (chunk, entities_in_chunk) in &mut world.entities_by_chunk {
        if entities_in_chunk.remove(&entity) {
            found.insert(*chunk);
        }
    }
    // no set left empty by the search
    world.entities_by_chunk.retain(|_, s| !s.is_empty());
    found
}

/// Take a local player out of the indexes of a world it leaves: the chunk
/// index, where it is filed under `chunk` (its [`EntityChunkPos`]), and the
/// id index, if `id` still points to it.
///
/// A local player is never despawned, so
/// [`remove_despawned_entities_from_indexes`] doesn't do this for it. Without
/// it, a world that other clients keep alive lists the player in the chunk
/// where it left, for as long as the world lives.
pub fn remove_local_entity_from_world(
    world: &mut World,
    entity: Entity,
    chunk: Option<ChunkPos>,
    id: Option<MinecraftEntityId>,
) {
    if !chunk.is_some_and(|chunk| world.remove_entity_from_chunk(chunk, entity)) {
        // not where it should be (or no chunk is known): look everywhere,
        // which is rare enough to pay for
        remove_from_every_chunk(world, entity);
    }
    if let Some(id) = id
        && world.entity_by_id.get(&id) == Some(&entity)
    {
        // network-safe: HashMap::remove by key, not an index
        world.entity_by_id.remove(&id);
    }
}

pub fn add_entity_to_indexes(
    entity_id: MinecraftEntityId,
    ecs_entity: Entity,
    entity_uuid: Option<Uuid>,
    entity_id_index: &mut EntityIdIndex,
    entity_uuid_index: &mut EntityUuidIndex,
    world: &mut World,
) {
    // per-client id index
    entity_id_index.insert(entity_id, ecs_entity);

    // per-world id index
    world.entity_by_id.insert(entity_id, ecs_entity);

    if let Some(uuid) = entity_uuid {
        // per-world uuid index
        entity_uuid_index.insert(uuid, ecs_entity);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entities<const N: usize>() -> [Entity; N] {
        let mut ecs = bevy_ecs::world::World::new();
        std::array::from_fn(|_| ecs.spawn_empty().id())
    }

    /// Both maps hold the same pairs, each way.
    fn assert_consistent(index: &EntityIdIndex) {
        assert_eq!(index.entity_by_id.len(), index.id_by_entity.len());
        for (id, entity) in &index.entity_by_id {
            assert_eq!(index.id_by_entity.get(entity), Some(id));
        }
    }

    /// The server gives an id to a new entity: the old entity is no longer
    /// known by that id, either way (it was left in `id_by_entity`, so a
    /// later lookup of the old entity answered with the new one's id).
    #[test]
    fn reused_id_drops_the_old_entity() {
        let [old, new] = entities();
        let mut index = EntityIdIndex::default();
        index.insert(MinecraftEntityId(7), old);
        index.insert(MinecraftEntityId(7), new);
        assert_eq!(
            index.get_by_minecraft_entity(MinecraftEntityId(7)),
            Some(new)
        );
        assert_eq!(index.get_by_ecs_entity(new), Some(MinecraftEntityId(7)));
        assert_eq!(index.get_by_ecs_entity(old), None);
        assert!(!index.contains_ecs_entity(old));
        assert_eq!(index.len(), 1);
        assert_consistent(&index);

        // removing the old entity leaves the new one alone
        assert_eq!(index.remove_by_ecs_entity(old), None);
        assert_eq!(
            index.get_by_minecraft_entity(MinecraftEntityId(7)),
            Some(new)
        );
        assert_consistent(&index);
    }

    /// An entity added again under a new id isn't known by its old id.
    #[test]
    fn new_id_for_an_entity_drops_its_old_id() {
        let [entity] = entities();
        let mut index = EntityIdIndex::default();
        index.insert(MinecraftEntityId(1), entity);
        index.insert(MinecraftEntityId(2), entity);
        assert_eq!(index.get_by_minecraft_entity(MinecraftEntityId(1)), None);
        assert!(!index.contains_minecraft_entity(MinecraftEntityId(1)));
        assert_eq!(index.get_by_ecs_entity(entity), Some(MinecraftEntityId(2)));
        assert_eq!(index.len(), 1);
        assert_consistent(&index);
    }

    /// Ids and entities swapped around stay paired one to one.
    #[test]
    fn mixed_reuse_stays_one_to_one() {
        let [a, b, c] = entities();
        let mut index = EntityIdIndex::default();
        index.insert(MinecraftEntityId(1), a);
        index.insert(MinecraftEntityId(2), b);
        index.insert(MinecraftEntityId(1), b);
        assert_consistent(&index);
        assert_eq!(index.len(), 1);
        index.insert(MinecraftEntityId(2), c);
        index.insert(MinecraftEntityId(3), a);
        assert_consistent(&index);
        assert_eq!(index.len(), 3);
        assert_eq!(
            index.remove_by_minecraft_entity(MinecraftEntityId(1)),
            Some(b)
        );
        assert_eq!(index.remove_by_ecs_entity(c), Some(MinecraftEntityId(2)));
        assert_eq!(index.remove_by_ecs_entity(a), Some(MinecraftEntityId(3)));
        assert!(index.is_empty());
        assert_consistent(&index);
    }

    /// A client that leaves its world keeps its own id (a respawn keeps
    /// it) and nothing of the entities it knew there.
    #[test]
    fn retain_only_keeps_the_own_entry() {
        let [own, cow, pig] = entities();
        let mut index = EntityIdIndex::default();
        index.insert(MinecraftEntityId(1), own);
        index.insert(MinecraftEntityId(2), cow);
        index.insert(MinecraftEntityId(3), pig);
        index.mark_capped(MinecraftEntityId(9));

        index.retain_only(own);

        assert_eq!(index.len(), 1);
        assert_eq!(
            index.get_by_minecraft_entity(MinecraftEntityId(1)),
            Some(own)
        );
        assert_eq!(index.get_by_ecs_entity(own), Some(MinecraftEntityId(1)));
        assert!(!index.contains_ecs_entity(cow));
        assert!(!index.contains_minecraft_entity(MinecraftEntityId(3)));
        assert!(!index.was_capped(MinecraftEntityId(9)));
        assert!(index.capped.is_empty());
        assert_consistent(&index);

        // without an entry of its own, nothing is left
        let mut index = EntityIdIndex::default();
        index.insert(MinecraftEntityId(2), cow);
        index.retain_only(own);
        assert!(index.is_empty());
        assert_consistent(&index);
    }

    /// The index of a crowded world doesn't keep its capacity.
    #[test]
    fn retain_only_gives_back_the_capacity_of_a_crowd() {
        let mut ecs = bevy_ecs::world::World::new();
        let own = ecs.spawn_empty().id();
        let mut index = EntityIdIndex::default();
        index.insert(MinecraftEntityId(0), own);
        for id in 1..5000 {
            index.insert(MinecraftEntityId(id), ecs.spawn_empty().id());
            index.mark_capped(MinecraftEntityId(10_000 + id));
        }
        assert!(index.entity_by_id.capacity() >= 5000);

        index.retain_only(own);

        assert_eq!(index.len(), 1);
        assert!(index.entity_by_id.capacity() <= KEPT_INDEX_CAPACITY);
        assert!(index.id_by_entity.capacity() <= KEPT_INDEX_CAPACITY);
        assert_eq!(index.capped.capacity(), 0);
        assert_eq!(index.capped_gens.capacity(), 0);
    }

    /// A local player that leaves a world is in neither of its indexes
    /// afterwards, wherever it was filed.
    #[test]
    fn a_local_entity_leaves_both_world_indexes() {
        let [player, other] = entities();
        let filed_under = ChunkPos::new(3, -2);
        let id = MinecraftEntityId(5);
        let world_with_player = || {
            let mut world = World::default();
            world.insert_entity_in_chunk(filed_under, player);
            world.insert_entity_in_chunk(filed_under, other);
            world.entity_by_id.insert(id, player);
            world
        };
        let chunk_entries = |world: &World| {
            world
                .entities_by_chunk
                .iter()
                .map(|(chunk, entities)| (*chunk, entities.to_vec()))
                .collect::<Vec<_>>()
        };

        let mut world = world_with_player();
        remove_local_entity_from_world(&mut world, player, Some(filed_under), Some(id));
        assert_eq!(chunk_entries(&world), [(filed_under, vec![other])]);
        assert!(world.entity_by_id.is_empty());

        // filed under another chunk than the one given, or none given
        for chunk in [Some(ChunkPos::new(0, 0)), None] {
            let mut world = world_with_player();
            remove_local_entity_from_world(&mut world, player, chunk, Some(id));
            assert_eq!(chunk_entries(&world), [(filed_under, vec![other])]);
        }

        // an id that another entity has by now stays
        let mut world = world_with_player();
        world.entity_by_id.insert(id, other);
        remove_local_entity_from_world(&mut world, player, Some(filed_under), Some(id));
        assert_eq!(world.entity_by_id.get(&id), Some(&other));
    }

    /// A world with one entity at `position`, filed in the chunk index under
    /// `filed_under`, loaded by nobody.
    fn world_with_unloaded_entity(
        position: azalea_core::position::Vec3,
        filed_under: ChunkPos,
    ) -> (
        bevy_ecs::world::World,
        std::sync::Arc<parking_lot::RwLock<World>>,
        Entity,
    ) {
        let mut ecs = bevy_ecs::world::World::new();
        let name = WorldName::new("minecraft:overworld");
        let mut worlds = Worlds::default();
        let world = worlds.get_or_insert(name.clone(), 384, -64, &Default::default());
        ecs.insert_resource(worlds);
        ecs.init_resource::<EntityUuidIndex>();

        let uuid = Uuid::from_u128(7);
        let entity = ecs
            .spawn((
                EntityUuid::new(uuid),
                MinecraftEntityId(7),
                Position::new(position),
                EntityChunkPos(filed_under),
                name,
                LoadedBy::default(),
            ))
            .id();
        ecs.resource_mut::<EntityUuidIndex>().insert(uuid, entity);
        {
            let mut world = world.write();
            world.entity_by_id.insert(MinecraftEntityId(7), entity);
            world.insert_entity_in_chunk(filed_under, entity);
        }
        (ecs, world, entity)
    }

    /// Entities of two worlds, and of one that no client holds, are filed
    /// and moved in their own world's index, whatever order they come in.
    #[test]
    fn entities_are_filed_in_the_index_of_their_own_world() {
        use azalea_core::position::Vec3;

        let mut ecs = bevy_ecs::world::World::new();
        let names = ["minecraft:overworld", "minecraft:the_nether"].map(WorldName::new);
        let mut worlds = Worlds::default();
        let held = names
            .clone()
            .map(|name| worlds.get_or_insert(name, 384, -64, &Default::default()));
        ecs.insert_resource(worlds);
        let gone = WorldName::new("minecraft:gone");

        // spawned in turns, so that a run changes worlds between neighbours
        let at = Vec3::new(0.5, 64., 0.5);
        let spawn = |ecs: &mut bevy_ecs::world::World, name: &WorldName| {
            let chunk = EntityChunkPos(ChunkPos::from(at));
            ecs.spawn((Position::new(at), chunk, name.clone())).id()
        };
        let mut entities = Vec::new();
        for _ in 0..3 {
            for name in [&names[0], &gone, &names[1]] {
                entities.push((spawn(&mut ecs, name), name.clone()));
            }
        }
        let mut schedule = Schedule::default();
        schedule.add_systems((insert_entity_chunk_position, update_entity_chunk_positions).chain());
        schedule.run(&mut ecs);

        let filed = |world: &parking_lot::RwLock<World>, chunk: ChunkPos| {
            let world = world.read();
            let mut filed = world
                .entities_by_chunk
                .get(&chunk)
                .map(|entities| entities.to_vec())
                .unwrap_or_default();
            filed.sort();
            filed
        };
        let of = |name: &WorldName| {
            let mut of: Vec<Entity> = entities
                .iter()
                .filter(|(_, n)| n == name)
                .map(|(e, _)| *e)
                .collect();
            of.sort();
            of
        };
        let origin = ChunkPos::new(0, 0);
        for (world, name) in held.iter().zip(&names) {
            assert_eq!(filed(world, origin), of(name));
        }

        // every entity crosses into the next chunk
        for (entity, _) in &entities {
            ecs.get_mut::<Position>(*entity).unwrap().x += 16.;
        }
        schedule.run(&mut ecs);
        let east = ChunkPos::new(1, 0);
        for (world, name) in held.iter().zip(&names) {
            assert_eq!(filed(world, east), of(name));
            assert!(filed(world, origin).is_empty());
            assert!(!world.read().entities_by_chunk.contains_key(&origin));
        }
        // an entity of a world nobody holds still knows its chunk
        for (entity, _) in &entities {
            assert_eq!(**ecs.get::<EntityChunkPos>(*entity).unwrap(), east);
        }
    }

    fn despawn_unloaded(ecs: &mut bevy_ecs::world::World) {
        let mut schedule = Schedule::default();
        schedule.add_systems(remove_despawned_entities_from_indexes);
        schedule.run(ecs);
    }

    /// An entity that crossed a chunk border in the update it despawns in is
    /// still filed under its old chunk (`EntityChunkPos`), not under the
    /// chunk of its position.
    #[test]
    fn a_despawn_looks_in_the_chunk_the_entity_is_filed_under() {
        let filed_under = ChunkPos::new(0, 0);
        let (mut ecs, world, entity) = world_with_unloaded_entity(
            azalea_core::position::Vec3::new(16.5, 64., 0.5),
            filed_under,
        );
        // another entity stays in that chunk, so its entry stays
        let other = ecs.spawn_empty().id();
        world.write().insert_entity_in_chunk(filed_under, other);

        despawn_unloaded(&mut ecs);

        assert!(ecs.get_entity(entity).is_err());
        let world = world.read();
        assert_eq!(
            world.entities_by_chunk.get(&filed_under),
            Some(&[other].into())
        );
        assert!(!world.entity_by_id.contains_key(&MinecraftEntityId(7)));
        assert!(
            !ecs.resource::<EntityUuidIndex>()
                .contains_key(&Uuid::from_u128(7))
        );
    }

    /// The uuid and the id of a despawning entity may already belong to a
    /// new entity (a player that came back, an entity that kept its id
    /// across a dimension change). Its entries aren't the old entity's to
    /// remove.
    #[test]
    fn a_despawn_leaves_the_entries_of_its_successor() {
        let chunk = ChunkPos::new(0, 0);
        let (mut ecs, world, entity) =
            world_with_unloaded_entity(azalea_core::position::Vec3::new(0.5, 64., 0.5), chunk);
        let successor = ecs.spawn_empty().id();
        ecs.resource_mut::<EntityUuidIndex>()
            .insert(Uuid::from_u128(7), successor);
        world
            .write()
            .entity_by_id
            .insert(MinecraftEntityId(7), successor);

        despawn_unloaded(&mut ecs);

        assert!(ecs.get_entity(entity).is_err());
        assert_eq!(
            ecs.resource::<EntityUuidIndex>().get(&Uuid::from_u128(7)),
            Some(successor)
        );
        assert_eq!(
            world.read().entity_by_id.get(&MinecraftEntityId(7)),
            Some(&successor)
        );
        assert!(world.read().entities_by_chunk.is_empty());
    }
}
