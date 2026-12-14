//! Light data kept per chunk, as the server sent it.
//!
//! Azalea's physics doesn't use light. It's kept so a proxy can replay a chunk
//! to an attached client exactly as received. Each chunk has one entry per
//! light section for sky light and for block light. There is one light
//! section per world section, plus one below and one above, as in vanilla's
//! `LevelLightEngine::getLightSectionCount`.
//!
//! A section sent all 0 or all 15 is stored without its bytes. That is common
//! for sky light above the terrain and for empty sections. Any other section
//! is stored as one LZ4 block, or raw if that isn't smaller. It reads back as
//! the 2048 bytes received. The data lives and is dropped with its chunk.

use azalea_core::{
    bitset::BitSet,
    decode_errors::{DecodeErrorKind, record_decode_error},
};

/// Bytes of one light section (4 bits for each of 16³ blocks).
pub const LIGHT_SECTION_BYTES: usize = 2048;

/// The largest LZ4 block one section can pack to.
const PACK_BUFFER: usize = lz4_flex::block::get_maximum_output_size(LIGHT_SECTION_BYTES);

/// What one light section of one layer holds.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LightSection {
    /// Never sent for this chunk.
    #[default]
    Missing,
    /// Sent in the empty mask (vanilla: a new, all-0 `DataLayer`).
    Empty,
    /// Sent with every byte 0.
    Zero,
    /// Sent with every byte 0xFF (light 15 everywhere).
    Full,
    /// Sent with other bytes, kept (read them with [`ChunkLight::bytes`]).
    Data,
}

/// How a section is stored. `Lz4` and `Raw` have an entry in the chunk's
/// data table, in the order of the kinds.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
enum Stored {
    Missing,
    Empty,
    Zero,
    Full,
    /// One LZ4 block that was checked to unpack to the received bytes.
    Lz4,
    /// The received bytes (2048 of them).
    Raw,
}

impl Stored {
    fn has_entry(self) -> bool {
        matches!(self, Stored::Lz4 | Stored::Raw)
    }

    fn public(self) -> LightSection {
        match self {
            Stored::Missing => LightSection::Missing,
            Stored::Empty => LightSection::Empty,
            Stored::Zero => LightSection::Zero,
            Stored::Full => LightSection::Full,
            Stored::Lz4 | Stored::Raw => LightSection::Data,
        }
    }
}

/// Which light layer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LightLayer {
    Sky,
    Block,
}

/// A chunk's light, both layers.
///
/// The number of `Lz4` and `Raw` kinds equals `data.len()`, and every `Raw`
/// entry is 2048 bytes. If that were ever broken, readers wouldn't panic: a
/// missing or bad entry reads as an unpack failure.
#[derive(Clone, Default)]
pub struct ChunkLight {
    /// One per light section: sky sections, then block sections.
    kinds: Box<[Stored]>,
    /// The bytes of every `Lz4` and `Raw` section, in the order of `kinds`.
    data: Box<[Box<[u8]>]>,
}

/// The light data of one packet couldn't all be used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LightDataError {
    /// Sections whose array wasn't 2048 bytes or was missing (the mask had
    /// more bits than the packet had arrays); those sections are unchanged.
    pub bad_sections: usize,
}

/// The new contents of a section: its index in `kinds`, how it is stored,
/// and its table entry.
type Update = (usize, Stored, Option<Box<[u8]>>);

/// What reading one stored section gave.
enum Read {
    /// The bytes are in the output buffer.
    Bytes,
    /// Nothing to read: never sent, or sent empty.
    Nothing,
    /// A stored section whose entry is missing or doesn't unpack.
    Failed,
}

fn forced_pack_mismatch() -> bool {
    #[cfg(test)]
    {
        tests::FORCE_PACK_MISMATCH.with(|f| f.get())
    }
    #[cfg(not(test))]
    {
        false
    }
}

/// Pack one data section.
///
/// Gives an LZ4 block if it is smaller than the bytes and unpacks to them,
/// or the bytes themselves. The flag is true if packing or the check failed,
/// which the caller counts.
fn pack(bytes: &[u8; LIGHT_SECTION_BYTES]) -> (Stored, Box<[u8]>, bool) {
    let raw = |fallback| (Stored::Raw, Box::<[u8]>::from(bytes.as_slice()), fallback);
    let mut buf = [0u8; PACK_BUFFER];
    let Ok(n) = lz4_flex::block::compress_into(bytes, &mut buf) else {
        return raw(true);
    };
    let Some(packed) = buf.get(..n) else {
        return raw(true);
    };
    if n >= LIGHT_SECTION_BYTES {
        // incompressible, so keep the received bytes
        return raw(false);
    }
    let mut check = [0u8; LIGHT_SECTION_BYTES];
    let unpacked = lz4_flex::block::decompress_into(packed, &mut check);
    if !matches!(unpacked, Ok(LIGHT_SECTION_BYTES)) || check != *bytes || forced_pack_mismatch() {
        return raw(true);
    }
    (Stored::Lz4, Box::from(packed), false)
}

