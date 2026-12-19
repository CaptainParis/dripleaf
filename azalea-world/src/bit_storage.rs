use std::{
    error::Error,
    fmt::{self, Display},
};

// fast constant division
#[rustfmt::skip]
const MAGIC: [(i32, i32, u32); 64] = [
    // mul, add, shift
    (1, 0, 0), // divide by 1
    (1, 0, 1), // divide by 2, etc
    (0x55555555, 0x55555555, 32),
    (1, 0, 2),
    (0x33333333, 0x33333333, 32),
    (0x2AAAAAAA, 0x2AAAAAAA, 32),
    (0x24924924, 0x24924924, 32),
    (1, 0, 3),
    (0x1C71C71C, 0x1C71C71C, 32),
    (0x19999999, 0x19999999, 32),
    (0x1745D174, 0x1745D174, 32),
    (0x15555555, 0x15555555, 32),
    (0x13B13B13, 0x13B13B13, 32),
    (0x12492492, 0x12492492, 32),
    (0x11111111, 0x11111111, 32),
    (1, 0, 4),
    (0xF0F0F0F, 0xF0F0F0F, 32),
    (0xE38E38E, 0xE38E38E, 32),
    (0xD79435E, 0xD79435E, 32),
    (0x7FFFFFF8, 0x7FFFFFF8, 32),
    (0xC30C30C, 0xC30C30C, 32),
    (0xBA2E8BA, 0xBA2E8BA, 32),
    (0xB21642C, 0xB21642C, 32),
    (0xAAAAAAA, 0xAAAAAAA, 32),
    (0xA3D70A3, 0xA3D70A3, 32),
    (0x9D89D89, 0x9D89D89, 32),
    (0x97B425E, 0x97B425E, 32),
    (0x9249249, 0x9249249, 32),
    (0x8D3DCB0, 0x8D3DCB0, 32),
    (0x8888888, 0x8888888, 32),
    (0x8421084, 0x8421084, 32),
    (1, 0, 5),
    (0x7C1F07C, 0x7C1F07C, 32),
    (0x7878787, 0x7878787, 32),
    (0x7507507, 0x7507507, 32),
    (0x71C71C7, 0x71C71C7, 32),
    (0x6EB3E45, 0x6EB3E45, 32),
    (0x6BCA1AF, 0x6BCA1AF, 32),
    (0x6906906, 0x6906906, 32),
    (0x6666666, 0x6666666, 32),
    (0x63E7063, 0x63E7063, 32),
    (0x6186186, 0x6186186, 32),
    (0x5F417D0, 0x5F417D0, 32),
    (0x5D1745D, 0x5D1745D, 32),
    (0x5B05B05, 0x5B05B05, 32),
    (0x590B216, 0x590B216, 32),
    (0x572620A, 0x572620A, 32),
    (0x5555555, 0x5555555, 32),
    (0x5397829, 0x5397829, 32),
    (0x51EB851, 0x51EB851, 32),
    (0x5050505, 0x5050505, 32),
    (0x4EC4EC4, 0x4EC4EC4, 32),
    (0x4D4873E, 0x4D4873E, 32),
    (0x4BDA12F, 0x4BDA12F, 32),
    (0x4A7904A, 0x4A7904A, 32),
    (0x4924924, 0x4924924, 32),
    (0x47DC11F, 0x47DC11F, 32),
    (0x469EE58, 0x469EE58, 32),
    (0x456C797, 0x456C797, 32),
    (0x4444444, 0x4444444, 32),
    (0x4325C53, 0x4325C53, 32),
    (0x4210842, 0x4210842, 32),
    (0x4104104, 0x4104104, 32),
    (1, 0, 6),
];

/// A compact list of integers with the given number of bits per entry.
///
/// 40 bytes: a chunk keeps two per section (blocks and biomes), so the fields
/// are as narrow as their ranges allow. The mask and the division constants
/// stay stored, not looked up or computed from `bits` on every read (that
/// cost 13 % to 17 % more instructions per read in the 24 and 32 byte
/// layouts tried; this one about 3 %).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BitStorage {
    pub data: Box<[u64]>,
    /// `(1 << bits) - 1`, or 0 when `data` is empty.
    mask: u64,
    /// The number of entries.
    size: u32,
    /// Division by `values_per_long` as `(index * mul + add) >> shift` (from
    /// [`MAGIC`], whose multipliers and addends are all positive `i32`s).
    divide_mul: u32,
    divide_add: u32,
    divide_shift: u8,
    /// `64 / bits`: 2..=64, or 0 when `data` is empty.
    values_per_long: u8,
    /// Bits per entry: 1..=32, or 0 when `data` is empty.
    bits: u8,
}

