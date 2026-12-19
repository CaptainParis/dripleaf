use std::{borrow::Cow, collections::HashSet, ops::Deref};

use crate::Registry;

/// Defines `static_tag`, the function that a generated tag module makes its
/// tags with, for the builtin registry enum of that module.
///
/// `static_tag` builds a [`RegistryTag`] that borrows a `'static` slice. The
/// entries have to be strictly ascending by protocol id, which a
/// `RegistryTag` relies on and can't fix up for a constant, so `static_tag`
/// panics if they aren't. In the initializer of a `static` that's a compile
/// error.
macro_rules! define_static_tag_fn {
    ($registry:ty) => {
        pub(super) const fn static_tag(entries: &'static [$registry]) -> RegistryTag<$registry> {
            // `Ord` can't be called in a `const fn`, but the builtin registry
            // enums are `repr(u32)` with their protocol id as the
            // discriminant, so the order of the ids is the order that their
            // derived `Ord` gives.
            let mut i = 1;
            while i < entries.len() {
                assert!(
                    (entries[i - 1] as u32) < entries[i] as u32,
                    "the entries of a tag must be sorted by protocol id, without duplicates"
                );
                i += 1;
            }
            RegistryTag::from_sorted_static(entries)
        }
    };
}

// these come after the macro that they use
pub mod blocks;
pub mod entities;
pub mod fluids;
pub mod items;

/// A set of registry items.
#[derive(Clone, Debug)]
pub struct RegistryTag<R: Registry + 'static> {
    // Sorted by `Ord` and without duplicates: the larger tags are binary
    // searched, and `remove` takes out the only copy of an entry.
    //
    // The generated tags borrow a `&'static [R]`, so each one is a plain
    // static that needs no heap memory and no initialization on first use.
    // A tag only owns its entries when the user collected it from an iterator
    // or removed something from it, which is why this is a `Cow` and not just
    // a slice.
    // yes, it could also be a [R; N] using a const generic, but that makes
    // RegistryTag annoying if the user wants to put it in their own code.
    entries: Cow<'static, [R]>,
}
impl<R: Registry + 'static> RegistryTag<R> {
    /// Makes a tag that borrows entries which are already strictly ascending.
    ///
    /// The order can't be checked here. That's done by the `static_tag` of
    /// `define_static_tag_fn!`, which is the only thing that should call
    /// this.
    pub(crate) const fn from_sorted_static(entries: &'static [R]) -> Self {
        Self {
            entries: Cow::Borrowed(entries),
        }
    }
}
impl<R: Registry + 'static> RegistryTag<R> {
    /// Returns whether the given item is contained in this registry.
    pub fn contains(&self, value: &R) -> bool {
        self.find(value).is_some()
    }

    /// Removes the given item from this tag, returning it if it was there.
    ///
    /// A tag that borrows its entries (like the generated ones do) copies
    /// them the first time something is removed from it.
    pub fn remove(&mut self, value: &R) -> Option<R> {
        self.find(value)
            .map(|index| self.entries.to_mut().remove(index))
    }

    fn find(&self, value: &R) -> Option<usize> {
        // TODO: tune this number; when does binary search actually start making
        // a difference?
        if self.entries.len() > 64 {
            self.binary_search_find(value)
        } else {
            self.linear_search_find(value)
        }
    }
    fn linear_search_find(&self, value: &R) -> Option<usize> {
        self.entries.iter().position(|e| e == value)
    }
    fn binary_search_find(&self, value: &R) -> Option<usize> {
        self.entries.binary_search(value).ok()
    }

    // this exists for convenience since the generated tags are statics, which
    // can't be moved into HashSet::from
    pub fn into_hashset(&self) -> HashSet<R> {
        self.iter().copied().collect()
    }
}

impl<R: Registry> IntoIterator for RegistryTag<R> {
    type Item = R;

    // A tag that borrows its entries copies them into a `Vec` for this, like
    // cloning a generated tag did when they all owned one. That way the
    // iterator is still the one that collects into a `Vec` without another
    // copy. `iter()` goes over the entries of any tag without copying them.
    type IntoIter = std::vec::IntoIter<R>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_owned().into_iter()
    }
}

impl<R: Registry> From<RegistryTag<R>> for HashSet<R> {
    fn from(tag: RegistryTag<R>) -> Self {
        tag.into_hashset()
    }
}

impl<R: Registry> Deref for RegistryTag<R> {
    type Target = [R];

    fn deref(&self) -> &Self::Target {
        &self.entries
    }
}

