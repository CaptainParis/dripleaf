use std::{
    array,
    cell::{RefCell, UnsafeCell},
    fmt::Debug,
    mem,
    sync::Arc,
};

use azalea_block::{
    BlockState,
    properties::{self, SlabKind, StairShape},
};
use azalea_core::{
    bitset::FastFixedBitSet,
    position::{BlockPos, ChunkPos, ChunkSectionBlockPos},
};
use azalea_physics::collision::BlockWithShape;
use azalea_registry::builtin::BlockKind;
use azalea_world::{Section, World, palette::PalettedContainer};
use parking_lot::RwLock;
use rustc_hash::FxHashMap;

use super::{
    mining::{MiningCache, is_water_plant},
    positions::RelBlockPos,
};
use crate::pathfinder::positions::SmallChunkSectionPos;

const MAX_VIEW_DISTANCE: usize = 32;

/// An efficient representation of the world used for the pathfinder.
pub struct CachedWorld {
    /// The origin that the [`RelBlockPos`] types will be relative to.
    ///
    /// This is for an optimization that reduces the size of the block positions
    /// that are used by the pathfinder.
    origin: BlockPos,

    min_y: i32,
    /// The first y above the world.
    end_y: i32,
    world_lock: Arc<RwLock<World>>,

    /// Whether this world is for a check of a few nodes (see
    /// [`Self::for_short_check`]) instead of a whole search.
    short_check: bool,
    /// The sections read from the live world so far. Only a
    /// [`Self::for_short_check`] world records them.
    section_reads: RefCell<SectionReads>,

    // we use the bounded cache by default and then switch if it gets too big
    bounded_chunk_cache: RefCell<Option<BoundedChunkCacheArray>>,
    unbounded_chunk_cache: RefCell<FxHashMap<ChunkPos, CachedChunk>>,

    cached_blocks: UnsafeCell<Option<Box<CachedSections>>>,

    #[allow(clippy::type_complexity)]
    cached_mining_costs: UnsafeCell<Option<Box<[(RelBlockPos, f32)]>>>,
}

// we store `PalettedContainer`s instead of `Chunk`s or `Section`s because it
// doesn't contain any unnecessary data like heightmaps or biomes.
type CachedChunk = Box<[Option<PalettedContainer<BlockState>>]>;
type BoundedChunkCacheArray = Box<[(ChunkPos, CachedChunk); MAX_VIEW_DISTANCE * MAX_VIEW_DISTANCE]>;

pub struct CachedSections {
    /// A slot for each section position modulo 16 on every axis, or no slots
    /// at all ([`Self::without_fast_sections`]): every section is then in
    /// [`Self::fallback_sections`].
    pub fast_sections: Box<[Option<CachedSection>]>,
    pub fallback_sections: FxHashMap<(i32, i32, i32), CachedSection>,
}

const FAST_SECTIONS_CACHE_SIZE: usize = 16 * 16 * 16;
fn fast_section_idx(pos: SmallChunkSectionPos) -> usize {
    (pos.y as usize % 16) + (pos.x as usize % 16) * 16 + (pos.z as usize % 16) * 16 * 16
}

impl CachedSections {
    pub fn get_mut(&mut self, pos: SmallChunkSectionPos) -> Option<&mut CachedSection> {
        let idx = fast_section_idx(pos);

        if let Some(Some(fast_item)) = self.fast_sections.get_mut(idx)
            && fast_item.pos == pos
        {
            return Some(fast_item);
        }

        if let Some(item) = self.fallback_sections.get_mut(&(pos.x, pos.y, pos.z)) {
            return Some(item);
        }

        None
    }

    #[inline]
    pub fn insert(&mut self, section: CachedSection) {
        let idx = fast_section_idx(section.pos);

        if let Some(item @ None) = self.fast_sections.get_mut(idx) {
            *item = Some(section);
            return;
        }

        self.fallback_sections
            .insert((section.pos.x, section.pos.y, section.pos.z), section);
    }
}
impl CachedSections {
    /// Sections for a check that reads a few of them: without the 4096
    /// slots (96 KiB), which only pay off over a whole search.
    pub fn without_fast_sections() -> Self {
        Self {
            fast_sections: Box::default(),
            fallback_sections: Default::default(),
        }
    }
}
impl Default for CachedSections {
    fn default() -> Self {
        Self {
            fast_sections: (0..FAST_SECTIONS_CACHE_SIZE).map(|_| None).collect(),
            fallback_sections: Default::default(),
        }
    }
}

const FLAG_PASSABLE: u8 = 1 << 0;
const FLAG_SOLID: u8 = 1 << 1;
const FLAG_STANDABLE: u8 = 1 << 2;
const FLAG_WATER: u8 = 1 << 3;

/// Compact representation of a cached section's 4 boolean layers.
///
/// Values `0..=15` store a 4-bit uniform mask (every block in the section
/// shares those flags), avoiding a 2 KiB [`SectionBitsets`] heap allocation.
/// `Mixed` uses the boxed bitsets. Leaving 239 niches preserves the 24-byte
/// size of `Option<CachedSection>`.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum SectionDataKind {
    U0 = 0,
    U1 = 1,
    U2 = 2,
    U3 = 3,
    U4 = 4,
    U5 = 5,
    U6 = 6,
    U7 = 7,
    U8 = 8,
    U9 = 9,
    U10 = 10,
    U11 = 11,
    U12 = 12,
    U13 = 13,
    U14 = 14,
    U15 = 15,
    Mixed = 16,
}

impl SectionDataKind {
    const fn from_uniform_mask(mask: u8) -> Self {
        match mask & 0x0f {
            0 => Self::U0,
            1 => Self::U1,
            2 => Self::U2,
            3 => Self::U3,
            4 => Self::U4,
            5 => Self::U5,
            6 => Self::U6,
            7 => Self::U7,
            8 => Self::U8,
            9 => Self::U9,
            10 => Self::U10,
            11 => Self::U11,
            12 => Self::U12,
            13 => Self::U13,
            14 => Self::U14,
            _ => Self::U15,
        }
    }

    #[inline]
    const fn uniform_mask(self) -> Option<u8> {
        let v = self as u8;
        if v < 16 { Some(v) } else { None }
    }
}

pub struct CachedSection {
    pub pos: SmallChunkSectionPos,
    kind: SectionDataKind,
    bitsets: Option<Box<SectionBitsets>>,
}

impl CachedSection {
    #[inline]
    fn has_flag(&self, flag: u8, index: usize) -> bool {
        if let Some(mask) = self.kind.uniform_mask() {
            return (mask & flag) != 0;
        }
        let Some(bitsets) = &self.bitsets else {
            return false;
        };
        match flag {
            FLAG_PASSABLE => bitsets.passable.index(index),
            FLAG_SOLID => bitsets.solid.index(index),
            FLAG_STANDABLE => bitsets.standable.index(index),
            FLAG_WATER => bitsets.water.index(index),
            _ => false,
        }
    }
}

impl Debug for CachedSection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedSection")
            .field("pos", &self.pos)
            .finish()
    }
}

#[derive(Default, PartialEq)]
pub struct SectionBitsets {
    /// Blocks that we can fully pass through (like air).
    pub passable: FastFixedBitSet<4096>,
    /// Blocks that we can stand on and do parkour from.
    pub solid: FastFixedBitSet<4096>,
    /// Blocks that we can stand on but might not be able to parkour from.
    pub standable: FastFixedBitSet<4096>,
    /// Water source blocks.
    pub water: FastFixedBitSet<4096>,
}

impl SectionBitsets {
    /// The bitsets of a section's blocks.
    #[cfg(test)]
    fn of(section: &PalettedContainer<BlockState>) -> Self {
        // A section of a single block state (all air above the ground, all
        // stone or deepslate below it) has no storage: every block is the
        // palette's one entry.
        if let (None, Some(&[block_state])) = (section.storage(), section.palette_entries()) {
            return Self::of_one_block_state(block_state);
        }
        Self::of_each_block(section)
    }