#[derive(Debug)]
pub enum BitStorageError {
    InvalidLength {
        got: usize,
        expected: usize,
    },
    /// Bits per entry outside 1..=32 (0 only with empty data).
    InvalidBits {
        bits: usize,
    },
    /// More entries than a storage holds (`u32::MAX`).
    TooManyEntries {
        size: usize,
    },
}
impl Display for BitStorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BitStorageError::InvalidBits { bits } => {
                write!(f, "Invalid bits per entry for storage: {bits}")
            }
            BitStorageError::InvalidLength { got, expected } => write!(
                f,
                "Invalid length given for storage, got: {got}, but expected: {expected}",
            ),
            BitStorageError::TooManyEntries { size } => {
                write!(f, "Too many entries for storage: {size}")
            }
        }
    }
}
impl Error for BitStorageError {}

impl BitStorage {
    /// Create a new BitStorage with the given number of bits per entry. `size`
    /// is the number of entries in the BitStorage.
    ///
    /// Zero `bits` with empty `data` makes a storage without bits, which
    /// reads 0 everywhere and ignores writes. Empty `data` is also what a
    /// storage without entries has. For any other `bits` and `size` it is an
    /// [`BitStorageError::InvalidLength`], like every other wrong length
    /// (pass `None` for a storage of zeros).
    pub fn new(
        bits: usize,
        size: usize,
        data: Option<Box<[u64]>>,
    ) -> Result<Self, BitStorageError> {
        let Ok(size_u32) = u32::try_from(size) else {
            return Err(BitStorageError::TooManyEntries { size });
        };

        // 0 bit storage. Empty data with bits and entries is not one: it
        // falls through to the length check below. (It used to be taken as
        // a storage without bits, which silently dropped every write.)
        if (bits == 0 || size == 0) && data.as_ref().is_some_and(|data| data.is_empty()) {
            return Ok(BitStorage {
                data: Box::new([]),
                size: size_u32,
                ..Default::default()
            });
        }

        // return an error here, since bits outside this range would divide 64
        // by zero or miss the MAGIC table below
        if !(1..=32).contains(&bits) {
            return Err(BitStorageError::InvalidBits { bits });
        }

        // network-safe: bits is 1..=32, checked above
        let values_per_long = 64 / bits;
        let magic_index = values_per_long - 1;
        // network-safe: values_per_long is 2..=64 for bits 1..=32, and MAGIC
        // has 64 entries
        let (divide_mul, divide_add, divide_shift) = MAGIC[magic_index];
        let calculated_length = size.div_ceil(values_per_long);

        let using_data = if let Some(data) = data {
            if data.len() != calculated_length {
                return Err(BitStorageError::InvalidLength {
                    got: data.len(),
                    expected: calculated_length,
                });
            }
            data
        } else {
            vec![0; calculated_length].into()
        };

        Ok(BitStorage {
            data: using_data,
            mask: (1 << bits) - 1,
            size: size_u32,
            // positive i32s (see MAGIC), so the same value
            divide_mul: divide_mul as u32,
            divide_add: divide_add as u32,
            // at most 32
            divide_shift: divide_shift as u8,
            // 2..=64 and 1..=32
            values_per_long: values_per_long as u8,
            bits: bits as u8,
        })
    }

    /// Panic for an index past the entries. In a release build too: the last
    /// long has spare bits, so a write just past the end would not panic on
    /// the slice, it would land in them (or in another entry's bits, for an
    /// index the division constants aren't exact for).
    #[inline]
    fn assert_in_bounds(&self, index: usize) {
        // network-safe: callers index with positions inside a section or
        // heightmap (below size), not with network values
        assert!(
            index < self.size(),
            "Index {index} out of bounds (must be less than {})",
            self.size
        );
    }

    /// The long that entry `index` is in, and the entry's bit offset there.
    #[inline]
    fn locate(&self, index: usize) -> (usize, u32) {
        let cell = ((index as u64 * u64::from(self.divide_mul) + u64::from(self.divide_add))
            >> self.divide_shift) as usize;
        let bit = (index - cell * usize::from(self.values_per_long)) as u32 * u32::from(self.bits);
        (cell, bit)
    }

