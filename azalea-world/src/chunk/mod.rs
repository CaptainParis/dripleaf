pub mod block_entities;
pub mod light;
pub mod partial;
pub mod storage;

use std::{
    fmt::Debug,
    io,
    io::{Cursor, Write},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use azalea_block::block_state::{BlockState, BlockStateIntegerRepr};
use azalea_buf::{AzBuf, BufReadError};
use azalea_core::{
    heightmap_kind::HeightmapKind,
    position::{ChunkBiomePos, ChunkBlockPos, ChunkSectionBiomePos, ChunkSectionBlockPos},
};
use azalea_registry::{builtin::BlockKind, data::Biome};
use tracing::warn;

use crate::{heightmap::Heightmap, palette::PalettedContainer};

const SECTION_HEIGHT: u32 = 16;

/// A single chunk in a world (16*?*16 blocks).
///
/// This only contains blocks and biomes. You can derive the height of the chunk
/// from the number of sections, but you need a [`ChunkStorage`] to get the
/// minimum Y coordinate.
///
/// [`ChunkStorage`]: crate::ChunkStorage
#[derive(Debug)]
pub struct Chunk {
    pub sections: Box<[Section]>,
    /// Heightmaps are used for identifying the surface blocks in a chunk.
    /// Usually for clients only `WorldSurface` and `MotionBlocking` are
    /// present.
    ///
    /// One entry per kind, in the order the server sent them. Look one up
    /// with [`Self::heightmap`]. A chunk has at most six, so a list is
    /// smaller and faster to walk on every block change than a map.
    pub heightmaps: Box<[(HeightmapKind, Heightmap)]>,
    /// Light as the server sent it (not used by physics; kept for replay).
    pub light: light::ChunkLight,
    /// Block entities as the server sent them, only while a client stores
    /// replay data. Empty otherwise.
    pub block_entities: block_entities::ChunkBlockEntities,
    /// The block-write count of the storage holding this chunk, set by
    /// `upsert` on [`WeakChunkStorage`](storage::WeakChunkStorage). `None`
    /// means writes are counted in [`unowned_block_writes`].
    writes: Option<WorldBlockWrites>,
}

/// A section of a chunk, i.e. a 16*16*16 block area.
#[derive(Debug)]
pub struct Section {
    /// The number of non-empty blocks in the section, which is initialized
    /// based on a value sent to us by the server.
    ///
    /// This may be updated every time [`Self::get_and_set_block_state`] is
    /// called.
    pub block_count: u16,
    /// Private so that every write goes through a setter that bumps
    /// [`Self::block_version`]. Read it with [`Self::states`].
    pub(crate) states: PalettedContainer<BlockState>,
    pub biomes: PalettedContainer<Biome>,
    /// See [`Self::block_version`].
    block_version: u64,
}

/// The epoch of the next section made (read, default, cloned or built with
/// [`Section::new`]): the high 40 bits of its [`Section::block_version`].
/// Starts at 1, so a version is never 0 before 2^40 sections are made. At
/// tens of thousands of sections a second, that takes centuries.
static SECTION_EPOCH: AtomicU64 = AtomicU64::new(1);

/// The low bits of a block version: the section's write count.
const WRITE_BITS: u32 = 24;
const WRITE_MASK: u64 = (1 << WRITE_BITS) - 1;

fn fresh_block_version() -> u64 {
    SECTION_EPOCH.fetch_add(1, Ordering::Relaxed) << WRITE_BITS
}

/// The version after one more write: the count wraps inside its 24 bits,
/// never into the epoch.
fn next_write(version: u64) -> u64 {
    (version & !WRITE_MASK) | (version.wrapping_add(1) & WRITE_MASK)
}

impl Default for Section {
    fn default() -> Self {
        Section::new(
            0,
            PalettedContainer::default(),
            PalettedContainer::default(),
        )
    }
}

/// A clone is a new section with a version of its own. Its content is equal,
/// so a reader keyed on versions only reads it again.
impl Clone for Section {
    fn clone(&self) -> Self {
        Section::new(self.block_count, self.states.clone(), self.biomes.clone())
    }
}

/// Equal blocks, count and biomes; the version is not content.
impl PartialEq for Section {
    fn eq(&self, other: &Self) -> bool {
        self.block_count == other.block_count
            && self.states == other.states
            && self.biomes == other.biomes
    }
}

/// Get the actual stored view distance for the selected view distance.
///
/// For some reason, Minecraft stores an extra 3 chunks.
pub fn calculate_chunk_storage_range(view_distance: u32) -> u32 {
    u32::max(view_distance, 2) + 3
}

impl Default for Chunk {
    fn default() -> Self {
        Chunk {
            sections: vec![Section::default(); (384 / 16) as usize].into(),
            heightmaps: Box::default(),
            light: light::ChunkLight::new((384 / 16) as usize),
            block_entities: Default::default(),
            writes: None,
        }
    }
}

impl Chunk {
    /// A chunk of these sections only (no heightmaps, block entities or
    /// light), counting its block writes in [`unowned_block_writes`].
    pub fn from_sections(sections: Box<[Section]>) -> Self {
        Chunk {
            light: light::ChunkLight::new(sections.len()),
            sections,
            heightmaps: Box::default(),
            block_entities: Default::default(),
            writes: None,
        }
    }

    /// The chunk's heightmap of `kind`, if the server sent one.
    pub fn heightmap(&self, kind: HeightmapKind) -> Option<&Heightmap> {
        self.heightmaps
            .iter()
            .find_map(|(k, heightmap)| (*k == kind).then_some(heightmap))
    }

    pub fn read_with_dimension_height(
        buf: &mut Cursor<&[u8]>,
        dimension_height: u32,
        min_y: i32,
        heightmaps_data: &[(HeightmapKind, Box<[u64]>)],
    ) -> Result<Self, BufReadError> {
        Self::read_with_dimension(buf, dimension_height, min_y, heightmaps_data, None)
    }

    /// Read a chunk's sections. `biome_registry_size` is the size of the
    /// biome registry, which sizes globally paletted biome storage as in
    /// vanilla (if it's `None`, the bits per entry the server sent are used).
    pub fn read_with_dimension(
        buf: &mut Cursor<&[u8]>,
        dimension_height: u32,
        min_y: i32,
        heightmaps_data: &[(HeightmapKind, Box<[u64]>)],
        biome_registry_size: Option<usize>,
    ) -> Result<Self, BufReadError> {
        // network-safe: SECTION_HEIGHT is the constant 16
        let section_count = dimension_height / SECTION_HEIGHT;
        let mut sections = Vec::with_capacity(section_count as usize);
        for _ in 0..section_count {
            let section = Section::read_with_biome_registry_size(buf, biome_registry_size)?;
            sections.push(section);
        }
        let sections = sections.into_boxed_slice();

        let mut heightmaps: Vec<(HeightmapKind, Heightmap)> =
            Vec::with_capacity(heightmaps_data.len());
        for (kind, data) in heightmaps_data {
            let heightmap = Heightmap::new(*kind, dimension_height, min_y, data.clone());
            // a kind that is sent twice keeps its place and takes the later
            // data, as a map did
            match heightmaps.iter_mut().find(|(k, _)| k == kind) {
                Some((_, sent_before)) => *sent_before = heightmap,
                None => heightmaps.push((*kind, heightmap)),
            }
        }

        Ok(Chunk {
            light: light::ChunkLight::new(sections.len()),
            sections,
            heightmaps: heightmaps.into_boxed_slice(),
            block_entities: Default::default(),
            writes: None,
        })
    }

    /// Replace every section's biomes with the containers in `buf` (the
    /// buffer of a `chunks_biomes` packet: one biome container per section,
    /// as in chunk data). Nothing changes if the buffer can't be read whole.
    pub fn replace_biomes(
        &mut self,
        buf: &mut Cursor<&[u8]>,
        biome_registry_size: Option<usize>,
    ) -> Result<(), BufReadError> {
        let mut biomes = Vec::with_capacity(self.sections.len());
        for _ in 0..self.sections.len() {
            biomes.push(PalettedContainer::<Biome>::read_with_registry_size(
                buf,
                biome_registry_size,
            )?);
        }
        for (section, b) in self.sections.iter_mut().zip(biomes) {
            section.biomes = b;
        }
        Ok(())
    }

    /// As vanilla `LevelChunk.setBlockState`: a block entity at `pos` goes
    /// when the block's type changes (a block's type decides whether it has
    /// one), and stays when only the state of the same block changes.
    fn block_changed(&mut self, pos: &ChunkBlockPos, old: BlockState, new: BlockState) {
        if !self.block_entities.is_empty() && BlockKind::from(old) != BlockKind::from(new) {
            // network-safe: a map remove by key, not an index
            self.block_entities.remove(pos);
        }
    }

    pub fn get_block_state(&self, pos: &ChunkBlockPos, min_y: i32) -> Option<BlockState> {
        get_block_state_from_sections(&self.sections, pos, min_y)
    }

    /// Count this chunk's block writes in `writes` (its storage's count, see
    /// [`ChunkStorageTrait::block_writes`](storage::ChunkStorageTrait::block_writes))
    /// instead of [`unowned_block_writes`]. A storage that hands its chunks a
    /// count must return it (plus the unowned count) from `block_writes`. The
    /// count stays with the chunk value (a chunk moved out of its storage,
    /// e.g. with `mem::take`, still counts there).
    pub fn count_block_writes_in(&mut self, writes: WorldBlockWrites) {
        self.writes = Some(writes);
    }

    fn set_block_state_inner(
        &mut self,
        pos: &ChunkBlockPos,
        state: BlockState,
        min_y: i32,
    ) -> Option<BlockState> {
        let section_index = section_index(pos.y, min_y);
        let Some(section) = self.sections.get_mut(section_index as usize) else {
            warn!(
                "Tried to set block state {state:?} at out-of-bounds relative chunk position {pos:?}"
            );
            return None;
        };
        let chunk_section_pos = ChunkSectionBlockPos::from(pos);
        let previous_state = section.get_and_set_block_state_uncounted(chunk_section_pos, state);
        count_block_write(self.writes.as_ref());

        for (_, heightmap) in self.heightmaps.iter_mut() {
            heightmap.update(pos, state, &self.sections);
        }
        self.block_changed(pos, previous_state, state);

        Some(previous_state)
    }

    #[must_use = "Use Chunk::set_block_state instead if you don't need the previous state"]
    pub fn get_and_set_block_state(
        &mut self,
        pos: &ChunkBlockPos,
        state: BlockState,
        min_y: i32,
    ) -> BlockState {
        self.set_block_state_inner(pos, state, min_y)
            .unwrap_or(BlockState::AIR)
    }

    pub fn set_block_state(&mut self, pos: &ChunkBlockPos, state: BlockState, min_y: i32) {
        let _ = self.set_block_state_inner(pos, state, min_y);
    }

    /// Get the biome at the given position, or `None` if it's out of bounds.
    ///
    /// `pos.y` is in biome cells (4 blocks each, see [`ChunkBiomePos`]).
    /// `min_y` is the world's lowest block y, as for the block getters.
    pub fn get_biome(&self, pos: ChunkBiomePos, min_y: i32) -> Option<Biome> {
        // A section is 4 biome cells tall and 16 blocks tall, so the two ys
        // meet in section coordinates. (Using the cell y as a block y read
        // the biome of a section 4 times too low.)
        let section_y = pos.y >> 2;
        let min_section_y = min_y >> 4;
        if section_y < min_section_y {
            // y position is out of bounds
            return None;
        }
        // no overflow: both are an i32 shifted right
        let section_index = (section_y - min_section_y) as usize;
        let Some(section) = self.sections.get(section_index) else {
            warn!("Tried to get biome at out-of-bounds relative chunk position {pos:?}",);
            return None;
        };
        let chunk_section_pos = ChunkSectionBiomePos::from(pos);
        Some(section.get_biome(chunk_section_pos))
    }
}

/// Get the block state at the given position from a list of sections. Returns
/// `None` if the position is out of bounds.
#[inline]
pub fn get_block_state_from_sections(
    sections: &[Section],
    pos: &ChunkBlockPos,
    min_y: i32,
) -> Option<BlockState> {
    if pos.y < min_y {
        // y position is out of bounds
        return None;
    }
    let section_index = section_index(pos.y, min_y) as usize;
    // y position out of bounds: None
    let section = sections.get(section_index)?;

    let chunk_section_pos = ChunkSectionBlockPos::from(pos);
    Some(section.get_block_state(chunk_section_pos))
}

impl AzBuf for Section {
    const MIN_ENCODED_SIZE: usize = 2; // the short block count (and two containers)

    fn azalea_read(buf: &mut Cursor<&[u8]>) -> Result<Self, BufReadError> {
        Self::read_with_biome_registry_size(buf, None)
    }
    fn azalea_write(&self, buf: &mut impl Write) -> io::Result<()> {
        self.block_count.azalea_write(buf)?;
        self.states.write(buf)?;
        self.biomes.write(buf)?;
        Ok(())
    }
}

impl Section {
    /// A section of these blocks and biomes, with a fresh
    /// [`Self::block_version`].
    pub fn new(
        block_count: u16,
        states: PalettedContainer<BlockState>,
        biomes: PalettedContainer<Biome>,
    ) -> Self {
        Section {
            block_count,
            states,
            biomes,
            block_version: fresh_block_version(),
        }
    }

    /// The section's block version, for cheap per-section change checks.
    ///
    /// It changes on every write through the block setters of this section or
    /// of [`Chunk`]. The high 40 bits are a process-wide epoch, unique per
    /// section made. The low 24 bits count writes and wrap. So the same version
    /// at the same place means the same blocks, if the reader reads at least
    /// every 2^24 - 1 writes. The block states are private to this crate, so
    /// no write can skip it. Never 0 before the epoch wraps. Biome
    /// writes do not change it; writing the state already there may or may not.
    pub fn block_version(&self) -> u64 {
        self.block_version
    }

    /// Read a section; see [`Chunk::read_with_dimension`] for
    /// `biome_registry_size`.
    pub fn read_with_biome_registry_size(
        buf: &mut Cursor<&[u8]>,
        biome_registry_size: Option<usize>,
    ) -> Result<Self, BufReadError> {
        // 1.21.4 LevelChunkSection.read: nonEmptyBlockCount, states, biomes
        // (no fluid count)
        let block_count = u16::azalea_read(buf)?;

        // this is commented out because the vanilla server is wrong
        // TODO: ^ this comment was written ages ago. needs more investigation.
        // assert!(
        //     block_count <= 16 * 16 * 16,
        //     "A section has more blocks than what should be possible. This is
        // a bug!" );

        let states = PalettedContainer::<BlockState>::read(buf)?;

        // every stored value is at most 2^bits - 1, so only a storage that
        // can hold a value past the last state needs its entries checked.
        // That is the global palette (15 bits). Other palettes store indexes
        // of at most 8 bits, and PaletteKind::read already checked their state
        // ids. An index past the palette's end reads as air, as before. A
        // single value has no storage (0 bits).
        let max_stored = (1u64 << states.bits_per_entry()) - 1;
        if max_stored > BlockState::MAX_STATE as u64
            && let Some(storage) = states.storage()
        {
            for i in 0..storage.size() {
                if !BlockState::is_valid_state(storage.get(i) as BlockStateIntegerRepr) {
                    return Err(BufReadError::Custom(
                        format!(
                            "Invalid block state {} (index {i}) found in section.",
                            storage.get(i)
                        )
                        .into(),
                    ));
                }
            }
        }

        let biomes = PalettedContainer::<Biome>::read_with_registry_size(buf, biome_registry_size)?;
        Ok(Section::new(block_count, states, biomes))
    }

    /// The block states of this section, read-only.
    ///
    /// To write one, use [`Self::set_block_state`] or
    /// [`Self::get_and_set_block_state`] (or the methods on [`Chunk`], which
    /// also count the write in the chunk's storage). They keep
    /// [`Self::block_version`] and [`Self::block_count`] right, which a write
    /// straight into the container would not.
    pub fn states(&self) -> &PalettedContainer<BlockState> {
        &self.states
    }

    pub fn get_block_state(&self, pos: ChunkSectionBlockPos) -> BlockState {
        self.states.get(pos)
    }
    /// [`Self::get_and_set_block_state`] without the previous state.
    pub fn set_block_state(&mut self, pos: ChunkSectionBlockPos, state: BlockState) {
        self.get_and_set_block_state(pos, state);
    }
    /// Set a block of this section, counted in [`unowned_block_writes`]. A
    /// section doesn't know its world. To count the write in the storage's
    /// count, write through the methods on [`Chunk`] instead.
    pub fn get_and_set_block_state(
        &mut self,
        pos: ChunkSectionBlockPos,
        state: BlockState,
    ) -> BlockState {
        count_block_write(None);
        self.get_and_set_block_state_uncounted(pos, state)
    }

    /// [`Self::get_and_set_block_state`] for a caller that counts the write.
    fn get_and_set_block_state_uncounted(
        &mut self,
        pos: ChunkSectionBlockPos,
        state: BlockState,
    ) -> BlockState {
        let previous_state = self.states.get_and_set(pos, state);
        self.block_version = next_write(self.block_version);

        // Count blocks as vanilla does. The count starts as the server's,
        // which can be lower than the number of blocks, so it saturates
        // instead of wrapping.
        match (previous_state.counts_as_air(), state.counts_as_air()) {
            (true, false) => self.block_count = self.block_count.saturating_add(1),
            (false, true) => self.block_count = self.block_count.saturating_sub(1),
            _ => {}
        }

        previous_state
    }

    pub fn get_biome(&self, pos: ChunkSectionBiomePos) -> Biome {
        self.biomes.get(pos)
    }
}

/// A world's block-write count: how many single-block writes the chunks of
/// one chunk storage have had ([`Chunk`]'s `set_block_state` and
/// `get_and_set_block_state`). Shared by the storage and its chunks; a clone
/// is the same count.
#[derive(Clone, Debug, Default)]
pub struct WorldBlockWrites(Arc<AtomicU64>);

impl WorldBlockWrites {
    pub fn new() -> Self {
        Self::default()
    }

    /// The count so far.
    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    /// Count one more write: a block, or a whole chunk put in the storage.
    pub(crate) fn increment(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

static UNOWNED_BLOCK_WRITES: AtomicU64 = AtomicU64::new(0);

fn count_block_write(writes: Option<&WorldBlockWrites>) {
    match writes {
        Some(w) => w.increment(),
        None => {
            UNOWNED_BLOCK_WRITES.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// How many single-block writes this process has made to chunks that no
/// storage counts: a chunk never put in a [`WeakChunkStorage`] (`upsert`), or
/// any write straight to a [`Section`] ([`Section::get_and_set_block_state`]).
/// Every storage's [`ChunkStorageTrait::block_writes`] includes it.
///
/// If a world's [`ChunkStorageTrait::block_writes`] is unchanged, none of its
/// blocks changed, as long as every write went through the setters of
/// [`Chunk`] or [`Section`]. Writes straight to `states` are not counted.
/// Uses relaxed ordering: a write from another app's thread may show late.
///
/// [`WeakChunkStorage`]: storage::WeakChunkStorage
/// [`ChunkStorageTrait::block_writes`]: storage::ChunkStorageTrait::block_writes
pub fn unowned_block_writes() -> u64 {
    UNOWNED_BLOCK_WRITES.load(Ordering::Relaxed)
}

/// Whether block `y` is inside a world that starts at `min_y` and is `height`
/// blocks tall. Dimensions come from the server, so this can't overflow.
#[inline]
pub(crate) fn y_in_world(y: i32, min_y: i32, height: u32) -> bool {
    let (y, min_y) = (i64::from(y), i64::from(min_y));
    y >= min_y && y < min_y + i64::from(height)
}

/// Get the index of where a section is in a chunk based on its y coordinate
/// and the minimum y coordinate of the world.
#[inline]
pub fn section_index(y: i32, min_y: i32) -> u32 {
    if y < min_y {
        #[cfg(debug_assertions)]
        tracing::warn!("y ({y}) must be at least {min_y}");
        #[cfg(not(debug_assertions))]
        tracing::trace!("y ({y}) must be at least {min_y}")
    };
    let min_section_index = min_y >> 4;
    ((y >> 4) - min_section_index) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::{PaletteKind, PalletedContainerKind, SectionPos};

    // the section block version

    fn stone() -> BlockState {
        BlockKind::Stone.into()
    }

    /// Air, cave air and void air all count as air, as in vanilla's
    /// `LevelChunkSection.recalcBlockCounts`. The count never wraps, even if
    /// the server's count is lower than the number of blocks.
    #[test]
    fn the_block_count_is_vanillas_and_never_wraps() {
        let cave: BlockState = BlockKind::CaveAir.into();
        let void: BlockState = BlockKind::VoidAir.into();
        let p = ChunkSectionBlockPos::new(1, 2, 3);
        let mut s = Section::default();
        assert_eq!(s.block_count, 0);
        s.get_and_set_block_state(p, stone());
        assert_eq!(s.block_count, 1);
        s.get_and_set_block_state(p, cave);
        assert_eq!(s.block_count, 0, "stone to cave air: one block fewer");
        s.get_and_set_block_state(p, void);
        assert_eq!(s.block_count, 0, "cave air to void air: still none");
        s.get_and_set_block_state(p, stone());
        assert_eq!(s.block_count, 1);
        // the server said 0 with a block in the section
        s.block_count = 0;
        s.get_and_set_block_state(p, BlockState::AIR);
        assert_eq!(s.block_count, 0, "no wrap below 0");
        // the largest count the server can send
        s.block_count = u16::MAX;
        s.get_and_set_block_state(p, stone());
        assert_eq!(s.block_count, u16::MAX, "no wrap above the top");
    }

    /// `states` is private, so the only write to a section's blocks from
    /// outside this crate is a setter. `set_block_state` is one: it moves the
    /// version and the count, and `states()` reads what it wrote.
    #[test]
    fn section_set_block_state_moves_the_version_and_the_count() {
        let p = ChunkSectionBlockPos::new(4, 5, 6);
        let mut s = Section::default();
        let before = s.block_version();
        s.set_block_state(p, stone());
        assert_ne!(s.block_version(), before);
        assert_eq!(s.block_count, 1);
        assert_eq!(s.states().get(p), stone());
        assert_eq!(s.get_block_state(p), stone());
    }

    #[test]
    fn every_block_setter_moves_the_section_version() {
        let mut c = Chunk::default();
        let p = ChunkBlockPos::new(1, 5, 2);
        let other = c.sections[1].block_version();
        let mut seen = vec![c.sections[0].block_version()];
        c.set_block_state(&p, stone(), 0);
        seen.push(c.sections[0].block_version());
        let _ = c.get_and_set_block_state(&p, BlockState::AIR, 0);
        seen.push(c.sections[0].block_version());
        let _ = c.sections[0].get_and_set_block_state(ChunkSectionBlockPos::new(1, 5, 2), stone());
        seen.push(c.sections[0].block_version());
        for w in seen.windows(2) {
            assert_ne!(w[0], w[1], "{seen:?}");
        }
        assert_eq!(
            c.sections[1].block_version(),
            other,
            "another section's version stays"
        );
        // a biome write is no block write
        let v = c.sections[0].block_version();
        let b0 = ChunkSectionBiomePos::new(0, 0, 0);
        let b = c.sections[0].get_biome(b0);
        c.sections[0].biomes.set(b0, b);
        assert_eq!(c.sections[0].block_version(), v);
    }

    #[test]
    fn a_new_section_never_takes_a_version_an_earlier_section_had() {
        use std::collections::HashSet;
        let mut seen = HashSet::new();
        let mut s = Section::default();
        seen.insert(s.block_version());
        for i in 0..1000u16 {
            let _ =
                s.get_and_set_block_state(ChunkSectionBlockPos::new((i % 16) as u8, 0, 0), stone());
            assert!(seen.insert(s.block_version()));
        }
        let mut bytes = Vec::new();
        s.azalea_write(&mut bytes).unwrap();
        let mut fresh = Vec::new();
        for _ in 0..500 {
            fresh.push(Section::default().block_version());
            fresh.push(s.clone().block_version());
            fresh.push(
                Section::azalea_read(&mut Cursor::new(bytes.as_slice()))
                    .unwrap()
                    .block_version(),
            );
            fresh.push(
                Section::new(0, PalettedContainer::new(), PalettedContainer::new()).block_version(),
            );
        }
        for c in Chunk::default().sections.iter() {
            fresh.push(c.block_version());
        }
        for v in fresh {
            assert!(seen.insert(v), "version {v:#x} seen before");
            assert_ne!(v, 0);
        }
    }

    #[test]
    fn a_write_never_takes_another_sections_version() {
        // a section made after `a` holds the next epoch: writes to `a` stay in
        // its own epoch
        let mut a = Section::default();
        let b = Section::default();
        for i in 0..64u8 {
            let _ =
                a.get_and_set_block_state(ChunkSectionBlockPos::new(i % 16, i / 16, 0), stone());
            assert_ne!(a.block_version(), b.block_version());
        }
        assert_eq!(
            a.block_version() & WRITE_MASK,
            64,
            "the low 24 bits count the writes"
        );
    }

    #[test]
    fn the_version_splits_into_a_40_bit_epoch_and_a_24_bit_write_count() {
        // a fresh section: its epoch in the high 40 bits, no writes
        let v = fresh_block_version();
        assert_eq!(v & WRITE_MASK, 0);
        assert_ne!(v >> WRITE_BITS, 0, "the epoch starts at 1: never 0");
        // a write counts in the low 24 bits only
        assert_eq!(next_write(v), v + 1);
        // the count wraps inside its own bits, after exactly 2^24 writes: the
        // epoch is never touched
        let full = (7 << WRITE_BITS) | WRITE_MASK;
        assert_eq!(next_write(full), 7 << WRITE_BITS);
        let mut w = 9 << WRITE_BITS;
        for _ in 0..3 {
            w = next_write(w);
        }
        assert_eq!((w >> WRITE_BITS, w & WRITE_MASK), (9, 3));
        assert_eq!(WRITE_BITS, 24);
        assert_eq!(WRITE_MASK, (1 << 24) - 1);
    }

    #[test]
    fn section_equality_ignores_the_version() {
        let mut s = Section::default();
        let _ = s.get_and_set_block_state(ChunkSectionBlockPos::new(1, 2, 3), stone());
        let t = s.clone();
        assert_ne!(s.block_version(), t.block_version());
        assert_eq!(s, t);
    }

    /// A chunk of `sections` sections where biome cell `y` of section `i`
    /// (cell x 1, z 2) is biome `i * 4 + y + 1`.
    fn chunk_with_a_biome_per_cell_y(sections: usize) -> Chunk {
        let mut chunk = Chunk::from_sections(vec![Section::default(); sections].into());
        for (i, section) in chunk.sections.iter_mut().enumerate() {
            for y in 0..4u8 {
                let biome = Biome::from(i as u32 * 4 + u32::from(y) + 1);
                section
                    .biomes
                    .set(ChunkSectionBiomePos::new(1, y, 2), biome);
            }
        }
        chunk
    }

    /// The cell y was used as a block y (and compared to the block `min_y`),
    /// so every biome was read from a section 4 times too low, and the
    /// biomes of the lowest cells of a world below y 0 were out of bounds.
    #[test]
    fn get_biome_reads_the_cell_of_the_block_in_every_section() {
        for (min_y, sections) in [(-64, 24), (0, 16), (-2032, 254), (16, 4)] {
            let chunk = chunk_with_a_biome_per_cell_y(sections);
            let top = min_y + sections as i32 * 16;
            for y in min_y..top {
                let block = azalea_core::position::BlockPos::new(5, y, 9);
                let cell = ((y - min_y) / 4) as u32;
                assert_eq!(
                    chunk.get_biome(ChunkBiomePos::from(block), min_y),
                    Some(Biome::from(cell + 1)),
                    "y {y} in a world from {min_y}"
                );
            }
            for y in [min_y - 1, min_y - 4, min_y - 64, top, top + 3, top + 1000] {
                let block = azalea_core::position::BlockPos::new(5, y, 9);
                assert_eq!(
                    chunk.get_biome(ChunkBiomePos::from(block), min_y),
                    None,
                    "y {y} is outside a world from {min_y} to {top}"
                );
            }
        }
        // no overflow at the ends of i32
        let chunk = Chunk::default();
        for y in [i32::MIN, i32::MAX] {
            for min_y in [i32::MIN, -64, i32::MAX] {
                let pos = ChunkBiomePos { x: 0, y, z: 0 };
                let _ = chunk.get_biome(pos, min_y);
            }
        }
    }

    #[test]
    fn y_in_world_never_overflows() {
        assert!(y_in_world(-64, -64, 384));
        assert!(y_in_world(319, -64, 384));
        assert!(!y_in_world(320, -64, 384));
        assert!(!y_in_world(-65, -64, 384));
        assert!(!y_in_world(0, 0, 0));
        // `min_y + height as i32` overflowed for these
        assert!(y_in_world(i32::MAX, i32::MAX, u32::MAX));
        assert!(y_in_world(i32::MAX, -64, u32::MAX));
        assert!(!y_in_world(i32::MIN, -64, u32::MAX));
        assert!(y_in_world(i32::MIN, i32::MIN, 1));
    }

    #[test]
    fn test_section_index() {
        assert_eq!(section_index(0, 0), 0);
        assert_eq!(section_index(128, 0), 8);
        assert_eq!(section_index(127, 0), 7);
        assert_eq!(section_index(0, -64), 4);
        assert_eq!(section_index(-64, -64), 0);
        assert_eq!(section_index(-49, -64), 0);
        assert_eq!(section_index(-48, -64), 1);
        assert_eq!(section_index(128, -64), 12);
    }

    #[test]
    fn serialize_and_deserialize_section() {
        let mut states = PalettedContainer::new();

        states.set(
            SectionPos::new(1, 2, 3),
            BlockState::try_from(BlockState::MAX_STATE).unwrap(),
        );
        states.set(
            SectionPos::new(4, 5, 6),
            BlockState::try_from(BlockState::MAX_STATE).unwrap(),
        );
        let biomes = PalettedContainer::new();
        let section = Section::new(2, states, biomes);

        let mut buf = Vec::new();
        section.azalea_write(&mut buf).unwrap();

        let mut cur = Cursor::new(buf.as_slice());
        let deserialized_section = Section::azalea_read(&mut cur).unwrap();
        assert_eq!(cur.position(), buf.len() as u64);

        assert_eq!(section, deserialized_section);
    }

    /// The section read the old way, with every entry checked, before the
    /// block-state check was limited to storages that can hold an invalid
    /// id. The tests below compare against it.
    fn read_with_full_state_check(buf: &mut Cursor<&[u8]>) -> Result<Section, BufReadError> {
        let block_count = u16::azalea_read(buf)?;
        let states = PalettedContainer::<BlockState>::read(buf)?;
        // a single value has no storage: every index is 0, a valid state
        if let Some(storage) = states.storage() {
            for i in 0..storage.size() {
                if !BlockState::is_valid_state(storage.get(i) as BlockStateIntegerRepr) {
                    return Err(BufReadError::Custom(
                        format!(
                            "Invalid block state {} (index {i}) found in section.",
                            storage.get(i)
                        )
                        .into(),
                    ));
                }
            }
        }
        let biomes = PalettedContainer::<Biome>::read_with_registry_size(buf, None)?;
        Ok(Section::new(block_count, states, biomes))
    }

    /// Read `bytes` with the real reader and the old one. Both must give the
    /// same result (the same section, or the same error) and stop at the same
    /// position.
    fn assert_reads_as_before(bytes: &[u8]) -> Result<Section, String> {
        let mut new_cur = Cursor::new(bytes);
        let mut old_cur = Cursor::new(bytes);
        let new = Section::azalea_read(&mut new_cur).map_err(|e| format!("{e:?}"));
        let old = read_with_full_state_check(&mut old_cur).map_err(|e| format!("{e:?}"));
        assert_eq!(new, old);
        if new.is_ok() {
            assert_eq!(new_cur.position(), old_cur.position());
        }
        new
    }

    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 33
        }
    }

    /// A section in the 1.21.4 wire format with `sent_bits`, the given
    /// palette ids (ignored for the global palette) and storage words made
    /// by `entry(index)`; single-value biomes.
    fn section_bytes(
        sent_bits: u8,
        palette: &[u32],
        mut entry: impl FnMut(usize) -> u64,
    ) -> Vec<u8> {
        use azalea_buf::AzBufVar;
        let storage_bits = BlockState::storage_bits(sent_bits, None) as usize;
        let mut buf = Vec::new();
        100u16.azalea_write(&mut buf).unwrap();
        sent_bits.azalea_write(&mut buf).unwrap();
        match BlockState::bits_per_entry_to_palette_kind(sent_bits) {
            PaletteKind::SingleValue => palette[0].azalea_write_var(&mut buf).unwrap(),
            PaletteKind::Linear | PaletteKind::Hashmap => {
                (palette.len() as u32).azalea_write_var(&mut buf).unwrap();
                for id in palette {
                    id.azalea_write_var(&mut buf).unwrap();
                }
            }
            PaletteKind::Global => {}
        }
        if let Some(per_word) = 64usize.checked_div(storage_bits) {
            let words = 4096usize.div_ceil(per_word);
            (words as u32).azalea_write_var(&mut buf).unwrap();
            let mask = (1u64 << storage_bits) - 1;
            for w in 0..words {
                let mut word = 0u64;
                for j in 0..per_word {
                    let i = w * per_word + j;
                    if i < 4096 {
                        word |= (entry(i) & mask) << (j * storage_bits);
                    }
                }
                word.azalea_write(&mut buf).unwrap();
            }
        } else {
            0u32.azalea_write_var(&mut buf).unwrap();
        }
        0u8.azalea_write(&mut buf).unwrap();
        0u32.azalea_write_var(&mut buf).unwrap();
        0u32.azalea_write_var(&mut buf).unwrap();
        buf
    }

    #[test]
    fn global_section_with_invalid_state_is_rejected() {
        let max = BlockState::MAX_STATE as u64;
        for sent_bits in [9u8, 15] {
            // all valid
            let ok = section_bytes(sent_bits, &[], |i| i as u64 % (max + 1));
            assert!(assert_reads_as_before(&ok).is_ok());
            // one entry just past the last state
            let bad = section_bytes(sent_bits, &[], |i| if i == 777 { max + 1 } else { 1 });
            let err = assert_reads_as_before(&bad).unwrap_err();
            assert!(
                err.contains(&format!("Invalid block state {} (index 777)", max + 1)),
                "{err}"
            );
            // the largest value 15 bits can hold
            let bad = section_bytes(sent_bits, &[], |i| if i == 4095 { 0x7fff } else { 0 });
            let err = assert_reads_as_before(&bad).unwrap_err();
            assert!(
                err.contains("Invalid block state 32767 (index 4095)"),
                "{err}"
            );
        }
    }

    #[test]
    fn non_global_section_reads_as_before() {
        let mut rng = Lcg(20_261_123);
        for sent_bits in 0u8..=8 {
            let kind = BlockState::bits_per_entry_to_palette_kind(sent_bits);
            let storage_bits = BlockState::storage_bits(sent_bits, None);
            let max_len = match kind {
                PaletteKind::SingleValue => 1,
                _ => 1usize << storage_bits,
            };
            for len in [1, 2, 3, max_len / 2, max_len] {
                let len = len.clamp(1, max_len);
                for _round in 0..4 {
                    let palette: Vec<u32> = (0..len)
                        .map(|_| (rng.next() % (BlockState::MAX_STATE as u64 + 1)) as u32)
                        .collect();
                    // any index the storage can hold, past the palette's
                    // length too
                    let bytes = section_bytes(sent_bits, &palette, |_| rng.next());
                    let section = assert_reads_as_before(&bytes)
                        .unwrap_or_else(|e| panic!("bits {sent_bits} len {len}: {e}"));
                    let old = read_with_full_state_check(&mut Cursor::new(&bytes[..])).unwrap();
                    for i in 0..4096 {
                        let pos = section.states.pos_from_index(i);
                        assert_eq!(section.get_block_state(pos), old.get_block_state(pos));
                    }
                }
            }
        }
    }

    #[test]
    fn invalid_palette_entry_is_rejected() {
        let bad = u32::from(BlockState::MAX_STATE) + 1;
        for sent_bits in [0u8, 4, 6] {
            let palette = if sent_bits == 0 {
                vec![bad]
            } else {
                vec![1, bad]
            };
            let bytes = section_bytes(sent_bits, &palette, |_| 0);
            let err = assert_reads_as_before(&bytes).unwrap_err();
            assert!(
                err.contains(&format!("Invalid palette entry {bad}")),
                "{err}"
            );
        }
    }

    /// The checked-in fuzz seeds for `chunk_section` (two bytes of target
    /// parameters, then sections back to back) read as before, section by
    /// section, with every sent bit width tried on each seed's sections.
    #[test]
    fn corpus_sections_read_as_before() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/chunk_section");
        let mut seeds = 0;
        let mut sections = 0;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let data = std::fs::read(entry.unwrap().path()).unwrap();
            seeds += 1;
            if data.len() < 2 {
                continue;
            }
            let mut pos = 2usize;
            while pos < data.len() {
                let rest = &data[pos..];
                let mut cur = Cursor::new(rest);
                match assert_reads_as_before(rest) {
                    Ok(_) => {
                        Section::azalea_read(&mut cur).unwrap();
                        sections += 1;
                        pos += cur.position() as usize;
                    }
                    Err(_) => break,
                }
            }
            // the same bytes with the bits-per-entry byte forced to every
            // value: valid and invalid states, all palette kinds
            if data.len() > 4 {
                for bits in 0..=u8::MAX {
                    let mut v = data[2..].to_vec();
                    v[2] = bits;
                    let _ = assert_reads_as_before(&v);
                }
            }
        }
        assert!(seeds >= 8, "{seeds} seeds in {dir:?}");
        assert!(sections > 0);
    }

    /// The bytes of a chunk of `sections` empty sections.
    fn empty_chunk_bytes(sections: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        for _ in 0..sections {
            Section::default().azalea_write(&mut bytes).unwrap();
        }
        bytes
    }

    /// A chunk has one heightmap per kind, in the order they were sent. A
    /// kind that is sent twice takes the later data. Every one of them
    /// follows a block change.
    #[test]
    fn heightmaps_are_kept_once_per_kind_in_the_order_sent() {
        use HeightmapKind::{MotionBlocking, OceanFloor, WorldSurface};
        // 9 bits for each of 256 columns of a world 384 high: 37 longs. The
        // lowest bits of the first one are the column at 0, 0.
        let longs = |height: u64| -> Box<[u64]> { vec![height; 37].into() };
        let bytes = empty_chunk_bytes(24);
        let mut chunk = Chunk::read_with_dimension_height(
            &mut Cursor::new(&bytes),
            384,
            -64,
            &[
                (MotionBlocking, longs(1)),
                (WorldSurface, longs(2)),
                (MotionBlocking, longs(3)),
            ],
        )
        .unwrap();
        let kinds: Vec<_> = chunk.heightmaps.iter().map(|(kind, _)| *kind).collect();
        assert_eq!(kinds, [MotionBlocking, WorldSurface]);
        for (kind, heightmap) in chunk.heightmaps.iter() {
            assert_eq!(*kind, heightmap.kind);
        }
        let first = |chunk: &Chunk, kind| {
            let heightmap: &Heightmap = chunk.heightmap(kind).expect("sent");
            heightmap.get_first_available(0, 0)
        };
        assert_eq!(first(&chunk, MotionBlocking), -64 + 3, "the later data");
        assert_eq!(first(&chunk, WorldSurface), -64 + 2);
        assert!(chunk.heightmap(OceanFloor).is_none());

        chunk.set_block_state(&ChunkBlockPos::new(0, 70, 0), stone(), -64);
        assert_eq!(first(&chunk, MotionBlocking), 71);
        assert_eq!(first(&chunk, WorldSurface), 71);
    }

    /// What a chunk holds next to its sections is small while it is unused:
    /// two boxed lists, the light's empty table and a null pointer for the
    /// block entities. (With a map of heightmaps and the block entities
    /// inline, it was nearly twice the size.)
    #[test]
    fn a_chunk_is_small_next_to_its_sections() {
        assert!(size_of::<Chunk>() <= 96, "{}", size_of::<Chunk>());
        let bytes = empty_chunk_bytes(24);
        let chunk =
            Chunk::read_with_dimension_height(&mut Cursor::new(&bytes), 384, -64, &[]).unwrap();
        assert_eq!(chunk.light.heap_bytes(), 0);
        assert_eq!(chunk.block_entities.heap_bytes(), 0);
        assert!(chunk.heightmaps.is_empty());
    }
}
