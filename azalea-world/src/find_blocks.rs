use std::{cmp::Ordering, collections::BinaryHeap, iter::Peekable};

use azalea_block::BlockStates;
use azalea_core::position::{BlockPos, ChunkPos};

use crate::{Chunk, World, chunk::storage::ChunkStorage, iterators::ChunkIterator};

impl World {
    /// Find the coordinates of a block in the world.
    ///
    /// Note that this is sorted by `x+y+z` and not `x^2+y^2+z^2` for
    /// performance purposes.
    ///
    /// Also see [`Self::find_blocks`].
    ///
    /// ```
    /// # use azalea_registry::builtin::BlockKind;
    /// # fn example(position: azalea_core::position::Vec3, world: &azalea_world::World) {
    /// let pos = world.find_block(position, &BlockKind::Chest.into());
    /// # }
    /// ```
    pub fn find_block(
        &self,
        nearest_to: impl Into<BlockPos>,
        block_states: &BlockStates,
    ) -> Option<BlockPos> {
        self.find_blocks(nearest_to, block_states).next()
    }

    /// Find all the coordinates of a block in the world.
    ///
    /// This returns an iterator that yields the [`BlockPos`]s of blocks that
    /// are in the given block states, nearest first. It looks in the loaded
    /// chunks less than [`FindBlocks::MAX_CHUNK_DISTANCE`] chunks away.
    ///
    /// Note that this is sorted by `x+y+z` and not `x^2+y^2+z^2` for
    /// performance purposes. Blocks that are at an equal distance are not
    /// guaranteed to be returned in any specific order.
    pub fn find_blocks<'a>(
        &'a self,
        nearest_to: impl Into<BlockPos>,
        block_states: &'a BlockStates,
    ) -> FindBlocks<'a> {
        FindBlocks::new(nearest_to.into(), &self.chunks, block_states)
    }
}

/// The iterator of [`World::find_blocks`].
///
/// Chunks are searched whole, ring by ring around the start (rings of equal
/// Manhattan distance in chunks). A block that was found is only yielded once
/// no chunk that is still to be searched can hold a nearer one.
pub struct FindBlocks<'a> {
    nearest_to: BlockPos,
    start_chunk: ChunkPos,
    chunk_iterator: Peekable<ChunkIterator>,
    chunks: &'a ChunkStorage,
    block_states: &'a BlockStates,

    /// The blocks found in the chunks searched so far that weren't yielded
    /// yet, nearest on top.
    found: BinaryHeap<Found>,
}

/// A found block and its distance. Ordered by distance alone, reversed, so
/// the nearest is the greatest (on top of a max-heap).
#[derive(Clone, Copy, Debug)]
struct Found {
    distance: u32,
    pos: BlockPos,
}
impl PartialEq for Found {
    fn eq(&self, other: &Self) -> bool {
        self.distance == other.distance
    }
}
impl Eq for Found {}
impl PartialOrd for Found {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Found {
    fn cmp(&self, other: &Self) -> Ordering {
        other.distance.cmp(&self.distance)
    }
}

impl<'a> FindBlocks<'a> {
    /// Chunks this many chunks away (Manhattan distance) or more are not
    /// searched.
    pub const MAX_CHUNK_DISTANCE: u32 = 32;

    pub fn new(
        nearest_to: BlockPos,
        chunks: &'a ChunkStorage,
        block_states: &'a BlockStates,
    ) -> Self {
        let start_chunk: ChunkPos = (&nearest_to).into();
        Self {
            nearest_to,
            start_chunk,
            chunk_iterator: ChunkIterator::new(start_chunk, Self::MAX_CHUNK_DISTANCE).peekable(),
            chunks,
            block_states,

            found: BinaryHeap::new(),
        }
    }