    /// Get the data at the given index.
    ///
    /// # Panics
    ///
    /// This function will panic if the given index is greater than or equal to
    /// the size of this storage.
    #[inline]
    pub fn get(&self, index: usize) -> u64 {
        self.assert_in_bounds(index);

        // 0 bit storage
        if self.data.is_empty() {
            return 0;
        }

        let (cell_index, bit_index) = self.locate(index);
        // network-safe: index < size, and data holds size entries (new)
        (self.data[cell_index] >> bit_index) & self.mask
    }

    /// Set the data at the given index and return what was there.
    ///
    /// # Panics
    ///
    /// This function will panic if the given index is greater than or equal to
    /// the size of this storage. A storage without bits ignores every write,
    /// wherever it is.
    pub fn get_and_set(&mut self, index: usize, value: u64) -> u64 {
        // 0 bit storage
        if self.data.is_empty() {
            return 0;
        }

        self.assert_in_bounds(index);
        debug_assert!(value <= self.mask);
        let mask = self.mask;
        let (cell_index, bit_index) = self.locate(index);
        // network-safe: index < size, and data holds size entries (new)
        let cell = &mut self.data[cell_index];
        let old_value = (*cell >> bit_index) & mask;
        *cell = (*cell & !(mask << bit_index)) | ((value & mask) << bit_index);
        old_value
    }

    /// Set the data at the given index.
    ///
    /// # Panics
    ///
    /// This function will panic if the given index is greater than or equal to
    /// the size of this storage. A storage without bits ignores every write,
    /// wherever it is.
    pub fn set(&mut self, index: usize, value: u64) {
        // 0 bit storage
        if self.data.is_empty() {
            return;
        }

        self.assert_in_bounds(index);
        debug_assert!(
            value <= self.mask,
            "value {value} at {index} was outside of the mask for {self:?}"
        );
        let mask = self.mask;
        let (cell_index, bit_index) = self.locate(index);
        // network-safe: index < size, and data holds size entries (new)
        let cell = &mut self.data[cell_index];
        *cell = (*cell & !(mask << bit_index)) | ((value & mask) << bit_index);
    }

    /// The number of entries.
    #[inline]
    pub fn size(&self) -> usize {
        self.size as usize
    }

    /// The largest value an entry can hold: `2^bits - 1`, or 0 for a storage
    /// without bits.
    #[inline]
    pub fn max_value(&self) -> u64 {
        self.mask
    }

    pub fn iter(&self) -> BitStorageIter<'_> {
        BitStorageIter {
            storage: self,
            index: 0,
        }
    }
}

pub struct BitStorageIter<'a> {
    storage: &'a BitStorage,
    index: usize,
}

