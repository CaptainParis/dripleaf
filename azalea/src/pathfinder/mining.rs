use std::{cell::UnsafeCell, ops::RangeInclusive, sync::LazyLock};

use azalea_block::{
    BlockState, BlockStates, block_state::BlockStateIntegerRepr, properties::Waterlogged,
};
use azalea_core::position::BlockPos;
use azalea_inventory::Menu;
use azalea_registry::builtin::BlockKind;
use nohash_hasher::IntMap;

use super::costs::BLOCK_BREAK_ADDITIONAL_PENALTY;
use crate::auto_tool::best_tool_in_hotbar_for_block;

pub struct MiningCache {
    block_state_id_costs: UnsafeCell<IntMap<BlockStateIntegerRepr, f32>>,
    inventory_menu: Option<Menu>,

    water_block_state_range: RangeInclusive<BlockStateIntegerRepr>,
    lava_block_state_range: RangeInclusive<BlockStateIntegerRepr>,

    falling_blocks: &'static [BlockState],

    /// Blocks that can't be broken whatever they are (see
    /// [`Self::with_unbreakable`]). Nearly always empty.
    unbreakable: Box<[BlockPos]>,
}

/// The lowest and highest state id of a block.
fn block_state_range(kind: BlockKind) -> RangeInclusive<BlockStateIntegerRepr> {
    let mut min = BlockStateIntegerRepr::MAX;
    let mut max = BlockStateIntegerRepr::MIN;
    for state in BlockStates::from(kind) {
        min = min.min(state.id());
        max = max.max(state.id());
    }
    min..=max
}

static WATER_BLOCK_STATE_RANGE: LazyLock<RangeInclusive<BlockStateIntegerRepr>> =
    LazyLock::new(|| block_state_range(BlockKind::Water));
static LAVA_BLOCK_STATE_RANGE: LazyLock<RangeInclusive<BlockStateIntegerRepr>> =
    LazyLock::new(|| block_state_range(BlockKind::Lava));

/// Every state of each of `kinds`, sorted by id.
fn sorted_states_of(kinds: &[BlockKind]) -> Box<[BlockState]> {
    let mut states: Vec<BlockState> = kinds
        .iter()
        .flat_map(|&kind| BlockStates::from(kind))
        .collect();
    states.sort_unstable_by_key(|state| state.id());
    states.into_boxed_slice()
}

/// Blocks that fall when the block under them is broken, in every state
/// (an anvil faces four ways, suspicious sand has four stages of dusting).
static FALLING_BLOCKS: LazyLock<Box<[BlockState]>> = LazyLock::new(|| {
    sorted_states_of(&[
        BlockKind::Sand,
        BlockKind::RedSand,
        BlockKind::Gravel,
        BlockKind::SuspiciousSand,
        BlockKind::SuspiciousGravel,
        BlockKind::Anvil,
        BlockKind::ChippedAnvil,
        BlockKind::DamagedAnvil,
        BlockKind::DragonEgg,
        // a stalactite falls, and scaffolding falls without its support
        BlockKind::PointedDripstone,
        BlockKind::Scaffolding,
        BlockKind::WhiteConcretePowder,
        BlockKind::OrangeConcretePowder,
        BlockKind::MagentaConcretePowder,
        BlockKind::LightBlueConcretePowder,
        BlockKind::YellowConcretePowder,
        BlockKind::LimeConcretePowder,
        BlockKind::PinkConcretePowder,
        BlockKind::GrayConcretePowder,
        BlockKind::LightGrayConcretePowder,
        BlockKind::CyanConcretePowder,
        BlockKind::PurpleConcretePowder,
        BlockKind::BlueConcretePowder,
        BlockKind::BrownConcretePowder,
        BlockKind::GreenConcretePowder,
        BlockKind::RedConcretePowder,
        BlockKind::BlackConcretePowder,
    ])
});

/// The blocks that are water without being the water block or having a
/// `waterlogged` property: breaking a block next to one lets the water in,
/// like next to a water block.
static WATER_PLANTS: LazyLock<Box<[BlockState]>> = LazyLock::new(|| {
    sorted_states_of(&[
        BlockKind::Seagrass,
        BlockKind::TallSeagrass,
        BlockKind::Kelp,
        BlockKind::KelpPlant,
        BlockKind::BubbleColumn,
    ])
});

/// Whether `block` is one of `sorted`, which is sorted by id.
fn contains_state(sorted: &[BlockState], block: BlockState) -> bool {
    sorted
        .binary_search_by_key(&block.id(), |state| state.id())
        .is_ok()
}

impl MiningCache {
    pub fn new(inventory_menu: Option<Menu>) -> Self {
        Self {
            block_state_id_costs: UnsafeCell::new(IntMap::default()),
            inventory_menu,
            water_block_state_range: WATER_BLOCK_STATE_RANGE.clone(),
            lava_block_state_range: LAVA_BLOCK_STATE_RANGE.clone(),
            falling_blocks: &FALLING_BLOCKS,
            unbreakable: Box::default(),
        }
    }

    /// Count the blocks at these positions as unbreakable: the ones that the
    /// bot gave up breaking (the server put them back, or it couldn't see
    /// them).
    pub fn with_unbreakable(mut self, blocks: &[BlockPos]) -> Self {
        self.unbreakable = blocks.into();
        self
    }