    /// The bitsets of a section where every block is `block_state`: the same
    /// as [`Self::of_each_block`] gives for it, without the 4096 lookups.
    #[cfg(test)]
    fn of_one_block_state(block_state: BlockState) -> Self {
        static EVERY_BLOCK: std::sync::LazyLock<FastFixedBitSet<4096>> =
            std::sync::LazyLock::new(|| {
                let mut every_block = FastFixedBitSet::new();
                for i in 0..4096 {
                    every_block.set(i);
                }
                every_block
            });
        let every_block_if = |flag: bool| {
            if flag {
                EVERY_BLOCK.clone()
            } else {
                FastFixedBitSet::new()
            }
        };

        let [passable, solid, standable, water] = block_state_flags(block_state);
        Self {
            passable: every_block_if(passable),
            solid: every_block_if(solid),
            standable: every_block_if(standable),
            water: every_block_if(water),
        }
    }

    /// The bitsets of a section, from the flags of each of its 4096 blocks.
    fn of_each_block(section: &PalettedContainer<BlockState>) -> Self {
        let mut bitsets = SectionBitsets::default();
        let mut set_flags = |i: usize, [passable, solid, standable, water]: [bool; 4]| {
            if passable {
                bitsets.passable.set(i);
            }
            if solid {
                bitsets.solid.set(i);
            }
            if standable {
                bitsets.standable.set(i);
            }
            if water {
                bitsets.water.set(i);
            }
        };

        if let Some(entries) = section.palette_entries() {
            let mut entry_flags = [[false; 4]; 256];
            for (i, entry) in entries.iter().take(256).enumerate() {
                entry_flags[i] = block_state_flags(*entry);
            }
            let default_flags = block_state_flags(BlockState::default());
            let storage = section.storage();
            for i in 0..4096 {
                let entry_index = storage.map_or(0, |storage| storage.get(i) as usize);
                let flags = if entry_index < entries.len() {
                    if entry_index < entry_flags.len() {
                        entry_flags[entry_index]
                    } else {
                        block_state_flags(entries[entry_index])
                    }
                } else {
                    default_flags
                };
                set_flags(i, flags);
            }
        } else {
            for i in 0..4096 {
                set_flags(i, block_state_flags(section.get_at_index(i)));
            }
        }
        bitsets
    }
}

/// What the pathfinder keeps of a block state, in the order of the fields of
/// [`SectionBitsets`]: passable, solid, standable, water.
fn block_state_flags(block_state: BlockState) -> [bool; 4] {
    [
        is_block_state_passable(block_state),
        is_block_state_solid(block_state),
        is_block_state_standable(block_state),
        is_block_state_water(block_state),
    ]
}

/// The sections that a [`CachedWorld::for_short_check`] world read from the
/// live world, each with the block version it had
/// ([`Section::block_version`]), or `None` if it wasn't loaded.
///
/// Every answer such a world gives is computed from these sections (and the
/// world's lowest y) alone. So while [`Self::are_current`] holds, a new world
/// asked the same questions reads the same sections, finds the same blocks in
/// them and gives the same answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SectionReads {
    min_y: i32,
    reads: Vec<(SmallChunkSectionPos, Option<u64>)>,
    /// More sections were read than are kept, so the reads say nothing.
    incomplete: bool,
}

impl SectionReads {
    /// The most sections kept. A check of a few nodes reads the sections
    /// around them; one that reads more (a long fall to look down) isn't
    /// worth comparing section by section.
    const MAX_SECTIONS: usize = 128;

    fn record(&mut self, section_pos: SmallChunkSectionPos, block_version: Option<u64>) {
        let read = (section_pos, block_version);
        // a loaded section is read once and cached after that, but one that
        // isn't loaded is read from the world every time it's asked for
        if self.incomplete || self.reads.contains(&read) {
            return;
        }
        if self.reads.len() == Self::MAX_SECTIONS {
            self.incomplete = true;
            return;
        }
        self.reads.push(read);
    }

    /// Whether every section that was read is the way it was: still not
    /// loaded, or loaded with the same block version, which means the same
    /// blocks (a block write through [`Chunk`] or [`Section`] changes the
    /// version, and a chunk that is replaced has new sections with versions
    /// of their own).
    ///
    /// [`Chunk`]: azalea_world::Chunk
    pub fn are_current(&self, world: &World) -> bool {
        !self.incomplete
            && world.chunks.min_y() == self.min_y
            && self.reads.iter().all(|&(section_pos, block_version)| {
                let live_block_version = section_slot(section_pos, self.min_y).and_then(|slot| {
                    with_live_section(world, slot, |section, _| section.block_version())
                });
                live_block_version == block_version
            })
    }
}

/// Where a section is kept: its chunk, and its index in the chunk's sections.
/// `None` for a section below the world.
fn section_slot(section_pos: SmallChunkSectionPos, min_y: i32) -> Option<(ChunkPos, usize)> {
    if section_pos.y * 16 < min_y {
        // y position is out of bounds
        return None;
    }
    let section_index = azalea_world::chunk::section_index(section_pos.y * 16, min_y) as usize;
    Some((ChunkPos::from(section_pos), section_index))
}

/// Read a section of the world as it is now. `f` also gets the number of
/// sections of the chunk. `None` if the chunk isn't loaded or has no such
/// section.
fn with_live_section<T>(
    world: &World,
    (chunk_pos, section_index): (ChunkPos, usize),
    f: impl FnOnce(&Section, usize) -> T,
) -> Option<T> {
    let chunk = world.chunks.get(&chunk_pos)?;
    let chunk = chunk.read();
    let section = chunk.sections.get(section_index)?;
    Some(f(section, chunk.sections.len()))
}

impl CachedWorld {
    pub fn new(world_lock: Arc<RwLock<World>>, origin: BlockPos) -> Self {
        let (min_y, height) = {
            let world = world_lock.read();
            (world.chunks.min_y(), world.chunks.height())
        };
        Self {
            origin,
            min_y,
            end_y: min_y.saturating_add_unsigned(height),
            world_lock,
            short_check: false,
            section_reads: RefCell::new(SectionReads {
                min_y,
                ..Default::default()
            }),
            bounded_chunk_cache: RefCell::new(None),
            unbounded_chunk_cache: Default::default(),
            cached_blocks: UnsafeCell::new(None),
            cached_mining_costs: UnsafeCell::new(None),
        }
    }

    /// A world for a check of a few nodes, like the obstruction check of the
    /// path being executed, which is made every tick.
    ///
    /// It gives the same answers as a world from [`Self::new`]. It doesn't
    /// allocate the tables that only pay off over a whole search (the mining
    /// costs by position, and the slots of the chunk and section caches),
    /// and it records the sections it reads, see [`Self::section_reads`].
    pub fn for_short_check(world_lock: Arc<RwLock<World>>, origin: BlockPos) -> Self {
        Self {
            short_check: true,
            ..Self::new(world_lock, origin)
        }
    }

    /// The sections that this world read so far. For a world that isn't
    /// from [`Self::for_short_check`], they are never
    /// [current](SectionReads::are_current).
    pub fn section_reads(&self) -> SectionReads {
        if !self.short_check {
            return SectionReads {
                incomplete: true,
                ..Default::default()
            };
        }
        self.section_reads.borrow().clone()
    }

    // ```
    // fn get_block_state(&self, pos: BlockPos) -> Option<BlockState> {
    //     self.with_section(ChunkSectionPos::from(pos), |section| {
    //         let state = section.get(pos.x as usize, pos.y as usize, pos.z as usize);
    //         BlockState::try_from(state).unwrap_or(BlockState::AIR)
    //     })
    // }
    // ```

