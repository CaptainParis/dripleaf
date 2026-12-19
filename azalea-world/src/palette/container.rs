use std::{
    fmt::Debug,
    io::{self, Cursor, Write},
    sync::Arc,
};

use azalea_block::BlockState;
use azalea_buf::{AzBuf, AzBufVar, BufReadError};
use azalea_core::{
    decode_errors::{DecodeErrorKind, record_decode_error},
    position::{ChunkSectionBiomePos, ChunkSectionBlockPos},
};
use azalea_registry::data::Biome;
use tracing::debug;

use super::{Palette, PaletteKind};
use crate::BitStorage;

/// The block states or biomes of a chunk section, as vanilla's
/// `PalettedContainer`.
///
/// Most containers hold a single value (all air, all stone, one biome), so
/// that case is kept inline and the container is two words; every other
/// container (linear, hashmap and global palettes) is boxed.
#[derive(Clone, Debug, PartialEq)]
pub struct PalettedContainer<S: PalletedContainerKind> {
    repr: Repr<S>,
}

#[derive(Clone, Debug, PartialEq)]
enum Repr<S: PalletedContainerKind> {
    /// Every entry is this value: vanilla's single value palette, with zero
    /// bits per entry and no storage. A container with a single value
    /// palette is always this.
    Single(S),
    /// Never a single value palette.
    Multi(Arc<Multi<S>>),
}

#[derive(Clone, Debug, PartialEq)]
struct Multi<S: PalletedContainerKind> {
    bits_per_entry: u8,
    /// This is usually a list of unique values that appear in the container so
    /// they can be indexed by the bit storage.
    ///
    /// Sometimes it doesn't contain anything if there's too many unique items
    /// in the bit storage, though.
    palette: Palette<S>,
    /// Compacted list of indices pointing to entry IDs in the Palette.
    storage: BitStorage,
}

pub trait PalletedContainerKind:
    Copy + Clone + Debug + Default + PartialEq + TryFrom<u32> + Into<u32>
{
    type SectionPos: SectionPos;

    fn size_bits() -> usize;

    fn size() -> usize {
        1 << (Self::size_bits() * 3)
    }

    fn bits_per_entry_to_palette_kind(bits_per_entry: u8) -> PaletteKind;

    /// The number of bits per entry the storage really uses for a container
    /// sent (or resized) with `bits_per_entry`, as vanilla's
    /// `PalettedContainer.Strategy.getConfiguration`: the global palette uses
    /// `ceillog2` of the registry size whatever the sent value is.
    /// `registry_size` is the size of the registry when it's only known at
    /// runtime (biomes).
    fn storage_bits(bits_per_entry: u8, registry_size: Option<usize>) -> u8;
}

/// `Mth.ceillog2`
fn ceil_log2(n: usize) -> u8 {
    if n <= 1 {
        0
    } else {
        (usize::BITS - (n - 1).leading_zeros()) as u8
    }
}
/// The fewest sent bits per entry that mean a global palette for `S`.
fn min_global_bits<S: PalletedContainerKind>() -> u8 {
    (0..=u8::MAX)
        .find(|&bits| S::bits_per_entry_to_palette_kind(bits) == PaletteKind::Global)
        // every kind has a global palette past some number of bits
        .unwrap_or(u8::MAX)
}
impl PalletedContainerKind for BlockState {
    type SectionPos = ChunkSectionBlockPos;

    fn size_bits() -> usize {
        4
    }

    fn bits_per_entry_to_palette_kind(bits_per_entry: u8) -> PaletteKind {
        match bits_per_entry {
            0 => PaletteKind::SingleValue,
            1..=4 => PaletteKind::Linear,
            5..=8 => PaletteKind::Hashmap,
            _ => PaletteKind::Global,
        }
    }