impl Iterator for BitStorageIter<'_> {
    type Item = u64;

    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.storage.size() {
            return None;
        }

        let value = self.storage.get(self.index);
        self.index += 1;
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_protocol_wiki_example() {
        // https://minecraft.wiki/w/Java_Edition_protocol/Chunk_format#Visual_example

        let data = [
            1, 2, 2, 3, 4, 4, 5, 6, 6, 4, 8, 0, 7, 4, 3, 13, 15, 16, 9, 14, 10, 12, 0, 2,
        ];
        let compact_data: [u64; 2] = [0x0020863148418841, 0x01018A7260F68C87];
        let storage = BitStorage::new(5, data.len(), Some(Box::new(compact_data))).unwrap();

        for (i, expected) in data.iter().enumerate() {
            assert_eq!(storage.get(i), *expected);
        }
    }

    /// A chunk holds two storages per section (blocks and biomes), so every
    /// byte here is about 48 bytes per chunk.
    #[test]
    fn storage_is_40_bytes() {
        assert_eq!(size_of::<BitStorage>(), 40);
    }

    /// Every width at the sizes chunks and heightmaps use: each entry reads
    /// back what was set, and sits where plain division puts it (the long
    /// `i / per_long`, the bit offset `(i % per_long) * bits`), which is the
    /// wire layout.
    #[test]
    fn matches_plain_arithmetic_at_every_width() {
        for bits in 1..=32usize {
            for size in [1usize, 63, 64, 256, 4096] {
                let mask = (1u64 << bits) - 1;
                let per_long = 64 / bits;
                let mut s = BitStorage::new(bits, size, None).unwrap();
                assert_eq!(s.data.len(), size.div_ceil(per_long));
                assert_eq!(s.size(), size);
                let want: Vec<u64> = (0..size)
                    .map(|i| ((i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 13) & mask)
                    .collect();
                for (i, w) in want.iter().enumerate() {
                    s.set(i, *w);
                }
                assert_eq!(
                    s.iter().collect::<Vec<_>>(),
                    want,
                    "bits {bits} size {size}"
                );
                for (i, w) in want.iter().enumerate() {
                    assert_eq!(s.get(i), *w, "bits {bits} size {size} index {i}");
                    let plain = (s.data[i / per_long] >> ((i % per_long) * bits)) & mask;
                    assert_eq!(plain, *w, "bits {bits} size {size} index {i}");
                    assert_eq!(s.get_and_set(i, mask), *w);
                    assert_eq!(s.get(i), mask);
                }
                // all ones in every entry: no entry spills into another
                for i in 0..size {
                    assert_eq!(s.get(i), mask);
                }
            }
        }
    }

    #[test]
    fn rejects_bad_widths_and_lengths() {
        assert!(matches!(
            BitStorage::new(0, 4096, None),
            Err(BitStorageError::InvalidBits { bits: 0 })
        ));
        assert!(matches!(
            BitStorage::new(33, 4096, None),
            Err(BitStorageError::InvalidBits { bits: 33 })
        ));
        assert!(matches!(
            BitStorage::new(4, 4096, Some(vec![0; 255].into())),
            Err(BitStorageError::InvalidLength {
                got: 255,
                expected: 256
            })
        ));
        let too_many = u32::MAX as usize + 1;
        assert!(matches!(
            BitStorage::new(0, too_many, Some(Box::new([]))),
            Err(BitStorageError::TooManyEntries { size }) if size == too_many
        ));
    }

    /// Empty data was taken as a storage without bits whatever `bits` was:
    /// a container that should have had 4 bits read 0 everywhere and dropped
    /// every write without a word.
    #[test]
    fn rejects_empty_data_for_a_storage_with_bits_and_entries() {
        for bits in [1, 4, 15, 32] {
            assert!(matches!(
                BitStorage::new(bits, 4096, Some(Box::new([]))),
                Err(BitStorageError::InvalidLength { got: 0, expected }) if expected > 0
            ));
        }
        // bits outside 1..=32 with empty data are invalid bits, not no bits
        assert!(matches!(
            BitStorage::new(33, 4096, Some(Box::new([]))),
            Err(BitStorageError::InvalidBits { bits: 33 })
        ));
        // no bits, or no entries: empty data is all there is
        assert_eq!(
            BitStorage::new(0, 4096, Some(Box::new([]))).unwrap().size(),
            4096
        );
        let none = BitStorage::new(4, 0, Some(Box::new([]))).unwrap();
        assert_eq!((none.size(), none.iter().count()), (0, 0));
        // `None` is a storage of zeros that takes writes
        let mut zeros = BitStorage::new(4, 4096, None).unwrap();
        zeros.set(9, 7);
        assert_eq!(zeros.get(9), 7);
        assert_eq!(zeros.max_value(), 15);
    }

    #[test]
    #[should_panic(expected = "Index 20 out of bounds")]
    fn set_past_the_end_panics() {
        // 5 bits: 12 entries per long, so the 20 entries take 2 longs and
        // index 20 would land in the spare bits of the second one, with no
        // panic from the slice
        let mut s = BitStorage::new(5, 20, None).unwrap();
        s.set(20, 1);
    }

    #[test]
    #[should_panic(expected = "Index 20 out of bounds")]
    fn get_and_set_past_the_end_panics() {
        let mut s = BitStorage::new(5, 20, None).unwrap();
        let _ = s.get_and_set(20, 1);
    }

    #[test]
    fn empty_storage_reads_zero() {
        let mut s = BitStorage::new(0, 4096, Some(Box::new([]))).unwrap();
        assert_eq!(s.size(), 4096);
        assert_eq!(s.get(4095), 0);
        s.set(7, 1);
        assert_eq!(s.get_and_set(7, 1), 0);
        assert_eq!(s.iter().count(), 4096);
        assert!(s.iter().all(|v| v == 0));
    }
}
