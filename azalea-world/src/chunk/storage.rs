use std::{
    any::Any,
    collections::hash_map::Entry,
    fmt::{self, Debug},
    ops::{Deref, DerefMut},
    sync::{Arc, Weak},
};

use azalea_block::{BlockState, fluid_state::FluidState};
use azalea_core::position::{BlockPos, ChunkBiomePos, ChunkBlockPos, ChunkPos};
use azalea_registry::data::Biome;
use parking_lot::RwLock;
use rustc_hash::FxHashMap;

use crate::{
    Chunk,
    chunk::{WorldBlockWrites, unowned_block_writes, y_in_world},
};

/// An abstract chunk storage backed by a [`ChunkStorageTrait`] implementation.
///
/// By default, this wraps a [`WeakChunkStorage`].
pub struct ChunkStorage(pub Box<dyn ChunkStorageTrait>);

pub trait ChunkStorageTrait: Send + Sync + Any {
    /// Return the lowest y coordinate in the world, usually `-64`.
    fn min_y(&self) -> i32;
    /// Return the height of the world in blocks, usually `384`.
    fn height(&self) -> u32;
    /// Return a reference to the chunk from the storage.
    #[must_use]
    fn get(&self, pos: &ChunkPos) -> Option<Arc<RwLock<Chunk>>>;
    /// Insert the chunk into the storage and return a reference to it.
    ///
    /// Since the storage may be a [`WeakChunkStorage`], you must immediately
    /// put the returned `Arc<RwLock<Chunk>>` somewhere (probably a
    /// [`PartialChunkStorage`](crate::PartialChunkStorage)).
    #[must_use]
    fn upsert(&mut self, pos: ChunkPos, chunk: Chunk) -> Arc<RwLock<Chunk>>;
    fn chunks(&self) -> Box<[&ChunkPos]>;
    fn clone_box(&self) -> Box<dyn ChunkStorageTrait>;

    /// A count that changes with every block write to the chunks in this
    /// storage (see [`unowned_block_writes`]) and with every chunk put in it
    /// ([`Self::upsert`]). If a reader sees the same value twice, no block in
    /// the storage changed in between. azalea-client's hit result uses this
    /// to skip its raycast, so a wrong value leaves a stale hit result. That
    /// is why there is no default implementation.
    ///
    /// - A storage whose chunks have no count of their own returns
    ///   [`unowned_block_writes`].
    /// - A storage whose chunks are counted somewhere else (by
    ///   [`Chunk::count_block_writes_in`], or by an inner [`WeakChunkStorage`]
    ///   that it delegates `upsert` to) returns that count plus the unowned
    ///   one, as [`WeakChunkStorage`] does.
    fn block_writes(&self) -> u64;

    /// How many entries the storage has (for a [`WeakChunkStorage`], dead
    /// entries not yet pruned included).
    fn len(&self) -> usize {
        self.chunks().len()
    }
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Forget the entry at `pos` if nothing holds its chunk anymore. Called
    /// when a client's ring drops or replaces the chunk.
    fn prune(&mut self, _pos: &ChunkPos) {}
    /// Forget every entry whose chunk nothing holds anymore; returns how
    /// many were forgotten.
    fn sweep(&mut self) -> usize {
        0
    }

    // these impls are here instead of in the `impl ChunkStorage` so rust is
    // able to inline more and thus optimize them a lot better.

    /// Returns the [`BlockState`] at the given position.
    ///
    /// If the block is outside of the world, then `None` is returned.
    fn get_block_state(&self, pos: BlockPos) -> Option<BlockState> {
        let chunk = self.get(&ChunkPos::from(pos))?;
        let chunk = chunk.read();
        chunk.get_block_state(&ChunkBlockPos::from(pos), self.min_y())
    }
    /// Set a [`BlockState`] at the given position.
    ///
    /// Returns the block that was previously there, or `None` if the position
    /// is outside of the world.
    fn set_block_state(&self, pos: BlockPos, state: BlockState) -> Option<BlockState> {
        if !y_in_world(pos.y, self.min_y(), self.height()) {
            return None;
        }
        let chunk = self.get(&ChunkPos::from(pos))?;
        let mut chunk = chunk.write();
        Some(chunk.get_and_set_block_state(&ChunkBlockPos::from(pos), state, self.min_y()))
    }
    fn get_fluid_state(&self, pos: BlockPos) -> Option<FluidState> {
        let block_state = self.get_block_state(pos)?;
        Some(FluidState::from(block_state))
    }
    fn get_biome(&self, pos: BlockPos) -> Option<Biome> {
        let chunk = self.get(&ChunkPos::from(pos))?;
        let chunk = chunk.read();
        chunk.get_biome(ChunkBiomePos::from(pos), self.min_y())
    }
}
impl ChunkStorage {
    /// Create a storage backed by a [`WeakChunkStorage`] with the given world
    /// dimensions.
    pub fn new(height: u32, min_y: i32) -> Self {
        Self(Box::new(WeakChunkStorage::new(height, min_y)))
    }

