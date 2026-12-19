//! Block entities of a chunk as the server sent them, for an attach proxy
//! that replays the chunk to a client. Azalea's own logic doesn't read them.
//! A client only fills them while its world has storage clients or sign
//! keepers (`ReplayStorage` and `KeepSignBlockEntities` in azalea-client).
//! Without those, this stays empty.

use std::{
    collections::HashMap,
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
};

use azalea_core::position::ChunkBlockPos;
use azalea_registry::builtin::BlockEntityKind;

/// The largest block entity NBT kept (network encoding). A bigger one is
/// not stored, and the caller counts it.
pub const BLOCK_ENTITY_NBT_CAP: usize = 8 * 1024;

/// The default cap on sign-type NBT bytes over the whole process (see
/// [`set_sign_store_cap`]).
pub const SIGN_STORE_BYTES: usize = 4 << 20;

static SIGN_BYTES: AtomicUsize = AtomicUsize::new(0);
static SIGN_CAP: AtomicUsize = AtomicUsize::new(SIGN_STORE_BYTES);
static SIGN_OVERFLOWED: AtomicU64 = AtomicU64::new(0);

/// Sign-type NBT bytes held over the whole process.
pub fn sign_store_bytes() -> usize {
    SIGN_BYTES.load(Ordering::Relaxed)
}

/// Set the cap on sign-type NBT bytes over the process (default
/// [`SIGN_STORE_BYTES`]).
pub fn set_sign_store_cap(bytes: usize) {
    SIGN_CAP.store(bytes, Ordering::Relaxed);
}

/// Sign-type entries not stored because the process cap was reached. This
/// is a process-wide counter for alerts, like `replay_storage_capped`.
pub fn replay_sign_store_overflowed() -> u64 {
    SIGN_OVERFLOWED.load(Ordering::Relaxed)
}

/// The kinds always kept for an attach. A refresh never resends the chunks
/// near the bot, and no serverbound packet can query block entity data again
/// without op. Every head and skull block uses the skull kind.
pub fn is_sign_kind(kind: BlockEntityKind) -> bool {
    matches!(
        kind,
        BlockEntityKind::Sign
            | BlockEntityKind::HangingSign
            | BlockEntityKind::Banner
            | BlockEntityKind::Skull
    )
}

/// One block entity: its type and its NBT as network bytes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredBlockEntity {
    pub kind: BlockEntityKind,
    pub nbt: Box<[u8]>,
}

impl StoredBlockEntity {
    /// The bytes this entry counts in [`sign_store_bytes`].
    fn sign_bytes(&self) -> usize {
        if is_sign_kind(self.kind) {
            self.nbt.len()
        } else {
            0
        }
    }
}

/// The block entities of one chunk, by position in the chunk. The number of
/// entries is bounded by the chunk's blocks, and each entry by
/// [`BLOCK_ENTITY_NBT_CAP`]. They are dropped with the chunk. Sign-type
/// entries also count in the process-wide [`sign_store_bytes`] from when
/// they are stored until they are removed, replaced or the set is dropped.
///
/// A set that nothing was ever stored or marked in is one null pointer in
/// its chunk. That is every chunk of a world without storage clients and
/// sign keepers.
#[derive(Clone, Debug, Default)]
pub struct ChunkBlockEntities(Option<Box<Entries>>);

/// What a [`ChunkBlockEntities`] holds once it is used.
#[derive(Debug, Default, Eq, PartialEq)]
struct Entries {
    map: HashMap<ChunkBlockPos, StoredBlockEntity>,
    /// Whether a chunk packet's whole set was stored. Set by
    /// [`ChunkBlockEntities::set_known`] when a storage client stores the
    /// set, and cleared by [`ChunkBlockEntities::clear`]. A chunk whose set
    /// isn't known replays with synthesized block entities.
    known: bool,
    /// The world's storage epoch the entries were stored under. A set counts
    /// as known only under its epoch. An update into a set of an older epoch
    /// resets it first ([`ChunkBlockEntities::reset_to`]).
    epoch: u64,
    /// Whether a chunk packet's sign-type entries were stored, under
    /// `sign_epoch`.
    signs_known: bool,
    /// The world's sign epoch the sign-type entries were known under.
    sign_epoch: u64,
    /// Sign-type NBT bytes in `map` (their share of [`sign_store_bytes`]).
    sign_bytes: usize,
}

impl Clone for Entries {
    /// The clone's sign-type bytes count too, so each copy's drop subtracts
    /// only its own.
    fn clone(&self) -> Self {
        if self.sign_bytes > 0 {
            SIGN_BYTES.fetch_add(self.sign_bytes, Ordering::Relaxed);
        }
        Self {
            map: self.map.clone(),
            known: self.known,
            epoch: self.epoch,
            signs_known: self.signs_known,
            sign_epoch: self.sign_epoch,
            sign_bytes: self.sign_bytes,
        }
    }
}

impl Drop for Entries {
    fn drop(&mut self) {
        // most sets hold no sign-type entry: no shared counter write then
        if self.sign_bytes > 0 {
            SIGN_BYTES.fetch_sub(self.sign_bytes, Ordering::Relaxed);
        }
    }
}

