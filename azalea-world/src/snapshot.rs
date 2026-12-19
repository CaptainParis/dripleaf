//! A copy of the blocks near a point, as a [`World`] of its own. Physics
//! prediction steps on it without holding the live world's lock.
//!
//! [`World::snapshot`] copies whole chunk columns (every section) in a square
//! around a block. A read of a column outside the square returns nothing (air
//! to collisions, like an unloaded chunk) and is recorded
//! ([`Snapshot::read_outside`]). A reader that read nothing outside saw
//! exactly the blocks of the source world, whatever it read and why.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use azalea_block::BlockState;
use azalea_core::position::{BlockPos, ChunkBiomePos, ChunkBlockPos, ChunkPos};
use azalea_registry::data::Biome;
use parking_lot::RwLock;
use rustc_hash::FxHashMap;

use crate::{
    Chunk, ChunkStorage, World,
    chunk::{WorldBlockWrites, storage::ChunkStorageTrait, unowned_block_writes, y_in_world},
};

/// The chunk storage of a [`World::snapshot`]. It owns its chunks through
/// strong references, unlike
/// [`WeakChunkStorage`](crate::chunk::storage::WeakChunkStorage), and shares
/// none with the live world. It records a read of a column outside its square.
///
/// It is not `Clone`. Cloning a [`ChunkStorage`] that holds it makes a deep
/// copy of the chunks that shares the record, so a read outside on a clone
/// sets the flag of the [`Snapshot`] it came from.
#[derive(Debug)]
pub struct SnapshotChunkStorage {
    min_y: i32,
    height: u32,
    // hashed, not an `IntMap`: see `WeakChunkStorage::map`
    map: FxHashMap<ChunkPos, Arc<RwLock<Chunk>>>,
    writes: WorldBlockWrites,
    /// The copied square of columns (both corners included).
    square: (ChunkPos, ChunkPos),
    read_outside: Arc<AtomicBool>,
}

impl SnapshotChunkStorage {
    /// An empty storage of the given dimensions for the columns from `min`
    /// to `max` (both included).
    pub fn new(height: u32, min_y: i32, min: ChunkPos, max: ChunkPos) -> Self {
        Self {
            min_y,
            height,
            map: FxHashMap::default(),
            writes: WorldBlockWrites::new(),
            square: (min, max),
            read_outside: Arc::new(AtomicBool::new(false)),
        }
    }

    fn in_square(&self, pos: &ChunkPos) -> bool {
        square_contains(self.square, pos)
    }
}

/// Whether `pos` is in the square of columns from `min` to `max` (both
/// included).
fn square_contains((min, max): (ChunkPos, ChunkPos), pos: &ChunkPos) -> bool {
    (min.x..=max.x).contains(&pos.x) && (min.z..=max.z).contains(&pos.z)
}

impl ChunkStorageTrait for SnapshotChunkStorage {
    fn min_y(&self) -> i32 {
        self.min_y
    }
    fn height(&self) -> u32 {
        self.height
    }
    fn get(&self, pos: &ChunkPos) -> Option<Arc<RwLock<Chunk>>> {
        if !self.in_square(pos) {
            self.read_outside.store(true, Ordering::Relaxed);
            return None;
        }
        self.map.get(pos).cloned()
    }
    fn upsert(&mut self, pos: ChunkPos, mut chunk: Chunk) -> Arc<RwLock<Chunk>> {
        chunk.count_block_writes_in(self.writes.clone());
        // a new or replaced chunk changes blocks too
        self.writes.increment();
        let arc = Arc::new(RwLock::new(chunk));
        self.map.insert(pos, arc.clone());
        arc
    }
    fn chunks(&self) -> Box<[&ChunkPos]> {
        self.map.keys().collect::<Vec<_>>().into_boxed_slice()
    }
    fn clone_box(&self) -> Box<dyn ChunkStorageTrait> {
        // a deep copy of the chunks; the record of reads outside is shared
        let mut copy = Self::new(self.height, self.min_y, self.square.0, self.square.1);
        copy.read_outside = self.read_outside.clone();
        for (pos, chunk) in &self.map {
            let chunk = chunk.read();
            let _ = copy.upsert(*pos, copy_sections(&chunk));
        }
        Box::new(copy)
    }
    fn block_writes(&self) -> u64 {
        self.writes.get().wrapping_add(unowned_block_writes())
    }
    fn len(&self) -> usize {
        self.map.len()
    }
    fn get_block_state(&self, pos: BlockPos) -> Option<BlockState> {
        if !self.in_square(&ChunkPos::from(pos)) {
            self.read_outside.store(true, Ordering::Relaxed);
            return None;
        }
        let chunk = self.map.get(&ChunkPos::from(pos))?;
        chunk
            .read()
            .get_block_state(&ChunkBlockPos::from(pos), self.min_y)
    }
    fn set_block_state(&self, pos: BlockPos, state: BlockState) -> Option<BlockState> {
        if !y_in_world(pos.y, self.min_y, self.height) {
            return None;
        }
        if !self.in_square(&ChunkPos::from(pos)) {
            self.read_outside.store(true, Ordering::Relaxed);
            return None;
        }
        let chunk = self.map.get(&ChunkPos::from(pos))?;
        Some(
            chunk
                .write()
                .get_and_set_block_state(&ChunkBlockPos::from(pos), state, self.min_y),
        )
    }
    fn get_biome(&self, pos: BlockPos) -> Option<Biome> {
        if !self.in_square(&ChunkPos::from(pos)) {
            self.read_outside.store(true, Ordering::Relaxed);
            return None;
        }
        let chunk = self.map.get(&ChunkPos::from(pos))?;
        chunk.read().get_biome(ChunkBiomePos::from(pos), self.min_y)
    }
}