    /// The least distance from `nearest_to` that a block in a chunk `ring`
    /// chunks away (Manhattan distance, or more) can have.
    ///
    /// The first chunk over on an axis starts where the start chunk ends:
    /// 1 to 16 blocks away, by where `nearest_to` is in its chunk. Every
    /// chunk after it on that axis is 16 more. The nearest chunk of a ring
    /// takes its first step on both axes (when it has two steps to take),
    /// since a first step is never more than 16.
    fn least_distance_in_ring(&self, ring: u32) -> u32 {
        // 1..=8: to the nearer edge of the start chunk, and one over it
        let first_step = |coord: i32| {
            let in_chunk = coord.rem_euclid(16) as u32;
            (in_chunk + 1).min(16 - in_chunk)
        };
        let (x, z) = (first_step(self.nearest_to.x), first_step(self.nearest_to.z));
        match ring {
            0 => 0,
            1 => x.min(z),
            _ => (ring - 2).saturating_mul(16).saturating_add(x + z),
        }
    }
}

impl Iterator for FindBlocks<'_> {
    type Item = BlockPos;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            // The chunk iterator goes ring by ring, so the next chunk's ring
            // is the nearest ring with chunks still to be searched.
            let Some(&chunk_pos) = self.chunk_iterator.peek() else {
                // every chunk was searched
                return self.found.pop().map(|found| found.pos);
            };
            // saturating: chunk positions wrap at the ends of i32
            let ring = chunk_pos
                .x
                .abs_diff(self.start_chunk.x)
                .saturating_add(chunk_pos.z.abs_diff(self.start_chunk.z));
            if let Some(nearest) = self.found.peek()
                && nearest.distance <= self.least_distance_in_ring(ring)
            {
                // nothing still to be searched is nearer
                return self.found.pop().map(|found| found.pos);
            }

            self.chunk_iterator.next();
            let Some(chunk) = self.chunks.get(&chunk_pos) else {
                // if the chunk isn't loaded then we skip it. we don't just
                // return since it *could* cause issues if there's a random
                // unloaded chunk and then more that are loaded. unlikely but
                // still something to consider, and it's not like this slows it
                // down much anyways.
                continue;
            };

            let nearest_to = self.nearest_to;
            let found = &mut self.found;
            find_blocks_in_chunk(
                self.block_states,
                chunk_pos,
                &chunk.read(),
                self.chunks.min_y(),
                |pos| {
                    found.push(Found {
                        distance: (nearest_to - pos).length_manhattan(),
                        pos,
                    });
                },
            );
        }
    }
}

