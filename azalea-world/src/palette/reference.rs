//! The paletted container as it was before the single-value case was kept
//! inline: every container held its bits, palette and bit
//! storage in one 104-byte struct. Kept verbatim as the oracle for the
//! equivalence tests in `tests.rs`.

// kept whole, though the tests don't call every method
#![allow(dead_code)]

use std::{
    fmt::Debug,
    io::{self, Cursor, Write},
};

use azalea_buf::{AzBuf, AzBufVar, BufReadError};
use azalea_core::decode_errors::{DecodeErrorKind, record_decode_error};
use tracing::debug;

use super::{Palette, PaletteKind, PalletedContainerKind, SectionPos};
use crate::BitStorage;

#[derive(Clone, Debug, PartialEq)]
pub struct OldPalettedContainer<S: PalletedContainerKind> {
    pub bits_per_entry: u8,
    /// This is usually a list of unique values that appear in the container so
    /// they can be indexed by the bit storage.
    ///
    /// Sometimes it doesn't contain anything if there's too many unique items
    /// in the bit storage, though.
    pub palette: Palette<S>,
    /// Compacted list of indices pointing to entry IDs in the Palette.
    pub storage: BitStorage,
}

impl<S: PalletedContainerKind> OldPalettedContainer<S> {
    pub fn new() -> Self {
        let palette = Palette::SingleValue(S::default());
        let size = S::size();
        // network-safe: empty data with 0 bits is always valid
        let storage = BitStorage::new(0, size, Some(Box::new([]))).unwrap();

        OldPalettedContainer {
            bits_per_entry: 0,
            palette,
            storage,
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

        let mut storage = BitStorage::new(
            bits_per_entry as usize,
            size,
            if bits_per_entry == 0 {
                Some(Box::new([]))
            } else {
                // we're going to update the data after creating the bitstorage
                None
            },
        )
        .map_err(|e| BufReadError::Custom(format!("Failed to create bit storage: {e:?}").into()))?;

        // now read the data. 1.21.4 prefixes the long array with its length
        // (PalettedContainer.read -> FriendlyByteBuf.readLongArray(long[])). if
        // the length doesn't match the storage we expect, vanilla reads the
        // longs into a new array and throws it away, so the storage stays
        // zeroed. we do the same.
        let data_len = azalea_buf::limits::read_collection_len(buf, 8)?;
        if data_len == storage.data.len() {
            for word in storage.data.iter_mut() {
                *word = u64::azalea_read(buf)?;
            }
        } else {
            debug!(
                "Paletted container data length {data_len} doesn't match expected {}, ignoring the data",
                storage.data.len()
            );
            record_decode_error(DecodeErrorKind::Chunk);
            // network-safe: read_collection_len checked that data_len * 8
            // bytes are left
            buf.set_position(buf.position() + data_len as u64 * 8);
        }

        Ok(OldPalettedContainer {
            bits_per_entry,
            palette,
            storage,
        })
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

    /// Returns the value at the given index.
    ///
    /// # Panics
    ///
    /// This function panics if the index is greater than or equal to the number
    /// of things in the storage. For example, for block states, it must be less
    /// than 4096.
    #[inline]
    pub fn get_at_index(&self, index: usize) -> S {
        // first get the palette id
        let paletted_value = self.storage.get(index);
        // and then get the value from that id
        self.palette.value_for(paletted_value as usize)
    }

    /// Returns the value at the given position.
    pub fn get(&self, pos: S::SectionPos) -> S {
        self.get_at_index(self.index_from_pos(pos))
    }

    /// Sets the ID at the given position and return the previous ID.
    pub fn get_and_set(&mut self, pos: S::SectionPos, value: S) -> S {
        let paletted_value = self.id_for(value);
        let old_paletted_value = self
            .storage
            .get_and_set(self.index_from_pos(pos), paletted_value as u64);
        self.palette.value_for(old_paletted_value as usize)
    }

    /// Sets the ID at the given index and return the previous ID. You probably
    /// want `.set` instead.
    pub fn set_at_index(&mut self, index: usize, value: S) {
        let paletted_value = self.id_for(value);
        self.storage.set(index, paletted_value as u64);
    }

    /// Sets the ID at the given position and return the previous ID.
    pub fn set(&mut self, pos: S::SectionPos, value: S) {
        self.set_at_index(self.index_from_pos(pos), value);
    }

    fn create_or_reuse_data(&self, bits_per_entry: u8) -> OldPalettedContainer<S> {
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
        // network-safe: storage_bits is at most 32 (biomes past 3 bits only
        // get here through a container read with at most 32) and S::size()
        // fits BitStorage
        .expect("valid bit storage");

        // sanity check
        debug_assert_eq!(storage.size(), S::size());

        // let palette = new_palette_type.as_empty_palette(1usize <<
        // (bits_per_entry as usize));
        let palette = new_palette_type.as_empty_palette();
        OldPalettedContainer {
            bits_per_entry: storage_bits,
            palette,
            storage,
        }
    }

    fn on_resize(&mut self, bits_per_entry: u8, value: S) -> usize {
        debug!(
            "Resizing OldPalettedContainer from {} bpe to {bits_per_entry} for {value:?} with palette={:?}",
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
        for i in 0..storage.size() {
            let value = palette.value_for(storage.get(i) as usize);
            let id = self.id_for(value) as u64;
            self.storage.set(i, id);
        }
    }

    pub fn id_for(&mut self, value: S) -> usize {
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
                let capacity = 2usize.pow(self.bits_per_entry.into());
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
                let capacity = 2usize.pow(self.bits_per_entry.into());
                if capacity > palette.len() {
                    palette.push(value);
                    palette.len() - 1
                } else {
                    self.on_resize(self.bits_per_entry + 1, value)
                }
            }
            Palette::Global => value.into() as usize,
        }
    }
}

impl<S: PalletedContainerKind> OldPalettedContainer<S> {
    pub fn write(&self, buf: &mut impl Write) -> io::Result<()> {
        // vanilla writes the storage bits. A global palette read from a
        // container sent with a small registry (biomes) can have fewer bits
        // than the global range starts at, which would read back as another
        // palette kind; a vanilla server never sends one (it picks a linear
        // palette there), so this changes no vanilla bytes.
        let bits = if matches!(self.palette, Palette::Global)
            && S::bits_per_entry_to_palette_kind(self.bits_per_entry) != PaletteKind::Global
        {
            (0..=u8::MAX)
                .find(|&b| S::bits_per_entry_to_palette_kind(b) == PaletteKind::Global)
                .unwrap_or(self.bits_per_entry)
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
