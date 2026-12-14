//! The allow list: the UUIDs that may attach to a bot. It is shared between
//! the listener and the bot app and can be replaced at any time; a pilot
//! removed from it is detached within a few seconds.

use std::{collections::HashSet, sync::Arc};

use parking_lot::RwLock;
use uuid::Uuid;

/// The UUIDs allowed to attach. Empty: nobody is.
#[derive(Clone, Debug, Default)]
pub struct AllowList(Arc<RwLock<HashSet<Uuid>>>);

impl AllowList {
    pub fn new(uuids: impl IntoIterator<Item = Uuid>) -> Self {
        Self(Arc::new(RwLock::new(uuids.into_iter().collect())))
    }

    /// Replace the list (every holder of a clone sees the new one).
    pub fn set(&self, uuids: impl IntoIterator<Item = Uuid>) {
        *self.0.write() = uuids.into_iter().collect();
    }

    pub fn contains(&self, uuid: Uuid) -> bool {
        self.0.read().contains(&uuid)
    }

    pub fn len(&self) -> usize {
        self.0.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.read().is_empty()
    }
}

/// Parse an allow list file's text: one UUID per line (with or without
/// dashes), blank lines and `#` comments ignored. A line that isn't a UUID
/// is an error (a typo must not silently allow nobody, or somebody else).
pub fn parse(text: &str) -> Result<HashSet<Uuid>, String> {
    let mut out = HashSet::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let u = Uuid::parse_str(line).map_err(|e| format!("line {}: {e}", i + 1))?;
        out.insert(u);
    }
    Ok(out)
}

/// Whether `uuid` is on `list`.
pub fn allowed(list: &AllowList, uuid: Uuid) -> bool {
    list.contains(uuid)
}

/// The offline-mode UUID of `name` (what an offline client logs in as).
pub fn offline_uuid(name: &str) -> Uuid {
    azalea_crypto::offline::generate_uuid(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_with_comments_and_both_forms() {
        let s = parse(
            "# pilots\n\n0f2d9e1c-8a4b-4c3d-9e2f-1a2b3c4d5e6f  # alice\n0f2d9e1c8a4b4c3d9e2f1a2b3c4d5e70\n",
        )
        .unwrap();
        assert_eq!(s.len(), 2);
        assert!(s.contains(&Uuid::parse_str("0f2d9e1c-8a4b-4c3d-9e2f-1a2b3c4d5e6f").unwrap()));
        assert!(parse("not-a-uuid\n").unwrap_err().contains("line 1"));
    }

    #[test]
    fn an_empty_list_allows_nobody_and_a_change_reaches_every_clone() {
        let u = Uuid::from_u128(42);
        let list = AllowList::default();
        let other = list.clone();
        assert!(!allowed(&list, u), "empty allows nobody");
        list.set([u]);
        assert!(allowed(&other, u));
        other.set([]);
        assert!(!allowed(&list, u), "revocation is immediate");
    }
}
