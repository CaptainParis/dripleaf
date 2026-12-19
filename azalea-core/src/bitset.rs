use core::gca;
use std::{
    io::{self, Cursor, Write},
    ops::Range,
};

use azalea_buf::{AzBuf, BufReadError};

/// Represents Java's BitSet, a list of bits.
#[derive(AzBuf, Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct BitSet {
    data: Box<[u64]>,
}

/// `log2(64)`.
const LOG2_BITS_PER_WORD: usize = 6;

// the Index trait requires us to return a reference, but we can't do that
impl BitSet {
    #[inline]
    pub fn new(num_bits: usize) -> Self {
        BitSet {
            data: vec![0; num_bits.div_ceil(64)].into(),
        }
    }

    /// Returns the bit at the given index.
    ///
    /// # Panics
    ///
    /// Panics if the index is out of bounds. Use [`Self::get`] for a
    /// non-panicking version.
    #[inline]
    pub fn index(&self, index: usize) -> bool {
        // as java.util.BitSet.get: bits past the end are clear (a bit set
        // from the network can be shorter than what it's indexed with)
        self.get(index).unwrap_or(false)
    }

    #[inline]
    pub fn get(&self, index: usize) -> Option<bool> {
        self.data
            .get(index / 64)
            .map(|word| (word & (1u64 << (index % 64))) != 0)
    }

    /// Zeros the bits in the given range.
    ///
    /// # Panics
    ///
    /// Panics if the range is invalid (start > end).
    pub fn clear(&mut self, range: Range<usize>) {
        // network-safe: only voxel shapes call this, with ranges they
        // computed, never with network data
        assert!(
            range.start <= range.end,
            "Range ends before it starts; {} must be less than or equal to {}",
            range.start,
            range.end
        );

        let from_idx = range.start;
        let mut to_idx = range.end;

        if from_idx == to_idx {
            return;
        }

        let start_word_idx = self.word_index(from_idx);
        if start_word_idx >= self.data.len() {
            return;
        }

        let mut end_word_idx = self.word_index(to_idx - 1);
        if end_word_idx >= self.data.len() {
            to_idx = self.len();
            end_word_idx = self.data.len() - 1;
        }

        // shifts are taken mod 64, as Java's
        let first_word_mask = u64::MAX.wrapping_shl((from_idx % 64) as u32);
        let last_word_mask = u64::MAX.wrapping_shr((64 - (to_idx % 64)) as u32);
        // start_word_idx and end_word_idx were checked against or clamped to
        // the length above
        if start_word_idx == end_word_idx {
            // one word
            self.data[start_word_idx] &= !(first_word_mask & last_word_mask); // network-safe: checked above
        } else {
            // multiple words
            self.data[start_word_idx] &= !first_word_mask; // network-safe: checked above
            // network-safe: clamped above
            for word in &mut self.data[start_word_idx + 1..end_word_idx] {
                *word = 0;
            }
            self.data[end_word_idx] &= !last_word_mask; // network-safe: clamped above
        }
    }

    /// Returns the index of the first bit that is set to `false`
    /// that occurs on or after the specified starting index.
    pub fn next_clear_bit(&self, from_index: usize) -> usize {
        let mut u = self.word_index(from_index);
        if u >= self.data.len() {
            return from_index;
        }

        // network-safe: u < data.len() (checked above)
        let mut word = !self.data[u] & u64::MAX.wrapping_shl((from_index % 64) as u32);

        loop {
            if word != 0 {
                return (u * 64) + word.trailing_zeros() as usize;
            }
            u += 1;
            if u == self.data.len() {
                return self.data.len() * 64;
            }
            word = !self.data[u]; // network-safe: u < data.len() (checked above)
        }
    }

    #[inline]
    fn word_index(&self, bit_index: usize) -> usize {
        bit_index >> LOG2_BITS_PER_WORD
    }

    /// Sets the bit at the given index to true.
    ///
    /// # Panics
    ///
    /// Panics if the index is out of bounds. Check [`Self::len`] first
    /// if you need to avoid this.
    #[inline]
    pub fn set(&mut self, bit_index: usize) {
        // network-safe: only called on bit sets we sized (voxel shapes,
        // pathfinder), never with network indices
        self.data[bit_index / 64] |= 1u64 << (bit_index % 64);
    }