    fn storage_bits(bits_per_entry: u8, _registry_size: Option<usize>) -> u8 {
        match bits_per_entry {
            0 => 0,
            1..=4 => 4,
            5..=8 => bits_per_entry,
            _ => ceil_log2(BlockState::MAX_STATE as usize + 1),
        }
    }
}
impl PalletedContainerKind for Biome {
    type SectionPos = ChunkSectionBiomePos;

    fn size_bits() -> usize {
        2
    }

    fn bits_per_entry_to_palette_kind(bits_per_entry: u8) -> PaletteKind {
        match bits_per_entry {
            0 => PaletteKind::SingleValue,
            1..=3 => PaletteKind::Linear,
            _ => PaletteKind::Global,
        }
    }

    fn storage_bits(bits_per_entry: u8, registry_size: Option<usize>) -> u8 {
        match bits_per_entry {
            0..=3 => bits_per_entry,
            // without the biome registry's size, the sent value (a vanilla
            // server sends ceillog2 of its registry size); read() refuses
            // more than 32
            _ => registry_size.map_or(bits_per_entry, ceil_log2),
        }
    }
}

/// A trait for position types that are sometimes valid ways to index into a
/// chunk section.
pub trait SectionPos {
    fn coords(&self) -> (usize, usize, usize);
    fn new(x: usize, y: usize, z: usize) -> Self;
}
impl SectionPos for ChunkSectionBlockPos {
    fn coords(&self) -> (usize, usize, usize) {
        (self.x as usize, self.y as usize, self.z as usize)
    }

    fn new(x: usize, y: usize, z: usize) -> Self {
        ChunkSectionBlockPos {
            x: x as u8,
            y: y as u8,
            z: z as u8,
        }
    }
}
impl SectionPos for ChunkSectionBiomePos {
    fn coords(&self) -> (usize, usize, usize) {
        (self.x as usize, self.y as usize, self.z as usize)
    }

    fn new(x: usize, y: usize, z: usize) -> Self {
        ChunkSectionBiomePos {
            x: x as u8,
            y: y as u8,
            z: z as u8,
        }
    }
}

impl<S: PalletedContainerKind> PalettedContainer<S> {
    /// A container where every entry is `S::default()`.
    pub fn new() -> Self {
        PalettedContainer {
            repr: Repr::Single(S::default()),
        }
    }

    pub fn read(buf: &mut Cursor<&[u8]>) -> Result<Self, BufReadError> {
        Self::read_with_registry_size(buf, None)
    }

    /// Read a container as vanilla's `PalettedContainer.read`: the palette
    /// kind and storage size follow the sent bits per entry through
    /// [`PalletedContainerKind::storage_bits`], palette entries must be valid
    /// ids (`byIdOrThrow`), a linear palette holds at most 2^bits entries,
    /// and a long array of the wrong length is read and ignored (counted as
    /// [`DecodeErrorKind::Chunk`]).
    pub fn read_with_registry_size(
        buf: &mut Cursor<&[u8]>,
        registry_size: Option<usize>,
    ) -> Result<Self, BufReadError> {
        let sent_bits = u8::azalea_read(buf)?;
        let palette_type = S::bits_per_entry_to_palette_kind(sent_bits);
        let bits_per_entry = S::storage_bits(sent_bits, registry_size);
        if bits_per_entry > 32 {
            return Err(BufReadError::Custom(
                format!("Paletted container with {bits_per_entry} bits per entry").into(),
            ));
        }
        let palette = palette_type.read(buf)?;
        if let Palette::Linear(values) = &palette
            && values.len() > 1 << bits_per_entry
        {
            // LinearPalette.read writes into an array of 2^bits
            return Err(BufReadError::Custom(
                format!(
                    "Linear palette with {} entries for {bits_per_entry} bits",
                    values.len()
                )
                .into(),
            ));
        }
        let size = S::size();
        let expected_len = match 64usize.checked_div(bits_per_entry as usize) {
            Some(per_word) if per_word > 0 => size.div_ceil(per_word),
            _ => 0,
        };
        let data_len = azalea_buf::limits::read_collection_len(buf, 8)?;
        let storage_result = if data_len == expected_len {
            let mut words = Vec::with_capacity(data_len);
            for _ in 0..data_len {
                words.push(u64::azalea_read(buf)?);
            }
            BitStorage::new(
                bits_per_entry as usize,
                size,
                Some(words.into_boxed_slice()),
            )
        } else {
            debug!(
                "Paletted container data length {data_len} doesn't match expected {expected_len}, ignoring the data"
            );
            record_decode_error(DecodeErrorKind::Chunk);
            buf.set_position(buf.position() + data_len as u64 * 8);
            BitStorage::new(
                bits_per_entry as usize,
                size,
                if bits_per_entry == 0 {
                    Some(Box::new([]))
                } else {
                    None
                },
            )
        };
        let storage = storage_result.map_err(|e| {
            BufReadError::Custom(format!("Failed to create bit storage: {e:?}").into())
        })?;

        let repr = match palette {
            // a single value palette only comes with 0 sent bits, which every
            // kind stores in 0 bits
            Palette::SingleValue(value) => {
                debug_assert_eq!(bits_per_entry, 0);
                Repr::Single(value)
            }
            palette => Repr::Multi(Arc::new(Multi {
                bits_per_entry,
                palette,
                storage,
            })),
        };
        Ok(PalettedContainer { repr })
    }