    fn with_section<T>(
        &self,
        section_pos: SmallChunkSectionPos,
        f: impl FnOnce(&azalea_world::palette::PalettedContainer<BlockState>) -> T,
    ) -> Option<T> {
        let (chunk_pos, section_index) = section_slot(section_pos, self.min_y)?;

        let mut unbounded_chunk_cache = self.unbounded_chunk_cache.borrow_mut();
        let mut bounded_chunk_cache = self.bounded_chunk_cache.borrow_mut();
        // a short check reads a few chunks: they go in the map, without the
        // array of slots
        let uses_bounded_cache = |unbounded_chunk_cache: &FxHashMap<_, _>| {
            !self.short_check && unbounded_chunk_cache.is_empty()
        };
        let mut cache_idx = 0;
        if uses_bounded_cache(&unbounded_chunk_cache) {
            let bounded = bounded_chunk_cache.get_or_insert_with(|| {
                Box::new(array::from_fn(|_| {
                    (ChunkPos::new(i32::MAX, i32::MAX), Default::default())
                }))
            });
            const D: i32 = MAX_VIEW_DISTANCE as i32;
            let cache_x = i32::rem_euclid(chunk_pos.x, D) * D;
            let cache_z = i32::rem_euclid(chunk_pos.z, D);
            cache_idx = (cache_x + cache_z) as usize;

            if !bounded[cache_idx].1.is_empty() {
                if bounded[cache_idx].0 != chunk_pos {
                    for (moving_chunk_pos, moving_chunk) in bounded.iter_mut() {
                        if !moving_chunk.is_empty() {
                            unbounded_chunk_cache
                                .insert(*moving_chunk_pos, mem::take(moving_chunk));
                        }
                    }
                } else {
                    let sections = &bounded[cache_idx].1;
                    if section_index >= sections.len() {
                        return None;
                    }
                    if let Some(section) = &sections[section_index] {
                        return Some(f(section));
                    }
                }
            }
        } else if let Some(sections) = unbounded_chunk_cache.get(&chunk_pos) {
            if section_index >= sections.len() {
                return None;
            }
            if let Some(section) = &sections[section_index] {
                return Some(f(section));
            }
        }

        let live_section = with_live_section(
            &self.world_lock.read(),
            (chunk_pos, section_index),
            // the version is read under the same chunk lock as the blocks, so
            // it is the version of these blocks
            |section, sections_len| {
                (
                    section.states().clone(),
                    section.block_version(),
                    sections_len,
                )
            },
        );
        if self.short_check {
            let block_version = live_section
                .as_ref()
                .map(|&(_, block_version, _)| block_version);
            self.section_reads
                .borrow_mut()
                .record(section_pos, block_version);
        }
        let (section, _, sections_len) = live_section?;

        let r = f(&section);

        if uses_bounded_cache(&unbounded_chunk_cache) {
            let bounded = bounded_chunk_cache.as_mut().unwrap();
            if bounded[cache_idx].1.is_empty() {
                bounded[cache_idx].0 = chunk_pos;
                bounded[cache_idx].1 = (0..sections_len).map(|_| None).collect();
            }
            bounded[cache_idx].1[section_index] = Some(section);
        } else {
            let sections = unbounded_chunk_cache
                .entry(chunk_pos)
                .or_insert_with(|| (0..sections_len).map(|_| None).collect());
            if section_index < sections.len() {
                sections[section_index] = Some(section);
            }
        }

        Some(r)
    }

    fn calculate_bitsets_for_section(
        &self,
        section_pos: SmallChunkSectionPos,
    ) -> Option<CachedSection> {
        enum ComputedSection {
            Uniform(u8),
            Mixed(Box<SectionBitsets>),
        }

        let computed = self.with_section(section_pos, |section| {
            if let (None, Some(&[block_state])) = (section.storage(), section.palette_entries()) {
                let [passable, solid, standable, water] = block_state_flags(block_state);
                let mask = (u8::from(passable) * FLAG_PASSABLE)
                    | (u8::from(solid) * FLAG_SOLID)
                    | (u8::from(standable) * FLAG_STANDABLE)
                    | (u8::from(water) * FLAG_WATER);
                ComputedSection::Uniform(mask)
            } else {
                ComputedSection::Mixed(Box::new(SectionBitsets::of_each_block(section)))
            }
        })?;

        Some(match computed {
            ComputedSection::Uniform(mask) => CachedSection {
                pos: section_pos,
                kind: SectionDataKind::from_uniform_mask(mask),
                bitsets: None,
            },
            ComputedSection::Mixed(bitsets) => CachedSection {
                pos: section_pos,
                kind: SectionDataKind::Mixed,
                bitsets: Some(bitsets),
            },
        })
    }

    #[inline]
    fn get_or_cache_section(&self, section_pos: SmallChunkSectionPos) -> &CachedSection {
        // SAFETY: we're only accessing this from one thread, and we never hold
        // multiple mutable references simultaneously; the returned reference is
        // valid while `cached_blocks` is not mutated further in the caller.
        let cached_blocks = unsafe { &mut *self.cached_blocks.get() };
        let cached_blocks = cached_blocks.get_or_insert_with(|| {
            Box::new(if self.short_check {
                CachedSections::without_fast_sections()
            } else {
                CachedSections::default()
            })
        });
        // Check first using raw pointer/re-lookup pattern? Look at get_mut
        // lifetime constraint: if present, return directly; else insert then
        // return via get_mut.
        if let Some(cached) = cached_blocks.get_mut(section_pos) {
            // Reborrow through raw pointer so the else branch can mutate
            // `cached_blocks`.
            return unsafe { &*(cached as *const CachedSection) };
        }

        let cached = self
            .calculate_bitsets_for_section(section_pos)
            .unwrap_or(CachedSection {
                pos: section_pos,
                kind: SectionDataKind::U0,
                bitsets: None,
            });
        cached_blocks.insert(cached);
        // SAFETY: just inserted at `section_pos`, no aliasing mutable borrows
        // remain
        cached_blocks
            .get_mut(section_pos)
            .expect("section was just inserted")
    }

    fn check_bitset_for_block(&self, pos: BlockPos, flag: u8) -> bool {
        let section_pos = SmallChunkSectionPos::from(pos);
        let index = u16::from(ChunkSectionBlockPos::from(pos)) as usize;
        self.get_or_cache_section(section_pos).has_flag(flag, index)
    }

    pub fn is_block_passable(&self, pos: RelBlockPos) -> bool {
        self.is_block_pos_passable(pos.apply(self.origin))
    }
    fn is_block_pos_passable(&self, pos: BlockPos) -> bool {
        self.check_bitset_for_block(pos, FLAG_PASSABLE)
    }

    pub fn is_block_water(&self, pos: RelBlockPos) -> bool {
        self.is_block_pos_water(pos.apply(self.origin))
    }
    fn is_block_pos_water(&self, pos: BlockPos) -> bool {
        self.check_bitset_for_block(pos, FLAG_WATER)
    }

    /// Get the block state at the given position.
    ///
    /// This is relatively slow, so you should avoid it whenever possible.
    pub fn get_block_state(&self, pos: RelBlockPos) -> BlockState {
        self.get_block_state_at_pos(pos.apply(self.origin))
    }

    fn get_block_state_at_pos(&self, pos: BlockPos) -> BlockState {
        let (section_pos, section_block_pos) = (
            SmallChunkSectionPos::from(pos),
            ChunkSectionBlockPos::from(pos),
        );
        let index = u16::from(section_block_pos) as usize;

        self.with_section(section_pos, |section| section.get_at_index(index))
            .unwrap_or_default()
    }

    pub fn is_block_solid(&self, pos: RelBlockPos) -> bool {
        self.is_block_pos_solid(pos.apply(self.origin))
    }
    pub fn is_block_standable(&self, pos: RelBlockPos) -> bool {
        self.is_block_pos_standable(pos.apply(self.origin))
    }

    fn is_block_pos_solid(&self, pos: BlockPos) -> bool {
        self.check_bitset_for_block(pos, FLAG_SOLID)
    }
    fn is_block_pos_standable(&self, pos: BlockPos) -> bool {
        self.check_bitset_for_block(pos, FLAG_STANDABLE)
    }

    /// Returns how much it costs to break this block.
    ///
    /// Returns 0 if the block is already passable.
    pub fn cost_for_breaking_block(&self, pos: RelBlockPos, mining_cache: &MiningCache) -> f32 {
        // A search that can't mine never needs the table of costs (every
        // block that isn't passable is one lookup away from infinite), and a
        // short check asks for too few costs for the table to pay off.
        if self.short_check || !mining_cache.can_mine() {
            return self.uncached_cost_for_breaking_block(pos, mining_cache);
        }

        let hash_index = calculate_cached_mining_costs_index(pos);
        // SAFETY: pathfinding is single-threaded, and this borrow of the
        // table ends before the cost is computed (which borrows it again)
        if let Some(cached_mining_costs) = unsafe { &*self.cached_mining_costs.get() } {
            let &(cached_pos, potential_cost) =
                unsafe { cached_mining_costs.get_unchecked(hash_index) };
            if cached_pos == pos {
                return potential_cost;
            }
        } else if self.is_block_passable(pos) {
            // Nothing was mined yet: the table isn't allocated before the
            // first block that might be.
            return 0.;
        }

        let cost = self.uncached_cost_for_breaking_block(pos, mining_cache);
        // The table is borrowed again here: the cost of a block with a
        // falling block on it asks for the cost of that block, which writes
        // to the table too.
        unsafe {
            *self.cached_mining_costs().get_unchecked_mut(hash_index) = (pos, cost);
        };

        cost
    }

