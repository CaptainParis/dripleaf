use std::{
    fmt::{self, Debug},
    ops::Deref,
    sync::Arc,
};

use azalea_block::{BlockState, fluid_state::FluidState};
use azalea_core::{
    position::{BlockPos, ChunkPos},
    registry_holder::RegistryHolder,
};
use azalea_registry::data::Biome;
use bevy_ecs::entity::Entity;
use nohash_hasher::IntMap;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::{ChunkStorage, PartialChunkStorage, chunk::storage::is_oversized};

/// A reference to a slice of the world, as seen by an individual client.
///
/// A `PartialWorld` will typically be owned by a client, and it holds strong
/// references to chunks and entities in a [`World`]s.
///
/// In other words, this type holds the chunks and entities that are within
/// render distance for a client. The same chunk/entity may be referenced by
/// more than one `PartialWorld`.
pub struct PartialWorld {
    pub chunks: PartialChunkStorage,
    /// Some metadata about entities, like what entities are in certain chunks.
    /// This does not contain the entity data itself, that's in the ECS.
    pub entity_infos: PartialEntityInfos,
}

impl PartialWorld {
    pub fn new(chunk_radius: u32, owner_entity: Option<Entity>) -> Self {
        PartialWorld {
            chunks: PartialChunkStorage::new(chunk_radius),
            entity_infos: PartialEntityInfos::new(owner_entity),
        }
    }

    /// Clears the internal references to chunks in the [`PartialWorld`],
    /// resets the view center, and forgets the entity update counts (they
    /// are counts of the world that is left).
    pub fn reset(&mut self) {
        self.chunks = PartialChunkStorage::new(self.chunks.chunk_radius);
        // a new map, so the capacity of the old world's counts goes too
        self.entity_infos.updates_received = IntMap::default();
    }
}

#[deprecated = "moved to `azalea_core::entity_id::MinecraftEntityId`."]
pub type MinecraftEntityId = azalea_core::entity_id::MinecraftEntityId;

/// Keep track of certain metadatas that are only relevant for this partial
/// world.
#[derive(Debug, Default)]
pub struct PartialEntityInfos {
    /// The entity ID of the player that owns this partial world.
    ///
    /// This will make `RelativeEntityUpdate` pretend this entity doesn't exist
    /// so it doesn't get modified from outside sources.
    pub owner_entity: Option<Entity>,
    /// A counter for each entity that tracks how many updates we've observed
    /// for it.
    ///
    /// This is used for shared worlds (i.e. swarms), to make sure we don't
    /// update entities twice on accident.
    pub updates_received: IntMap<azalea_core::entity_id::MinecraftEntityId, u32>,
    // ^ note: using MinecraftEntityId for entity ids is acceptable here since
    // there's no chance of collisions
}

impl PartialEntityInfos {
    pub fn new(owner_entity: Option<Entity>) -> Self {
        Self {
            owner_entity,
            updates_received: IntMap::default(),
        }
    }
}

/// A Minecraft world, sometimes referred to as a dimension.
///
/// This is the most commonly used type to interact with the world that a client
/// is in. In here, all chunks are stored as weak pointers, which means that
/// clients in different areas of the same world can share the same `World`
/// instance.
///
/// Also see [`PartialWorld`].
///
/// Note that this is distinct from Bevy's `World` type, which contains all of
/// the data for every client. When referring to the Bevy `World` within Azalea,
/// the term "ECS" is generally used instead.
#[derive(Debug, Default)]
#[doc(alias("instance", "dimension", "level"))]
pub struct World {
    pub chunks: ChunkStorage,

    /// An index of all the entities we know are in the chunks of the world.
    ///
    /// A chunk without entities has no entry. Change it through
    /// [`Self::insert_entity_in_chunk`] and
    /// [`Self::remove_entity_from_chunk`], which keep it that way.
    pub entities_by_chunk: FxHashMap<ChunkPos, ChunkEntities>,

    /// An index of Minecraft entity IDs to Azalea ECS entities.
    ///
    /// You should avoid using this (particularly if you're using swarms) and
    /// instead use `azalea_entity::EntityIdIndex`, since some servers may
    /// give different entity IDs for the same entities to different
    /// players.
    pub entity_by_id: IntMap<azalea_core::entity_id::MinecraftEntityId, Entity>,

    /// The registries of the server this world is on.
    ///
    /// They don't change once the configuration is over, so the worlds of
    /// one client (and the clients of one world) share them. Change them
    /// with [`Arc::make_mut`], which copies them only while they are shared.
    pub registries: Arc<RegistryHolder>,

    /// How many clients in this world keep attach replay data. azalea-client
    /// maintains these counts. Every client that parses a chunk or a block
    /// entity update for this world stores data according to these counts,
    /// not its own markers, so a re-parse rebuilds what it replaces.
    pub replay: ReplayCounts,
}