/// How one received array is stored, or `None` if it isn't 2048 bytes.
fn classify(bytes: &[u8]) -> Option<(Stored, Option<Box<[u8]>>)> {
    let arr: &[u8; LIGHT_SECTION_BYTES] = bytes.try_into().ok()?;
    Some(if arr.iter().all(|b| *b == 0) {
        (Stored::Zero, None)
    } else if arr.iter().all(|b| *b == 0xFF) {
        (Stored::Full, None)
    } else {
        let (kind, data, fallback) = pack(arr);
        if fallback {
            record_decode_error(DecodeErrorKind::LightPackFallback);
        }
        (kind, Some(data))
    })
}

/// Read one stored section into `out`.
fn unpack(kind: Stored, entry: Option<&[u8]>, out: &mut [u8; LIGHT_SECTION_BYTES]) -> Read {
    match kind {
        Stored::Missing | Stored::Empty => Read::Nothing,
        Stored::Zero => {
            out.fill(0);
            Read::Bytes
        }
        Stored::Full => {
            out.fill(0xFF);
            Read::Bytes
        }
        Stored::Raw => match entry.and_then(|e| <&[u8; LIGHT_SECTION_BYTES]>::try_from(e).ok()) {
            Some(e) => {
                *out = *e;
                Read::Bytes
            }
            None => Read::Failed,
        },
        Stored::Lz4 => match entry.map(|e| lz4_flex::block::decompress_into(e, out)) {
            Some(Ok(LIGHT_SECTION_BYTES)) => Read::Bytes,
            _ => Read::Failed,
        },
    }
}

/// The sections of one layer in order, with their bytes; see
/// [`ChunkLight::sections_with_bytes`].
struct Sections<'a> {
    light: &'a ChunkLight,
    /// The next section's index in `kinds`, and the end of the layer.
    pos: usize,
    end: usize,
    /// The next entry in `data`.
    entry: usize,
    /// Record a failed read as a decode error.
    count: bool,
}

impl Iterator for Sections<'_> {
    type Item = (LightSection, Option<[u8; LIGHT_SECTION_BYTES]>);

    fn next(&mut self) -> Option<Self::Item> {
        if self.pos >= self.end {
            return None;
        }
        let kind = *self.light.kinds.get(self.pos)?;
        self.pos += 1;
        let entry = if kind.has_entry() {
            self.entry += 1;
            self.light.data.get(self.entry - 1).map(|e| &**e)
        } else {
            None
        };
        let mut out = [0u8; LIGHT_SECTION_BYTES];
        Some(match unpack(kind, entry, &mut out) {
            Read::Bytes => (kind.public(), Some(out)),
            Read::Nothing => (kind.public(), None),
            Read::Failed => {
                if self.count {
                    record_decode_error(DecodeErrorKind::LightUnpackFailure);
                }
                (LightSection::Missing, None)
            }
        })
    }
}

impl ChunkLight {
    /// Light for a chunk of `world_sections` sections (`world_sections + 2`
    /// light sections per layer), nothing sent yet.
    pub fn new(world_sections: usize) -> Self {
        let n = world_sections + 2;
        Self {
            kinds: vec![Stored::Missing; 2 * n].into(),
            data: Box::default(),
        }
    }

    /// Light sections per layer.
    pub fn sections(&self) -> usize {
        self.kinds.len() / 2
    }

    /// The index in `kinds` of a layer's first section.
    fn offset(&self, layer: LightLayer) -> usize {
        match layer {
            LightLayer::Sky => 0,
            LightLayer::Block => self.sections(),
        }
    }

    /// The kind and data entry of section `k` of a layer (`None` past the
    /// end).
    fn stored(&self, layer: LightLayer, k: usize) -> Option<(Stored, Option<&[u8]>)> {
        if k >= self.sections() {
            return None;
        }
        let pos = self.offset(layer) + k;
        let kind = *self.kinds.get(pos)?;
        let entry = if kind.has_entry() {
            let rank = self
                .kinds
                .iter()
                .take(pos)
                .filter(|s| s.has_entry())
                .count();
            self.data.get(rank).map(|e| &**e)
        } else {
            None
        };
        Some((kind, entry))
    }

    /// The kind of section `k` of a layer.
    ///
    /// Gives `Missing` past the end, and for a stored section that can't be
    /// unpacked. Unlike [`Self::bytes`], this doesn't count the failure.
    pub fn kind(&self, layer: LightLayer, k: usize) -> LightSection {
        let Some((kind, entry)) = self.stored(layer, k) else {
            return LightSection::Missing;
        };
        if !kind.has_entry() {
            return kind.public();
        }
        let mut out = [0u8; LIGHT_SECTION_BYTES];
        match unpack(kind, entry, &mut out) {
            Read::Bytes => kind.public(),
            Read::Nothing | Read::Failed => LightSection::Missing,
        }
    }

    /// The bytes of section `k` as the server sent them.
    ///
    /// Gives `None` if the section was never sent, was sent in the empty mask,
    /// is past the end, or can't be unpacked. A failed unpack is counted, as
    /// in [`Self::bytes_into`].
    pub fn bytes(&self, layer: LightLayer, k: usize) -> Option<[u8; LIGHT_SECTION_BYTES]> {
        let mut out = [0u8; LIGHT_SECTION_BYTES];
        self.bytes_into(layer, k, &mut out).then_some(out)
    }

