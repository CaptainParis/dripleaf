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
    id_by_entity: HashMap<Entity, MinecraftEntityId>,
    /// Ids the client's entity cap dropped, most recent last (at most
    /// [`CAPPED_IDS`]): later packets about them aren't unknown entities.
    capped: std::collections::VecDeque<(MinecraftEntityId, u64)>,
    capped_gens: IntMap<MinecraftEntityId, u64>,
    capped_seq: u64,
}

/// How many entity-cap-dropped ids an index remembers.
pub const CAPPED_IDS: usize = 4096;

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

/// Update the chunk position indexes in [`World::entities_by_chunk`].
///
/// [`World::entities_by_chunk`]: azalea_world::World::entities_by_chunk
pub fn update_entity_chunk_positions(
    mut query: Query<(Entity, &Position, &WorldName, &mut EntityChunkPos), Changed<Position>>,
    worlds: Res<Worlds>,
) {
    for (entity, pos, world_name, mut entity_chunk_pos) in query.iter_mut() {
        let old_chunk = **entity_chunk_pos;
        let new_chunk = ChunkPos::from(*pos);
        if old_chunk != new_chunk {
            **entity_chunk_pos = new_chunk;

            if old_chunk != new_chunk {
                let Some(world_lock) = worlds.get(world_name) else {
                    continue;
                };
                let mut world = world_lock.write();

                // move the entity from the old chunk to the new one; a chunk
                // with no entities left has no entry (the index stays bounded
                // by the chunks that have entities)
                if let Some(entities) = world.entities_by_chunk.get_mut(&old_chunk) {
                    entities.remove(&entity);
                    if entities.is_empty() {
                        // network-safe: HashMap::remove by key, not an index
                        world.entities_by_chunk.remove(&old_chunk);
                    }
                }
                world
                    .entities_by_chunk
                    .entry(new_chunk)
                    .or_default()
                    .insert(entity);
                trace!("Entity {entity:?} moved from {old_chunk:?} to {new_chunk:?}");
            }
        }
    }
}

/// Insert new entities into [`World::entities_by_chunk`].
pub fn insert_entity_chunk_position(
    query: Query<(Entity, &Position, &WorldName), Added<EntityChunkPos>>,
    worlds: Res<Worlds>,
) {
    for (entity, pos, world_name) in query.iter() {
        let Some(world_lock) = worlds.get(world_name) else {
            // entity must've been despawned already
            continue;
        };
        let mut world = world_lock.write();

        let chunk = ChunkPos::from(*pos);
        world
            .entities_by_chunk
            .entry(chunk)
            .or_default()
            .insert(entity);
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
            &WorldName,
            &LoadedBy,
        ),
        (Changed<LoadedBy>, Without<LocalEntity>),
    >,
    mut entity_id_index_query: Query<&mut EntityIdIndex>,
) {
    for (entity, uuid, minecraft_id, position, world_name, loaded_by) in &query {
        let Some(world_lock) = worlds.get(world_name) else {
            // the world isn't even loaded by us, so we can safely delete the
            // entity
            debug!("Despawned entity {entity:?} because it's in a world that isn't loaded anymore");
            // network-safe: HashMap::remove by key, not an index
            if entity_uuid_index.entity_by_uuid.remove(uuid).is_none() {
                warn!(
                    "Tried to remove entity {entity:?} from the uuid index but it was not there."
                );
            }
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

        // remove the entity from the chunk index
        let chunk = ChunkPos::from(position);
        match world.entities_by_chunk.get_mut(&chunk) {
            Some(entities_in_chunk) => {
                if entities_in_chunk.remove(&entity) {
                    // remove the chunk if there's no entities in it anymore
                    if entities_in_chunk.is_empty() {
                        world.entities_by_chunk.remove(&chunk);
                    }
                } else {
                    // search all the other chunks for it :(
                    let mut found_in_other_chunks = HashSet::new();
                    for (other_chunk, entities_in_other_chunk) in &mut world.entities_by_chunk {
                        if entities_in_other_chunk.remove(&entity) {
                            found_in_other_chunks.insert(*other_chunk);
                        }
                    }
                    // no set left empty by the search
                    world.entities_by_chunk.retain(|_, s| !s.is_empty());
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
            }
            _ => {
                let mut found_in_other_chunks = HashSet::new();
                for (other_chunk, entities_in_other_chunk) in &mut world.entities_by_chunk {
                    if entities_in_other_chunk.remove(&entity) {
                        found_in_other_chunks.insert(*other_chunk);
                    }
                }
                // no set left empty by the search
                world.entities_by_chunk.retain(|_, s| !s.is_empty());
                if found_in_other_chunks.is_empty() {
                    warn!(
                        "Tried to remove entity {entity:?} from chunk {chunk:?} but the chunk was not found and the entity wasn't in any other chunks."
                    );
                } else {
                    warn!(
                        "Tried to remove entity {entity:?} from chunk {chunk:?} but the chunk was not found. Entity found in and removed from other chunk(s): {found_in_other_chunks:?}"
                    );
                }
            }
        }
        // remove it from the uuid index
        // network-safe: HashMap::remove by key, not an index
        if entity_uuid_index.entity_by_uuid.remove(uuid).is_none() {
            warn!("Tried to remove entity {entity:?} from the uuid index but it was not there.");
        }
        // network-safe: HashMap::remove by key, not an index
        if world.entity_by_id.remove(minecraft_id).is_none() {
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
}
