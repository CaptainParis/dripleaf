//! Light data kept per chunk, as the server sent it.
//!
//! Azalea's physics doesn't use light. It's kept so a proxy can replay a chunk
//! to an attached client exactly as received, and only in a world that has a
//! client asking for it (`light_keepers` in
//! [`ReplayCounts`](crate::ReplayCounts)). Each chunk has one entry per light
//! section for sky light and for block light. There is one light section per
//! world section, plus one below and one above, as in vanilla's
//! `LevelLightEngine::getLightSectionCount`.
//!
//! A section sent all 0 or all 15 is stored without its bytes. That is common
//! for sky light above the terrain and for empty sections. Any other section
//! is stored as one LZ4 block, or raw if that isn't smaller. It reads back as
//! the 2048 bytes received. A chunk's blocks lie end to end in one
//! allocation, next to a table of one `u16` per light section. A chunk
//! without light has neither. The data lives and is dropped with its chunk.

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

/// How a section is stored. `Lz4` and `Raw` have bytes in the chunk's data.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Stored {
    Missing,
    Empty,
    Zero,
    Full,
    /// One LZ4 block, shorter than the received bytes.
    Lz4,
    /// The received bytes (2048 of them).
    Raw,
}

impl Stored {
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

/// One light section's entry in a chunk's table: how the section is stored
/// and, if it has bytes in the chunk's data, how many.
///
/// - 0: never sent
/// - 1 to 2047: an LZ4 block of that many bytes
/// - 2048: the received bytes
/// - the three highest values: sent empty, sent all 0, sent all 0xFF
///
/// The length says which of the two stored forms it is, since a block is
/// only kept if it is shorter than the bytes.
#[derive(Clone, Copy, Default, Eq, Hash, PartialEq)]
struct Slot(u16);

impl Slot {
    const MISSING: Self = Self(0);
    const RAW: Self = Self(LIGHT_SECTION_BYTES as u16);
    const EMPTY: Self = Self(u16::MAX);
    const ZERO: Self = Self(u16::MAX - 1);
    const FULL: Self = Self(u16::MAX - 2);

    /// The slot of an LZ4 block of `len` bytes. `None` for a block that is
    /// empty or not shorter than the bytes it packs.
    fn lz4(len: usize) -> Option<Self> {
        let len = u16::try_from(len).ok()?;
        (len > Self::MISSING.0 && len < Self::RAW.0).then_some(Self(len))
    }

    fn stored(self) -> Stored {
        match self {
            Self::MISSING => Stored::Missing,
            Self::EMPTY => Stored::Empty,
            Self::ZERO => Stored::Zero,
            Self::FULL => Stored::Full,
            Self::RAW => Stored::Raw,
            Self(len) if len < Self::RAW.0 => Stored::Lz4,
            // no slot is made with another value
            _ => Stored::Missing,
        }
    }

    /// The bytes this section has in the chunk's data.
    fn len(self) -> usize {
        if self.0 <= Self::RAW.0 {
            usize::from(self.0)
        } else {
            0
        }
    }
}

impl std::fmt::Debug for Slot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.stored() {
            Stored::Lz4 => write!(f, "Lz4({})", self.len()),
            other => other.fmt(f),
        }
    }
}

/// Which light layer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LightLayer {
    Sky,
    Block,
}

/// One layer of a light packet, as [`ChunkLight::apply`] takes it: its mask,
/// its empty mask and the arrays of the sections in its mask.
#[derive(Clone, Copy, Debug)]
pub struct LayerUpdate<'a> {
    pub mask: &'a BitSet,
    pub empty: &'a BitSet,
    pub arrays: &'a [Box<[u8]>],
}

/// A chunk's light, both layers.
///
/// The lengths in `table` add up to `data.len()`. If that were ever broken,
/// readers wouldn't panic: a section whose bytes aren't there reads as an
/// unpack failure.
#[derive(Clone, Default)]
pub struct ChunkLight {
    /// Light sections per layer.
    sections: u32,
    /// Whether a chunk packet's light was stored, under `epoch`.
    known: bool,
    /// The world's light epoch the sections were stored under.
    epoch: u64,
    /// One per light section: sky sections, then block sections. Empty until
    /// a section is stored, so a chunk nobody keeps light for allocates
    /// nothing.
    table: Box<[Slot]>,
    /// The bytes of every `Lz4` and `Raw` section end to end, in the order
    /// of `table`.
    data: Box<[u8]>,
}