    /// Like [`Self::bytes`], but writes into the caller's buffer.
    ///
    /// Returns false where `bytes` gives `None`. The contents of `out` are
    /// then unspecified. A stored section that can't be unpacked is recorded
    /// as [`DecodeErrorKind::LightUnpackFailure`].
    pub fn bytes_into(
        &self,
        layer: LightLayer,
        k: usize,
        out: &mut [u8; LIGHT_SECTION_BYTES],
    ) -> bool {
        let Some((kind, entry)) = self.stored(layer, k) else {
            return false;
        };
        match unpack(kind, entry, out) {
            Read::Bytes => true,
            Read::Nothing => false,
            Read::Failed => {
                record_decode_error(DecodeErrorKind::LightUnpackFailure);
                false
            }
        }
    }

    fn walk(&self, layer: LightLayer, count: bool) -> Sections<'_> {
        let pos = self.offset(layer);
        let entry = self
            .kinds
            .iter()
            .take(pos)
            .filter(|s| s.has_entry())
            .count();
        Sections {
            light: self,
            pos,
            end: pos + self.sections(),
            entry,
            count,
        }
    }

    /// The kind and bytes of every section of a layer, in order.
    ///
    /// This is one pass over the table. A stored section that can't be
    /// unpacked comes as `(Missing, None)` and isn't counted.
    pub fn sections_with_bytes(
        &self,
        layer: LightLayer,
    ) -> impl Iterator<Item = (LightSection, Option<[u8; LIGHT_SECTION_BYTES]>)> + '_ {
        self.walk(layer, false)
    }

    /// One layer of a light packet as vanilla writes it: `(mask, empty mask,
    /// arrays)`.
    ///
    /// - A section with bytes sets its mask bit and adds one array.
    /// - An `Empty` section sets its empty bit.
    /// - Any other section sets neither. That is a section that was never sent
    ///   or can't be unpacked. A failed unpack is counted, as in
    ///   [`Self::bytes_into`].
    ///
    /// Each mask is as wide as its highest set bit, because vanilla's
    /// `BitSet.toLongArray` drops trailing zero words.
    pub fn packet_layer(&self, layer: LightLayer) -> (BitSet, BitSet, Vec<Box<[u8]>>) {
        let mut set = Vec::new();
        let mut empty = Vec::new();
        let mut arrays = Vec::new();
        for (k, (kind, bytes)) in self.walk(layer, true).enumerate() {
            match (kind, bytes) {
                (_, Some(b)) => {
                    set.push(k);
                    arrays.push(Box::<[u8]>::from(b.as_slice()));
                }
                (LightSection::Empty, None) => empty.push(k),
                _ => {}
            }
        }
        let bits = |ks: &[usize]| {
            let mut b = BitSet::new(ks.last().map_or(0, |k| k + 1));
            for &k in ks {
                // network-safe: the set is sized to the largest index in ks
                b.set(k);
            }
            b
        };
        (bits(&set), bits(&empty), arrays)
    }

    /// Apply one layer of a light packet the way vanilla's
    /// `ClientPacketListener.readSectionList` does: for each light section
    /// `k`, a set bit in `mask` takes the next array, a set bit in `empty`
    /// marks it empty, neither leaves it as it was. Bits past the chunk's
    /// light sections are ignored.
    pub fn apply(
        &mut self,
        layer: LightLayer,
        mask: &BitSet,
        empty: &BitSet,
        arrays: &[Box<[u8]>],
    ) -> Result<(), LightDataError> {
        let n = self.sections();
        let offset = self.offset(layer);
        if !(0..n).any(|k| mask.index(k) || empty.index(k)) {
            return Ok(());
        }
        // the new contents of the named sections, by index in `kinds`
        let mut updates: Vec<Update> = Vec::new();
        let mut arrays = arrays.iter();
        let mut bad = 0;
        for k in 0..n {
            if mask.index(k) {
                match arrays.next().and_then(|a| classify(a)) {
                    Some((kind, data)) => updates.push((offset + k, kind, data)),
                    None => bad += 1,
                }
            } else if empty.index(k) {
                updates.push((offset + k, Stored::Empty, None));
            }
        }
        if !self.update_in_place(&mut updates) {
            self.rebuild(updates);
        }
        if bad == 0 {
            Ok(())
        } else {
            Err(LightDataError { bad_sections: bad })
        }
    }

    /// Apply the updates without a new table. This works only if no section
    /// gains or loses a table entry. Otherwise it changes nothing and returns
    /// false.
    fn update_in_place(&mut self, updates: &mut [Update]) -> bool {
        let entries = self.kinds.iter().filter(|s| s.has_entry()).count();
        if entries != self.data.len()
            || updates.iter().any(|(pos, kind, data)| {
                self.kinds.get(*pos).map(|s| s.has_entry()) != Some(kind.has_entry())
                    || kind.has_entry() != data.is_some()
            })
        {
            return false;
        }
        let mut rank = 0;
        let mut updates = updates.iter_mut().peekable();
        for (pos, s) in self.kinds.iter_mut().enumerate() {
            if let Some((_, kind, data)) = updates.next_if(|(p, ..)| *p == pos) {
                *s = *kind;
                if let (Some(slot), Some(data)) = (self.data.get_mut(rank), data.take()) {
                    *slot = data;
                }
            }
            if s.has_entry() {
                rank += 1;
            }
        }
        true
    }

    /// Apply the updates with a new table of the exact size. The entries of
    /// other sections are moved to it as they are.
    fn rebuild(&mut self, updates: Vec<Update>) {
        let mut updates = updates.into_iter().peekable();
        let mut old = std::mem::take(&mut self.data).into_vec().into_iter();
        // the new kinds first, for the table's exact size
        let mut new: Vec<(Stored, Option<Box<[u8]>>)> = Vec::with_capacity(self.kinds.len());
        for (pos, s) in self.kinds.iter().enumerate() {
            let kept = if s.has_entry() { old.next() } else { None };
            match updates.next_if(|(p, ..)| *p == pos) {
                Some((_, kind, data)) => new.push((kind, data)),
                // the table has no entry for this section, so from now on
                // it reads as never sent
                None if s.has_entry() && kept.is_none() => new.push((Stored::Missing, None)),
                None => new.push((*s, kept)),
            }
        }
        let count = new.iter().filter(|(kind, _)| kind.has_entry()).count();
        let mut data = Vec::with_capacity(count);
        for ((kind, entry), s) in new.into_iter().zip(self.kinds.iter_mut()) {
            match entry {
                Some(e) if kind.has_entry() => {
                    data.push(e);
                    *s = kind;
                }
                _ if kind.has_entry() => *s = Stored::Missing,
                _ => *s = kind,
            }
        }
        self.data = data.into_boxed_slice();
    }

    /// The heap bytes this light requested from the allocator: the kinds, the
    /// data table and every stored entry. An entry that can't be unpacked
    /// counts too.
    pub fn heap_bytes(&self) -> usize {
        self.kinds.len() * size_of::<Stored>()
            + self.data.len() * size_of::<Box<[u8]>>()
            + self.data.iter().map(|e| e.len()).sum::<usize>()
    }

    /// The number of sections stored with bytes, which are neither all 0 nor
    /// all 15. A section that can't be unpacked counts too.
    pub fn data_sections(&self) -> usize {
        self.kinds.iter().filter(|s| s.has_entry()).count()
    }

    /// The most heap bytes one chunk's light can hold: about 105 KiB for 24
    /// world sections. That is when every section of both layers has data
    /// that doesn't compress, so it's kept raw.
    pub fn worst_case_bytes(world_sections: usize) -> usize {
        let n = world_sections + 2;
        2 * n * (size_of::<Stored>() + size_of::<Box<[u8]>>() + LIGHT_SECTION_BYTES)
    }

    /// How many bytes [`Self::apply`] stores for one data array: the length
    /// of its LZ4 block, or 2048 if it's kept raw.
    pub fn stored_len(bytes: &[u8; LIGHT_SECTION_BYTES]) -> usize {
        pack(bytes).1.len()
    }
}