/// An optimized function for finding the block positions in a chunk that match
/// the given block states.
///
/// This is used internally by [`World::find_block`] and
/// [`World::find_blocks`].
pub fn find_blocks_in_chunk(
    block_states: &BlockStates,
    chunk_pos: ChunkPos,
    chunk: &Chunk,
    min_y: i32,
    mut cb: impl FnMut(BlockPos),
) {
    for (section_index, section) in chunk.sections.iter().enumerate() {
        let mut emit = |i: usize| {
            let section_pos = section.states.pos_from_index(i);
            cb(BlockPos {
                x: chunk_pos.x * 16 + section_pos.x as i32,
                y: min_y + (section_index * 16) as i32 + section_pos.y as i32,
                z: chunk_pos.z * 16 + section_pos.z as i32,
            });
        };
        match (section.states.palette_entries(), section.states.storage()) {
            (Some(entries), Some(storage)) => {
                let mut matched = [false; 256];
                for (slot, id) in matched.iter_mut().zip(entries.iter()) {
                    *slot = block_states.contains(id);
                }
                let limit = entries.len().min(256);
                let Some(matched) = matched.get(..limit) else {
                    continue;
                };
                if !matched.iter().any(|&m| m) {
                    continue;
                }
                for i in 0..4096 {
                    let id = storage.get(i) as usize;
                    let hit = matched
                        .get(id)
                        .copied()
                        .unwrap_or_else(|| block_states.contains(&section.states.get_at_index(i)));
                    if hit {
                        emit(i);
                    }
                }
            }
            (Some(entries), None) => {
                if entries.first().is_some_and(|id| block_states.contains(id)) {
                    for i in 0..4096 {
                        emit(i);
                    }
                }
            }
            _ => {
                for i in 0..4096 {
                    if block_states.contains(&section.states.get_at_index(i)) {
                        emit(i);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use azalea_registry::builtin::BlockKind;

    use super::*;
    use crate::{Chunk, chunk::partial::PartialChunkStorage};

    #[test]
    fn find_block() {
        let mut world = World::default();

        let chunk_storage = &mut world.chunks;
        let mut partial_chunk_storage = PartialChunkStorage::default();

        // block at (17, 0, 0) and (0, 18, 0)

        partial_chunk_storage.set(
            &ChunkPos { x: 0, z: 0 },
            Some(Chunk::default()),
            chunk_storage,
        );
        partial_chunk_storage.set(
            &ChunkPos { x: 1, z: 0 },
            Some(Chunk::default()),
            chunk_storage,
        );

        chunk_storage.set_block_state(BlockPos { x: 17, y: 0, z: 0 }, BlockKind::Stone.into());
        chunk_storage.set_block_state(BlockPos { x: 0, y: 18, z: 0 }, BlockKind::Stone.into());

        let pos = world.find_block(BlockPos { x: 0, y: 0, z: 0 }, &BlockKind::Stone.into());
        assert_eq!(pos, Some(BlockPos { x: 17, y: 0, z: 0 }));
    }

    #[test]
    fn find_blocks() {
        let mut world = World::default();

        let chunk_storage = &mut world.chunks;
        let mut partial_chunk_storage = PartialChunkStorage::default();

        // must be ordered by distance already
        let mut positions = Vec::new();
        for x in 0..50 {
            positions.push(BlockPos::new(x, 0, 0));
        }

        for &pos in &positions {
            let chunk_pos = ChunkPos::from(pos);
            if !partial_chunk_storage.has(&chunk_pos) {
                partial_chunk_storage.set(&chunk_pos, Some(Chunk::default()), chunk_storage);
            }
            chunk_storage.set_block_state(pos, BlockKind::Stone.into());
        }

        let result = world
            .find_blocks(BlockPos { x: 0, y: 0, z: 0 }, &BlockKind::Stone.into())
            .collect::<Box<[_]>>();
        let positions = positions.into();
        assert_eq!(result, positions);
    }

    fn stone() -> BlockStates {
        BlockKind::Stone.into()
    }

    /// A world with the chunks at most `radius` chunks from `center` on both
    /// axes loaded.
    fn world_around(center: ChunkPos, radius: i32) -> (World, PartialChunkStorage) {
        let mut world = World::default();
        let mut partial = PartialChunkStorage::new(radius as u32 + 1);
        partial.update_view_center(center);
        for x in -radius..=radius {
            for z in -radius..=radius {
                partial.set(
                    &ChunkPos::new(center.x + x, center.z + z),
                    Some(Chunk::default()),
                    &mut world.chunks,
                );
            }
        }
        (world, partial)
    }

    /// The bound that decides when a found block may be yielded, against
    /// every chunk of the ring.
    #[test]
    fn least_distance_in_ring_is_the_nearest_block_of_the_ring() {
        let chunks = ChunkStorage::default();
        let states = stone();
        for (x, z) in [(0, 0), (15, 15), (7, 8), (-1, -16), (-9, 35), (16, 0)] {
            let nearest_to = BlockPos::new(x, 64, z);
            let find = FindBlocks::new(nearest_to, &chunks, &states);
            let start = ChunkPos::from(nearest_to);
            for ring in 0..6i32 {
                let mut least = u32::MAX;
                for dx in -ring..=ring {
                    for dz in [ring - dx.abs(), dx.abs() - ring] {
                        let chunk = ChunkPos::new(start.x + dx, start.z + dz);
                        // the block of the chunk that is nearest on each axis
                        let nearest_x = x.clamp(chunk.x * 16, chunk.x * 16 + 15);
                        let nearest_z = z.clamp(chunk.z * 16, chunk.z * 16 + 15);
                        least = least.min(x.abs_diff(nearest_x) + z.abs_diff(nearest_z));
                    }
                }
                assert_eq!(
                    find.least_distance_in_ring(ring as u32),
                    least,
                    "ring {ring} around ({x}, {z})"
                );
            }
            // no overflow for a ring that can't be
            assert_eq!(find.least_distance_in_ring(u32::MAX), u32::MAX);
        }
    }

    /// The blocks found so far used to be yielded all at once, sorted among
    /// themselves, as soon as the nearest of them was nearer than a bound
    /// that depended on which chunk happened to be searched last. A block of
    /// a chunk searched later could be nearer than one already yielded.
    #[test]
    fn find_blocks_yields_every_block_nearest_first() {
        // a small generator, so the test is the same every run
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut below = |n: u64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        for nearest_to in [
            BlockPos::new(0, 64, 0),
            BlockPos::new(15, -64, 15),
            BlockPos::new(-1, 319, -1),
            BlockPos::new(8, 100, 7),
            BlockPos::new(-200, 0, 345),
        ] {
            let center = ChunkPos::from(nearest_to);
            let (world, _partial) = world_around(center, 4);
            let mut placed = std::collections::HashSet::new();
            for _ in 0..400 {
                let pos = BlockPos::new(
                    center.x * 16 + below(9 * 16) as i32 - 4 * 16,
                    below(384) as i32 - 64,
                    center.z * 16 + below(9 * 16) as i32 - 4 * 16,
                );
                world.set_block_state(pos, BlockKind::Stone.into()).unwrap();
                placed.insert((pos.x, pos.y, pos.z));
            }
            // one far above in the start chunk, and nearer ones in the
            // chunks around it
            for pos in [nearest_to.up(50), nearest_to.north(17), nearest_to.east(33)] {
                if world
                    .set_block_state(pos, BlockKind::Stone.into())
                    .is_some()
                {
                    placed.insert((pos.x, pos.y, pos.z));
                }
            }

            let states = stone();
            let got: Vec<BlockPos> = world.find_blocks(nearest_to, &states).collect();
            let distance = |p: &BlockPos| (nearest_to - *p).length_manhattan();
            assert!(
                got.is_sorted_by_key(distance),
                "not nearest first around {nearest_to:?}: {:?}",
                got.iter().map(distance).collect::<Vec<_>>()
            );
            assert_eq!(got.len(), placed.len(), "around {nearest_to:?}");
            let got_set: std::collections::HashSet<_> =
                got.iter().map(|p| (p.x, p.y, p.z)).collect();
            assert_eq!(got_set, placed, "around {nearest_to:?}");

            // and the first one is the nearest of all
            let nearest = placed
                .iter()
                .map(|&(x, y, z)| distance(&BlockPos::new(x, y, z)))
                .min();
            assert_eq!(
                world.find_block(nearest_to, &states).map(|p| distance(&p)),
                nearest
            );
        }
    }

    /// A near block is yielded once no unsearched chunk can hold a nearer
    /// one: here, without searching past the chunks next to the start.
    #[test]
    fn find_block_does_not_wait_for_far_chunks() {
        let nearest_to = BlockPos::new(8, 64, 8);
        let (world, _partial) = world_around(ChunkPos::new(0, 0), 3);
        world
            .set_block_state(nearest_to.up(3), BlockKind::Stone.into())
            .unwrap();
        let states = stone();
        let mut find = world.find_blocks(nearest_to, &states);
        assert_eq!(find.next(), Some(nearest_to.up(3)));
        // only the start chunk was searched: the next ring is 8 blocks away
        assert_eq!(find.chunk_iterator.peek(), Some(&ChunkPos::new(1, 0)));
        assert_eq!(find.next(), None);
    }

    #[test]
    fn find_block_next_to_chunk_border() {
        let mut world = World::default();

        let chunk_storage = &mut world.chunks;
        let mut partial_chunk_storage = PartialChunkStorage::default();

        // block at (-1, 0, 0) and (15, 0, 0)

        partial_chunk_storage.set(
            &ChunkPos { x: -1, z: 0 },
            Some(Chunk::default()),
            chunk_storage,
        );
        partial_chunk_storage.set(
            &ChunkPos { x: 0, z: 0 },
            Some(Chunk::default()),
            chunk_storage,
        );

        chunk_storage.set_block_state(BlockPos { x: -1, y: 0, z: 0 }, BlockKind::Stone.into());
        chunk_storage.set_block_state(BlockPos { x: 15, y: 0, z: 0 }, BlockKind::Stone.into());

        let pos = world.find_block(BlockPos { x: 0, y: 0, z: 0 }, &BlockKind::Stone.into());
        assert_eq!(pos, Some(BlockPos { x: -1, y: 0, z: 0 }));
    }
}