    /// Returns the maximum number of items that could be in this `BitSet`.
    ///
    /// This will always be a multiple of 64.
    #[inline]
    pub fn len(&self) -> usize {
        self.data.len() * 64
    }

    /// Returns true if the `BitSet` was created with a size of 0.
    ///
    /// Equivalent to `self.len() == 0`.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl From<Vec<u64>> for BitSet {
    fn from(data: Vec<u64>) -> Self {
        BitSet { data: data.into() }
    }
}

impl From<Vec<u8>> for BitSet {
    fn from(data: Vec<u8>) -> Self {
        let mut words = vec![0; data.len().div_ceil(8)];
        for (i, byte) in data.iter().enumerate() {
            // network-safe: words has len.div_ceil(8) entries
            words[i / 8] |= (*byte as u64) << ((i % 8) * 8);
        }
        BitSet { data: words.into() }
    }
}

/// A compact fixed-size array of bits.
///
/// The `N` is the number of bits reserved for the bitset. You're encouraged to
/// use it like `FixedBitSet<20>` if you need 20 bits.
///
/// Note that this is optimized for fast serialization and deserialization for
/// Minecraft, and may not be as performant as it could be for other purposes.
/// Consider using [`FastFixedBitSet`] if you don't need the `AzBuf`
/// implementation.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct FixedBitSet<const N: usize> {
    data: ByteArray<N>,
}

type ByteArray<const N: usize> = [u8; gca!(BYTESIZE::<N>)];
const BYTESIZE<const N: usize>: usize = const { N.div_ceil(8) };

impl<const N: usize> FixedBitSet<N> {
    /// Create a new, empty [`FixedBitSet`].
    #[must_use]
    pub const fn new() -> Self {
        FixedBitSet { data: [0; _] }
    }

    /// Create a new [`FixedBitSet`].
    #[must_use]
    pub const fn new_with_data(data: ByteArray<N>) -> Self {
        FixedBitSet { data }
    }

    /// Get the number of bits in this [`FixedBitSet`].
    #[inline]
    #[must_use]
    pub const fn bit_len(&self) -> usize {
        N
    }

    /// Get the number of bytes used to store this [`FixedBitSet`].
    #[inline]
    #[must_use]
    pub const fn byte_len(&self) -> usize {
        BYTESIZE::<N>
    }

    /// Get the bit at the given index. An index of `N` or more reads as
    /// clear.
    #[inline]
    #[must_use]
    pub fn index(&self, index: usize) -> bool {
        // `N` bits take whole bytes, and a set read from the network can have
        // the spare bits of its last byte set: they are not part of the set
        index < N
            && self
                .data
                .get(index / 8)
                .is_some_and(|byte| byte & (1u8 << (index % 8)) != 0)
    }

    /// Set the bit at the given index to true.
    ///
    /// # Panics
    ///
    /// Panics if the index is out of bounds (greater than `N`).
    #[inline]
    pub fn set(&mut self, bit_index: usize) {
        // network-safe: callers set constant flag bits below N
        assert!(bit_index < N, "Out of bounds write to FixedBitSet!");

        self.data[bit_index / 8] |= 1u8 << (bit_index % 8); // network-safe: asserted above
    }
}

impl<const N: usize> AzBuf for FixedBitSet<N> {
    const MIN_ENCODED_SIZE: usize = BYTESIZE::<N>; // every byte of `data`

    fn azalea_read(buf: &mut Cursor<&[u8]>) -> Result<Self, BufReadError> {
        let mut data = [0; _];
        for item in data.iter_mut() {
            *item = u8::azalea_read(buf)?;
        }
        Ok(FixedBitSet { data })
    }
    fn azalea_write(&self, buf: &mut impl Write) -> io::Result<()> {
        for item in self.data {
            item.azalea_write(buf)?;
        }
        Ok(())
    }
}
impl<const N: usize> Default for FixedBitSet<N> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