impl<R: Registry> FromIterator<R> for RegistryTag<R> {
    fn from_iter<T: IntoIterator<Item = R>>(iter: T) -> Self {
        let mut entries = iter.into_iter().collect::<Vec<_>>();
        entries.sort();
        // a tag is a set, and `remove` expects to find an entry only once
        entries.dedup();
        Self {
            entries: Cow::Owned(entries),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtin::{BlockKind, EntityKind, Fluid, ItemKind};

    fn every<R: Registry>() -> impl Iterator<Item = R> {
        (0..).map_while(R::from_u32)
    }

    #[test]
    fn static_tag_takes_strictly_ascending_entries() {
        let tag = blocks::static_tag(&[BlockKind::Air, BlockKind::Stone, BlockKind::Dirt]);
        assert_eq!(
            &tag[..],
            [BlockKind::Air, BlockKind::Stone, BlockKind::Dirt]
        );
        assert!(blocks::static_tag(&[]).is_empty());
        assert_eq!(&fluids::static_tag(&[Fluid::Lava])[..], [Fluid::Lava]);
    }
    #[test]
    #[should_panic(expected = "must be sorted by protocol id")]
    fn static_tag_rejects_unsorted_entries() {
        blocks::static_tag(&[BlockKind::Air, BlockKind::Dirt, BlockKind::Stone]);
    }
    #[test]
    #[should_panic(expected = "must be sorted by protocol id")]
    fn static_tag_rejects_duplicate_entries() {
        items::static_tag(&[ItemKind::Stone, ItemKind::Stone]);
    }

    /// `static_tag` compares protocol ids at compile time, and the lookups
    /// compare with `Ord`. The two have to be the same order for every
    /// registry that has generated tags.
    #[test]
    fn ord_is_the_order_of_protocol_ids() {
        fn check<R: Registry>() {
            let all = every::<R>().collect::<Vec<_>>();
            assert!(all.len() > 1);
            assert!(all.windows(2).all(|pair| pair[0] < pair[1]));
        }
        check::<BlockKind>();
        check::<EntityKind>();
        check::<Fluid>();
        check::<ItemKind>();
    }

    #[test]
    fn generated_tags_borrow_their_entries() {
        assert!(matches!(blocks::MINEABLE_PICKAXE.entries, Cow::Borrowed(_)));
        assert!(matches!(entities::BOAT.entries, Cow::Borrowed(_)));
        assert!(matches!(fluids::WATER.entries, Cow::Borrowed(_)));
        assert!(matches!(items::LOGS.entries, Cow::Borrowed(_)));
        assert!(matches!(
            blocks::MINEABLE_PICKAXE.clone().entries,
            Cow::Borrowed(_)
        ));

        assert_eq!(&fluids::WATER[..], [Fluid::FlowingWater, Fluid::Water]);
        assert!(blocks::INCORRECT_FOR_NETHERITE_TOOL.is_empty());
    }

    /// Both the linear and the binary search agree with a plain scan.
    #[test]
    fn contains_on_both_sides_of_the_search_threshold() {
        let small = &blocks::FENCE_GATES;
        let large = &blocks::MINEABLE_PICKAXE;
        assert!(small.len() <= 64 && large.len() > 64);
        for tag in [small, large] {
            let mut found = 0;
            for kind in every::<BlockKind>() {
                // the slice's own `contains`, which is a scan
                let expected = tag[..].contains(&kind);
                assert_eq!(tag.contains(&kind), expected, "{kind:?}");
                found += expected as usize;
            }
            assert_eq!(found, tag.len());
        }
        assert!(blocks::FENCE_GATES.contains(&BlockKind::OakFenceGate));
        assert!(!blocks::FENCE_GATES.contains(&BlockKind::OakFence));
        assert!(blocks::MINEABLE_PICKAXE.contains(&BlockKind::Stone));
        assert!(!blocks::MINEABLE_PICKAXE.contains(&BlockKind::Dirt));
    }

    #[test]
    fn collecting_sorts_and_dedups() {
        let tag = [
            BlockKind::Stone,
            BlockKind::Air,
            BlockKind::Stone,
            BlockKind::Dirt,
            BlockKind::Air,
        ]
        .into_iter()
        .collect::<RegistryTag<_>>();
        assert_eq!(
            &tag[..],
            [BlockKind::Air, BlockKind::Stone, BlockKind::Dirt]
        );

        // enough entries to be binary searched, collected out of order
        let all = every::<BlockKind>().collect::<Vec<_>>();
        let tag = all
            .iter()
            .rev()
            .chain(&all)
            .copied()
            .collect::<RegistryTag<_>>();
        assert_eq!(&tag[..], all);
        assert!(all.iter().all(|kind| tag.contains(kind)));
    }

    #[test]
    fn remove_copies_a_borrowed_tag() {
        let mut tag = blocks::AIR.clone();
        // nothing to remove, so nothing to copy
        assert_eq!(tag.remove(&BlockKind::Stone), None);
        assert!(matches!(tag.entries, Cow::Borrowed(_)));

        assert_eq!(tag.remove(&BlockKind::VoidAir), Some(BlockKind::VoidAir));
        assert_eq!(&tag[..], [BlockKind::Air, BlockKind::CaveAir]);
        assert!(!tag.contains(&BlockKind::VoidAir));
        assert_eq!(tag.remove(&BlockKind::VoidAir), None);

        assert_eq!(
            &blocks::AIR[..],
            [BlockKind::Air, BlockKind::VoidAir, BlockKind::CaveAir]
        );

        let mut large = blocks::MINEABLE_PICKAXE.clone();
        assert_eq!(large.remove(&BlockKind::Stone), Some(BlockKind::Stone));
        assert!(!large.contains(&BlockKind::Stone));
        assert_eq!(large.len(), blocks::MINEABLE_PICKAXE.len() - 1);
    }

    #[test]
    fn into_iter_of_borrowed_and_owned_tags() {
        let borrowed = blocks::AIR.clone();
        let owned = blocks::AIR.iter().copied().collect::<RegistryTag<_>>();
        assert!(matches!(owned.entries, Cow::Owned(_)));
        for tag in [borrowed, owned] {
            assert_eq!(
                tag.clone().into_iter().collect::<Vec<_>>(),
                [BlockKind::Air, BlockKind::VoidAir, BlockKind::CaveAir]
            );
            let set = HashSet::from([BlockKind::Air, BlockKind::VoidAir, BlockKind::CaveAir]);
            assert_eq!(tag.into_hashset(), set);
            assert_eq!(HashSet::from(tag), set);
        }
    }
}
