//! Block reads over a small area with the chunks' locks taken once.
//!
//! [`ChunkStorage::get_block_state`] finds the chunk, locks it, reads one
//! block and unlocks it. A collision walk or a fluid check reads tens of
//! blocks of the same one to four chunks, so [`ChunkWindow`] finds those
//! chunks once and [`WindowBlocks`] holds their read locks while the blocks
//! are read.
//!
//! # Locks
//!
//! The order is the world's lock, then chunk locks, as everywhere else. The
//! chunks of a window are locked in one order (by `x`, then `z`), so two
//! windows can't wait for each other. Nothing takes a chunk's lock and then
//! waits for another lock while it has it.
//!
//! While a [`WindowBlocks`] is alive, its thread must read blocks through it
//! and not through the storage: a second read lock on a chunk that this
//! thread has locked can wait behind a writer that waits for the first, and
//! then neither ends. For the same reason a `WindowBlocks` lives for one
//! walk or loop of this crate and never while code of a caller runs.

use std::sync::Arc;

use azalea_block::{BlockState, fluid_state::FluidState};
use azalea_core::position::{BlockPos, ChunkBlockPos, ChunkPos};
use azalea_world::{Chunk, ChunkStorage, World};
use parking_lot::{RwLock, RwLockReadGuard};

/// The most chunks along `x` or `z` that a window holds. An area of at most
/// 17 blocks across is inside 2 chunks, which is every collision box of a
/// move of up to about 13 blocks a tick.
const SPAN: i32 = 2;
const SLOTS: usize = (SPAN * SPAN) as usize;

/// Something that blocks are read from: the world, or the part of it that a
/// [`WindowBlocks`] has locked.
pub(crate) trait BlockSource {
    /// The block at `pos`, as [`World::get_block_state`]: `None` outside the
    /// world's height or in a chunk that isn't loaded.
    fn block_state(&self, pos: BlockPos) -> Option<BlockState>;

    /// As [`World::get_fluid_state`].
    fn fluid_state(&self, pos: BlockPos) -> Option<FluidState> {
        self.block_state(pos).map(FluidState::from)
    }
}

impl BlockSource for World {
    fn block_state(&self, pos: BlockPos) -> Option<BlockState> {
        self.get_block_state(pos)
    }
}

/// The chunks of a block area, found once.
///
/// An area over more than [`SPAN`] chunks along `x` or `z`, or an empty one,
/// gives a window without chunks: its reads go to the storage one by one.
pub(crate) struct ChunkWindow {
    /// The chunk of the first slot.
    min: ChunkPos,
    /// How many chunks the window has along `x` and `z`: both 0, or both 1
    /// to [`SPAN`].
    size_x: u32,
    size_z: u32,
    /// The chunk at `(min.x + dx, min.z + dz)` is at `dx * SPAN + dz`: by
    /// `x`, then `z`. `None` if it isn't loaded.
    chunks: [Option<Arc<RwLock<Chunk>>>; SLOTS],
}

impl ChunkWindow {
    /// The chunks of the blocks from `min` to `max` (both included; `y` is
    /// not looked at).
    pub(crate) fn new(storage: &ChunkStorage, min: BlockPos, max: BlockPos) -> Self {
        let (min, max) = (ChunkPos::from(min), ChunkPos::from(max));
        let size_x = i64::from(max.x) - i64::from(min.x) + 1;
        let size_z = i64::from(max.z) - i64::from(min.z) + 1;
        let fits = |size: i64| (1..=i64::from(SPAN)).contains(&size);
        if !fits(size_x) || !fits(size_z) {
            return Self {
                min,
                size_x: 0,
                size_z: 0,
                chunks: [const { None }; SLOTS],
            };
        }
        let (size_x, size_z) = (size_x as i32, size_z as i32);
        Self {
            min,
            size_x: size_x as u32,
            size_z: size_z as u32,
            chunks: std::array::from_fn(|slot| {
                // network-safe: SPAN is the constant 2
                let (dx, dz) = (slot as i32 / SPAN, slot as i32 % SPAN);
                if dx < size_x && dz < size_z {
                    // chunk positions are block positions over 16: no overflow
                    storage.get(&ChunkPos::new(min.x + dx, min.z + dz))
                } else {
                    None
                }
            }),
        }
    }

    /// Lock the window's chunks for reading, in slot order. `storage` is the
    /// one given to [`Self::new`].
    pub(crate) fn read<'a>(&'a self, storage: &'a ChunkStorage) -> WindowBlocks<'a> {
        WindowBlocks {
            storage,
            min_y: storage.min_y(),
            min: self.min,
            size_x: self.size_x,
            size_z: self.size_z,
            chunks: self
                .chunks
                .each_ref()
                .map(|chunk| chunk.as_deref().map(RwLock::read)),
        }
    }
}

/// The read locks of a [`ChunkWindow`]'s chunks: see the module's
/// documentation for what may run while one is alive.
pub(crate) struct WindowBlocks<'a> {
    storage: &'a ChunkStorage,
    min_y: i32,
    min: ChunkPos,
    size_x: u32,
    size_z: u32,
    chunks: [Option<RwLockReadGuard<'a, Chunk>>; SLOTS],
}

impl BlockSource for WindowBlocks<'_> {
    /// What the storage's `get_block_state` returns for `pos`. In the window
    /// it is read from the locked chunk. Outside (which is every read of a
    /// window without chunks) the storage is asked, and that chunk isn't one
    /// this window has locked.
    fn block_state(&self, pos: BlockPos) -> Option<BlockState> {
        let chunk_pos = ChunkPos::from(pos);
        // a chunk before `min` wraps to a large number
        let dx = chunk_pos.x.wrapping_sub(self.min.x) as u32;
        let dz = chunk_pos.z.wrapping_sub(self.min.z) as u32;
        if dx >= self.size_x || dz >= self.size_z {
            return self.storage.get_block_state(pos);
        }
        let slot = dx as usize * SPAN as usize + dz as usize;
        // `None` twice: no such slot (there always is one), or the chunk
        // isn't loaded
        let chunk = self.chunks.get(slot)?.as_ref()?;
        chunk.get_block_state(&ChunkBlockPos::from(pos), self.min_y)
    }
}