/// A slightly faster compact fixed-size array of bits.
///
/// The `N` is the number of bits reserved for the bitset. You're encouraged to
/// use it like `FastFixedBitSet<20>` if you need 20 bits.
///
/// This is almost identical to [`FixedBitSet`], but more efficient (~20% faster
/// access) and doesn't implement `AzBuf`.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct FastFixedBitSet<const N: usize> {
    data: LongArray<N>,
}

type LongArray<const N: usize> = [u64; gca!(LONGSIZE::<N>)];
const LONGSIZE<const N: usize>: usize = const { N.div_ceil(64) };

impl<const N: usize> FastFixedBitSet<N> {
    /// Create a new, empty [`FastFixedBitSet`].
    #[must_use]
    pub const fn new() -> Self {
        FastFixedBitSet { data: [0; _] }
    }

    /// Get the number of bits in this [`FastFixedBitSet`].
    #[inline]
    #[must_use]
    pub const fn bit_len(&self) -> usize {
        N
    }

    /// Get the number of longs used to store this [`FastFixedBitSet`].
    #[inline]
    #[must_use]
    pub const fn long_len(&self) -> usize {
        LONGSIZE::<N>
    }

    /// Get the bit at the given index. An index of `N` or more reads as
    /// clear.
    #[inline]
    #[must_use]
    pub fn index(&self, index: usize) -> bool {
        index < N
            && self
                .data
                .get(index / 64)
                .is_some_and(|word| word & (1u64 << (index % 64)) != 0)
    }

    /// Set the bit at the given index to true.
    ///
    /// # Panics
    ///
    /// Panics if the index is out of bounds (greater than `N`).
    #[inline]
    pub fn set(&mut self, bit_index: usize) {
        // network-safe: only the pathfinder sets these, below N
        assert!(bit_index < N, "Out of bounds write to FastFixedBitSet!");

        self.data[bit_index / 64] |= 1u64 << (bit_index % 64); // network-safe: asserted above
    }
}
impl<const N: usize> Default for FastFixedBitSet<N> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bitset() {
        let mut bitset = BitSet::new(64);
        assert!(!bitset.index(0));
        assert!(!bitset.index(1));
        assert!(!bitset.index(2));
        bitset.set(1);
        assert!(!bitset.index(0));
        assert!(bitset.index(1));
        assert!(!bitset.index(2));
    }

    /// A `FixedBitSet<N>` takes whole bytes, so one read from the network
    /// can have bits past `N` set. They are not part of the set.
    #[test]
    fn fixed_bitset_index_ignores_the_spare_bits_of_the_last_byte() {
        let set = FixedBitSet::<3>::azalea_read(&mut Cursor::new(&[0xFF][..])).unwrap();
        assert!(set.index(0) && set.index(1) && set.index(2));
        for i in 3..16 {
            assert!(!set.index(i), "bit {i} is past the set's 3 bits");
        }
        let set = FixedBitSet::<10>::new_with_data([0xFF, 0xFF]);
        assert!(set.index(9));
        assert!(!set.index(10));
        assert!(!set.index(15));
        assert!(!set.index(usize::MAX));
        // every bit of the set still reads
        let mut set = FixedBitSet::<20>::new();
        set.set(19);
        assert!(set.index(19));
        assert!(!set.index(18));

        let mut fast = FastFixedBitSet::<70>::new();
        fast.set(69);
        assert!(fast.index(69));
        assert!(!fast.index(70));
        assert!(!fast.index(127));
        assert!(!fast.index(usize::MAX));
    }

    #[test]
    fn test_clear() {
        let mut bitset = BitSet::new(128);
        bitset.set(62);
        bitset.set(63);
        bitset.set(64);
        bitset.set(65);
        bitset.set(66);

        bitset.clear(63..65);

        assert!(bitset.index(62));
        assert!(!bitset.index(63));
        assert!(!bitset.index(64));
        assert!(bitset.index(65));
        assert!(bitset.index(66));
    }

    #[test]
    fn test_clear_2() {
        let mut bitset = BitSet::new(128);
        bitset.set(64);
        bitset.set(65);
        bitset.set(66);
        bitset.set(67);
        bitset.set(68);

        bitset.clear(65..67);

        assert!(bitset.index(64));
        assert!(!bitset.index(65));
        assert!(!bitset.index(66));
        assert!(bitset.index(67));
        assert!(bitset.index(68));
    }
}