impl Entries {
    fn remove(&mut self, pos: &ChunkBlockPos) -> Option<StoredBlockEntity> {
        // network-safe: a map remove by key, not an index
        let old = self.map.remove(pos)?;
        self.forget_sign_bytes(old.sign_bytes());
        Some(old)
    }

    fn forget_sign_bytes(&mut self, n: usize) {
        if n > 0 {
            self.sign_bytes -= n;
            SIGN_BYTES.fetch_sub(n, Ordering::Relaxed);
        }
    }

    /// Remove every entry that is not a sign kind, since those go only with
    /// their chunk. The set is no longer known.
    fn clear_lazy(&mut self) {
        if self.sign_bytes == 0 && self.map.values().all(|e| !is_sign_kind(e.kind)) {
            self.map = HashMap::new();
        } else {
            self.map.retain(|_, e| is_sign_kind(e.kind));
            self.map.shrink_to_fit();
        }
        self.known = false;
    }

    /// Nothing stored and nothing marked: the same as no entries at all.
    fn is_unused(&self) -> bool {
        *self == Self::default()
    }
}

impl PartialEq for ChunkBlockEntities {
    /// A set that was used and holds nothing equals one that never was.
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => a == b,
            (Some(used), None) | (None, Some(used)) => used.is_unused(),
            (None, None) => true,
        }
    }
}

impl Eq for ChunkBlockEntities {}

impl ChunkBlockEntities {
    /// The entries, allocated on first use.
    fn entries_mut(&mut self) -> &mut Entries {
        self.0.get_or_insert_default()
    }