/// The light data of one packet couldn't all be used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LightDataError {
    /// Sections whose array wasn't 2048 bytes or was missing (the mask had
    /// more bits than the packet had arrays); those sections are unchanged.
    pub bad_sections: usize,
}

/// The new contents of a section: its index in the table and its slot. The
/// bytes of the updates of one packet lie end to end in one buffer.
type Update = (usize, Slot);

/// What reading one stored section gave.
enum Read {
    /// The bytes are in the output buffer.
    Bytes,
    /// Nothing to read: never sent, or sent empty.
    Nothing,
    /// A stored section whose bytes are missing or don't unpack.
    Failed,
}

#[cfg(any(test, debug_assertions))]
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

/// Whether `block` is there and unpacks to `bytes`.
///
/// The round trip is only run in tests and debug builds. lz4_flex's safe
/// encoder and decoder are tested against each other upstream, and in a
/// release build the check would cost about as much as the packing.
fn unpacks_to(block: Option<&[u8]>, bytes: &[u8; LIGHT_SECTION_BYTES]) -> bool {
    let Some(block) = block else {
        return false;
    };
    #[cfg(any(test, debug_assertions))]
    {
        let mut check = [0u8; LIGHT_SECTION_BYTES];
        let unpacked = lz4_flex::block::decompress_into(block, &mut check);
        matches!(unpacked, Ok(LIGHT_SECTION_BYTES)) && check == *bytes && !forced_pack_mismatch()
    }
    #[cfg(not(any(test, debug_assertions)))]
    {
        let _ = (block, bytes);
        true
    }
}

/// Pack one data section onto the end of `out`.
///
/// Appends an LZ4 block if it is shorter than the bytes, or else the bytes
/// themselves. The flag is true if packing or its check failed, which the
/// caller counts.
fn pack(bytes: &[u8; LIGHT_SECTION_BYTES], out: &mut Vec<u8>) -> (Slot, bool) {
    let start = out.len();
    // packed in place, so a section costs no buffer of its own
    out.resize(start + PACK_BUFFER, 0);
    let packed = out
        .get_mut(start..)
        .and_then(|buf| lz4_flex::block::compress_into(bytes, buf).ok());
    if let Some(n) = packed
        && let Some(slot) = Slot::lz4(n)
        && unpacks_to(out.get(start..start + n), bytes)
    {
        out.truncate(start + n);
        return (slot, false);
    }
    out.truncate(start);
    out.extend_from_slice(bytes);
    // bytes that don't pack smaller are kept as they are, which is no failure
    let incompressible = packed.is_some_and(|n| n >= LIGHT_SECTION_BYTES);
    (Slot::RAW, !incompressible)
}

/// How one received array is stored, or `None` if it isn't 2048 bytes. The
/// bytes of a data section are appended to `packed`.
fn classify(bytes: &[u8], packed: &mut Vec<u8>) -> Option<Slot> {
    let arr: &[u8; LIGHT_SECTION_BYTES] = bytes.try_into().ok()?;
    Some(if arr.iter().all(|b| *b == 0) {
        Slot::ZERO
    } else if arr.iter().all(|b| *b == 0xFF) {
        Slot::FULL
    } else {
        let (slot, fallback) = pack(arr, packed);
        if fallback {
            record_decode_error(DecodeErrorKind::LightPackFallback);
        }
        slot
    })
}

