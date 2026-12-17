use std::{cell::UnsafeCell, ops::RangeInclusive, sync::LazyLock};

use azalea_block::{
    BlockState, BlockStates, block_state::BlockStateIntegerRepr, properties::Waterlogged,
};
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
}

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
static FALLING_BLOCKS: LazyLock<Box<[BlockState]>> = LazyLock::new(|| {
    let mut falling_blocks: Vec<BlockState> = vec![
        BlockKind::Sand.into(),
        BlockKind::RedSand.into(),
        BlockKind::Gravel.into(),
        BlockKind::Anvil.into(),
        BlockKind::ChippedAnvil.into(),
        BlockKind::DamagedAnvil.into(),
        BlockKind::WhiteConcretePowder.into(),
        BlockKind::OrangeConcretePowder.into(),
        BlockKind::MagentaConcretePowder.into(),
        BlockKind::LightBlueConcretePowder.into(),
        BlockKind::YellowConcretePowder.into(),
        BlockKind::LimeConcretePowder.into(),
        BlockKind::PinkConcretePowder.into(),
        BlockKind::GrayConcretePowder.into(),
        BlockKind::LightGrayConcretePowder.into(),
        BlockKind::CyanConcretePowder.into(),
        BlockKind::PurpleConcretePowder.into(),
        BlockKind::BlueConcretePowder.into(),
        BlockKind::BrownConcretePowder.into(),
        BlockKind::GreenConcretePowder.into(),
        BlockKind::RedConcretePowder.into(),
        BlockKind::BlackConcretePowder.into(),
    ];
    falling_blocks.sort_unstable_by_key(|block| block.id());
    falling_blocks.into_boxed_slice()
});

impl MiningCache {
    pub fn new(inventory_menu: Option<Menu>) -> Self {
        Self {
            block_state_id_costs: UnsafeCell::new(IntMap::default()),
            inventory_menu,
            water_block_state_range: WATER_BLOCK_STATE_RANGE.clone(),
            lava_block_state_range: LAVA_BLOCK_STATE_RANGE.clone(),
            falling_blocks: &FALLING_BLOCKS,
        }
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
    }

    pub fn is_falling_block(&self, block: BlockState) -> bool {
        self.falling_blocks
            .binary_search_by_key(&block.id(), |block| block.id())
            .is_ok()
    }
}

pub fn is_waterlogged(block: BlockState) -> bool {
    block.property::<Waterlogged>().unwrap_or_default()
}
