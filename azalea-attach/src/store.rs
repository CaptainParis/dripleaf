//! The per-process login-data store: the frames a server
//! sends once per configuration phase (registries, tags, features, brand,
//! known packs, server links, report details) and the play frames sent at
//! join and on reload (`UpdateRecipes`, `ServerData`), kept once per process
//! and shared between bots by content.
//!
//! Entries are re-encoded frames (packet id and body), keyed by the protocol
//! state, the packet id and a 64-bit hash of the bytes. A hash hit is
//! compared in full: equal bytes share the entry, unequal bytes (a collision)
//! make a separate one, so neither a collision nor a hostile server can make
//! one bot replay another bot's data. The index holds `Weak`s: an entry goes
//! when the last bot set or replay holding it drops it, and each insert
//! prunes only its own key's dead entries. Past a bound the frame is kept as
//! an unshared copy for the caller (counted; the caller alerts), so an attach
//! still works.
//!
//! One mutex, held only for an insert: configuration phases and attach
//! starts, never per play frame.

use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    sync::{
        Arc, Weak,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

use azalea::protocol::packets::ConnectionProtocol;
use parking_lot::Mutex;

/// One stored frame: its state and its bytes (packet id and body).
#[derive(Debug, Eq, PartialEq)]
pub struct Entry {
    pub state: ConnectionProtocol,
    pub raw: Arc<[u8]>,
}

type Key = (u8, u32, u64);

/// The hash of a frame's bytes (replaceable in tests to force collisions).
pub type FrameHasher = fn(&[u8]) -> u64;

fn default_hash(raw: &[u8]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    raw.hash(&mut h);
    h.finish()
}

#[derive(Default)]
struct Index {
    /// Each entry with the bytes it is counted for.
    map: HashMap<Key, Vec<(Weak<Entry>, usize)>>,
    entries: usize,
    bytes: usize,
}

impl Index {
    /// Drop every dead entry and its share of the counts.
    fn prune(&mut self) {
        let (mut entries, mut bytes) = (0, 0);
        self.map.retain(|_, list| {
            list.retain(|(w, n)| {
                let live = w.strong_count() > 0;
                if live {
                    entries += 1;
                    bytes += n;
                }
                live
            });
            !list.is_empty()
        });
        self.entries = entries;
        self.bytes = bytes;
    }

    fn prune_key(&mut self, key: &Key) {
        let (mut dead_entries, mut dead_bytes) = (0, 0);
        let mut empty = false;
        if let Some(list) = self.map.get_mut(key) {
            list.retain(|(w, n)| {
                let live = w.strong_count() > 0;
                if !live {
                    dead_entries += 1;
                    dead_bytes += *n;
                }
                live
            });
            empty = list.is_empty();
        }
        if empty {
            self.map.remove(key);
        }
        self.entries -= dead_entries;
        self.bytes -= dead_bytes;
    }
}

pub struct SharedStore {
    index: Mutex<Index>,
    hasher: FrameHasher,
    cap_bytes: AtomicUsize,
    cap_entries: AtomicUsize,
    full: AtomicU64,
}

impl std::fmt::Debug for SharedStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (entries, bytes) = self.counts();
        f.debug_struct("SharedStore")
            .field("entries", &entries)
            .field("bytes", &bytes)
            .finish()
    }
}

/// What an insert gave back.
#[derive(Debug)]
pub struct Stored {
    pub entry: Arc<Entry>,
    /// `false`: past a bound, an unshared copy for the caller only (count
    /// `proxy_shared_store_full_total` and alert).
    pub shared: bool,
}

impl SharedStore {
    pub fn new(cap_bytes: usize, cap_entries: usize) -> Self {
        Self::with_hasher(cap_bytes, cap_entries, default_hash)
    }

    /// [`Self::new`] with another hash (tests force collisions with it).
    pub fn with_hasher(cap_bytes: usize, cap_entries: usize, hasher: FrameHasher) -> Self {
        Self {
            index: Mutex::default(),
            hasher,
            cap_bytes: AtomicUsize::new(cap_bytes),
            cap_entries: AtomicUsize::new(cap_entries),
            full: AtomicU64::new(0),
        }
    }

    /// Change the bounds (`attach.shared_store_bytes`, `_entries`); entries
    /// already held stay.
    pub fn set_caps(&self, cap_bytes: usize, cap_entries: usize) {
        self.cap_bytes.store(cap_bytes, Ordering::Relaxed);
        self.cap_entries.store(cap_entries, Ordering::Relaxed);
    }