/// A chunk holding copies of `chunk`'s sections and nothing else (no
/// heightmaps, light or block entities: physics reads none of them).
fn copy_sections(chunk: &Chunk) -> Chunk {
    Chunk::from_sections(chunk.sections.clone())
}

/// Copy the column at `pos` of `from` into `to`, if it's loaded.
fn copy_column(from: &ChunkStorage, to: &mut SnapshotChunkStorage, pos: ChunkPos) {
    if let Some(chunk) = from.get(&pos) {
        let _ = to.upsert(pos, copy_sections(&chunk.read()));
    }
}

/// A [`World::snapshot`]: the copy, and whether a reader of it read a
/// column outside the copied square.
#[derive(Debug)]
pub struct Snapshot {
    pub world: World,
    read_outside: Arc<AtomicBool>,
}

impl Snapshot {
    /// Whether anything read a column outside the copied square since the
    /// snapshot was taken (or since the last [`Self::take_read_outside`]).
    /// If not, every block read was the source world's.
    pub fn read_outside(&self) -> bool {
        self.read_outside.load(Ordering::Relaxed)
    }
    /// [`Self::read_outside`], and start over.
    pub fn take_read_outside(&self) -> bool {
        self.read_outside.swap(false, Ordering::Relaxed)
    }
}

impl World {
    /// Copy the chunk columns at most `chunk_radius` chunks from `center`'s
    /// column, every section (columns not loaded here are not loaded in the
    /// copy). Entities and registries are not copied. The copy reads as
    /// `self` in its square; a read of a column outside it reads as unloaded
    /// and sets [`Snapshot::read_outside`].
    pub fn snapshot(&self, center: BlockPos, chunk_radius: u32) -> Snapshot {
        let c = ChunkPos::from(center);
        // a radius past i32 is every column (`as i32` made it negative, and
        // the square empty)
        let r = i32::try_from(chunk_radius).unwrap_or(i32::MAX);
        let min = ChunkPos::new(c.x.saturating_sub(r), c.z.saturating_sub(r));
        let max = ChunkPos::new(c.x.saturating_add(r), c.z.saturating_add(r));
        let mut storage =
            SnapshotChunkStorage::new(self.chunks.height(), self.chunks.min_y(), min, max);
        // Walk the square, or the loaded columns when there are fewer of
        // them: the square of a huge radius has up to 2^64 columns.
        let columns = (u64::from(max.x.abs_diff(min.x)) + 1)
            .saturating_mul(u64::from(max.z.abs_diff(min.z)) + 1);
        if columns <= self.chunks.len() as u64 {
            for x in min.x..=max.x {
                for z in min.z..=max.z {
                    copy_column(&self.chunks, &mut storage, ChunkPos::new(x, z));
                }
            }
        } else {
            for pos in self.chunks.chunks() {
                if square_contains((min, max), pos) {
                    copy_column(&self.chunks, &mut storage, *pos);
                }
            }
        }
        let read_outside = storage.read_outside.clone();
        Snapshot {
            world: World::from(ChunkStorage::new_with(Box::new(storage))),
            read_outside,
        }
    }
}

#[cfg(test)]
mod tests {
    use azalea_block::BlockState;
    use azalea_registry::builtin::BlockKind;

    use super::*;
    use crate::PartialChunkStorage;

    fn live() -> (World, PartialChunkStorage) {
        let mut world = World::default();
        let mut partial = PartialChunkStorage::new(8);
        for x in -2..=2 {
            for z in -2..=2 {
                partial.set(
                    &ChunkPos::new(x, z),
                    Some(Chunk::default()),
                    &mut world.chunks,
                );
            }
        }
        (world, partial)
    }