    /// Calculates the index of the given position.
    pub fn index_from_pos(&self, pos: S::SectionPos) -> usize {
        let size_bits = S::size_bits();
        let (x, y, z) = pos.coords();
        (((y << size_bits) | z) << size_bits) | x
    }

    pub fn pos_from_index(&self, index: usize) -> S::SectionPos {
        let size_bits = S::size_bits();
        let mask = (1 << size_bits) - 1;
        S::SectionPos::new(
            index & mask,
            (index >> size_bits >> size_bits) & mask,
            (index >> size_bits) & mask,
        )
    }

    /// The number of bits each entry takes in the storage: 0 for a single
    /// value.
    pub fn bits_per_entry(&self) -> u8 {
        match &self.repr {
            Repr::Single(_) => 0,
            Repr::Multi(m) => m.bits_per_entry,
        }
    }

    /// The kind of palette the container uses, as it would be written.
    pub fn palette_kind(&self) -> PaletteKind {
        match &self.repr {
            Repr::Single(_) => PaletteKind::SingleValue,
            Repr::Multi(m) => (&m.palette).into(),
        }
    }

    /// The values of the palette (the one value of a single value palette),
    /// or `None` for the global palette, which can hold any value.
    pub fn palette_entries(&self) -> Option<&[S]> {
        match &self.repr {
            Repr::Single(value) => Some(std::slice::from_ref(value)),
            Repr::Multi(m) => match &m.palette {
                Palette::SingleValue(value) => Some(std::slice::from_ref(value)),
                Palette::Linear(values) | Palette::Hashmap(values) => Some(values),
                Palette::Global => None,
            },
        }
    }

    /// The palette indexes (global ids for the global palette), or `None`
    /// for a single value, whose zero-bit storage reads 0 everywhere.
    pub fn storage(&self) -> Option<&BitStorage> {
        match &self.repr {
            Repr::Single(_) => None,
            Repr::Multi(m) => Some(&m.storage),
        }
    }

    /// Returns the value at the given index.
    ///
    /// # Panics
    ///
    /// This function panics if the index is greater than or equal to the number
    /// of things in the storage. For example, for block states, it must be less
    /// than 4096.
    #[inline]
    pub fn get_at_index(&self, index: usize) -> S {
        match &self.repr {
            Repr::Single(value) => {
                // as the zero-bit storage did. network-safe: callers index
                // with positions inside a section (below size), not with
                // network values
                assert!(
                    index < S::size(),
                    "Index {index} out of bounds (must be less than {})",
                    S::size()
                );
                *value
            }
            Repr::Multi(m) => m.get_at_index(index),
        }
    }