    // this is fine because pathfinding is single-threaded
    #[allow(clippy::mut_from_ref)]
    fn cached_mining_costs(&self) -> &mut [(RelBlockPos, f32)] {
        // SAFETY: again, pathfinding is single-threaded
        let cached_mining_costs = unsafe { &mut *self.cached_mining_costs.get() };
        if let Some(cached_mining_costs) = cached_mining_costs {
            return cached_mining_costs;
        }
        // delay initialization so we don't have to create this if it's unused

        // this uses about 3 MiB of memory (2^18 entries of 12 bytes). it
        // *really* helps though.
        *cached_mining_costs = Some(
            vec![(RelBlockPos::new(i16::MAX, i32::MAX, i16::MAX), 0.); CACHED_MINING_COSTS_SIZE]
                .into(),
        );

        cached_mining_costs.as_mut().unwrap()
    }

    fn uncached_cost_for_breaking_block(
        &self,
        pos: RelBlockPos,
        mining_cache: &MiningCache,
    ) -> f32 {
        if self.is_block_passable(pos) {
            // if the block is passable then it doesn't need to be broken
            return 0.;
        }

        let rel_pos = pos;
        let pos = pos.apply(self.origin);

        if mining_cache.is_unbreakable_at(pos) {
            // the bot gave this block up
            return f32::INFINITY;
        }

        let (section_pos, section_block_pos) = (
            SmallChunkSectionPos::from(pos),
            ChunkSectionBlockPos::from(pos),
        );

        // we use this as an optimization to avoid getting the section again if
        // the block is in the same section
        let up_is_in_same_section = section_block_pos.y != 15;
        let north_is_in_same_section = section_block_pos.z != 0;
        let east_is_in_same_section = section_block_pos.x != 15;
        let south_is_in_same_section = section_block_pos.z != 15;
        let west_is_in_same_section = section_block_pos.x != 0;

        let mut is_falling_block_above = false;

        let Some(mut mining_cost) = self.with_section(section_pos, |section| {
            let block_state = section.get_at_index(u16::from(section_block_pos) as usize);
            let mining_cost = mining_cache.cost_for(block_state);

            if mining_cost == f32::INFINITY {
                // the block is unbreakable
                return f32::INFINITY;
            }

            // if there's a falling block or liquid above this block, abort
            if up_is_in_same_section {
                let up_block = section.get_at_index(u16::from(section_block_pos.up(1)) as usize);
                if mining_cache.is_liquid(up_block) {
                    return f32::INFINITY;
                }
                if mining_cache.is_falling_block(up_block) {
                    is_falling_block_above = true;
                }
            }

            // if there's a liquid to the north of this block, abort
            if north_is_in_same_section {
                let north_block =
                    section.get_at_index(u16::from(section_block_pos.north(1)) as usize);
                if mining_cache.is_liquid(north_block) {
                    return f32::INFINITY;
                }
            }

            // liquid to the east
            if east_is_in_same_section {
                let east_block =
                    section.get_at_index(u16::from(section_block_pos.east(1)) as usize);
                if mining_cache.is_liquid(east_block) {
                    return f32::INFINITY;
                }
            }

            // liquid to the south
            if south_is_in_same_section {
                let south_block =
                    section.get_at_index(u16::from(section_block_pos.south(1)) as usize);
                if mining_cache.is_liquid(south_block) {
                    return f32::INFINITY;
                }
            }

            // liquid to the west
            if west_is_in_same_section {
                let west_block =
                    section.get_at_index(u16::from(section_block_pos.west(1)) as usize);
                if mining_cache.is_liquid(west_block) {
                    return f32::INFINITY;
                }
            }

            // the block is probably safe to break, we'll have to check the
            // adjacent blocks that weren't in the same section next though
            mining_cost
        }) else {
            // There's no section here. Above the world that is open air.
            // Anywhere else (a chunk that isn't loaded, or under the world)
            // nothing is known of the block, so it can't be planned through.
            // (An unloaded chunk used to cost nothing: its blocks read as
            // not solid, like every block that isn't loaded.)
            return if pos.y >= self.end_y {
                0.
            } else {
                f32::INFINITY
            };
        };

        if mining_cost == f32::INFINITY {
            // the block is unbreakable
            return f32::INFINITY;
        }

        fn check_should_avoid_this_block(
            world: &CachedWorld,
            pos: BlockPos,
            check: impl FnOnce(BlockState) -> bool,
        ) -> bool {
            let block_state = world
                .with_section(SmallChunkSectionPos::from(pos), |section| {
                    section.get_at_index(u16::from(ChunkSectionBlockPos::from(pos)) as usize)
                })
                .unwrap_or_default();
            check(block_state)
        }

        // check the adjacent blocks that weren't in the same section
        if !up_is_in_same_section
            && check_should_avoid_this_block(self, pos.up(1), |b| {
                if mining_cache.is_falling_block(b) {
                    is_falling_block_above = true;
                }
                mining_cache.is_liquid(b)
            })
        {
            return f32::INFINITY;
        }
        if !north_is_in_same_section
            && check_should_avoid_this_block(self, pos.north(1), |b| mining_cache.is_liquid(b))
        {
            return f32::INFINITY;
        }
        if !east_is_in_same_section
            && check_should_avoid_this_block(self, pos.east(1), |b| mining_cache.is_liquid(b))
        {
            return f32::INFINITY;
        }
        if !south_is_in_same_section
            && check_should_avoid_this_block(self, pos.south(1), |b| mining_cache.is_liquid(b))
        {
            return f32::INFINITY;
        }
        if !west_is_in_same_section
            && check_should_avoid_this_block(self, pos.west(1), |b| mining_cache.is_liquid(b))
        {
            return f32::INFINITY;
        }

        if is_falling_block_above {
            mining_cost += self.cost_for_breaking_block(rel_pos.up(1), mining_cache);
        }

        mining_cost
    }

    /// Whether this block and the block above are passable
    pub fn is_passable(&self, pos: RelBlockPos) -> bool {
        self.is_passable_at_block_pos(pos.apply(self.origin))
    }
    fn is_passable_at_block_pos(&self, pos: BlockPos) -> bool {
        let up = pos.up(1);
        if (pos.y & 15) != 15 {
            let section = self.get_or_cache_section(SmallChunkSectionPos::from(pos));
            if let Some(mask) = section.kind.uniform_mask() {
                return (mask & FLAG_PASSABLE) != 0;
            }
            let Some(bitsets) = &section.bitsets else {
                return false;
            };
            let idx_lo = u16::from(ChunkSectionBlockPos::from(pos)) as usize;
            let idx_hi = u16::from(ChunkSectionBlockPos::from(up)) as usize;
            return bitsets.passable.index(idx_lo) && bitsets.passable.index(idx_hi);
        }
        self.is_block_pos_passable(pos) && self.is_block_pos_passable(up)
    }

    pub fn cost_for_passing(&self, pos: RelBlockPos, mining_cache: &MiningCache) -> f32 {
        self.cost_for_breaking_block(pos, mining_cache)
            + self.cost_for_breaking_block(pos.up(1), mining_cache)
    }

    /// Whether we can stand in this position.
    ///
    /// Checks if the block below is solid, and that the two blocks above that
    /// are passable.
    pub fn is_standable(&self, pos: RelBlockPos) -> bool {
        self.is_standable_at_block_pos(pos.apply(self.origin))
    }
    fn is_standable_at_block_pos(&self, pos: BlockPos) -> bool {
        let local_y = pos.y & 15;
        if (1..15).contains(&local_y) {
            let section = self.get_or_cache_section(SmallChunkSectionPos::from(pos));
            if let Some(mask) = section.kind.uniform_mask() {
                return (mask & FLAG_STANDABLE) != 0 && (mask & FLAG_PASSABLE) != 0;
            }
            let Some(bitsets) = &section.bitsets else {
                return false;
            };
            let idx_down = u16::from(ChunkSectionBlockPos::from(pos.down(1))) as usize;
            let idx_mid = u16::from(ChunkSectionBlockPos::from(pos)) as usize;
            let idx_up = u16::from(ChunkSectionBlockPos::from(pos.up(1))) as usize;
            return bitsets.standable.index(idx_down)
                && bitsets.passable.index(idx_mid)
                && bitsets.passable.index(idx_up);
        }
        self.is_block_pos_standable(pos.down(1)) && self.is_passable_at_block_pos(pos)
    }