    fn stone() -> BlockState {
        BlockKind::Stone.into()
    }

    #[test]
    fn reads_as_live_in_its_square_and_records_reads_outside() {
        let (world, _partial) = live();
        let center = BlockPos::new(3, 70, -5);
        for (pos, inside) in [
            (BlockPos::new(3, 70, -5), true),
            (BlockPos::new(-16, -64, -32), true),
            (BlockPos::new(31, 319, 15), true),
            (BlockPos::new(32, 70, -5), false),
            (BlockPos::new(3, 70, 16), false),
        ] {
            world.set_block_state(pos, stone());
            let snap = world.snapshot(center, 1);
            assert!(!snap.read_outside());
            let want = if inside { Some(stone()) } else { None };
            assert_eq!(snap.world.get_block_state(pos), want, "{pos:?}");
            assert_eq!(snap.read_outside(), !inside, "{pos:?}");
            assert_eq!(snap.take_read_outside(), !inside);
            assert!(!snap.read_outside());
            assert_eq!(world.get_block_state(pos), Some(stone()));
        }
    }

    #[test]
    fn an_unloaded_column_in_the_square_is_not_a_read_outside() {
        let (world, _partial) = live();
        // the square around chunk (2, 0) reaches x 3, which isn't loaded
        let edge = world.snapshot(BlockPos::new(2 * 16, 64, 0), 1);
        assert_eq!(edge.world.chunks.chunks().len(), 6);
        assert_eq!(
            edge.world.get_block_state(BlockPos::new(3 * 16, 64, 0)),
            None
        );
        assert!(!edge.read_outside());
    }

    /// `chunk_radius as i32` was negative for a radius past `i32::MAX`,
    /// which made the square empty. And a square that large can't be walked
    /// column by column.
    #[test]
    fn a_huge_radius_copies_every_loaded_column() {
        let (world, _partial) = live();
        let pos = BlockPos::new(-20, 64, 20);
        world.set_block_state(pos, stone());
        for radius in [u32::MAX, i32::MAX as u32 + 1, i32::MAX as u32, 1 << 20] {
            let snap = world.snapshot(BlockPos::new(3, 70, -5), radius);
            assert_eq!(snap.world.chunks.len(), 25, "radius {radius}");
            assert_eq!(snap.world.get_block_state(pos), Some(stone()));
            assert!(!snap.read_outside());
        }
        // a small square in a world with more columns than it has
        let snap = world.snapshot(BlockPos::new(3, 70, -5), 1);
        assert_eq!(snap.world.chunks.len(), 9);
        // radius 0 is the center's column
        let snap = world.snapshot(pos, 0);
        assert_eq!(snap.world.chunks.len(), 1);
        assert_eq!(snap.world.get_block_state(pos), Some(stone()));
    }

    /// A column put in a storage changes blocks, so it moves the count a
    /// reader compares to know whether any block changed.
    #[test]
    fn upsert_moves_the_block_write_count() {
        let mut storage =
            SnapshotChunkStorage::new(384, -64, ChunkPos::new(-1, -1), ChunkPos::new(1, 1));
        let before = storage.block_writes();
        let _ = storage.upsert(ChunkPos::new(0, 0), Chunk::default());
        // the count includes the process's unowned writes, which other
        // tests move: it only ever grows
        let after_first = storage.block_writes();
        assert!(after_first > before);
        let _ = storage.upsert(ChunkPos::new(0, 0), Chunk::default());
        assert!(storage.block_writes() > after_first);
    }

    #[test]
    fn a_copy_not_a_view() {
        let (world, _partial) = live();
        let pos = BlockPos::new(1, 64, 1);
        world.set_block_state(pos, stone());
        let snap = world.snapshot(pos, 1);
        let live_writes = world.chunks.block_writes();
        world.set_block_state(pos, BlockState::AIR);
        assert_eq!(snap.world.get_block_state(pos), Some(stone()));
        // a write to the copy is counted in the copy only
        let live_writes = world.chunks.block_writes().max(live_writes);
        snap.world.set_block_state(pos, BlockState::AIR);
        assert_eq!(world.chunks.block_writes(), live_writes);
        let cloned = snap.world.chunks.clone();
        snap.world.set_block_state(pos, stone());
        assert_eq!(cloned.get_block_state(pos), Some(BlockState::AIR));
        // ... that records a read outside where the snapshot sees it
        assert!(!snap.read_outside());
        assert_eq!(cloned.get_block_state(BlockPos::new(64, 64, 0)), None);
        assert!(snap.take_read_outside());
    }
}