    /// Returns the value at the given position.
    pub fn get(&self, pos: S::SectionPos) -> S {
        self.get_at_index(self.index_from_pos(pos))
    }

    /// The boxed container to set `value` in, upgrading a single value first
    /// when `value` differs from it; `Err` with the single value when it's
    /// the same (a set that changes nothing, wherever it is, as the zero-bit
    /// storage ignored it).
    #[inline]
    fn multi_for_set(&mut self, value: S) -> Result<&mut Multi<S>, S> {
        if let Repr::Single(single) = self.repr {
            if single.into() == value.into() {
                return Err(single);
            }
            self.repr = Repr::Multi(Arc::new(Multi::upgraded_from_single(single)));
        }
        match &mut self.repr {
            Repr::Multi(m) => Ok(Arc::make_mut(m)),
            // network-safe: a single value was replaced just above
            Repr::Single(_) => unreachable!("upgraded above"),
        }
    }

    /// Sets the ID at the given position and return the previous ID.
    pub fn get_and_set(&mut self, pos: S::SectionPos, value: S) -> S {
        let index = self.index_from_pos(pos);
        match self.multi_for_set(value) {
            Ok(m) => m.get_and_set(index, value),
            Err(single) => single,
        }
    }

    /// Sets the ID at the given index and return the previous ID. You probably
    /// want `.set` instead.
    pub fn set_at_index(&mut self, index: usize, value: S) {
        if let Ok(m) = self.multi_for_set(value) {
            m.set_at_index(index, value);
        }
    }

    /// Sets the ID at the given position and return the previous ID.
    pub fn set(&mut self, pos: S::SectionPos, value: S) {
        self.set_at_index(self.index_from_pos(pos), value);
    }

    /// The palette id of `value`, adding it to the palette (and resizing)
    /// when it isn't there.
    pub fn id_for(&mut self, value: S) -> usize {
        match self.multi_for_set(value) {
            Ok(m) => m.id_for(value),
            Err(_) => 0,
        }
    }

    pub fn write(&self, buf: &mut impl Write) -> io::Result<()> {
        match &self.repr {
            Repr::Single(value) => {
                // 0 bits, the value, and an empty long array
                0u8.azalea_write(buf)?;
                (*value).into().azalea_write_var(buf)?;
                0u32.azalea_write_var(buf)
            }
            Repr::Multi(m) => m.write(buf),
        }
    }
}

impl<S: PalletedContainerKind> Multi<S> {
    /// The boxed form of a container whose every entry is `single`, with
    /// room in its palette for the second value that the caller is about to
    /// set.
    ///
    /// It is what [`Self::on_resize`] makes of [`Self::single`], without the
    /// copy: a new storage reads 0 everywhere, and 0 is the id that `single`
    /// gets as the first value of the new palette. The first block placed in
    /// an empty section took two passes over its 4096 entries before.
    #[cold]
    fn upgraded_from_single(single: S) -> Self {
        let mut multi = Self::single(single).create_or_reuse_data(1);
        let id = multi.id_for(single);
        debug_assert_eq!(id, 0, "the first value of an empty palette");
        multi
    }

    /// A single value in the boxed form, only to be resized right away.
    #[cold]
    fn single(value: S) -> Self {
        Multi {
            bits_per_entry: 0,
            palette: Palette::SingleValue(value),
            // network-safe: empty data with 0 bits is always valid
            storage: BitStorage::new(0, S::size(), Some(Box::new([]))).unwrap(),
        }
    }

    #[inline]
    fn get_at_index(&self, index: usize) -> S {
        // first get the palette id
        let paletted_value = self.storage.get(index);
        // and then get the value from that id
        self.palette.value_for(paletted_value as usize)
    }