impl PartialEq for ChunkLight {
    /// Compares the kinds and bytes of the sections, not how they are stored.
    fn eq(&self, other: &Self) -> bool {
        self.sections() == other.sections()
            && [LightLayer::Sky, LightLayer::Block]
                .into_iter()
                .all(|layer| self.walk(layer, false).eq(other.walk(layer, false)))
    }
}

impl Eq for ChunkLight {}

impl std::fmt::Debug for ChunkLight {
    /// The stored kinds and entry lengths, without unpacking.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChunkLight")
            .field("kinds", &self.kinds)
            .field(
                "stored",
                &self.data.iter().map(|e| e.len()).collect::<Vec<_>>(),
            )
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use LightLayer::{Block, Sky};
    use azalea_core::decode_errors::decode_errors;

    use super::*;

    thread_local! {
        /// While set, packing on this thread fails its check. It's
        /// thread-local, so tests on other threads don't see it.
        pub(super) static FORCE_PACK_MISMATCH: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
    }

    /// Held by tests that check the exact values of the two light counters.
    static COUNTERS: Mutex<()> = Mutex::new(());

    fn mask(bits: &[usize]) -> BitSet {
        let mut b = BitSet::new(64);
        for &i in bits {
            b.set(i);
        }
        b
    }

    fn arr(fill: u8) -> Box<[u8]> {
        vec![fill; LIGHT_SECTION_BYTES].into()
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// Bytes LZ4 can't shrink.
    fn noise(seed: u64) -> Box<[u8]> {
        let mut r = Rng(seed | 1);
        (0..LIGHT_SECTION_BYTES).map(|_| r.next() as u8).collect()
    }

    /// A light gradient (packs well).
    fn gradient(seed: u8) -> Box<[u8]> {
        (0..LIGHT_SECTION_BYTES)
            .map(|i| {
                let level = ((i / 128) as u8 + seed) & 0x0F;
                level | (level.saturating_sub(1) << 4)
            })
            .collect()
    }

    fn fixed(a: &[u8]) -> &[u8; LIGHT_SECTION_BYTES] {
        a.try_into().unwrap()
    }

    fn invariant(l: &ChunkLight) {
        assert_eq!(
            l.data_sections(),
            l.data.len(),
            "one table entry per stored section"
        );
        let mut rank = 0;
        for s in l.kinds.iter() {
            if *s == Stored::Raw {
                assert_eq!(l.data[rank].len(), LIGHT_SECTION_BYTES);
            }
            if s.has_entry() {
                rank += 1;
            }
        }
    }

    #[test]
    fn shared_sections_hold_no_bytes() {
        let mut l = ChunkLight::new(24);
        assert_eq!(l.sections(), 26);
        let mut mixed = vec![0u8; LIGHT_SECTION_BYTES];
        mixed[7] = 0x3F;
        l.apply(
            Sky,
            &mask(&[0, 1, 2]),
            &mask(&[5]),
            &[arr(0), arr(0xFF), mixed.clone().into()],
        )
        .unwrap();
        assert_eq!(l.kind(Sky, 0), LightSection::Zero);
        assert_eq!(l.kind(Sky, 1), LightSection::Full);
        assert_eq!(l.kind(Sky, 2), LightSection::Data);
        assert_eq!(l.kind(Sky, 3), LightSection::Missing);
        assert_eq!(l.kind(Sky, 5), LightSection::Empty);
        assert_eq!(l.data_sections(), 1);
        assert_eq!(l.bytes(Sky, 2).unwrap().to_vec(), mixed);
        assert_eq!(l.bytes(Sky, 1).unwrap(), [0xFF; LIGHT_SECTION_BYTES]);
        let p = ChunkLight::stored_len(fixed(&mixed));
        assert!(p < LIGHT_SECTION_BYTES);
        assert_eq!(l.heap_bytes(), 52 + 16 + p);
        assert_eq!(
            l.heap_bytes(),
            52 + 16 + 26,
            "lz4_flex packs this array to another length now: harmless, but look at the \
             compression ratio of real light"
        );
    }

    #[test]
    fn update_changes_only_the_sections_it_names() {
        let mut l = ChunkLight::new(24);
        l.apply(Block, &mask(&[3, 4]), &BitSet::new(0), &[arr(1), arr(2)])
            .unwrap();
        l.apply(Block, &mask(&[4]), &mask(&[3]), &[arr(0)]).unwrap();
        assert_eq!(l.kind(Block, 3), LightSection::Empty);
        assert_eq!(l.kind(Block, 4), LightSection::Zero);
        assert_eq!(l.data_sections(), 0);
        assert!(
            l.sections_with_bytes(Sky)
                .all(|(kind, _)| kind == LightSection::Missing)
        );
    }

    #[test]
    fn bad_arrays_leave_sections_unchanged_and_bits_past_the_end_are_ignored() {
        let mut l = ChunkLight::new(24);
        let short: Box<[u8]> = vec![1; 100].into();
        let err = l
            .apply(
                Sky,
                &mask(&[0, 1, 2, 40]),
                &BitSet::new(0),
                &[short, arr(1)],
            )
            .unwrap_err();
        // section 0's array is short, section 2 has none; bit 40 is past 26
        assert_eq!(err.bad_sections, 2);
        assert_eq!(l.kind(Sky, 0), LightSection::Missing);
        assert_eq!(l.kind(Sky, 1), LightSection::Data);
        assert_eq!(l.kind(Sky, 2), LightSection::Missing);
    }

    #[test]
    fn worst_case_is_about_105_kib() {
        let mut l = ChunkLight::new(24);
        let all: Vec<usize> = (0..26).collect();
        let arrays: Vec<Box<[u8]>> = (0..26).map(noise).collect();
        l.apply(Sky, &mask(&all), &BitSet::new(0), &arrays).unwrap();
        l.apply(Block, &mask(&all), &BitSet::new(0), &arrays)
            .unwrap();
        assert_eq!(l.heap_bytes(), ChunkLight::worst_case_bytes(24));
        assert!(l.heap_bytes() <= 107_418);
        assert_eq!(l.data_sections(), 52);
    }

    /// Every kind reads back as applied, in both layers, and is stored in
    /// the expected form.
    #[test]
    fn every_kind_round_trips() {
        let mut one_byte = vec![0u8; LIGHT_SECTION_BYTES];
        one_byte[1000] = 0x01;
        let mut full_but_one = vec![0xFFu8; LIGHT_SECTION_BYTES];
        full_but_one[3] = 0xFE;
        let mut zero_but_last = vec![0u8; LIGHT_SECTION_BYTES];
        zero_but_last[LIGHT_SECTION_BYTES - 1] = 0xF0;
        // (array, kind, stored form)
        let cases: Vec<(Box<[u8]>, LightSection, Stored)> = vec![
            (arr(0), LightSection::Zero, Stored::Zero),
            (arr(0xFF), LightSection::Full, Stored::Full),
            (gradient(3), LightSection::Data, Stored::Lz4),
            (noise(7), LightSection::Data, Stored::Raw),
            (one_byte.into(), LightSection::Data, Stored::Lz4),
            (arr(0x0F), LightSection::Data, Stored::Lz4),
            (arr(0xF0), LightSection::Data, Stored::Lz4),
            (full_but_one.into(), LightSection::Data, Stored::Lz4),
            (zero_but_last.into(), LightSection::Data, Stored::Lz4),
        ];
        for layer in [Sky, Block] {
            let mut l = ChunkLight::new(24);
            let ks: Vec<usize> = (0..cases.len()).collect();
            let arrays: Vec<Box<[u8]>> = cases.iter().map(|c| c.0.clone()).collect();
            l.apply(layer, &mask(&ks), &mask(&[20]), &arrays).unwrap();
            invariant(&l);
            let walked: Vec<_> = l.sections_with_bytes(layer).collect();
            for (k, (a, kind, stored)) in cases.iter().enumerate() {
                assert_eq!(l.kind(layer, k), *kind, "{k}");
                assert_eq!(l.kinds[l.offset(layer) + k], *stored, "{k}");
                assert_eq!(&l.bytes(layer, k).unwrap()[..], &a[..], "{k}");
                let mut out = [0x55; LIGHT_SECTION_BYTES];
                assert!(l.bytes_into(layer, k, &mut out));
                assert_eq!(&out[..], &a[..]);
                assert_eq!(walked[k].0, *kind);
                assert_eq!(&walked[k].1.unwrap()[..], &a[..]);
            }
            assert_eq!(l.kind(layer, 20), LightSection::Empty);
            assert_eq!(l.bytes(layer, 20), None);
            assert_eq!(l.kind(layer, 21), LightSection::Missing);
            assert_eq!(l.bytes(layer, 21), None);
            assert_eq!(l.kind(layer, 26), LightSection::Missing, "past the end");
            assert_eq!(l.bytes(layer, 26), None);
            let other = if layer == Sky { Block } else { Sky };
            assert!(
                l.sections_with_bytes(other)
                    .all(|s| s == (LightSection::Missing, None))
            );
        }
    }

    /// The unpacked representation, used as a model to compare with.
    #[derive(Clone, Debug, PartialEq)]
    enum Old {
        Missing,
        Empty,
        Zero,
        Full,
        Data(Box<[u8; LIGHT_SECTION_BYTES]>),
    }

    impl Old {
        fn from_bytes(bytes: &[u8]) -> Option<Self> {
            let arr: &[u8; LIGHT_SECTION_BYTES] = bytes.try_into().ok()?;
            Some(if arr.iter().all(|b| *b == 0) {
                Old::Zero
            } else if arr.iter().all(|b| *b == 0xFF) {
                Old::Full
            } else {
                Old::Data(Box::new(*arr))
            })
        }
        fn bytes(&self) -> Option<[u8; LIGHT_SECTION_BYTES]> {
            match self {
                Old::Missing | Old::Empty => None,
                Old::Zero => Some([0; LIGHT_SECTION_BYTES]),
                Old::Full => Some([0xFF; LIGHT_SECTION_BYTES]),
                Old::Data(d) => Some(**d),
            }
        }
        fn kind(&self) -> LightSection {
            match self {
                Old::Missing => LightSection::Missing,
                Old::Empty => LightSection::Empty,
                Old::Zero => LightSection::Zero,
                Old::Full => LightSection::Full,
                Old::Data(_) => LightSection::Data,
            }
        }
    }

    fn old_apply(
        sections: &mut [Old],
        mask: &BitSet,
        empty: &BitSet,
        arrays: &[Box<[u8]>],
    ) -> usize {
        let mut arrays = arrays.iter();
        let mut bad = 0;
        for (k, section) in sections.iter_mut().enumerate() {
            if mask.index(k) {
                match arrays.next().and_then(|a| Old::from_bytes(a)) {
                    Some(s) => *section = s,
                    None => bad += 1,
                }
            } else if empty.index(k) {
                *section = Old::Empty;
            }
        }
        bad
    }

    /// Encode one layer of the model as a light packet.
    fn old_packet_layer(sections: &[Old]) -> (BitSet, BitSet, Vec<Box<[u8]>>) {
        let bits =
            |want: &dyn Fn(&Old) -> bool| sections.iter().rposition(want).map_or(0, |i| i + 1);
        let mut mask = BitSet::new(bits(&|s| {
            !matches!(s, Old::Missing | Old::Empty) && s.bytes().is_some()
        }));
        let mut empty = BitSet::new(bits(&|s| matches!(s, Old::Empty)));
        let mut arrays = Vec::new();
        for (i, s) in sections.iter().enumerate() {
            match s {
                Old::Missing => {}
                Old::Empty => empty.set(i),
                _ => {
                    if let Some(b) = s.bytes() {
                        mask.set(i);
                        arrays.push(b.to_vec().into_boxed_slice());
                    }
                }
            }
        }
        (mask, empty, arrays)
    }

    /// One random array, sometimes of a bad length.
    fn random_array(r: &mut Rng) -> Box<[u8]> {
        match r.below(10) {
            0 => arr(0),
            1 => arr(0xFF),
            2 | 3 => gradient(r.below(16) as u8),
            4 => noise(r.next()),
            5 => vec![1u8; [0, 100, 2047, 2049][r.below(4) as usize]].into(),
            6 => {
                let mut a = vec![0u8; LIGHT_SECTION_BYTES];
                a[r.below(2048) as usize] = r.next() as u8 | 1;
                a.into()
            }
            7 => arr(0x0F),
            _ => {
                let mut a = vec![0xFFu8; LIGHT_SECTION_BYTES];
                a[r.below(2048) as usize] = 0x7F;
                a.into()
            }
        }
    }

    fn random_bits(r: &mut Rng, n: usize, per_mille: u64) -> BitSet {
        // widths: none, the chunk's, a word, and past the end
        let width = [0, n, 64, 128][r.below(4) as usize];
        let mut b = BitSet::new(width);
        for k in 0..width {
            if r.below(1000) < per_mille {
                b.set(k);
            }
        }
        b
    }

    /// Apply random packets to the light and to the model. After each one,
    /// kinds, bytes, counts, errors and the encoded packet match. Every
    /// transition between stored forms happens at least once.
    #[test]
    fn random_updates_match_the_old_representation() {
        let mut r = Rng(0x5eed_1a17_0000_0001);
        let mut transitions = std::collections::HashSet::new();
        for round in 0..40 {
            let world = [24usize, 16, 0][round % 3];
            let n = world + 2;
            let mut l = ChunkLight::new(world);
            let mut model = [vec![Old::Missing; n], vec![Old::Missing; n]];
            for _ in 0..60 {
                let layer = if r.below(2) == 0 { Sky } else { Block };
                let li = (layer == Block) as usize;
                let mask = random_bits(&mut r, n, 300);
                let empty = random_bits(&mut r, n, 150);
                let named = (0..mask.len()).filter(|&k| mask.index(k)).count();
                // fewer arrays than mask bits, as many, more
                let count = (named as i64 + r.below(5) as i64 - 2).max(0) as usize;
                let arrays: Vec<Box<[u8]>> = (0..count).map(|_| random_array(&mut r)).collect();
                let before: Vec<Stored> = l.kinds.to_vec();
                let got = l.apply(layer, &mask, &empty, &arrays);
                let bad = old_apply(&mut model[li], &mask, &empty, &arrays);
                assert_eq!(got.map_err(|e| e.bad_sections).err().unwrap_or(0), bad);
                for (pos, (b, a)) in before.iter().zip(l.kinds.iter()).enumerate() {
                    let k = pos % n.max(1);
                    let in_layer = (pos >= n) as usize == li;
                    if in_layer && (mask.index(k) || empty.index(k)) && (a != b || mask.index(k)) {
                        transitions.insert((*b, *a));
                    }
                }
                invariant(&l);
                for (lay, m) in [(Sky, &model[0]), (Block, &model[1])] {
                    for (k, s) in m.iter().enumerate() {
                        assert_eq!(l.kind(lay, k), s.kind(), "{lay:?} {k}");
                        assert_eq!(l.bytes(lay, k), s.bytes(), "{lay:?} {k}");
                    }
                    let walked: Vec<_> = l.sections_with_bytes(lay).collect();
                    let want: Vec<_> = m.iter().map(|s| (s.kind(), s.bytes())).collect();
                    assert_eq!(walked, want);
                    assert_eq!(l.packet_layer(lay), old_packet_layer(m));
                }
                let data = model
                    .iter()
                    .flatten()
                    .filter(|s| matches!(s, Old::Data(_)))
                    .count();
                assert_eq!(l.data_sections(), data);
            }
        }
        use Stored::*;
        for from in [Missing, Empty, Zero, Full, Lz4, Raw] {
            for to in [Empty, Zero, Full, Lz4, Raw] {
                assert!(
                    transitions.contains(&(from, to)),
                    "{from:?} -> {to:?} never seen"
                );
            }
        }
    }

    /// An update doesn't move the entries of other sections. The in-place
    /// path keeps the table, and an update without sections changes nothing.
    #[test]
    fn untouched_entries_are_not_repacked() {
        let mut l = ChunkLight::new(24);
        l.apply(
            Sky,
            &mask(&[2, 5]),
            &BitSet::new(0),
            &[gradient(1), noise(9)],
        )
        .unwrap();
        l.apply(Block, &mask(&[1]), &BitSet::new(0), &[gradient(2)])
            .unwrap();
        let ptrs = |l: &ChunkLight| l.data.iter().map(|e| e.as_ptr()).collect::<Vec<_>>();
        let before = ptrs(&l);
        // new entry before the block one: rebuilt, old boxes moved
        l.apply(Sky, &mask(&[7]), &BitSet::new(0), &[gradient(4)])
            .unwrap();
        let after = ptrs(&l);
        assert_eq!(after.len(), 4);
        assert_eq!(
            (after[0], after[1], after[3]),
            (before[0], before[1], before[2])
        );
        // in place: section 7 stays data, the table itself is kept
        let table = l.data.as_ptr();
        l.apply(Sky, &mask(&[7]), &BitSet::new(0), &[noise(3)])
            .unwrap();
        assert_eq!(l.data.as_ptr(), table);
        assert_eq!(ptrs(&l)[0], after[0]);
        assert_eq!(&l.bytes(Sky, 7).unwrap()[..], &noise(3)[..]);
        // names nothing (bits past the end only): nothing changes
        let kinds = l.kinds.as_ptr();
        let mut far = BitSet::new(64);
        far.set(40);
        l.apply(Sky, &far, &far, &[gradient(5)]).unwrap();
        assert_eq!((l.kinds.as_ptr(), l.data.as_ptr()), (kinds, table));
        invariant(&l);
    }

    /// Heap bytes are exact.
    #[test]
    fn heap_bytes_are_exact() {
        let mut l = ChunkLight::new(24);
        assert_eq!(l.heap_bytes(), 52);
        let g = gradient(6);
        l.apply(Sky, &mask(&[1, 2]), &BitSet::new(0), &[g.clone(), noise(4)])
            .unwrap();
        let p = ChunkLight::stored_len(fixed(&g));
        assert!(p < LIGHT_SECTION_BYTES);
        assert_eq!(
            ChunkLight::stored_len(fixed(&noise(4))),
            LIGHT_SECTION_BYTES
        );
        assert_eq!(l.heap_bytes(), 52 + 2 * 16 + p + LIGHT_SECTION_BYTES);
    }

    /// A section whose check fails after packing is kept raw, with the same
    /// bytes, and counted once.
    #[test]
    fn a_failed_pack_check_keeps_the_section_raw() {
        let _g = COUNTERS.lock().unwrap_or_else(|e| e.into_inner());
        let before = decode_errors();
        FORCE_PACK_MISMATCH.with(|f| f.set(true));
        let mut l = ChunkLight::new(24);
        let g = gradient(8);
        l.apply(
            Block,
            &mask(&[4]),
            &BitSet::new(0),
            std::slice::from_ref(&g),
        )
        .unwrap();
        FORCE_PACK_MISMATCH.with(|f| f.set(false));
        let after = decode_errors();
        assert_eq!(l.kinds[26 + 4], Stored::Raw);
        assert_eq!(&l.bytes(Block, 4).unwrap()[..], &g[..]);
        assert_eq!(after.light_pack_fallback - before.light_pack_fallback, 1);
        assert_eq!(after.light_unpack_failure, before.light_unpack_failure);
    }

    /// A stored section that can't be unpacked doesn't panic and reads as
    /// never sent. Only the reads that count failures count it, and the
    /// encoded packet stays well formed.
    #[test]
    fn a_broken_block_reads_as_missing_and_is_counted() {
        let _g = COUNTERS.lock().unwrap_or_else(|e| e.into_inner());
        // (case, the broken section, the sections still sent)
        for (case, broken, sent) in [("truncated", 3, [1, 6]), ("entry removed", 6, [1, 3])] {
            let mut l = ChunkLight::new(24);
            let arrays = [gradient(1), gradient(2), noise(5)];
            l.apply(Sky, &mask(&[1, 3, 6]), &mask(&[4]), &arrays)
                .unwrap();
            assert_eq!((l.kinds[3], l.kinds[6]), (Stored::Lz4, Stored::Raw));
            if broken == 3 {
                let e = &mut l.data[1];
                *e = e[..e.len() / 2].into();
            } else {
                // make the table one entry short
                let mut d = l.data.to_vec();
                d.pop();
                l.data = d.into();
            }
            let count = || decode_errors().light_unpack_failure;
            let c0 = count();
            assert_eq!(l.kind(Sky, broken), LightSection::Missing, "{case}");
            let walked: Vec<_> = l.sections_with_bytes(Sky).collect();
            assert_eq!(walked[broken], (LightSection::Missing, None), "{case}");
            let _ = l == l.clone();
            let _ = format!("{l:?}");
            assert_eq!(
                count(),
                c0,
                "{case}: kind, the walk, == and Debug count nothing"
            );
            assert_eq!(l.bytes(Sky, broken), None);
            let mut out = [0; LIGHT_SECTION_BYTES];
            assert!(!l.bytes_into(Sky, broken, &mut out));
            assert_eq!(count(), c0 + 2, "{case}");
            for (k, a) in [1, 3, 6].into_iter().zip(&arrays) {
                if k != broken {
                    assert_eq!(&l.bytes(Sky, k).unwrap()[..], &a[..], "{case} {k}");
                }
            }
            let (m, e, packed) = l.packet_layer(Sky);
            assert_eq!(count(), c0 + 3, "{case}: one per packet_layer read");
            let set: Vec<usize> = (0..m.len()).filter(|&k| m.index(k)).collect();
            assert_eq!(set, sent, "{case}");
            assert_eq!(set.len(), packed.len(), "{case}: a mask bit per array");
            assert!(!e.index(broken) && e.index(4));
            assert_eq!(m.len(), 64, "{case}: one word, up to the highest set bit");
            for (k, p) in set.iter().zip(&packed) {
                assert_eq!(&p[..], &l.bytes(Sky, *k).unwrap()[..]);
            }
            // a later update over the broken table doesn't panic either
            l.apply(Sky, &mask(&[2]), &BitSet::new(0), &[gradient(9)])
                .unwrap();
            invariant(&l);
        }
    }

    /// Equality compares contents.
    #[test]
    fn equality_is_by_contents() {
        let mut one = ChunkLight::new(24);
        one.apply(Sky, &mask(&[1, 2]), &mask(&[3]), &[gradient(1), noise(2)])
            .unwrap();
        let mut several = ChunkLight::new(24);
        several
            .apply(Sky, &mask(&[2]), &BitSet::new(0), &[noise(2)])
            .unwrap();
        several
            .apply(Sky, &mask(&[1]), &mask(&[3]), &[gradient(1)])
            .unwrap();
        assert_eq!(one, several);
        let mut g = gradient(1).to_vec();
        g[100] ^= 1;
        let mut byte = ChunkLight::new(24);
        byte.apply(Sky, &mask(&[1, 2]), &mask(&[3]), &[g.into(), noise(2)])
            .unwrap();
        assert_ne!(one, byte, "one byte differs");
        let mut raw = ChunkLight::new(24);
        raw.apply(Sky, &mask(&[1, 2]), &mask(&[3]), &[noise(8), noise(2)])
            .unwrap();
        assert_ne!(one, raw, "packed against raw, other bytes");
        assert_ne!(ChunkLight::new(24), ChunkLight::new(16));
    }
}