/// Attach replay counts of one [`World`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReplayCounts {
    /// Clients that keep sign-type block entities (`KeepSignBlockEntities`).
    pub sign_keepers: u32,
    /// Clients that keep the full replay data (`ReplayStorage`).
    pub storage_clients: u32,
    /// Incremented whenever `storage_clients` goes from 0 to above 0. Chunk
    /// sets and entity states carry the epoch they were stored under and are
    /// used only under that epoch. Data that a clear (when storage turned off)
    /// hasn't reached yet is never used by the next storage client.
    pub storage_epoch: u64,
    /// Incremented whenever `sign_keepers` goes from 0 to above 0. Sign-type
    /// entries stored under an older epoch may have missed updates while no
    /// client kept them.
    pub sign_epoch: u64,
    /// Clients that keep the chunks' light (`KeepLight`). While it is 0, no
    /// client of this world stores light or reads a light update.
    pub light_keepers: u32,
    /// Incremented whenever `light_keepers` goes from 0 to above 0. Light
    /// stored under an older epoch may have missed updates while no client
    /// kept it.
    pub light_epoch: u64,
}

impl ReplayCounts {
    /// Whether any client keeps anything in this world. While none does, a
    /// chunk packet stores nothing next to the chunk's blocks.
    pub fn any_keeper(&self) -> bool {
        self.sign_keepers > 0 || self.storage_clients > 0 || self.light_keepers > 0
    }
}

#[deprecated = "renamed to `World`."]
pub type Instance = World;

/// The entities of one chunk in [`World::entities_by_chunk`]: a set, in the
/// order the entities were added (a removal moves the last one into the gap).
///
/// Up to four entities are stored without a heap allocation. Most chunks
/// with entities have a few, and a lookup in a short list is faster than a
/// hash.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ChunkEntities(SmallVec<[Entity; 4]>);

impl ChunkEntities {
    /// Add `entity`. Returns whether it was new.
    pub fn insert(&mut self, entity: Entity) -> bool {
        if self.0.contains(&entity) {
            return false;
        }
        self.0.push(entity);
        true
    }

    /// Take `entity` out. Returns whether it was there.
    pub fn remove(&mut self, entity: &Entity) -> bool {
        let Some(index) = self.0.iter().position(|e| e == entity) else {
            return false;
        };
        // network-safe: `index` is a position `iter()` just returned
        self.0.swap_remove(index);
        // a chunk that held a crowd doesn't keep the crowd's allocation
        if self.0.spilled() && self.0.len() <= self.0.inline_size() {
            self.0.shrink_to_fit();
        }
        true
    }
}

impl Deref for ChunkEntities {
    type Target = [Entity];

    fn deref(&self) -> &[Entity] {
        &self.0
    }
}

impl<'a> IntoIterator for &'a ChunkEntities {
    type Item = &'a Entity;
    type IntoIter = std::slice::Iter<'a, Entity>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl FromIterator<Entity> for ChunkEntities {
    fn from_iter<T: IntoIterator<Item = Entity>>(iter: T) -> Self {
        let mut entities = Self::default();
        for entity in iter {
            entities.insert(entity);
        }
        entities
    }
}

impl<const N: usize> From<[Entity; N]> for ChunkEntities {
    fn from(entities: [Entity; N]) -> Self {
        entities.into_iter().collect()
    }
}

impl World {
    /// An empty world with these chunks and registries.
    pub fn new(chunks: ChunkStorage, registries: Arc<RegistryHolder>) -> Self {
        Self {
            chunks,
            entities_by_chunk: FxHashMap::default(),
            entity_by_id: IntMap::default(),
            registries,
            replay: ReplayCounts::default(),
        }
    }

    /// File `entity` under `chunk` in [`Self::entities_by_chunk`]. Returns
    /// whether it wasn't there yet.
    pub fn insert_entity_in_chunk(&mut self, chunk: ChunkPos, entity: Entity) -> bool {
        self.entities_by_chunk
            .entry(chunk)
            .or_default()
            .insert(entity)
    }

    /// Take `entity` out of the entities of `chunk`. A chunk left with no
    /// entities loses its entry, and a map that has become much larger than
    /// what it holds is shrunk. Returns whether the entity was there.
    pub fn remove_entity_from_chunk(&mut self, chunk: ChunkPos, entity: Entity) -> bool {
        let Some(entities) = self.entities_by_chunk.get_mut(&chunk) else {
            return false;
        };
        if !entities.remove(&entity) {
            return false;
        }
        if entities.is_empty() {
            // network-safe: HashMap::remove by key, not an index
            self.entities_by_chunk.remove(&chunk);
            if is_oversized(
                self.entities_by_chunk.capacity(),
                self.entities_by_chunk.len(),
            ) {
                self.entities_by_chunk.shrink_to_fit();
            }
        }
        true
    }