    fn get_and_set(&mut self, index: usize, value: S) -> S {
        let paletted_value = self.id_for(value);
        let old_paletted_value = self.storage.get_and_set(index, paletted_value as u64);
        self.palette.value_for(old_paletted_value as usize)
    }

    fn set_at_index(&mut self, index: usize, value: S) {
        let paletted_value = self.id_for(value);
        self.storage.set(index, paletted_value as u64);
    }

    fn create_or_reuse_data(&self, bits_per_entry: u8) -> Multi<S> {
        let new_palette_type = S::bits_per_entry_to_palette_kind(bits_per_entry);

        let old_palette_type = (&self.palette).into();
        if S::storage_bits(bits_per_entry, None) == self.bits_per_entry
            && new_palette_type == old_palette_type
        {
            return self.clone();
        }
        let storage_bits = S::storage_bits(bits_per_entry, None);
        let storage = BitStorage::new(
            storage_bits as usize,
            S::size(),
            (storage_bits == 0).then(|| Box::new([]) as Box<[u64]>),
        )
        // network-safe: storage_bits is at most 15 (a resize asks for at
        // most one bit more than a linear or hashmap palette has, and block
        // states past 8 bits get 15) and S::size() fits BitStorage
        .expect("valid bit storage");

        // sanity check
        debug_assert_eq!(storage.size(), S::size());

        let palette = new_palette_type.as_empty_palette();
        Multi {
            bits_per_entry: storage_bits,
            palette,
            storage,
        }
    }

    fn on_resize(&mut self, bits_per_entry: u8, value: S) -> usize {
        debug!(
            "Resizing PalettedContainer from {} bpe to {bits_per_entry} for {value:?} with palette={:?}",
            self.bits_per_entry, self.palette
        );
        // in vanilla this is always true, but it's sometimes false in purpur
        // servers
        // ```
        // assert!(bits_per_entry <= 5, "bits_per_entry must be <= 5");
        // ```
        let mut new_data = self.create_or_reuse_data(bits_per_entry);
        new_data.copy_from(&self.palette, &self.storage);
        *self = new_data;
        self.id_for(value)
    }

    fn copy_from(&mut self, palette: &Palette<S>, storage: &BitStorage) {
        if matches!(palette, Palette::Global) {
            for i in 0..storage.size() {
                let value = palette.value_for(storage.get(i) as usize);
                let id = self.id_for(value) as u64;
                self.storage.set(i, id);
            }
            return;
        }
        let mut lut = [0u64; 256];
        let mut seen = [false; 256];
        for i in 0..storage.size() {
            let old_id = storage.get(i) as usize;
            debug_assert!(old_id < 256, "non-global palette ids fit in 8 bits");
            if let (Some(slot), Some(seen_old)) = (lut.get_mut(old_id), seen.get_mut(old_id))
                && !*seen_old
            {
                *seen_old = true;
                *slot = self.id_for(palette.value_for(old_id)) as u64;
            }
        }
        for i in 0..storage.size() {
            let old_id = storage.get(i) as usize;
            let id = lut.get(old_id).copied().unwrap_or_default();
            self.storage.set(i, id);
        }
    }

    fn id_for(&mut self, value: S) -> usize {
        match &mut self.palette {
            Palette::SingleValue(v) => {
                if (*v).into() != value.into() {
                    self.on_resize(1, value)
                } else {
                    0
                }
            }
            Palette::Linear(palette) => {
                if let Some(index) = palette.iter().position(|&v| v.into() == value.into()) {
                    return index;
                }
                let capacity = 1usize << self.bits_per_entry;
                if capacity > palette.len() {
                    palette.push(value);
                    palette.len() - 1
                } else {
                    self.on_resize(self.bits_per_entry + 1, value)
                }
            }
            Palette::Hashmap(palette) => {
                // TODO? vanilla keeps this in memory as a hashmap, but it
                // should be benchmarked before changing it
                if let Some(index) = palette.iter().position(|v| (*v).into() == value.into()) {
                    return index;
                }
                let capacity = 1usize << self.bits_per_entry;
                if capacity > palette.len() {
                    palette.push(value);
                    palette.len() - 1
                } else {
                    self.on_resize(self.bits_per_entry + 1, value)
                }
            }
            Palette::Global => {
                let id: u32 = value.into();
                if u64::from(id) > self.storage.max_value() {
                    self.widen_global_storage(id);
                }
                id as usize
            }
        }
    }