/// Read one stored section into `out`.
fn unpack(slot: Slot, entry: Option<&[u8]>, out: &mut [u8; LIGHT_SECTION_BYTES]) -> Read {
    match slot.stored() {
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
    /// The next section's index in the table, and the end of the layer.
    pos: usize,
    end: usize,
    /// Where the next section's bytes start in `data`.
    at: usize,
    /// Record a failed read as a decode error.
    count: bool,
}

impl Iterator for Sections<'_> {
    type Item = (LightSection, Option<[u8; LIGHT_SECTION_BYTES]>);

    fn next(&mut self) -> Option<Self::Item> {
        if self.pos >= self.end {
            return None;
        }
        let slot = self.light.slot(self.pos);
        self.pos += 1;
        let entry = self.light.entry(slot, self.at);
        self.at += slot.len();
        let kind = slot.stored().public();
        let mut out = [0u8; LIGHT_SECTION_BYTES];
        Some(match unpack(slot, entry, &mut out) {
            Read::Bytes => (kind, Some(out)),
            Read::Nothing => (kind, None),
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
    /// light sections per layer), nothing sent yet. This doesn't allocate.
    pub fn new(world_sections: usize) -> Self {
        Self {
            sections: u32::try_from(world_sections.saturating_add(2)).unwrap_or(u32::MAX),
            ..Default::default()
        }
    }

    /// Light sections per layer.
    pub fn sections(&self) -> usize {
        self.sections as usize
    }

    /// The index in the table of a layer's first section.
    fn offset(&self, layer: LightLayer) -> usize {
        match layer {
            LightLayer::Sky => 0,
            LightLayer::Block => self.sections(),
        }
    }

    /// The slot at `pos` in the table. A table that was never allocated reads
    /// as all `Missing`.
    fn slot(&self, pos: usize) -> Slot {
        self.table.get(pos).copied().unwrap_or_default()
    }

    /// The bytes of a section whose slot is `slot` and whose bytes start at
    /// `at` in `data`. `None` if it has none, or they aren't there.
    fn entry(&self, slot: Slot, at: usize) -> Option<&[u8]> {
        if slot.len() == 0 {
            return None;
        }
        self.data.get(at..at + slot.len())
    }

    /// The slot and bytes of section `k` of a layer (`None` past the end).
    fn stored(&self, layer: LightLayer, k: usize) -> Option<(Slot, Option<&[u8]>)> {
        if k >= self.sections() {
            return None;
        }
        let pos = self.offset(layer) + k;
        let slot = self.slot(pos);
        let at = self.table.iter().take(pos).map(|s| s.len()).sum();
        Some((slot, self.entry(slot, at)))
    }

    /// The kind of section `k` of a layer, or `Missing` past the end.
    ///
    /// This reads the table only. A section stored with bytes is `Data`
    /// without a check that they unpack; [`Self::bytes`] makes that check.
    pub fn kind(&self, layer: LightLayer, k: usize) -> LightSection {
        if k >= self.sections() {
            return LightSection::Missing;
        }
        self.slot(self.offset(layer) + k).stored().public()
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
        let Some((slot, entry)) = self.stored(layer, k) else {
            return false;
        };
        match unpack(slot, entry, out) {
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
        Sections {
            light: self,
            pos,
            end: pos + self.sections(),
            at: self.table.iter().take(pos).map(|s| s.len()).sum(),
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
        let update = LayerUpdate {
            mask,
            empty,
            arrays,
        };
        self.apply_layers(&[(layer, update)])
    }

    /// [`Self::apply`] for both layers of one light packet. The chunk's data
    /// is written once for the two, not once for each.
    pub fn apply_both(
        &mut self,
        sky: LayerUpdate<'_>,
        block: LayerUpdate<'_>,
    ) -> Result<(), LightDataError> {
        self.apply_layers(&[(LightLayer::Sky, sky), (LightLayer::Block, block)])
    }

    /// Apply the layers of one packet. They are given in table order, sky
    /// before block.
    fn apply_layers(
        &mut self,
        layers: &[(LightLayer, LayerUpdate<'_>)],
    ) -> Result<(), LightDataError> {
        let n = self.sections();
        // the new slots of the named sections in table order, and their bytes
        let mut updates: Vec<Update> = Vec::new();
        let mut packed = Vec::new();
        let mut bad = 0;
        for (layer, update) in layers {
            let offset = self.offset(*layer);
            let mut arrays = update.arrays.iter();
            for k in 0..n {
                if update.mask.index(k) {
                    match arrays.next().and_then(|a| classify(a, &mut packed)) {
                        Some(slot) => updates.push((offset + k, slot)),
                        None => bad += 1,
                    }
                } else if update.empty.index(k) {
                    updates.push((offset + k, Slot::EMPTY));
                }
            }
        }
        if !updates.is_empty() {
            self.store(&updates, &packed);
        }
        if bad == 0 {
            Ok(())
        } else {
            Err(LightDataError { bad_sections: bad })
        }
    }

    /// Put the updates' slots in the table and their bytes, which lie end to
    /// end in `packed`, in the data.
    fn store(&mut self, updates: &[Update], packed: &[u8]) {
        if self.table.is_empty() {
            self.table = vec![Slot::MISSING; 2 * self.sections()].into();
        }
        let same_lengths = updates
            .iter()
            .all(|(pos, slot)| self.slot(*pos).len() == slot.len());
        if same_lengths {
            self.write_in_place(updates, packed);
        } else {
            self.rebuild(updates, packed);
        }
    }

    /// Apply updates that keep the length of every section they name. The
    /// bytes of the other sections stay where they are, and nothing is
    /// allocated.
    fn write_in_place(&mut self, updates: &[Update], packed: &[u8]) {
        let mut updates = updates.iter().peekable();
        // where the section's bytes start in `data`, and its update's in
        // `packed`
        let (mut at, mut from) = (0, 0);
        for (pos, slot) in self.table.iter_mut().enumerate() {
            let len = slot.len();
            if let Some((_, new)) = updates.next_if(|(p, _)| *p == pos) {
                *slot = *new;
                if let (Some(to), Some(bytes)) = (
                    self.data.get_mut(at..at + len),
                    packed.get(from..from + len),
                ) {
                    // network-safe: both slices were taken with length `len`
                    to.copy_from_slice(bytes);
                }
                from += len;
            }
            at += len;
        }
    }

    /// Apply the updates with new data of the exact size. The bytes of the
    /// other sections are copied to it as they are, without unpacking.
    fn rebuild(&mut self, updates: &[Update], packed: &[u8]) {
        let replaced: usize = updates.iter().map(|(pos, _)| self.slot(*pos).len()).sum();
        let old = std::mem::take(&mut self.data);
        let mut data = Vec::with_capacity(old.len().saturating_sub(replaced) + packed.len());
        let mut updates = updates.iter().peekable();
        let (mut at, mut from) = (0, 0);
        for (pos, slot) in self.table.iter_mut().enumerate() {
            let old_len = slot.len();
            let (source, start, len) = match updates.next_if(|(p, _)| *p == pos) {
                Some((_, new)) => {
                    *slot = *new;
                    let start = from;
                    from += new.len();
                    (packed, start, new.len())
                }
                None => (&*old, at, old_len),
            };
            at += old_len;
            if len == 0 {
                continue;
            }
            match source.get(start..start + len) {
                Some(bytes) => data.extend_from_slice(bytes),
                // its bytes aren't there, so from now on it reads as never
                // sent
                None => *slot = Slot::MISSING,
            }
        }
        self.data = data.into_boxed_slice();
    }

    /// Whether a chunk packet's light is stored under `epoch`, the world's
    /// current light epoch. Only then is it whole and up to date, because no
    /// update can have been missed while no client kept light.
    pub fn known_at(&self, epoch: u64) -> bool {
        self.known && self.epoch == epoch
    }

    /// Mark the light as a chunk packet's, stored under `epoch`.
    pub fn set_known(&mut self, epoch: u64) {
        self.known = true;
        self.epoch = epoch;
    }

    /// Call before a light update under `epoch`. Light of another epoch may
    /// have missed updates, so it is dropped first. The light is stamped with
    /// `epoch` but not marked known, since an update doesn't make a chunk's
    /// whole light.
    pub fn reset_to(&mut self, epoch: u64) {
        if self.epoch != epoch {
            self.clear();
            self.epoch = epoch;
        }
    }

    /// Drop every section and its memory. The light is no longer known.
    pub fn clear(&mut self) {
        self.table = Box::default();
        self.data = Box::default();
        self.known = false;
    }

    /// The heap bytes this light requested from the allocator: the table and
    /// the data. Bytes that can't be unpacked count too.
    pub fn heap_bytes(&self) -> usize {
        self.table.len() * size_of::<Slot>() + self.data.len()
    }

    /// The number of sections stored with bytes, which are neither all 0 nor
    /// all 15. A section that can't be unpacked counts too.
    pub fn data_sections(&self) -> usize {
        self.table.iter().filter(|s| s.len() > 0).count()
    }

    /// The most heap bytes one chunk's light can hold: about 104 KiB for 24
    /// world sections. That is when every section of both layers has data
    /// that doesn't compress, so it's kept raw.
    pub fn worst_case_bytes(world_sections: usize) -> usize {
        let n = world_sections + 2;
        2 * n * (size_of::<Slot>() + LIGHT_SECTION_BYTES)
    }

    /// How many bytes [`Self::apply`] stores for one data array: the length
    /// of its LZ4 block, or 2048 if it's kept raw.
    pub fn stored_len(bytes: &[u8; LIGHT_SECTION_BYTES]) -> usize {
        pack(bytes, &mut Vec::new()).0.len()
    }
}

impl PartialEq for ChunkLight {
    /// Compares the kinds and bytes of the sections, not how they are stored
    /// or under which epoch.
    fn eq(&self, other: &Self) -> bool {
        self.sections() == other.sections()
            && [LightLayer::Sky, LightLayer::Block]
                .into_iter()
                .all(|layer| self.walk(layer, false).eq(other.walk(layer, false)))
    }
}

impl Eq for ChunkLight {}

impl std::fmt::Debug for ChunkLight {
    /// The table and the size of the data, without unpacking.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChunkLight")
            .field("sections", &self.sections)
            .field("known", &self.known_at(self.epoch).then_some(self.epoch))
            .field("table", &self.table)
            .field("data_bytes", &self.data.len())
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
            l.table.iter().map(|s| s.len()).sum::<usize>(),
            l.data.len(),
            "the table's lengths add up to the data"
        );
        assert!(
            l.table.is_empty() || l.table.len() == 2 * l.sections(),
            "no table, or one slot per section of both layers"
        );
    }

    /// How section `k` of a layer is stored.
    fn stored_as(l: &ChunkLight, layer: LightLayer, k: usize) -> Stored {
        l.slot(l.offset(layer) + k).stored()
    }

    /// How every section is stored, sky then block.
    fn all_stored(l: &ChunkLight) -> Vec<Stored> {
        (0..2 * l.sections())
            .map(|pos| l.slot(pos).stored())
            .collect()
    }

    /// The bytes of section `k` of a layer in the data, as stored.
    fn entry(l: &ChunkLight, layer: LightLayer, k: usize) -> &[u8] {
        l.stored(layer, k).unwrap().1.unwrap()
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
        // a u16 for each of the 52 sections, and the one block
        assert_eq!(l.heap_bytes(), 104 + p);
        assert_eq!(
            l.heap_bytes(),
            104 + 26,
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
    fn worst_case_is_about_104_kib() {
        let mut l = ChunkLight::new(24);
        let all: Vec<usize> = (0..26).collect();
        let arrays: Vec<Box<[u8]>> = (0..26).map(noise).collect();
        l.apply(Sky, &mask(&all), &BitSet::new(0), &arrays).unwrap();
        l.apply(Block, &mask(&all), &BitSet::new(0), &arrays)
            .unwrap();
        assert_eq!(l.heap_bytes(), ChunkLight::worst_case_bytes(24));
        assert_eq!(l.heap_bytes(), 52 * (2 + LIGHT_SECTION_BYTES));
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
                assert_eq!(stored_as(&l, layer, k), *stored, "{k}");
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
                let before = all_stored(&l);
                let got = l.apply(layer, &mask, &empty, &arrays);
                let bad = old_apply(&mut model[li], &mask, &empty, &arrays);
                assert_eq!(got.map_err(|e| e.bad_sections).err().unwrap_or(0), bad);
                for (pos, (b, a)) in before.iter().zip(&all_stored(&l)).enumerate() {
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

    /// An update copies the bytes of other sections as they are stored. One
    /// that changes no length is written in place, and one that names no
    /// section changes nothing.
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
        let before = [entry(&l, Sky, 2), entry(&l, Sky, 5), entry(&l, Block, 1)].map(Vec::from);
        // a new entry before the block one: new data, the old bytes copied
        l.apply(Sky, &mask(&[7]), &BitSet::new(0), &[gradient(4)])
            .unwrap();
        assert_eq!(l.data_sections(), 4);
        let after = [entry(&l, Sky, 2), entry(&l, Sky, 5), entry(&l, Block, 1)].map(Vec::from);
        assert_eq!(after, before);
        assert_eq!(
            l.data.len(),
            before.iter().map(Vec::len).sum::<usize>() + entry(&l, Sky, 7).len()
        );
        // in place: section 5 stays raw, so the data isn't allocated again
        let data = l.data.as_ptr();
        l.apply(Sky, &mask(&[5]), &mask(&[20]), &[noise(3)])
            .unwrap();
        assert_eq!(l.data.as_ptr(), data);
        assert_eq!(&l.bytes(Sky, 5).unwrap()[..], &noise(3)[..]);
        assert_eq!(l.kind(Sky, 20), LightSection::Empty);
        assert_eq!(entry(&l, Sky, 2), &before[0][..]);
        assert_eq!(entry(&l, Block, 1), &before[2][..]);
        // names nothing (bits past the end only): nothing changes
        let table = l.table.as_ptr();
        let mut far = BitSet::new(64);
        far.set(40);
        l.apply(Sky, &far, &far, &[gradient(5)]).unwrap();
        assert_eq!((l.table.as_ptr(), l.data.as_ptr()), (table, data));
        invariant(&l);
    }

    /// A chunk allocates nothing for light until a section is stored, and
    /// nothing again once it is cleared.
    #[test]
    fn light_that_was_never_sent_allocates_nothing() {
        let mut l = ChunkLight::new(24);
        assert_eq!(l.heap_bytes(), 0);
        assert_eq!(l.sections(), 26);
        assert_eq!(l.kind(Sky, 3), LightSection::Missing);
        assert_eq!(l.bytes(Block, 25), None);
        assert_eq!(l.sections_with_bytes(Sky).count(), 26);
        assert_eq!(
            l.packet_layer(Block),
            (BitSet::new(0), BitSet::new(0), vec![])
        );
        // a packet that names no section of the chunk stores nothing
        l.apply(Sky, &BitSet::new(0), &BitSet::new(0), &[]).unwrap();
        assert_eq!(l.heap_bytes(), 0);
        // the same light with a table compares equal
        let mut with_table = ChunkLight::new(24);
        with_table
            .apply(Sky, &mask(&[1]), &BitSet::new(0), &[arr(0)])
            .unwrap();
        assert_ne!(l, with_table);
        l.apply(Sky, &mask(&[1]), &BitSet::new(0), &[arr(0)])
            .unwrap();
        assert_eq!(l.heap_bytes(), 104);
        assert_eq!(l, with_table);
        l.clear();
        assert_eq!(l.heap_bytes(), 0);
        assert_eq!(l, ChunkLight::new(24));
        assert_eq!(l.sections(), 26);
    }

    /// Both layers of a packet at once give what one layer after the other
    /// gives, with the bad sections of both counted.
    #[test]
    fn both_layers_at_once_match_one_after_the_other() {
        let mut r = Rng(0xb074_u64);
        for round in 0..200 {
            let n = [26usize, 18, 2][round % 3];
            let mut both = ChunkLight::new(n - 2);
            let mut each = ChunkLight::new(n - 2);
            for _ in 0..6 {
                let mut layer = || {
                    let mask = random_bits(&mut r, n, 300);
                    let empty = random_bits(&mut r, n, 150);
                    let named = (0..mask.len()).filter(|&k| mask.index(k)).count();
                    let count = (named as i64 + r.below(3) as i64 - 1).max(0) as usize;
                    let arrays: Vec<Box<[u8]>> = (0..count).map(|_| random_array(&mut r)).collect();
                    (mask, empty, arrays)
                };
                let (sky, block) = (layer(), layer());
                fn update(l: &(BitSet, BitSet, Vec<Box<[u8]>>)) -> LayerUpdate<'_> {
                    LayerUpdate {
                        mask: &l.0,
                        empty: &l.1,
                        arrays: &l.2,
                    }
                }
                let got = both.apply_both(update(&sky), update(&block));
                let bad = [(Sky, &sky), (Block, &block)]
                    .into_iter()
                    .map(|(layer, l)| each.apply(layer, &l.0, &l.1, &l.2))
                    .map(|r| r.map_err(|e| e.bad_sections).err().unwrap_or(0))
                    .sum::<usize>();
                assert_eq!(got.map_err(|e| e.bad_sections).err().unwrap_or(0), bad);
                invariant(&both);
                assert_eq!(both, each);
                assert_eq!(all_stored(&both), all_stored(&each));
                assert_eq!(both.data, each.data);
            }
        }
    }

    /// Light is known only under the epoch it was stored under, and light of
    /// another epoch goes before an update is applied to it.
    #[test]
    fn light_of_another_epoch_is_dropped_before_an_update() {
        let mut l = ChunkLight::new(24);
        assert!(!l.known_at(0), "new light is not known, also under epoch 0");
        l.apply(Sky, &mask(&[1]), &BitSet::new(0), &[gradient(1)])
            .unwrap();
        l.set_known(3);
        assert!(l.known_at(3) && !l.known_at(4));
        // an update under the same epoch keeps what is there
        l.reset_to(3);
        assert!(l.known_at(3));
        assert_eq!(l.kind(Sky, 1), LightSection::Data);
        // under the next one, the old light may have missed updates
        l.reset_to(4);
        assert_eq!(l.heap_bytes(), 0);
        assert!(!l.known_at(4), "one update doesn't make a chunk's light");
        l.apply(Sky, &mask(&[2]), &BitSet::new(0), &[gradient(2)])
            .unwrap();
        l.reset_to(4);
        assert_eq!(l.kind(Sky, 2), LightSection::Data);
        assert_eq!(l.kind(Sky, 1), LightSection::Missing);
    }

    /// Heap bytes are exact.
    #[test]
    fn heap_bytes_are_exact() {
        let mut l = ChunkLight::new(24);
        assert_eq!(l.heap_bytes(), 0);
        let g = gradient(6);
        l.apply(Sky, &mask(&[1, 2]), &BitSet::new(0), &[g.clone(), noise(4)])
            .unwrap();
        let p = ChunkLight::stored_len(fixed(&g));
        assert!(p < LIGHT_SECTION_BYTES);
        assert_eq!(
            ChunkLight::stored_len(fixed(&noise(4))),
            LIGHT_SECTION_BYTES
        );
        assert_eq!(l.heap_bytes(), 104 + p + LIGHT_SECTION_BYTES);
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
        assert_eq!(stored_as(&l, Block, 4), Stored::Raw);
        assert_eq!(&l.bytes(Block, 4).unwrap()[..], &g[..]);
        assert_eq!(after.light_pack_fallback - before.light_pack_fallback, 1);
        assert_eq!(after.light_unpack_failure, before.light_unpack_failure);
    }

    /// A stored section that can't be unpacked doesn't panic and reads
    /// without bytes. Only the reads that count failures count it, and the
    /// encoded packet stays well formed.
    #[test]
    fn a_broken_block_reads_as_missing_and_is_counted() {
        let _g = COUNTERS.lock().unwrap_or_else(|e| e.into_inner());
        // (case, the broken section, the sections still sent)
        for (case, broken, sent) in [("bad block", 3, [1, 6]), ("data cut short", 6, [1, 3])] {
            let mut l = ChunkLight::new(24);
            let arrays = [gradient(1), gradient(2), noise(5)];
            l.apply(Sky, &mask(&[1, 3, 6]), &mask(&[4]), &arrays)
                .unwrap();
            assert_eq!(
                (stored_as(&l, Sky, 3), stored_as(&l, Sky, 6)),
                (Stored::Lz4, Stored::Raw)
            );
            if broken == 3 {
                // a block of length bytes that never end
                let (at, len) = (l.slot(1).len(), l.slot(3).len());
                l.data[at..at + len].fill(0xFF);
            } else {
                // the last section's bytes end past the data
                let mut d = l.data.to_vec();
                d.pop();
                l.data = d.into();
            }
            let count = || decode_errors().light_unpack_failure;
            let c0 = count();
            assert_eq!(
                l.kind(Sky, broken),
                LightSection::Data,
                "{case}: kind reads the table only"
            );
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
            // a later update over the broken data doesn't panic either, and
            // leaves the lengths right again
            l.apply(Sky, &mask(&[2]), &BitSet::new(0), &[gradient(9)])
                .unwrap();
            invariant(&l);
            assert_eq!(&l.bytes(Sky, 2).unwrap()[..], &gradient(9)[..]);
            assert_eq!(&l.bytes(Sky, 1).unwrap()[..], &arrays[0][..], "{case}");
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