    /// Whether the block at `pos` is one of [`Self::with_unbreakable`].
    pub fn is_unbreakable_at(&self, pos: BlockPos) -> bool {
        // empty nearly always, and a few positions otherwise
        !self.unbreakable.is_empty() && self.unbreakable.contains(&pos)
    }

    /// The positions of [`Self::with_unbreakable`].
    pub(crate) fn unbreakable(&self) -> &[BlockPos] {
        &self.unbreakable
    }

    /// Whether blocks can be mined at all: without an inventory,
    /// [`Self::cost_for`] is infinite for every block.
    pub fn can_mine(&self) -> bool {
        self.inventory_menu.is_some()
    }

    pub fn cost_for(&self, block: BlockState) -> f32 {
        let Some(inventory_menu) = &self.inventory_menu else {
            return f32::INFINITY;
        };

        // SAFETY: mining is single-threaded, so this is safe
        let block_state_id_costs = unsafe { &mut *self.block_state_id_costs.get() };

        if let Some(cost) = block_state_id_costs.get(&block.id()) {
            *cost
        } else {
            let best_tool_result = best_tool_in_hotbar_for_block(block, inventory_menu);
            let mut cost = 1. / best_tool_result.percentage_per_tick;

            cost += BLOCK_BREAK_ADDITIONAL_PENALTY;

            block_state_id_costs.insert(block.id(), cost);
            cost
        }
    }

    pub fn is_liquid(&self, block: BlockState) -> bool {
        // this already runs in about 1 nanosecond, so if you wanna try
        // optimizing it at least run the benchmarks (in benches/checks.rs)

        self.water_block_state_range.contains(&block.id())
            || self.lava_block_state_range.contains(&block.id())
            || is_waterlogged(block)
            || is_water_plant(block)
    }

    pub fn is_falling_block(&self, block: BlockState) -> bool {
        contains_state(self.falling_blocks, block)
    }
}

pub fn is_waterlogged(block: BlockState) -> bool {
    block.property::<Waterlogged>().unwrap_or_default()
}

/// Whether `block` is a plant that only grows in water (seagrass, kelp) or a
/// bubble column: water, though it's neither the water block nor
/// waterlogged.
pub fn is_water_plant(block: BlockState) -> bool {
    contains_state(&WATER_PLANTS, block)
}

#[cfg(test)]
mod tests {
    use azalea_block::{blocks, properties::FacingCardinal};

    use super::*;

    /// The list had the default state of each block only: an anvil that
    /// faces north, and none of the blocks below.
    #[test]
    fn every_state_of_a_falling_block_falls() {
        let cache = MiningCache::new(None);
        for kind in [
            BlockKind::Anvil,
            BlockKind::ChippedAnvil,
            BlockKind::DamagedAnvil,
            BlockKind::SuspiciousSand,
            BlockKind::SuspiciousGravel,
            BlockKind::DragonEgg,
            BlockKind::PointedDripstone,
            BlockKind::Scaffolding,
            BlockKind::Sand,
            BlockKind::Gravel,
            BlockKind::CyanConcretePowder,
        ] {
            for state in BlockStates::from(kind) {
                assert!(cache.is_falling_block(state), "{state:?}");
            }
        }
        for facing in [
            FacingCardinal::North,
            FacingCardinal::South,
            FacingCardinal::West,
            FacingCardinal::East,
        ] {
            assert!(cache.is_falling_block(blocks::Anvil { facing }.into()));
        }
        for kind in [BlockKind::Stone, BlockKind::Air, BlockKind::Sandstone] {
            assert!(!cache.is_falling_block(kind.into()), "{kind:?}");
        }
        // sorted, for the binary search
        assert!(FALLING_BLOCKS.is_sorted_by_key(|state| state.id()));
        assert!(WATER_PLANTS.is_sorted_by_key(|state| state.id()));
    }

    /// Breaking a block next to kelp floods the hole like breaking one next
    /// to a water block, but kelp has no `waterlogged` property.
    #[test]
    fn the_plants_that_grow_in_water_are_liquid() {
        let cache = MiningCache::new(None);
        for kind in [
            BlockKind::Water,
            BlockKind::Lava,
            BlockKind::Seagrass,
            BlockKind::TallSeagrass,
            BlockKind::Kelp,
            BlockKind::KelpPlant,
            BlockKind::BubbleColumn,
        ] {
            for state in BlockStates::from(kind) {
                assert!(cache.is_liquid(state), "{state:?}");
            }
        }
        for kind in [BlockKind::Stone, BlockKind::Air, BlockKind::ShortGrass] {
            assert!(!cache.is_liquid(kind.into()), "{kind:?}");
        }
    }

    #[test]
    fn a_block_that_was_given_up_is_unbreakable_where_it_is() {
        let given_up = BlockPos::new(1, 2, 3);
        assert!(!MiningCache::new(None).is_unbreakable_at(given_up));
        let cache = MiningCache::new(None).with_unbreakable(&[given_up]);
        assert!(cache.is_unbreakable_at(given_up));
        assert!(!cache.is_unbreakable_at(given_up.up(1)));
        assert_eq!(cache.unbreakable(), [given_up]);
    }
}