    /// Give the storage of a global palette the bits `id` needs.
    ///
    /// The global palette of block states always has the bits of the last
    /// state. That of biomes has `ceillog2` of the registry's size, which is
    /// only known when a container is read with it. A container that grew out
    /// of its linear palette has 4 bits (ids below 16), and one read without
    /// the size has the bits that were sent. Storing a larger id there kept
    /// only its low bits: another biome.
    ///
    /// The storage gets at least the fewest bits that are sent for a global
    /// palette, so what [`Self::write`] writes reads back with the same bits.
    #[cold]
    fn widen_global_storage(&mut self, id: u32) {
        // the bits of `id` itself: 1..=32, since an id of 0 always fits
        let bits = ((u32::BITS - id.leading_zeros()) as u8).max(min_global_bits::<S>());
        let mut storage = BitStorage::new(bits as usize, S::size(), None)
            // network-safe: bits is 1..=32 (the fewest global bits are 4 for
            // biomes and 9 for block states) and S::size() fits BitStorage
            .expect("valid bit storage");
        // a storage without bits reads 0 everywhere, as it did
        for i in 0..self.storage.size() {
            storage.set(i, self.storage.get(i));
        }
        self.storage = storage;
        self.bits_per_entry = bits;
    }

    fn write(&self, buf: &mut impl Write) -> io::Result<()> {
        // vanilla writes the storage bits. A global palette read from a
        // container sent with a small registry (biomes) can have fewer bits
        // than the global range starts at, which would read back as another
        // palette kind; a vanilla server never sends one (it picks a linear
        // palette there), so this changes no vanilla bytes.
        let bits = if matches!(self.palette, Palette::Global)
            && S::bits_per_entry_to_palette_kind(self.bits_per_entry) != PaletteKind::Global
        {
            min_global_bits::<S>()
        } else {
            self.bits_per_entry
        };
        bits.azalea_write(buf)?;
        self.palette.write(buf)?;
        // 1.21.4 writes the length of the long array before it
        (self.storage.data.len() as u32).azalea_write_var(buf)?;
        for word in &self.storage.data {
            word.azalea_write(buf)?;
        }

        Ok(())
    }
}

impl<S: PalletedContainerKind> Default for PalettedContainer<S> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shortcut for the first other value in a single value container
    /// gives the storage, the palette and the id that the general resize
    /// gives.
    #[test]
    fn upgrading_a_single_value_matches_the_general_resize() {
        fn check<S: PalletedContainerKind>(single: u32, value: u32) {
            let value_of = |id: u32| S::try_from(id).unwrap_or_default();
            let (single, value) = (value_of(single), value_of(value));
            let mut shortcut = Multi::upgraded_from_single(single);
            assert_eq!(shortcut.get_at_index(S::size() - 1), single);
            let mut general = Multi::single(single);
            assert_eq!(shortcut.id_for(value), general.id_for(value));
            assert_eq!(shortcut, general);
            let (mut a, mut b) = (Vec::new(), Vec::new());
            shortcut.write(&mut a).unwrap();
            general.write(&mut b).unwrap();
            assert_eq!(a, b);
        }
        for (single, value) in [(0, 1), (1, 0), (14, 9000), (9000, 14)] {
            check::<BlockState>(single, value);
        }
        for (single, value) in [(0, 1), (1, 0), (5, 40), (40, 5)] {
            check::<Biome>(single, value);
        }
    }
}