    pub fn cost_for_standing(&self, pos: RelBlockPos, mining_cache: &MiningCache) -> f32 {
        if !self.is_block_standable(pos.down(1)) {
            return f32::INFINITY;
        }
        self.cost_for_passing(pos, mining_cache)
    }

    /// Get the amount of air/passable blocks until the next non-passable block
    /// below this one.
    pub fn fall_distance(&self, pos: RelBlockPos) -> u32 {
        let start = pos.apply(self.origin);
        let mut distance = 0u32;
        let mut y = start.y - 1;
        let chunk_x = start.x >> 4;
        let chunk_z = start.z >> 4;

        while y >= self.min_y {
            let section_pos = SmallChunkSectionPos::new(chunk_x, y >> 4, chunk_z);
            let section = self.get_or_cache_section(section_pos);
            let local_y = y & 15;
            let section_bottom = y - local_y;
            if let Some(mask) = section.kind.uniform_mask() {
                if (mask & FLAG_PASSABLE) == 0 {
                    return distance;
                }
                if section_bottom <= self.min_y {
                    return u32::MAX;
                }
                distance += (local_y + 1) as u32;
                y = section_bottom - 1;
                continue;
            }
            let Some(bitsets) = &section.bitsets else {
                return distance;
            };
            let min_local_y = (self.min_y - section_bottom).max(0);
            for ly in (min_local_y..=local_y).rev() {
                let idx = u16::from(ChunkSectionBlockPos::from(BlockPos::new(
                    start.x,
                    section_bottom + ly,
                    start.z,
                ))) as usize;
                if !bitsets.passable.index(idx) {
                    return distance;
                }
                distance += 1;
                y -= 1;
            }
        }
        u32::MAX
    }

    /// Whether the block at `pos` is higher than a block, like a fence or a
    /// wall (a block and a half): one that is jumped over as if it were two
    /// blocks high.
    ///
    /// This reads the block state, which is slow next to the other checks.
    pub fn is_block_taller_than_full(&self, pos: RelBlockPos) -> bool {
        if self.is_block_passable(pos) || self.is_block_standable(pos) {
            // open, or a block to stand on, which is at most a block high
            return false;
        }
        // the shape is relative to the block's own corner
        let shape = self.get_block_state(pos).base_collision_shape();
        !shape.is_empty() && shape.bounds().max.y > 1.
    }

    pub fn origin(&self) -> BlockPos {
        self.origin
    }
}

const CACHED_MINING_COSTS_SIZE: usize = 2usize.pow(18);
fn calculate_cached_mining_costs_index(pos: RelBlockPos) -> usize {
    // create an 18-bit index by taking the bottom bits from each axis

    const X_BITS: usize = 6;
    const Y_BITS: usize = 6;
    const Z_BITS: usize = 6;

    const X_MASK: usize = (1 << X_BITS) - 1;
    const Y_MASK: usize = (1 << Y_BITS) - 1;
    const Z_MASK: usize = (1 << Z_BITS) - 1;

    let hash_index = ((pos.x as usize & X_MASK) << (Y_BITS + Z_BITS))
        | ((pos.z as usize & Z_MASK) << Y_BITS)
        | (pos.y as usize & Y_MASK);
    debug_assert!(hash_index < CACHED_MINING_COSTS_SIZE);
    hash_index
}

/// Whether our client could pass through this block.
pub fn is_block_state_passable(block_state: BlockState) -> bool {
    // i already tried optimizing this by having it cache in an IntMap/FxHashMap
    // but it wasn't measurably faster

    if block_state.is_air() {
        // fast path
        return true;
    }
    let registry_block = BlockKind::from(block_state);
    if !block_state.is_collision_shape_empty() {
        // a carpet is a sixteenth of a block high: it is stepped onto
        // without a jump, and the bot is counted as in its block
        return is_carpet(registry_block);
    }
    if registry_block == BlockKind::Water {
        return false;
    }
    if block_state
        .property::<azalea_block::properties::Waterlogged>()
        .unwrap_or_default()
    {
        return false;
    }
    if registry_block == BlockKind::Lava {
        return false;
    }
    // the waterlogged property doesn't account for the plants that only
    // grow in water, or for bubble columns
    if is_water_plant(block_state) {
        return false;
    }

    // don't walk into fire
    if registry_block == BlockKind::Fire || registry_block == BlockKind::SoulFire {
        return false;
    }

    if registry_block == BlockKind::PowderSnow {
        // we can't jump out of powder snow
        return false;
    }

    if matches!(
        registry_block,
        BlockKind::SweetBerryBush | BlockKind::WitherRose
    ) {
        // these hurt us
        return false;
    }

    if registry_block == BlockKind::Cobweb {
        // we'd be stuck in it
        return false;
    }

    true
}

/// Whether this is a carpet (wool, moss or pale moss).
fn is_carpet(block: BlockKind) -> bool {
    matches!(block, BlockKind::MossCarpet | BlockKind::PaleMossCarpet)
        || azalea_registry::tags::blocks::WOOL_CARPETS.contains(&block)
}

/// Whether this block has a solid hitbox at the top (i.e. we can stand on it
/// and do parkour from it).
#[inline]
#[expect(clippy::needless_bool, reason = "Kept for future improvements")]
pub fn is_block_state_solid(block_state: BlockState) -> bool {
    if block_state.is_air() {
        // fast path
        return false;
    }

    if block_state.is_collision_shape_full() {
        // hazard
        if block_state == BlockState::from(BlockKind::MagmaBlock) {
            return false;
        };

        return true;
    }

    if matches!(
        block_state.property::<properties::SlabKind>(),
        Some(properties::SlabKind::Top | properties::SlabKind::Double)
    ) {
        // top slabs
        return true;
    }

    let block = BlockKind::from(block_state);
    // solid enough
    if matches!(block, BlockKind::DirtPath | BlockKind::Farmland) {
        return true;
    }

    false
}

/// Whether we can stand on this block (but not necessarily do parkour jumps
/// from it).
pub fn is_block_state_standable(block_state: BlockState) -> bool {
    if block_state.is_air() {
        // fast path
        return false;
    }

    if is_block_state_solid(block_state) {
        return true;
    }

    if block_state.property::<SlabKind>().is_some()
        || block_state.property::<StairShape>().is_some()
    {
        return true;
    }

    // An eighth or a sixteenth lower than a full block, so their shapes
    // aren't full. They're walked on like one. They aren't solid: they slow
    // the bot down (soul sand, honey) or halve its jump (honey), so no
    // parkour starts from them.
    if matches!(
        BlockKind::from(block_state),
        BlockKind::SoulSand | BlockKind::HoneyBlock | BlockKind::Mud
    ) {
        return true;
    }

    false
}