    /// Set the entry at `pos`; `false` (nothing stored, the old entry gone)
    /// if the NBT is over [`BLOCK_ENTITY_NBT_CAP`], or if it is a sign kind
    /// and the process's sign store is full (counted in
    /// [`replay_sign_store_overflowed`]).
    pub fn set(&mut self, pos: ChunkBlockPos, kind: BlockEntityKind, nbt: Box<[u8]>) -> bool {
        // the old entry goes in every case: the server replaced it
        self.remove(&pos);
        if nbt.len() > BLOCK_ENTITY_NBT_CAP {
            return false;
        }
        let entry = StoredBlockEntity { kind, nbt };
        let add = entry.sign_bytes();
        if add > 0 {
            let cap = SIGN_CAP.load(Ordering::Relaxed);
            let ok = SIGN_BYTES
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |b| {
                    b.checked_add(add).filter(|n| *n <= cap)
                })
                .is_ok();
            if !ok {
                SIGN_OVERFLOWED.fetch_add(1, Ordering::Relaxed);
                return false;
            }
        }
        let entries = self.entries_mut();
        entries.sign_bytes += add;
        entries.map.insert(pos, entry);
        true
    }

    pub fn get(&self, pos: &ChunkBlockPos) -> Option<&StoredBlockEntity> {
        self.0.as_ref()?.map.get(pos)
    }

    pub fn remove(&mut self, pos: &ChunkBlockPos) -> Option<StoredBlockEntity> {
        // network-safe: a map remove by key, not an index
        self.0.as_mut()?.remove(pos)
    }

    /// Remove every entry (their memory too); neither the set nor its signs
    /// are known any more.
    pub fn clear(&mut self) {
        let Some(entries) = &mut self.0 else {
            return;
        };
        entries.map = HashMap::new();
        entries.forget_sign_bytes(entries.sign_bytes);
        entries.known = false;
        entries.signs_known = false;
    }

    /// Whether a chunk packet's whole set is stored, under any epoch.
    pub fn known(&self) -> bool {
        self.0.as_ref().is_some_and(|e| e.known)
    }

    /// Whether a chunk packet's whole set is stored under `epoch`, the
    /// world's current storage epoch. Only then is it used.
    pub fn known_at(&self, epoch: u64) -> bool {
        self.0.as_ref().is_some_and(|e| e.known && e.epoch == epoch)
    }

    /// The storage epoch the entries were stored under (0 for a set that was
    /// never used).
    pub fn epoch(&self) -> u64 {
        self.0.as_ref().map_or(0, |e| e.epoch)
    }

    /// Mark the entries as a chunk packet's whole set, stored under `epoch`.
    /// To mark its sign-type entries as known too, use
    /// [`Self::set_signs_known`].
    pub fn set_known(&mut self, epoch: u64) {
        let entries = self.entries_mut();
        entries.known = true;
        entries.epoch = epoch;
    }

    /// Whether a chunk packet's sign-type entries are stored, under any sign
    /// epoch.
    pub fn signs_known(&self) -> bool {
        self.0.as_ref().is_some_and(|e| e.signs_known)
    }

    /// Whether a chunk packet's sign-type entries are stored under
    /// `sign_epoch`, the world's current one. Only then are they up to date,
    /// because no update can have been missed while no client kept signs.
    pub fn signs_known_at(&self, sign_epoch: u64) -> bool {
        self.0
            .as_ref()
            .is_some_and(|e| e.signs_known && e.sign_epoch == sign_epoch)
    }

    /// Mark a chunk packet's sign-type entries as stored under `sign_epoch`.
    pub fn set_signs_known(&mut self, sign_epoch: u64) {
        let entries = self.entries_mut();
        entries.signs_known = true;
        entries.sign_epoch = sign_epoch;
    }

    /// Call before an update under `epoch`. A set of an older epoch loses its
    /// lazy entries first and is stamped with `epoch`. It is not marked known,
    /// since one update doesn't make a whole set. This way an old set never
    /// comes back as current with only the latest change in it. Sign-type
    /// entries stay.
    pub fn reset_to(&mut self, epoch: u64) {
        // the stamp is kept even in a set that holds nothing yet: the entry
        // that the caller is about to store belongs to this epoch
        let entries = self.entries_mut();
        if entries.epoch != epoch {
            entries.clear_lazy();
            entries.epoch = epoch;
        }
    }

    /// The clear when storage turns off. Lazy entries stored under `upto` or
    /// an older epoch are removed, and sign-type ones stay. Returns `true` if
    /// the set was cleared.
    pub fn clear_up_to(&mut self, upto: u64) -> bool {
        let Some(entries) = &mut self.0 else {
            return false;
        };
        if entries.epoch > upto || (entries.map.is_empty() && !entries.known) {
            return false;
        }
        entries.clear_lazy();
        true
    }

    pub fn len(&self) -> usize {
        self.0.as_ref().map_or(0, |e| e.map.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = (&ChunkBlockPos, &StoredBlockEntity)> {
        self.0.iter().flat_map(|e| e.map.iter())
    }

    /// Bytes held on the heap (NBT, map slots and the set's own allocation).
    pub fn heap_bytes(&self) -> usize {
        self.0.as_ref().map_or(0, |e| {
            size_of::<Entries>()
                + e.map.capacity() * size_of::<(ChunkBlockPos, StoredBlockEntity)>()
                + e.map.values().map(|e| e.nbt.len()).sum::<usize>()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unused_set_is_a_null_pointer() {
        assert_eq!(size_of::<ChunkBlockEntities>(), size_of::<usize>());
        let set = ChunkBlockEntities::default();
        assert_eq!(set.heap_bytes(), 0);
        assert_eq!((set.len(), set.iter().count()), (0, 0));
        assert!(!set.known() && !set.signs_known());
        assert!(!set.known_at(0) && !set.signs_known_at(0));
        assert_eq!(set.epoch(), 0);
    }

    /// Reading, removing from and clearing a set that was never used
    /// allocates nothing for it.
    #[test]
    fn reads_and_removals_leave_an_unused_set_unused() {
        let mut set = ChunkBlockEntities::default();
        let pos = ChunkBlockPos { x: 1, y: 2, z: 3 };
        assert_eq!(set.get(&pos), None);
        assert_eq!(set.remove(&pos), None);
        set.clear();
        assert!(!set.clear_up_to(u64::MAX));
        assert!(set.0.is_none());
        // too large to store: the set stays unused
        let big = vec![0u8; BLOCK_ENTITY_NBT_CAP + 1].into();
        assert!(!set.set(pos, BlockEntityKind::Chest, big));
        assert!(set.0.is_none());
    }

    /// A set that was used behaves as before it was boxed: an entry stored
    /// after `reset_to` survives the next `reset_to` of the same epoch, and
    /// `clear` keeps the epoch.
    #[test]
    fn the_epoch_stamp_is_kept_with_the_set() {
        let mut set = ChunkBlockEntities::default();
        let pos = ChunkBlockPos { x: 1, y: 2, z: 3 };
        set.reset_to(4);
        assert!(set.set(pos, BlockEntityKind::Chest, Box::from([1u8, 2, 3])));
        set.reset_to(4);
        assert_eq!(set.len(), 1);
        assert!(!set.known_at(4), "an update doesn't make a whole set");
        set.set_known(4);
        assert!(set.known_at(4) && !set.known_at(5));
        set.clear();
        assert_eq!((set.len(), set.epoch(), set.known()), (0, 4, false));
        set.reset_to(5);
        assert!(set.set(pos, BlockEntityKind::Chest, Box::from([1u8])));
        set.reset_to(6);
        assert_eq!(set.len(), 0, "an entry of an older epoch goes");
        assert_eq!(
            set.heap_bytes(),
            size_of::<Entries>(),
            "an emptied map holds nothing"
        );
    }

    #[test]
    fn a_used_set_without_contents_equals_an_unused_one() {
        let mut used = ChunkBlockEntities::default();
        let pos = ChunkBlockPos { x: 0, y: 0, z: 0 };
        assert!(used.set(pos, BlockEntityKind::Chest, Box::from([1u8])));
        assert_ne!(used, ChunkBlockEntities::default());
        used.remove(&pos);
        assert!(used.0.is_some());
        assert_eq!(used, ChunkBlockEntities::default());
        assert_eq!(ChunkBlockEntities::default(), used);
        used.set_known(1);
        assert_ne!(used, ChunkBlockEntities::default());
    }
}