    /// Get the block at the given position, or `None` if it's outside of the
    /// world that we have loaded.
    pub fn get_block_state(&self, pos: BlockPos) -> Option<BlockState> {
        self.chunks.get_block_state(pos)
    }

    /// Similar to [`Self::get_block_state`], but returns data about the fluid
    /// at the position, including for waterlogged blocks.
    pub fn get_fluid_state(&self, pos: BlockPos) -> Option<FluidState> {
        self.chunks.get_block_state(pos).map(FluidState::from)
    }

    /// Get the biome at the given position.
    ///
    /// You can then use `Client::with_resolved_registry` to get the name and
    /// data from the biome.
    ///
    /// Note that biomes are internally stored as 4x4x4 blocks, so if you're
    /// writing code that searches for a specific biome it'll probably be more
    /// efficient to avoid scanning every single block.
    pub fn get_biome(&self, pos: BlockPos) -> Option<Biome> {
        self.chunks.get_biome(pos)
    }

    pub fn set_block_state(&self, pos: BlockPos, state: BlockState) -> Option<BlockState> {
        self.chunks.set_block_state(pos, state)
    }
}

impl Debug for PartialWorld {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PartialWorld")
            .field("chunks", &self.chunks)
            .field("entity_infos", &self.entity_infos)
            .finish()
    }
}

impl Default for PartialWorld {
    /// Creates a completely self-contained [`PartialWorld`]. This is only for
    /// testing and shouldn't be used in actual code!
    fn default() -> Self {
        let chunk_storage = PartialChunkStorage::default();
        let entity_storage = PartialEntityInfos::default();
        Self {
            chunks: chunk_storage,
            entity_infos: entity_storage,
        }
    }
}

impl From<ChunkStorage> for World {
    /// Make an empty world from this `ChunkStorage`. This is meant to be a
    /// convenience function for tests.
    fn from(chunks: ChunkStorage) -> Self {
        Self::new(chunks, Arc::default())
    }
}

#[cfg(test)]
mod tests {
    use azalea_core::entity_id::MinecraftEntityId;

    use super::*;

    fn entities<const N: usize>() -> [Entity; N] {
        std::array::from_fn(|i| Entity::from_raw_u32(i as u32 + 1).unwrap())
    }

    #[test]
    fn chunk_entities_is_a_set() {
        let [a, b] = entities();
        let mut chunk = ChunkEntities::default();
        assert!(chunk.insert(a));
        assert!(!chunk.insert(a), "added twice");
        assert!(chunk.insert(b));
        assert_eq!(&*chunk, [a, b]);
        assert!(chunk.remove(&a));
        assert!(!chunk.remove(&a), "removed twice");
        assert_eq!(&*chunk, [b]);
    }

    /// A chunk that held a crowd goes back to its inline storage.
    #[test]
    fn chunk_entities_gives_back_a_crowds_allocation() {
        let crowd: [Entity; 64] = entities();
        let mut chunk = ChunkEntities::from(crowd);
        assert!(chunk.0.spilled());
        for entity in &crowd[4..] {
            chunk.remove(entity);
        }
        assert_eq!(chunk.len(), 4);
        assert!(!chunk.0.spilled());
    }

    /// A chunk without entities has no entry, and the map doesn't keep the
    /// capacity of the most chunks that ever had entities.
    #[test]
    fn the_chunk_index_keeps_no_empty_entry_and_no_stale_capacity() {
        let [entity] = entities();
        let mut world = World::default();
        for x in 0..4096 {
            assert!(world.insert_entity_in_chunk(ChunkPos::new(x, 0), entity));
        }
        assert!(!world.insert_entity_in_chunk(ChunkPos::new(0, 0), entity));
        let crowded = world.entities_by_chunk.capacity();
        for x in 1..4096 {
            assert!(world.remove_entity_from_chunk(ChunkPos::new(x, 0), entity));
        }
        assert!(!world.remove_entity_from_chunk(ChunkPos::new(1, 0), entity));
        assert_eq!(world.entities_by_chunk.len(), 1);
        let left = world.entities_by_chunk.capacity();
        assert!(left < crowded / 4, "{left} of {crowded}");
        assert!(world.remove_entity_from_chunk(ChunkPos::new(0, 0), entity));
        assert!(world.entities_by_chunk.is_empty());
    }

    /// The update counts are those of the entities of the world that a
    /// client leaves, by ids that the next world gives to other entities.
    #[test]
    fn a_reset_partial_world_forgets_the_update_counts() {
        let mut partial = PartialWorld::default();
        for id in 0..1000 {
            partial
                .entity_infos
                .updates_received
                .insert(MinecraftEntityId(id), 7);
        }
        partial.reset();
        assert!(partial.entity_infos.updates_received.is_empty());
        assert_eq!(partial.entity_infos.updates_received.capacity(), 0);
    }
}