/// Whether the bot swims in this block: water that is still, flowing or
/// falling, and the plants that only grow in water (they're water too, and
/// are swum through).
///
/// A bubble column isn't: it's water that pushes the bot up or drags it
/// down, so nothing is planned through it. A waterlogged block isn't either.
pub fn is_block_state_water(block_state: BlockState) -> bool {
    let block = BlockKind::from(block_state);
    block == BlockKind::Water || (block != BlockKind::BubbleColumn && is_water_plant(block_state))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use azalea_buf::AzBufVar;
    use azalea_inventory::Menu;
    use azalea_world::{Chunk, ChunkStorage, PartialChunkStorage, PartialWorld};

    use super::*;
    use crate::pathfinder::{
        astar::tests::assert_same_edges, call_successors_fn,
        custom_state::CustomPathfinderStateRef, moves::default_move,
    };

    /// A container with the single-value palette of `block_state`, as the
    /// server sends it.
    fn single_value_section(block_state: BlockState) -> PalettedContainer<BlockState> {
        // zero bits per entry, the value, and no longs
        let mut bytes = vec![0u8];
        u32::from(block_state.id())
            .azalea_write_var(&mut bytes)
            .unwrap();
        0u32.azalea_write_var(&mut bytes).unwrap();
        let section = PalettedContainer::read(&mut Cursor::new(bytes.as_slice())).unwrap();
        assert!(section.storage().is_none(), "not a single value");
        section
    }

    #[test]
    fn a_single_value_section_gets_the_bitsets_of_its_4096_blocks() {
        // every flag set and clear, and the blocks the flags have a rule for
        let mut block_states: Vec<BlockState> = [
            BlockKind::Air,
            BlockKind::CaveAir,
            BlockKind::Stone,
            BlockKind::Bedrock,
            BlockKind::Water,
            BlockKind::Lava,
            BlockKind::Seagrass,
            BlockKind::Fire,
            BlockKind::SoulFire,
            BlockKind::PowderSnow,
            BlockKind::SweetBerryBush,
            BlockKind::MagmaBlock,
            BlockKind::DirtPath,
            BlockKind::Farmland,
            BlockKind::OakSlab,
            BlockKind::OakStairs,
            BlockKind::OakFence,
            BlockKind::ShortGrass,
            BlockKind::SculkVein,
            BlockKind::Gravel,
        ]
        .into_iter()
        .map(BlockState::from)
        .collect();
        // and a state out of every five of all of them (slab kinds, stair
        // shapes, waterlogged states)
        block_states.extend(
            (0..=BlockState::MAX_STATE)
                .step_by(5)
                .map(|id| BlockState::try_from(id).unwrap()),
        );

        let mut seen_flags = [[false; 2]; 4];
        for block_state in block_states {
            let section = single_value_section(block_state);
            let filled = SectionBitsets::of_one_block_state(block_state);
            assert!(
                filled == SectionBitsets::of_each_block(&section),
                "{block_state:?}"
            );
            // and that is what a section gets
            assert!(filled == SectionBitsets::of(&section), "{block_state:?}");

            for (flag, seen) in block_state_flags(block_state)
                .into_iter()
                .zip(&mut seen_flags)
            {
                seen[usize::from(flag)] = true;
            }
        }
        assert_eq!(seen_flags, [[true; 2]; 4], "a flag was never set or clear");
    }

    #[test]
    fn a_section_of_several_block_states_gets_the_bitsets_of_each_block() {
        let stone = BlockState::from(BlockKind::Stone);
        // one block state in every block, but in a palette with storage:
        // not a single value
        let mut all_stone = PalettedContainer::<BlockState>::new();
        for i in 0..4096 {
            all_stone.set_at_index(i, stone);
        }
        let mut mixed = all_stone.clone();
        mixed.set_at_index(77, BlockKind::Water.into());
        mixed.set_at_index(4095, BlockState::AIR);

        for section in [all_stone, mixed] {
            assert!(section.storage().is_some());
            let bitsets = SectionBitsets::of(&section);
            for i in 0..4096 {
                let flags = [
                    bitsets.passable.index(i),
                    bitsets.solid.index(i),
                    bitsets.standable.index(i),
                    bitsets.water.index(i),
                ];
                assert_eq!(flags, block_state_flags(section.get_at_index(i)), "{i}");
            }
        }
    }

    /// A world of one chunk around the origin, with every kind of block the
    /// mining costs care about, and next to it a chunk that isn't loaded.
    /// The storage keeps the chunk alive.
    fn world_with_blocks_to_mine() -> (PartialWorld, Arc<RwLock<World>>) {
        let mut partial_world = PartialWorld::default();
        let mut chunks = ChunkStorage::default();
        partial_world.chunks.set(
            &ChunkPos { x: 0, z: 0 },
            Some(Chunk::default()),
            &mut chunks,
        );
        for x in 0..16 {
            for z in 0..16 {
                // a floor that runs up to the sides of its section, a
                // boulder on it, and columns of gravel, water and lava
                let column: &[BlockKind] = match (x, z) {
                    (4..=6, 4..=6) => &[BlockKind::Stone, BlockKind::Stone, BlockKind::Stone],
                    (8, 8) => &[BlockKind::Stone, BlockKind::Gravel, BlockKind::Gravel],
                    (10, 10) => &[BlockKind::Stone, BlockKind::Water],
                    (12, 3) => &[BlockKind::Stone, BlockKind::Lava],
                    (2, 12) => &[BlockKind::Bedrock],
                    _ => &[BlockKind::Stone],
                };
                for (y, &block) in (63..).zip(column) {
                    chunks.set_block_state(BlockPos::new(x, y, z), block.into());
                }
            }
        }
        (partial_world, Arc::new(RwLock::new(chunks.into())))
    }

    /// Every position that a search around the floor of
    /// [`world_with_blocks_to_mine`] asks a cost for, the chunk that isn't
    /// loaded and the section below included.
    fn positions_to_mine() -> impl Iterator<Item = RelBlockPos> {
        (-3..19).flat_map(|x| {
            (-3..19).flat_map(move |z| (61..68).map(move |y| RelBlockPos::new(x, y, z)))
        })
    }

    fn mining_cache(can_mine: bool) -> MiningCache {
        MiningCache::new(can_mine.then(|| Menu::Player(azalea_inventory::Player::default())))
    }

    fn mining_costs_are_allocated(world: &CachedWorld) -> bool {
        // SAFETY: nothing else has the table while this looks at it
        unsafe { &*world.cached_mining_costs.get() }.is_some()
    }

    #[test]
    fn breaking_costs_are_the_same_with_and_without_the_table() {
        let (_chunks, world_lock) = world_with_blocks_to_mine();
        for can_mine in [false, true] {
            let mining_cache = mining_cache(can_mine);
            let reference = CachedWorld::new(world_lock.clone(), BlockPos::default());
            let search = CachedWorld::new(world_lock.clone(), BlockPos::default());
            let short_check = CachedWorld::for_short_check(world_lock.clone(), BlockPos::default());

            let mut costs_seen = std::collections::HashSet::new();
            // twice: the second time, a search has the costs in its table
            for _ in 0..2 {
                for pos in positions_to_mine() {
                    // the cost from the blocks, which is what the table has
                    let expected = reference.uncached_cost_for_breaking_block(pos, &mining_cache);
                    let in_search = search.cost_for_breaking_block(pos, &mining_cache);
                    let in_check = short_check.cost_for_breaking_block(pos, &mining_cache);
                    assert_eq!(in_search.to_bits(), expected.to_bits(), "{pos:?}");
                    assert_eq!(in_check.to_bits(), expected.to_bits(), "{pos:?}");
                    costs_seen.insert(expected.to_bits());
                }
            }
            // free, impossible, and (if it can mine) some finite costs
            assert!(costs_seen.contains(&0f32.to_bits()));
            assert!(costs_seen.contains(&f32::INFINITY.to_bits()));
            assert_eq!(costs_seen.len() > 2, can_mine, "{costs_seen:?}");

            assert_eq!(mining_costs_are_allocated(&search), can_mine);
            assert!(!mining_costs_are_allocated(&short_check));
        }
    }

    #[test]
    fn the_table_of_mining_costs_is_only_allocated_for_a_block_that_could_be_mined() {
        let (_chunks, world_lock) = world_with_blocks_to_mine();
        let world = CachedWorld::new(world_lock, BlockPos::default());
        let can_mine = mining_cache(true);

        // air, where nothing is to be mined
        assert_eq!(
            world.cost_for_breaking_block(RelBlockPos::new(1, 70, 1), &can_mine),
            0.
        );
        assert_eq!(
            world.cost_for_passing(RelBlockPos::new(1, 64, 1), &can_mine),
            0.
        );
        // stone, without anything to mine it with
        let stone = RelBlockPos::new(5, 64, 5);
        assert_eq!(
            world.cost_for_breaking_block(stone, &mining_cache(false)),
            f32::INFINITY
        );
        assert!(!mining_costs_are_allocated(&world));

        let cost = world.cost_for_breaking_block(stone, &can_mine);
        assert!(cost > 0. && cost.is_finite(), "{cost}");
        assert!(mining_costs_are_allocated(&world));
        // the table that was not allocated: 3 MiB
        assert_eq!(
            size_of::<(RelBlockPos, f32)>() * CACHED_MINING_COSTS_SIZE,
            3 * 1024 * 1024
        );
    }

    #[test]
    fn a_short_check_world_gives_the_moves_of_a_search_world_without_its_tables() {
        let (_chunks, world_lock) = world_with_blocks_to_mine();
        for can_mine in [false, true] {
            let mining_cache = mining_cache(can_mine);
            let search = CachedWorld::new(world_lock.clone(), BlockPos::default());
            let short_check = CachedWorld::for_short_check(world_lock.clone(), BlockPos::default());

            let custom_state = CustomPathfinderStateRef::default();
            let successors = |world: &CachedWorld, pos: RelBlockPos| {
                call_successors_fn(world, &mining_cache, &custom_state, default_move, pos)
            };
            let mut edges = 0;
            for pos in positions_to_mine() {
                let expected = successors(&search, pos);
                assert_same_edges(&successors(&short_check, pos), &expected);
                edges += expected.len();
            }
            assert!(edges > 1000, "{edges} edges");

            assert!(!mining_costs_are_allocated(&short_check));
            assert!(short_check.bounded_chunk_cache.borrow().is_none());
            assert!(search.bounded_chunk_cache.borrow().is_some());
            // SAFETY: nothing else has the sections while this looks at them
            let fast_sections = |world: &CachedWorld| {
                let cached_blocks = unsafe { &*world.cached_blocks.get() };
                cached_blocks.as_ref().unwrap().fast_sections.len()
            };
            assert_eq!(fast_sections(&short_check), 0);
            assert_eq!(fast_sections(&search), FAST_SECTIONS_CACHE_SIZE);
            assert_eq!(
                size_of::<Option<CachedSection>>() * FAST_SECTIONS_CACHE_SIZE,
                96 * 1024
            );
        }
    }

    #[test]
    fn section_reads_are_current_until_a_section_that_was_read_changes() {
        let mut partial_world = PartialWorld::default();
        let mut chunks = ChunkStorage::default();
        for x in 0..3 {
            partial_world
                .chunks
                .set(&ChunkPos { x, z: 0 }, Some(Chunk::default()), &mut chunks);
        }
        chunks.set_block_state(BlockPos::new(0, 70, 0), BlockKind::Stone.into());
        let world_lock = Arc::new(RwLock::new(World::from(chunks)));

        // reads the sections at y 64 of chunks 0 and 1, and looks for the
        // one of chunk 5, which isn't loaded at first
        let read_some = |chunk_5_is_loaded: bool| {
            let world = CachedWorld::for_short_check(world_lock.clone(), BlockPos::default());
            assert!(world.is_block_pos_solid(BlockPos::new(0, 70, 0)));
            assert!(world.is_block_pos_passable(BlockPos::new(16, 70, 0)));
            assert_eq!(
                world.is_block_pos_passable(BlockPos::new(80, 70, 0)),
                chunk_5_is_loaded
            );
            world.section_reads()
        };
        let is_current = |reads: &SectionReads| reads.are_current(&world_lock.read());
        let set_block = |pos: BlockPos, block: BlockKind| {
            world_lock.read().chunks.set_block_state(pos, block.into());
        };

        let reads = read_some(false);
        assert_eq!(reads.reads.len(), 3);
        assert!(is_current(&reads));

        // blocks of sections that weren't read: another chunk, and the
        // sections above and below in a chunk that was read
        set_block(BlockPos::new(32, 70, 0), BlockKind::Stone);
        set_block(BlockPos::new(0, 80, 0), BlockKind::Stone);
        set_block(BlockPos::new(16, 63, 0), BlockKind::Stone);
        assert!(is_current(&reads));

        // a block of a section that was read
        set_block(BlockPos::new(16, 64, 15), BlockKind::Stone);
        assert!(!is_current(&reads));
        let reads = read_some(false);
        assert!(is_current(&reads));

        // the same block state written again may or may not count; a
        // different one always does, also when it's written back
        set_block(BlockPos::new(0, 70, 0), BlockKind::Dirt);
        set_block(BlockPos::new(0, 70, 0), BlockKind::Stone);
        assert!(!is_current(&reads));
        let reads = read_some(false);

        // the chunk that wasn't loaded is loaded
        partial_world.chunks.set(
            &ChunkPos { x: 5, z: 0 },
            Some(Chunk::default()),
            &mut world_lock.write().chunks,
        );
        assert!(!is_current(&reads));
        let reads = read_some(true);
        assert!(is_current(&reads));

        // a chunk that was read is replaced by one with the same blocks
        partial_world.chunks.set(
            &ChunkPos { x: 1, z: 0 },
            Some(Chunk::default()),
            &mut world_lock.write().chunks,
        );
        assert!(!is_current(&reads));
        let reads = read_some(true);
        assert!(is_current(&reads));

        // a chunk that was read is unloaded
        partial_world.chunks.set(
            &ChunkPos { x: 1, z: 0 },
            None,
            &mut world_lock.write().chunks,
        );
        assert!(!is_current(&reads));

        // the reads of another world, lower than this one
        let reads = SectionReads {
            min_y: world_lock.read().chunks.min_y() - 16,
            ..SectionReads::default()
        };
        assert!(!is_current(&reads));
    }

    #[test]
    fn only_a_short_check_world_with_few_sections_has_reads_to_compare() {
        let mut partial_world = PartialWorld::default();
        let mut chunks = ChunkStorage::default();
        partial_world.chunks.set(
            &ChunkPos { x: 0, z: 0 },
            Some(Chunk::default()),
            &mut chunks,
        );
        let world_lock = Arc::new(RwLock::new(World::from(chunks)));

        // a section that isn't loaded is read from the world every time: it
        // is recorded once
        let world = CachedWorld::for_short_check(world_lock.clone(), BlockPos::default());
        for _ in 0..3 {
            assert_eq!(
                world.get_block_state_at_pos(BlockPos::new(-1, 70, 0)),
                BlockState::AIR
            );
        }
        assert_eq!(world.section_reads().reads.len(), 1);
        assert!(world.section_reads().are_current(&world_lock.read()));

        // more sections than are kept
        for x in 2..=SectionReads::MAX_SECTIONS as i32 {
            world.get_block_state_at_pos(BlockPos::new(-16 * x, 70, 0));
        }
        assert!(world.section_reads().are_current(&world_lock.read()));
        world.get_block_state_at_pos(BlockPos::new(0, 70, -16));
        assert!(!world.section_reads().are_current(&world_lock.read()));

        // a search world doesn't record what it reads
        let world = CachedWorld::new(world_lock.clone(), BlockPos::default());
        assert!(world.is_block_pos_passable(BlockPos::new(0, 70, 0)));
        assert!(!world.section_reads().are_current(&world_lock.read()));
    }

    #[test]
    fn test_is_passable() {
        let mut partial_world = PartialWorld::default();
        let mut world = ChunkStorage::default();

        partial_world
            .chunks
            .set(&ChunkPos { x: 0, z: 0 }, Some(Chunk::default()), &mut world);
        partial_world.chunks.set_block_state(
            BlockPos::new(0, 0, 0),
            BlockKind::Stone.into(),
            &world,
        );
        partial_world
            .chunks
            .set_block_state(BlockPos::new(0, 1, 0), BlockState::AIR, &world);

        let ctx = CachedWorld::new(Arc::new(RwLock::new(world.into())), BlockPos::default());
        assert!(!ctx.is_block_pos_passable(BlockPos::new(0, 0, 0)));
        assert!(ctx.is_block_pos_passable(BlockPos::new(0, 1, 0)));
    }

    #[test]
    fn test_is_solid() {
        let mut partial_world = PartialWorld::default();
        let mut world = ChunkStorage::default();
        partial_world
            .chunks
            .set(&ChunkPos { x: 0, z: 0 }, Some(Chunk::default()), &mut world);
        partial_world.chunks.set_block_state(
            BlockPos::new(0, 0, 0),
            BlockKind::Stone.into(),
            &world,
        );
        partial_world
            .chunks
            .set_block_state(BlockPos::new(0, 1, 0), BlockState::AIR, &world);

        let ctx = CachedWorld::new(Arc::new(RwLock::new(world.into())), BlockPos::default());
        assert!(ctx.is_block_pos_solid(BlockPos::new(0, 0, 0)));
        assert!(!ctx.is_block_pos_solid(BlockPos::new(0, 1, 0)));
    }

    #[test]
    fn test_is_standable() {
        let mut partial_world = PartialWorld::default();
        let mut world = ChunkStorage::default();
        partial_world
            .chunks
            .set(&ChunkPos { x: 0, z: 0 }, Some(Chunk::default()), &mut world);
        partial_world.chunks.set_block_state(
            BlockPos::new(0, 0, 0),
            BlockKind::Stone.into(),
            &world,
        );
        partial_world
            .chunks
            .set_block_state(BlockPos::new(0, 1, 0), BlockState::AIR, &world);
        partial_world
            .chunks
            .set_block_state(BlockPos::new(0, 2, 0), BlockState::AIR, &world);
        partial_world
            .chunks
            .set_block_state(BlockPos::new(0, 3, 0), BlockState::AIR, &world);

        let ctx = CachedWorld::new(Arc::new(RwLock::new(world.into())), BlockPos::default());
        assert!(ctx.is_standable_at_block_pos(BlockPos::new(0, 1, 0)));
        assert!(!ctx.is_standable_at_block_pos(BlockPos::new(0, 0, 0)));
        assert!(!ctx.is_standable_at_block_pos(BlockPos::new(0, 2, 0)));
    }

    /// Water was the still water block and seagrass only, and the low and
    /// the slow blocks had the rule of whatever their shape made of them.
    #[test]
    fn blocks_are_classified_as_a_player_meets_them() {
        use azalea_block::{BlockStates, blocks, properties::WaterLevel};

        // [passable, solid, standable, water]
        let flags_of = |kind: BlockKind| block_state_flags(kind.into());
        let swum = [false, false, false, true];
        let walked_through = [true, false, false, false];
        let avoided = [false, false, false, false];
        let walked_on = [false, false, true, false];

        // every level of water, flowing and falling
        for state in BlockStates::from(BlockKind::Water) {
            assert_eq!(block_state_flags(state), swum, "{state:?}");
        }
        let flowing: BlockState = blocks::Water {
            level: WaterLevel::_7,
        }
        .into();
        assert!(is_block_state_water(flowing));
        for kind in [
            BlockKind::Seagrass,
            BlockKind::TallSeagrass,
            BlockKind::Kelp,
            BlockKind::KelpPlant,
        ] {
            for state in BlockStates::from(kind) {
                assert_eq!(block_state_flags(state), swum, "{state:?}");
            }
        }
        for kind in [
            // it's water, but it pushes the bot up or drags it down
            BlockKind::BubbleColumn,
            BlockKind::Lava,
            BlockKind::Cobweb,
            BlockKind::WitherRose,
            BlockKind::SweetBerryBush,
            BlockKind::Fire,
            BlockKind::PowderSnow,
            BlockKind::OakFence,
        ] {
            assert_eq!(flags_of(kind), avoided, "{kind:?}");
        }
        for kind in [
            BlockKind::WhiteCarpet,
            BlockKind::BlackCarpet,
            BlockKind::MossCarpet,
            BlockKind::PaleMossCarpet,
            BlockKind::ShortGrass,
            BlockKind::Poppy,
        ] {
            assert_eq!(flags_of(kind), walked_through, "{kind:?}");
        }
        for kind in [BlockKind::SoulSand, BlockKind::HoneyBlock, BlockKind::Mud] {
            assert_eq!(flags_of(kind), walked_on, "{kind:?}");
        }
        // a waterlogged block is neither open nor swum in
        let waterlogged: BlockState = blocks::OakFence {
            east: false,
            north: false,
            south: false,
            waterlogged: true,
            west: false,
        }
        .into();
        assert_eq!(block_state_flags(waterlogged), avoided);
    }

    /// A block in a chunk that isn't loaded read as free to pass, so paths
    /// were planned through chunks that nothing is known of.
    #[test]
    fn nothing_is_planned_through_a_chunk_that_is_not_loaded() {
        let (_chunks, world_lock) = world_with_blocks_to_mine();
        let world = CachedWorld::new(world_lock, BlockPos::default());
        for can_mine in [false, true] {
            let mining_cache = mining_cache(can_mine);
            let cost = |x, y, z| {
                world.uncached_cost_for_breaking_block(RelBlockPos::new(x, y, z), &mining_cache)
            };
            // air in the chunk that is loaded
            assert_eq!(cost(1, 70, 1), 0.);
            // the chunk next to it, at every height in the world
            for y in [-64, 0, 64, 70, 319] {
                assert_eq!(cost(-1, y, 1), f32::INFINITY, "y {y}");
                assert_eq!(cost(16, y, 20), f32::INFINITY, "y {y}");
            }
            // under the world, loaded or not
            assert_eq!(cost(1, -65, 1), f32::INFINITY);
            assert_eq!(cost(-1, -65, 1), f32::INFINITY);
            // over the world it's open air, loaded or not
            assert_eq!(cost(1, 320, 1), 0.);
            assert_eq!(cost(-1, 320, 1), 0.);
            assert_eq!(cost(-1, 400, 1), 0.);
        }
    }

    #[test]
    fn a_block_that_the_bot_gave_up_costs_infinity_where_it_is() {
        let (_chunks, world_lock) = world_with_blocks_to_mine();
        let stone = BlockPos::new(5, 64, 5);
        let other_stone = BlockPos::new(5, 65, 5);
        let air = BlockPos::new(1, 70, 1);

        let given_up = mining_cache(true).with_unbreakable(&[stone, air]);
        let world = CachedWorld::new(world_lock, BlockPos::default());
        let cost = |pos: BlockPos, mining_cache: &MiningCache| {
            world.uncached_cost_for_breaking_block(
                RelBlockPos::from_origin(BlockPos::default(), pos),
                mining_cache,
            )
        };
        assert!(cost(stone, &mining_cache(true)).is_finite());
        assert_eq!(cost(stone, &given_up), f32::INFINITY);
        assert!(cost(other_stone, &given_up).is_finite());
        // a block that is gone needs no breaking
        assert_eq!(cost(air, &given_up), 0.);
    }

    #[test]
    fn a_fence_and_a_wall_are_taller_than_a_block() {
        let mut partial_world = PartialWorld::default();
        let mut chunks = ChunkStorage::default();
        partial_world.chunks.set(
            &ChunkPos { x: 0, z: 0 },
            Some(Chunk::default()),
            &mut chunks,
        );
        let blocks = [
            (BlockKind::OakFence, true),
            (BlockKind::CobblestoneWall, true),
            (BlockKind::OakFenceGate, true),
            (BlockKind::Stone, false),
            (BlockKind::OakSlab, false),
            (BlockKind::Air, false),
            (BlockKind::Lava, false),
            (BlockKind::SoulSand, false),
            (BlockKind::Cactus, false),
        ];
        for (x, (block, _)) in (0..).zip(blocks) {
            chunks.set_block_state(BlockPos::new(x, 70, 0), block.into());
        }
        let world = CachedWorld::new(Arc::new(RwLock::new(chunks.into())), BlockPos::default());
        for (x, (block, is_taller)) in (0..).zip(blocks) {
            assert_eq!(
                world.is_block_taller_than_full(RelBlockPos::new(x, 70, 0)),
                is_taller,
                "{block:?}"
            );
        }
    }

    #[test]
    fn test_chunk_slot_collision_does_not_poison_bitsets() {
        let mut partial_world = PartialWorld {
            chunks: PartialChunkStorage::new(32),
            ..Default::default()
        };
        let mut world = ChunkStorage::default();
        for chunk_x in [0, 32] {
            partial_world.chunks.set(
                &ChunkPos { x: chunk_x, z: 0 },
                Some(Chunk::default()),
                &mut world,
            );
            partial_world.chunks.set_block_state(
                BlockPos::new(chunk_x * 16, 0, 0),
                BlockKind::Stone.into(),
                &world,
            );
        }

        let ctx = CachedWorld::new(Arc::new(RwLock::new(world.into())), BlockPos::default());
        assert!(ctx.is_block_pos_solid(BlockPos::new(0, 0, 0)));
        assert!(ctx.is_block_pos_solid(BlockPos::new(32 * 16, 0, 0)));
        assert!(ctx.is_block_pos_solid(BlockPos::new(0, 0, 0)));
        assert!(!ctx.is_block_pos_passable(BlockPos::new(32 * 16, 0, 0)));
    }
}