    /// Create a storage backed by a custom [`ChunkStorageTrait`]
    /// implementation.
    pub fn new_with(inner: Box<dyn ChunkStorageTrait>) -> Self {
        Self(inner)
    }
}

impl Deref for ChunkStorage {
    type Target = dyn ChunkStorageTrait;

    fn deref(&self) -> &Self::Target {
        &*self.0
    }
}
impl DerefMut for ChunkStorage {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut *self.0
    }
}
impl Clone for ChunkStorage {
    fn clone(&self) -> Self {
        Self(self.0.clone_box())
    }
}

/// A storage for chunks where they're only stored weakly, so if they're not
/// actively being used somewhere else they'll be forgotten.
///
/// This is used for shared worlds.
///
/// An entry whose chunk nothing holds anymore is a dead `Weak` (its
/// allocation and map slot stay): it's pruned when a client's ring drops or
/// replaces the chunk ([`ChunkStorageTrait::prune`]) and by a periodic
/// [`ChunkStorageTrait::sweep`] (azalea-client's `ResourcesPlugin`).
///
/// This is relatively cheap to clone since it's just a map of `Weak`
/// pointers.
#[derive(Clone, Debug)]
pub struct WeakChunkStorage {
    /// The height of the world.
    ///
    /// To get the maximum y position (exclusive), you have to combine this with
    /// [`Self::min_y`].
    pub height: u32,
    /// The lowest y position in the world that can still have blocks placed on
    /// it.
    ///
    /// This exists because in modern Minecraft versions, worlds can extend
    /// below y=0.
    pub min_y: i32,
    /// The chunks by position.
    ///
    /// The map hashes its keys (`FxHashMap`). A map that uses a `ChunkPos`
    /// as its own hash puts every chunk with the same `x` in one bucket,
    /// with the same tag for nearby `z`: `x` is the low half of the hash and
    /// `z` the high half, and the table takes the bucket from the low bits
    /// and the tag from the top seven. A lookup then walks the whole column.
    pub map: FxHashMap<ChunkPos, Weak<RwLock<Chunk>>>,
    /// The block writes of the chunks stored here (each chunk gets it at
    /// `upsert`, which counts as a write too); a clone of the storage shares
    /// it.
    writes: WorldBlockWrites,
}

impl WeakChunkStorage {
    pub fn new(height: u32, min_y: i32) -> Self {
        WeakChunkStorage {
            height,
            min_y,
            map: FxHashMap::default(),
            writes: WorldBlockWrites::new(),
        }
    }

    /// Give back the map's memory when it is much larger than what the map
    /// holds: after a client left for another dimension, or a view distance
    /// shrank, the capacity would stay at the most chunks ever loaded.
    fn shrink_if_oversized(&mut self) {
        if is_oversized(self.map.capacity(), self.map.len()) {
            self.map.shrink_to_fit();
        }
    }
}

/// Whether a map with room for `capacity` entries that holds `len` should be
/// shrunk: it has more than four times the room it needs, and at least 64
/// entries too many (small maps aren't worth a rehash).
///
/// A shrunk map has to shrink to under a quarter again before the next
/// shrink, so maps that grow and shrink in turns don't rehash every time.
pub(crate) fn is_oversized(capacity: usize, len: usize) -> bool {
    capacity > len.saturating_mul(4).saturating_add(64)
}

