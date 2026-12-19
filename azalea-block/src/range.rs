use std::{
    cmp::Ordering,
    collections::HashSet,
    ops::{Add, RangeInclusive},
    sync::LazyLock,
};

use azalea_registry::{builtin::BlockKind, tags::RegistryTag};

use crate::{BlockState, block_state::BlockStateIntegerRepr, generated::BLOCK_KIND_STATE_RANGES};

#[derive(Clone, Debug)]
pub struct BlockStates {
    ranges: Box<[(BlockStateIntegerRepr, BlockStateIntegerRepr)]>,
}

pub struct BlockStatesIntoIter {
    ranges: std::vec::IntoIter<(BlockStateIntegerRepr, BlockStateIntegerRepr)>,
    current: Option<(BlockStateIntegerRepr, BlockStateIntegerRepr)>,
}

impl Iterator for BlockStatesIntoIter {
    type Item = BlockState;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let (id, end) = self.current?;
            self.current = if id < end {
                Some((id + 1, end))
            } else {
                self.ranges.next()
            };
            if let Ok(state) = BlockState::try_from(id) {
                return Some(state);
            }
        }
    }
}

impl BlockStates {
    fn from_ranges(mut ranges: Vec<(BlockStateIntegerRepr, BlockStateIntegerRepr)>) -> Self {
        ranges.retain(|(start, end)| start <= end);
        ranges.sort_unstable();
        let mut merged: Vec<(BlockStateIntegerRepr, BlockStateIntegerRepr)> =
            Vec::with_capacity(ranges.len());
        for (start, end) in ranges {
            if let Some(last) = merged.last_mut()
                && start <= last.1.saturating_add(1)
            {
                last.1 = last.1.max(end);
            } else {
                merged.push((start, end));
            }
        }
        Self {
            ranges: merged.into_boxed_slice(),
        }
    }

    fn from_kinds<'a>(kinds: impl IntoIterator<Item = &'a BlockKind>) -> Self {
        let ranges = kinds
            .into_iter()
            .map(|&block| BLOCK_KIND_STATE_RANGES[block as usize])
            .collect();
        Self::from_ranges(ranges)
    }
}

impl From<BlockKind> for BlockStates {
    fn from(block: BlockKind) -> Self {
        Self {
            ranges: Box::new([BLOCK_KIND_STATE_RANGES[block as usize]]),
        }
    }
}

impl From<RangeInclusive<BlockStateIntegerRepr>> for BlockStates {
    fn from(range: RangeInclusive<BlockStateIntegerRepr>) -> Self {
        let start = *range.start();
        let end = (*range.end()).min(BlockState::MAX_STATE);
        Self::from_ranges(vec![(start, end)])
    }
}

impl IntoIterator for BlockStates {
    type Item = BlockState;
    type IntoIter = BlockStatesIntoIter;

    fn into_iter(self) -> Self::IntoIter {
        let mut ranges = self.ranges.into_vec().into_iter();
        let current = ranges.next();
        BlockStatesIntoIter { ranges, current }
    }
}

impl BlockStates {
    pub fn contains(&self, state: &BlockState) -> bool {
        let id = state.id();
        self.ranges
            .binary_search_by(|&(start, end)| {
                if end < id {
                    Ordering::Less
                } else if start > id {
                    Ordering::Greater
                } else {
                    Ordering::Equal
                }
            })
            .is_ok()
    }
}

impl Add for BlockStates {
    type Output = Self;

    fn add(self, rhs: Self) -> Self::Output {
        let mut ranges: Vec<(BlockStateIntegerRepr, BlockStateIntegerRepr)> =
            Vec::with_capacity(self.ranges.len() + rhs.ranges.len());
        ranges.extend_from_slice(&self.ranges);
        ranges.extend_from_slice(&rhs.ranges);
        Self::from_ranges(ranges)
    }
}

impl From<HashSet<BlockKind>> for BlockStates {
    fn from(set: HashSet<BlockKind>) -> Self {
        Self::from(&set)
    }
}

impl From<&HashSet<BlockKind>> for BlockStates {
    fn from(set: &HashSet<BlockKind>) -> Self {
        Self::from_kinds(set)
    }
}

impl From<&[BlockKind]> for BlockStates {
    fn from(arr: &[BlockKind]) -> Self {
        Self::from_kinds(arr)
    }
}
impl<const N: usize> From<[BlockKind; N]> for BlockStates {
    fn from(arr: [BlockKind; N]) -> Self {
        Self::from(&arr[..])
    }
}
impl From<&RegistryTag<BlockKind>> for BlockStates {
    fn from(tag: &RegistryTag<BlockKind>) -> Self {
        Self::from(&**tag)
    }
}
impl From<&LazyLock<RegistryTag<BlockKind>>> for BlockStates {
    fn from(tag: &LazyLock<RegistryTag<BlockKind>>) -> Self {
        Self::from(&**tag)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(id: BlockStateIntegerRepr) -> BlockState {
        BlockState::try_from(id).unwrap()
    }

    #[test]
    fn range_contains_and_iterates() {
        let states = BlockStates::from(2..=4);
        assert!(!states.contains(&state(1)));
        assert!(states.contains(&state(2)));
        assert!(states.contains(&state(4)));
        assert!(!states.contains(&state(5)));
        assert_eq!(
            states.into_iter().collect::<Vec<_>>(),
            vec![state(2), state(3), state(4)]
        );
    }

    #[test]
    fn reversed_range_is_empty() {
        let (start, end) = (5, 3);
        let states = BlockStates::from(start..=end);
        assert!(!states.contains(&state(4)));
        assert_eq!(states.into_iter().count(), 0);
    }

    #[test]
    fn range_beyond_max_is_clamped() {
        let states = BlockStates::from(BlockState::MAX_STATE..=u16::MAX);
        assert!(states.contains(&state(BlockState::MAX_STATE)));
        assert_eq!(states.into_iter().count(), 1);
    }

    #[test]
    fn kind_is_single_range() {
        let states = BlockStates::from(BlockKind::Stone);
        assert_eq!(states.ranges.len(), 1);
        assert!(states.contains(&state(states.ranges[0].0)));
    }

    #[test]
    fn add_unions_ranges() {
        let states =
            BlockStates::from(1..=2) + BlockStates::from(3..=5) + BlockStates::from(10..=10);
        assert_eq!(states.ranges.len(), 2);
        assert!(states.contains(&state(4)));
        assert!(!states.contains(&state(6)));
        assert_eq!(states.into_iter().count(), 6);
    }
}