    /// The shared entry for `raw` in `state` (inserted if new).
    pub fn insert(&self, state: ConnectionProtocol, raw: Arc<[u8]>) -> Stored {
        let id = crate::ids::frame_id(&raw).map_or(u32::MAX, |(id, _)| id);
        let key = (state as u8, id, (self.hasher)(&raw));
        let mut index = self.index.lock();
        index.prune_key(&key);
        if let Some(found) = index.map.get(&key).and_then(|list| {
            list.iter()
                .filter_map(|(w, _)| w.upgrade())
                .find(|e| e.state == state && e.raw == raw)
        }) {
            return Stored {
                entry: found,
                shared: true,
            };
        }
        let len = raw.len();
        let entry = Arc::new(Entry { state, raw });
        if index.entries + 1 > self.cap_entries.load(Ordering::Relaxed)
            || index.bytes.saturating_add(len) > self.cap_bytes.load(Ordering::Relaxed)
        {
            index.prune();
        }
        if index.entries + 1 > self.cap_entries.load(Ordering::Relaxed)
            || index.bytes.saturating_add(len) > self.cap_bytes.load(Ordering::Relaxed)
        {
            self.full.fetch_add(1, Ordering::Relaxed);
            return Stored {
                entry,
                shared: false,
            };
        }
        index.entries += 1;
        index.bytes += len;
        index
            .map
            .entry(key)
            .or_default()
            .push((Arc::downgrade(&entry), len));
        Stored {
            entry,
            shared: true,
        }
    }

    /// Live entries (`proxy_shared_store_entries`; prunes the dead first).
    pub fn entries(&self) -> usize {
        let mut i = self.index.lock();
        i.prune();
        i.entries
    }

    /// Bytes of the live entries (`proxy_shared_store_bytes`).
    pub fn bytes(&self) -> usize {
        let mut i = self.index.lock();
        i.prune();
        i.bytes
    }

    pub fn counts(&self) -> (usize, usize) {
        let mut i = self.index.lock();
        i.prune();
        (i.entries, i.bytes)
    }

    /// Frames kept unshared because a bound was reached
    /// (`proxy_shared_store_full_total`).
    pub fn full_total(&self) -> u64 {
        self.full.load(Ordering::Relaxed)
    }
}

impl Default for SharedStore {
    fn default() -> Self {
        Self::new(
            crate::config::DEFAULT_SHARED_STORE_BYTES,
            crate::config::DEFAULT_SHARED_STORE_ENTRIES,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CFG: ConnectionProtocol = ConnectionProtocol::Configuration;

    fn frame(id: u8, body: &[u8]) -> Arc<[u8]> {
        let mut v = vec![id];
        v.extend_from_slice(body);
        v.into()
    }

    #[test]
    fn two_bots_with_the_same_frames_share_one_entry() {
        let s = SharedStore::default();
        let a = s.insert(CFG, frame(7, b"registry"));
        let b = s.insert(CFG, frame(7, b"registry"));
        assert!(a.shared && b.shared);
        assert!(Arc::ptr_eq(&a.entry, &b.entry), "one entry, a handle each");
        assert_eq!(s.entries(), 1);
        assert_eq!(s.bytes(), 9);
        // other bytes, or the same bytes in another state, are another entry
        let c = s.insert(CFG, frame(7, b"other"));
        let d = s.insert(ConnectionProtocol::Game, frame(7, b"registry"));
        assert!(!Arc::ptr_eq(&a.entry, &c.entry));
        assert!(!Arc::ptr_eq(&a.entry, &d.entry));
        assert_eq!(s.entries(), 3);
    }

    #[test]
    fn a_forced_collision_keeps_each_bots_bytes() {
        let s = SharedStore::with_hasher(1 << 20, 100, |_| 42);
        let a = s.insert(CFG, frame(7, b"bot a's registry"));
        let b = s.insert(CFG, frame(7, b"bot b's registry"));
        assert!(!Arc::ptr_eq(&a.entry, &b.entry));
        assert_eq!(&a.entry.raw[1..], b"bot a's registry");
        assert_eq!(&b.entry.raw[1..], b"bot b's registry");
        assert_eq!(s.entries(), 2);
        // and a third bot with bot a's bytes shares bot a's entry
        let c = s.insert(CFG, frame(7, b"bot a's registry"));
        assert!(Arc::ptr_eq(&a.entry, &c.entry));
    }

    #[test]
    fn the_last_drop_frees_an_entry_and_prunes_the_index() {
        let s = SharedStore::default();
        let a = s.insert(CFG, frame(7, b"x"));
        let b = s.insert(CFG, frame(7, b"x"));
        let weak = Arc::downgrade(&a.entry);
        drop(a);
        assert_eq!(s.entries(), 1, "b still holds it");
        drop(b);
        assert!(weak.upgrade().is_none(), "freed at the last drop");
        assert_eq!((s.entries(), s.bytes()), (0, 0));
    }

    #[test]
    fn past_a_bound_a_frame_is_an_unshared_copy_and_counted() {
        let s = SharedStore::new(1 << 20, 1);
        let a = s.insert(CFG, frame(7, b"first"));
        let b = s.insert(CFG, frame(7, b"second"));
        assert!(a.shared);
        assert!(!b.shared, "past the entry cap");
        assert_eq!(&b.entry.raw[1..], b"second", "kept for the caller");
        assert_eq!(s.full_total(), 1);
        assert_eq!(s.entries(), 1, "not in the index");
        let s = SharedStore::new(8, 100);
        assert!(
            !s.insert(CFG, frame(7, b"too many bytes")).shared,
            "past the byte cap"
        );
        // room again once the holder drops its entry
        let s = SharedStore::new(1 << 20, 1);
        drop(s.insert(CFG, frame(7, b"first")));
        assert!(s.insert(CFG, frame(7, b"second")).shared);
    }
}