impl ChunkStorageTrait for WeakChunkStorage {
    fn min_y(&self) -> i32 {
        self.min_y
    }
    fn height(&self) -> u32 {
        self.height
    }
    fn get(&self, pos: &ChunkPos) -> Option<Arc<RwLock<Chunk>>> {
        self.map.get(pos).and_then(|chunk| chunk.upgrade())
    }

    fn upsert(&mut self, pos: ChunkPos, mut chunk: Chunk) -> Arc<RwLock<Chunk>> {
        chunk.count_block_writes_in(self.writes.clone());
        // a new or replaced chunk changes blocks too
        self.writes.increment();
        match self.map.entry(pos) {
            Entry::Occupied(mut e) => {
                if let Some(existing) = e.get_mut().upgrade() {
                    *existing.write() = chunk;
                    existing
                } else {
                    let arc = Arc::new(RwLock::new(chunk));
                    e.insert(Arc::downgrade(&arc));
                    arc
                }
            }
            Entry::Vacant(e) => {
                let arc = Arc::new(RwLock::new(chunk));
                e.insert(Arc::downgrade(&arc));
                arc
            }
        }
    }

    fn chunks(&self) -> Box<[&ChunkPos]> {
        self.map.keys().collect::<Vec<_>>().into_boxed_slice()
    }

    fn len(&self) -> usize {
        self.map.len()
    }

    fn prune(&mut self, pos: &ChunkPos) {
        if self.map.get(pos).is_some_and(|w| w.strong_count() == 0) {
            // network-safe: HashMap::remove by key, not an index
            self.map.remove(pos);
            self.shrink_if_oversized();
        }
    }

    fn sweep(&mut self) -> usize {
        let before = self.map.len();
        self.map.retain(|_, w| w.strong_count() > 0);
        self.shrink_if_oversized();
        before - self.map.len()
    }

    fn clone_box(&self) -> Box<dyn ChunkStorageTrait> {
        Box::new(self.clone())
    }

    fn block_writes(&self) -> u64 {
        self.writes.get().wrapping_add(unowned_block_writes())
    }
}

impl Default for WeakChunkStorage {
    fn default() -> Self {
        Self::new(384, -64)
    }
}
impl Default for ChunkStorage {
    fn default() -> Self {
        Self::new(384, -64)
    }
}

impl Debug for ChunkStorage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChunkStorage")
            .field("min_y", &self.0.min_y())
            .field("height", &self.0.height())
            .field("chunk_count", &self.0.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::partial::PartialChunkStorage;

    /// A chunk that replaces another in place (the same `Arc`) or fills a
    /// new entry changes blocks without a block write. The count a reader
    /// compares (azalea-client's hit result) must move for it too.
    #[test]
    fn upsert_moves_the_block_write_count() {
        let mut storage = WeakChunkStorage::default();
        let pos = ChunkPos { x: 0, z: 0 };
        // the count includes the process's unowned writes, which other
        // tests move: it only ever grows
        let empty = storage.block_writes();
        let first = storage.upsert(pos, Chunk::default());
        let loaded = storage.block_writes();
        assert!(loaded > empty, "a new chunk");
        let replaced = storage.upsert(pos, Chunk::default());
        assert!(Arc::ptr_eq(&first, &replaced));
        assert!(storage.block_writes() > loaded, "a chunk replaced in place");
        // the storage's own count, without the unowned part
        assert_eq!(storage.writes.get(), 2);
        storage.set_block_state(BlockPos { x: 0, y: 0, z: 0 }, Default::default());
        assert_eq!(storage.writes.get(), 3);
    }

    /// A view distance of 32 is a ring of 65 by 65 chunks.
    fn ring() -> impl Iterator<Item = ChunkPos> {
        (-32..=32).flat_map(|x| (-32..=32).map(move |z| ChunkPos::new(x, z)))
    }

    /// The table takes a key's bucket from the low bits of its hash and its
    /// tag from the top seven. With the position as its own hash (`x` low,
    /// `z` high), the chunks of one column share both.
    #[test]
    fn chunks_of_one_column_spread_over_the_map() {
        use std::{collections::HashSet, hash::BuildHasher};

        let storage = WeakChunkStorage::default();
        let column = || (-32..=32).map(|z| ChunkPos::new(5, z));
        let hash = |pos: ChunkPos| storage.map.hasher().hash_one(pos);
        // the buckets of a table with room for the ring (8192 buckets)
        let buckets: HashSet<u64> = column().map(|pos| hash(pos) & 8191).collect();
        assert!(
            buckets.len() > 55,
            "{} buckets for 65 chunks",
            buckets.len()
        );
        let tags: HashSet<u64> = column().map(|pos| hash(pos) >> 57).collect();
        assert!(tags.len() > 30, "{} tags for 65 chunks", tags.len());
        // and over the whole ring (a perfect hash would fill about 3300)
        let buckets: HashSet<u64> = ring().map(|pos| hash(pos) & 8191).collect();
        assert!(
            buckets.len() > 2000,
            "{} buckets for 4225 chunks",
            buckets.len()
        );
        // the position as its own hash, which the map used to have: one
        // bucket per column, and one tag for each sign of `z`
        let own = |pos: ChunkPos| u64::from(pos);
        let buckets: HashSet<u64> = ring().map(|pos| own(pos) & 8191).collect();
        assert_eq!(buckets.len(), 65);
        let tags: HashSet<u64> = ring().map(|pos| own(pos) >> 57).collect();
        assert_eq!(tags.len(), 2);
    }

    /// A world that a client left for another dimension gives the map's
    /// memory back at the next sweep; one that is in use keeps it.
    #[test]
    fn a_sweep_shrinks_a_map_that_lost_its_chunks() {
        let mut storage = WeakChunkStorage::default();
        let mut held: Vec<_> = ring()
            .map(|pos| storage.upsert(pos, Chunk::default()))
            .collect();
        let full = storage.map.capacity();
        assert_eq!(storage.sweep(), 0);
        assert_eq!(storage.map.capacity(), full, "nothing to give back");

        held.truncate(10);
        assert_eq!(storage.sweep(), 65 * 65 - 10);
        assert_eq!(storage.len(), 10);
        let left = storage.map.capacity();
        assert!(left < 64, "{left} of {full}");

        // the last chunks go one by one, as a ring drops them
        held.clear();
        for pos in ring() {
            storage.prune(&pos);
        }
        assert!(storage.is_empty());
    }

    #[test]
    fn only_much_too_large_maps_are_oversized() {
        assert!(!is_oversized(0, 0));
        assert!(!is_oversized(64, 0), "small maps aren't worth a rehash");
        assert!(is_oversized(65, 0));
        assert!(!is_oversized(464, 100));
        assert!(is_oversized(465, 100));
        assert!(!is_oversized(usize::MAX, usize::MAX));
    }

    #[test]
    fn set_block_state_outside_a_huge_world_does_not_overflow() {
        // `min_y + height as i32` overflowed
        let storage = ChunkStorage::new(u32::MAX, i32::MAX - 15);
        assert!(
            storage
                .set_block_state(BlockPos { x: 0, y: 0, z: 0 }, Default::default())
                .is_none()
        );
        assert!(
            storage
                .set_block_state(BlockPos::new(0, i32::MAX, 0), Default::default())
                .is_none(),
            "inside, but no chunk is loaded"
        );
    }

    #[test]
    fn test_out_of_bounds_y() {
        let mut chunk_storage = ChunkStorage::default();
        let mut partial_chunk_storage = PartialChunkStorage::default();
        partial_chunk_storage.set(
            &ChunkPos { x: 0, z: 0 },
            Some(Chunk::default()),
            &mut chunk_storage,
        );
        assert!(
            chunk_storage
                .get_block_state(BlockPos { x: 0, y: 319, z: 0 })
                .is_some()
        );
        assert!(
            chunk_storage
                .get_block_state(BlockPos { x: 0, y: 320, z: 0 })
                .is_none()
        );
        assert!(
            chunk_storage
                .get_block_state(BlockPos { x: 0, y: 338, z: 0 })
                .is_none()
        );
        assert!(
            chunk_storage
                .get_block_state(BlockPos { x: 0, y: -64, z: 0 })
                .is_some()
        );
        assert!(
            chunk_storage
                .get_block_state(BlockPos { x: 0, y: -65, z: 0 })
                .is_none()
        );
    }
}
