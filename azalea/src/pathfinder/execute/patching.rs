use std::{
    cmp,
    collections::VecDeque,
    ops::RangeInclusive,
    ptr,
    sync::Arc,
    time::{Duration, Instant},
};

use azalea_core::position::BlockPos;
use azalea_entity::inventory::Inventory;
use azalea_world::{World, WorldName, Worlds};
use bevy_ecs::{
    change_detection::{DetectChanges, Ref, Tick},
    component::Component,
    entity::Entity,
    system::{Query, Res},
};
use parking_lot::RwLock;
use tracing::{debug, error, warn};

use crate::pathfinder::{
    CalculatePathCtx, ExecutingPath, Pathfinder, PathfinderOpts,
    astar::{self, PathfinderTimeout},
    calculate_path, call_successors_fn,
    custom_state::CustomPathfinderState,
    goals::BlockPosGoal,
    mining::MiningCache,
    moves::{self, SuccessorsFn},
    positions::RelBlockPos,
    world::{CachedWorld, SectionReads},
};

#[allow(clippy::type_complexity)]
pub fn check_for_path_obstruction(
    mut query: Query<(
        Entity,
        &mut Pathfinder,
        &mut ExecutingPath,
        &WorldName,
        Ref<Inventory>,
        Option<&CustomPathfinderState>,
        Option<&mut ObstructionCheckMemo>,
    )>,
    worlds: Res<Worlds>,
) {
    query.par_iter_mut().for_each(|(entity, mut pathfinder, mut executing_path, world_name, inventory, custom_state, mut memo)| {
        let Some(opts) = pathfinder.opts.clone() else {
            return;
        };

        let world_lock = worlds
            .get(world_name)
            .expect("Entity tried to pathfind but the entity isn't in a valid world");

        // obstruction check (the path we're executing isn't possible anymore)
        let custom_state = custom_state.cloned().unwrap_or_default();
        // don't bother spending more than 10ms per tick on this
        let timeout = Duration::from_millis(10);
        let Some(obstructed_index) = find_obstruction(
            memo.as_deref_mut(),
            &world_lock,
            &executing_path,
            &opts,
            &pathfinder.mining_cache(opts.allow_mining, &inventory),
            inventory.last_changed(),
            &custom_state,
            timeout,
        ) else {
            return;
        };

        warn!(
            "path obstructed at index {obstructed_index} (starting at {:?})",
            executing_path.last_reached_node,
        );
        debug!("obstructed path: {:?}", executing_path.path);
        // if it's near the end, don't bother recalculating a patch, just truncate and
        // mark it as partial
        if obstructed_index + 5 > executing_path.path.len() {
            debug!(
                "obstruction is near the end of the path, truncating and marking path as partial"
            );
            executing_path.path.truncate(obstructed_index);
            executing_path.is_path_partial = true;
            return;
        }

        let Some(opts) = pathfinder.opts.clone() else {
            error!("got PatchExecutingPathEvent but the bot has no pathfinder opts");
            return;
        };

        let world_lock = worlds
            .get(world_name)
            .expect("Entity tried to pathfind but the entity isn't in a valid world");

        // patch up to 20 nodes
        let patch_end_index = cmp::min(obstructed_index + 20, executing_path.path.len() - 1);

        patch_path(
            obstructed_index..=patch_end_index,
            &mut executing_path,
            &mut pathfinder,
            &inventory,
            entity,
            world_lock,
            custom_state.clone(),
            opts,
        );
    });
}

/// A full check is made after this many checks in a row were skipped
/// because nothing they depend on changed (see [`ObstructionCheckMemo`]), so
/// once a second.
///
/// Nothing known needs it: every block write moves its section's version
/// (the block states of a [`Section`](azalea_world::Section) are private to
/// azalea-world). It bounds how long a change that the memo doesn't know of
/// could go unnoticed.
const MAX_SKIPPED_CHECKS: u8 = 19;

/// What the last obstruction check of the path being executed depended on,
/// if it found the path clear.
///
/// With the built-in moves ([`moves::is_built_in`]), the result of a check is
/// a function of the node the check starts from, of the targets and costs of
/// the edges it looks at, of the moves, of the mining costs (which come from
/// the hotbar and the blocks that were given up, if mining is allowed), and
/// of the blocks of the sections it read. While none of these changed, a check
/// would find the path clear again, so [`check_for_path_obstruction`] doesn't
/// make it.
///
/// Entities and fluids that flow aren't an exception: the moves only look at
/// block states, and a fluid that spreads is a block write.
///
/// An entity without this component (it's required by [`ExecutingPath`], so
/// that takes removing it) is checked every tick.
#[derive(Component, Default)]
pub struct ObstructionCheckMemo(Option<Box<ClearCheck>>);

struct ClearCheck {
    last_reached_node: BlockPos,
    /// The target and the cost of every edge that was looked at.
    edges: Vec<(BlockPos, f32)>,
    successors_fn: SuccessorsFn,
    /// When the inventory last changed, or `None` if mining isn't allowed
    /// (the inventory isn't looked at then).
    inventory_changed: Option<Tick>,
    /// The blocks that the mining costs counted as unbreakable.
    unbreakable: Box<[BlockPos]>,
    section_reads: SectionReads,
    /// How many checks in a row were skipped since.
    skipped: u8,
}

impl ClearCheck {
    /// Whether a check of `executing_path` would start from the same node,
    /// look at the same edges and use the same moves and mining costs.
    fn is_for(
        &self,
        executing_path: &ExecutingPath,
        opts: &PathfinderOpts,
        inventory_changed: Option<Tick>,
        unbreakable: &[BlockPos],
    ) -> bool {
        let edges = executing_path.path.iter().take(OBSTRUCTION_LOOKAHEAD);
        self.last_reached_node == executing_path.last_reached_node
            && ptr::fn_addr_eq(self.successors_fn, opts.successors_fn)
            && self.inventory_changed == inventory_changed
            && *self.unbreakable == *unbreakable
            && self.edges.len() == edges.len()
            && edges.zip(&self.edges).all(|(edge, &(target, cost))| {
                edge.movement.target == target && edge.cost.to_bits() == cost.to_bits()
            })
    }
}

impl ObstructionCheckMemo {
    /// How many checks in a row were skipped, if the last check that was
    /// made found the path clear.
    #[cfg(test)]
    pub(crate) fn skipped_checks(&self) -> Option<u8> {
        Some(self.0.as_ref()?.skipped)
    }

    /// Whether a check of `executing_path` would find it clear because the
    /// last one did and nothing it depends on changed. Counts as a skipped
    /// check if so.
    fn is_still_clear(
        &mut self,
        world_lock: &RwLock<World>,
        executing_path: &ExecutingPath,
        opts: &PathfinderOpts,
        inventory_changed: Option<Tick>,
        unbreakable: &[BlockPos],
    ) -> bool {
        let Some(clear) = &mut self.0 else {
            return false;
        };
        if clear.skipped >= MAX_SKIPPED_CHECKS
            || !clear.is_for(executing_path, opts, inventory_changed, unbreakable)
            || !clear.section_reads.are_current(&world_lock.read())
        {
            return false;
        }
        clear.skipped += 1;
        true
    }
}

/// Look for an obstruction on the next nodes of the path being executed (a
/// node that can't be reached anymore, or costs more than when the path was
/// found). Returns the index of the first obstructed node.
///
/// `mining_cache` has the mining costs of the inventory (see
/// [`Pathfinder::mining_cache`]), and `inventory_changed` is when that
/// inventory last changed. The check isn't made if `memo` says that it would
/// find nothing, see [`ObstructionCheckMemo`]. A check that takes longer than
/// `timeout` is given up.
#[allow(clippy::too_many_arguments)]
fn find_obstruction(
    memo: Option<&mut ObstructionCheckMemo>,
    world_lock: &Arc<RwLock<World>>,
    executing_path: &ExecutingPath,
    opts: &PathfinderOpts,
    mining_cache: &MiningCache,
    inventory_changed: Tick,
    custom_state: &CustomPathfinderState,
    timeout: Duration,
) -> Option<usize> {
    // custom moves can depend on anything (the custom state, for one), so
    // only the built-in ones have a memo
    let mut memo = memo.filter(|_| moves::is_built_in(opts.successors_fn));
    let inventory_changed = opts.allow_mining.then_some(inventory_changed);
    let unbreakable = mining_cache.unbreakable();
    if let Some(memo) = &mut memo
        && memo.is_still_clear(
            world_lock,
            executing_path,
            opts,
            inventory_changed,
            unbreakable,
        )
    {
        return None;
    }

    let origin = executing_path.last_reached_node;
    let cached_world = CachedWorld::for_short_check(world_lock.clone(), origin);
    let custom_state_ref = custom_state.0.read();
    let successors = |pos: RelBlockPos| {
        call_successors_fn(
            &cached_world,
            mining_cache,
            &custom_state_ref,
            opts.successors_fn,
            pos,
        )
    };

    let check = look_for_obstruction(
        origin,
        RelBlockPos::from_origin(origin, executing_path.last_reached_node),
        &executing_path.path,
        successors,
        timeout,
    );

    if let Some(memo) = memo {
        // a check that ran out of time didn't look at every node
        memo.0 = (check == PathCheck::Clear).then(|| {
            Box::new(ClearCheck {
                last_reached_node: executing_path.last_reached_node,
                edges: executing_path
                    .path
                    .iter()
                    .take(OBSTRUCTION_LOOKAHEAD)
                    .map(|edge| (edge.movement.target, edge.cost))
                    .collect(),
                successors_fn: opts.successors_fn,
                inventory_changed,
                unbreakable: unbreakable.into(),
                section_reads: cached_world.section_reads(),
                skipped: 0,
            })
        });
    }

    match check {
        PathCheck::Obstructed(index) => Some(index),
        PathCheck::Clear | PathCheck::TimedOut => None,
    }
}

/// Update the given [`ExecutingPath`] to recalculate the path of the nodes in
/// the given index range.
///
/// You should avoid making the range too large, since the timeout for the A*
/// calculation is very low. About 20 nodes is a good amount.
#[allow(clippy::too_many_arguments)]
pub fn patch_path(
    patch_nodes: RangeInclusive<usize>,
    executing_path: &mut ExecutingPath,
    pathfinder: &mut Pathfinder,
    inventory: &Inventory,
    entity: Entity,
    world_lock: Arc<RwLock<azalea_world::World>>,
    custom_state: CustomPathfinderState,
    opts: PathfinderOpts,
) {
    let patch_start = if *patch_nodes.start() == 0 {
        executing_path.last_reached_node
    } else {
        executing_path.path[*patch_nodes.start() - 1]
            .movement
            .target
    };

    let patch_end = executing_path.path[*patch_nodes.end()].movement.target;

    // this doesn't override the main goal, it's just the goal for this A*
    // calculation
    let goal = Arc::new(BlockPosGoal(patch_end));

    let goto_id_atomic = pathfinder.goto_id.clone();
    let mining_cache = pathfinder.mining_cache(opts.allow_mining, inventory);

    // the timeout is small enough that this doesn't need to be async
    let path_found_event = calculate_path(CalculatePathCtx {
        entity,
        start: patch_start,
        goal,
        world_lock,
        goto_id_atomic,
        mining_cache,
        custom_state,
        opts: PathfinderOpts {
            min_timeout: PathfinderTimeout::Nodes(10_000),
            max_timeout: PathfinderTimeout::Nodes(10_000),
            ..opts
        },
    });

    // this is necessary in case we interrupted another ongoing path calculation
    pathfinder.is_calculating = false;

    debug!("obstruction patch: {path_found_event:?}");

    let mut new_path = VecDeque::new();
    if *patch_nodes.start() > 0 {
        new_path.extend(
            executing_path
                .path
                .iter()
                .take(*patch_nodes.start())
                .cloned(),
        );
    }

    let mut is_patch_complete = false;
    if let Some(path_found_event) = path_found_event {
        if let Some(found_path_patch) = path_found_event.path
            && !found_path_patch.is_empty()
        {
            new_path.extend(found_path_patch);

            if !path_found_event.is_partial {
                // the patch ends at the target of the last patched node, so
                // the old path goes on from the node after it (keeping that
                // node too would add a move from its target to its target)
                new_path.extend(
                    executing_path
                        .path
                        .iter()
                        .skip(*patch_nodes.end() + 1)
                        .cloned(),
                );
                is_patch_complete = true;
                debug!("the patch is not partial :)");
            } else {
                debug!("the patch is partial, throwing away rest of path :(");
            }
        }
    } else {
        // no path found, rip
    }

    executing_path.path = new_path;
    if !is_patch_complete {
        executing_path.is_path_partial = true;
    }
}

const OBSTRUCTION_LOOKAHEAD: usize = 24;

/// Checks whether the path has been obstructed, and returns Some(index) if it
/// has been.
///
/// The index is of the first obstructed node.
pub fn check_path_obstructed<SuccessorsFn>(
    origin: BlockPos,
    current_position: RelBlockPos,
    path: &VecDeque<astar::Edge<BlockPos, moves::MoveData>>,
    successors_fn: SuccessorsFn,
    timeout: Duration,
) -> Option<usize>
where
    SuccessorsFn: Fn(RelBlockPos) -> Vec<astar::Edge<RelBlockPos, moves::MoveData>>,
{
    match look_for_obstruction(origin, current_position, path, successors_fn, timeout) {
        PathCheck::Obstructed(index) => Some(index),
        PathCheck::Clear | PathCheck::TimedOut => None,
    }
}

/// What a look at the next nodes of a path found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PathCheck {
    /// Every node that is looked at (the next [`OBSTRUCTION_LOOKAHEAD`]) can
    /// still be reached at its cost. The node being executed isn't judged.
    Clear,
    /// The time ran out before every node was looked at. None of those that
    /// were is obstructed.
    TimedOut,
    /// The index of the first obstructed node.
    Obstructed(usize),
}

/// [`check_path_obstructed`] that tells a path that is clear from one that
/// it had no time to look at whole.
fn look_for_obstruction<SuccessorsFn>(
    origin: BlockPos,
    mut current_position: RelBlockPos,
    path: &VecDeque<astar::Edge<BlockPos, moves::MoveData>>,
    successors_fn: SuccessorsFn,
    timeout: Duration,
) -> PathCheck
where
    SuccessorsFn: Fn(RelBlockPos) -> Vec<astar::Edge<RelBlockPos, moves::MoveData>>,
{
    let start_time = Instant::now();

    for (i, edge) in path.iter().take(OBSTRUCTION_LOOKAHEAD).enumerate() {
        if start_time.elapsed() > timeout {
            return PathCheck::TimedOut;
        }

        let movement_target = RelBlockPos::from_origin(origin, edge.movement.target);

        let mut found_edge = None;
        for candidate_edge in successors_fn(current_position) {
            if candidate_edge.movement.target == movement_target {
                found_edge = Some(candidate_edge);
                break;
            }
        }

        current_position = movement_target;
        // if found_edge is None or the cost increased, then return the index
        if found_edge
            .map(|found_edge| found_edge.cost > edge.cost)
            .unwrap_or(true)
        {
            // if the node that we're currently executing was obstructed then
            // it's often too late to change the path, so it's usually better to
            // just ignore this case :/
            if i == 0 {
                warn!("path obstructed at index 0 ({edge:?}), ignoring");
                continue;
            }

            return PathCheck::Obstructed(i);
        }
    }

    PathCheck::Clear
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use azalea_block::BlockState;
    use azalea_core::position::ChunkPos;
    use azalea_registry::builtin::BlockKind;
    use azalea_world::{Chunk, ChunkStorage, PartialChunkStorage};

    use super::*;
    use crate::pathfinder::{custom_state::CustomPathfinderStateRef, moves::MovesCtx};

    const LONG: Duration = Duration::from_secs(3600);

    /// A floor 5 blocks wide (x 0 to 4) at y 70, from z 0 to 47, over three
    /// chunks. The storage keeps the chunks alive.
    fn floor_world() -> (PartialChunkStorage, Arc<RwLock<World>>) {
        let mut partial_chunks = PartialChunkStorage::default();
        let mut chunks = ChunkStorage::default();
        for z in 0..3 {
            partial_chunks.set(&ChunkPos { x: 0, z }, Some(Chunk::default()), &mut chunks);
        }
        for x in 0..5 {
            for z in 0..48 {
                chunks.set_block_state(BlockPos::new(x, 70, z), BlockKind::Stone.into());
            }
        }
        (partial_chunks, Arc::new(RwLock::new(chunks.into())))
    }

    fn opts(allow_mining: bool, successors_fn: SuccessorsFn) -> PathfinderOpts {
        PathfinderOpts::new()
            .allow_mining(allow_mining)
            .successors_fn(successors_fn)
            .min_timeout(PathfinderTimeout::Nodes(usize::MAX))
            .max_timeout(PathfinderTimeout::Nodes(usize::MAX))
    }

    /// The path down the middle of the floor, from z 0 to z 40, about to be
    /// executed.
    fn path_down_the_floor(
        world_lock: &Arc<RwLock<World>>,
        opts: &PathfinderOpts,
        inventory: &Inventory,
    ) -> ExecutingPath {
        let start = BlockPos::new(2, 71, 0);
        let found = calculate_path(CalculatePathCtx {
            entity: Entity::PLACEHOLDER,
            start,
            goal: Arc::new(BlockPosGoal(BlockPos::new(2, 71, 40))),
            world_lock: world_lock.clone(),
            goto_id_atomic: Default::default(),
            mining_cache: MiningCache::new(
                opts.allow_mining
                    .then(|| (*inventory.inventory_menu).clone()),
            ),
            custom_state: CustomPathfinderState::default(),
            opts: opts.clone(),
        })
        .unwrap();
        assert!(!found.is_partial);
        let path = found.path.unwrap();
        assert!(path.len() > OBSTRUCTION_LOOKAHEAD);
        ExecutingPath {
            path,
            queued_path: None,
            last_reached_node: start,
            ticks_since_last_node_reached: 0,
            is_path_partial: false,
        }
    }

    /// The check as it was made every tick: with a world for a whole search,
    /// and whatever the last check found.
    fn check_as_before(
        world_lock: &Arc<RwLock<World>>,
        executing_path: &ExecutingPath,
        opts: &PathfinderOpts,
        mining_cache: &MiningCache,
    ) -> Option<usize> {
        let origin = executing_path.last_reached_node;
        let cached_world = CachedWorld::new(world_lock.clone(), origin);
        let custom_state = CustomPathfinderStateRef::default();
        check_path_obstructed(
            origin,
            RelBlockPos::from_origin(origin, executing_path.last_reached_node),
            &executing_path.path,
            |pos| {
                call_successors_fn(
                    &cached_world,
                    mining_cache,
                    &custom_state,
                    opts.successors_fn,
                    pos,
                )
            },
            LONG,
        )
    }

    /// One bot's obstruction checks, each compared with the check as it was.
    pub(crate) struct Checks {
        pub(crate) _chunks: PartialChunkStorage,
        pub(crate) world_lock: Arc<RwLock<World>>,
        pub(crate) opts: PathfinderOpts,
        pub(crate) inventory: Inventory,
        pub(crate) inventory_changed: Tick,
        /// The blocks that the bot gave up breaking.
        pub(crate) unbreakable: Vec<BlockPos>,
        pub(crate) executing_path: ExecutingPath,
        pub(crate) memo: Option<ObstructionCheckMemo>,
    }
    impl Checks {
        pub(crate) fn new(allow_mining: bool, successors_fn: SuccessorsFn) -> Self {
            let (chunks, world_lock) = floor_world();
            let opts = opts(allow_mining, successors_fn);
            let inventory = Inventory::default();
            let executing_path = path_down_the_floor(&world_lock, &opts, &inventory);
            Self {
                _chunks: chunks,
                world_lock,
                opts,
                inventory,
                inventory_changed: Tick::new(1),
                unbreakable: Vec::new(),
                executing_path,
                memo: Some(ObstructionCheckMemo::default()),
            }
        }

        /// The mining costs that the bot's pathfinder would give a check.
        pub(crate) fn mining_cache(&self) -> MiningCache {
            MiningCache::new(
                self.opts
                    .allow_mining
                    .then(|| (*self.inventory.inventory_menu).clone()),
            )
            .with_unbreakable(&self.unbreakable)
        }

        fn set_block(&self, pos: BlockPos, block: impl Into<BlockState>) -> BlockState {
            let chunks = &self.world_lock.read().chunks;
            chunks.set_block_state(pos, block.into()).unwrap()
        }

        /// How many checks in a row the memo skipped, if it has a clear
        /// check.
        fn skipped(&self) -> Option<u8> {
            self.memo.as_ref()?.skipped_checks()
        }

        /// The next tick's check. Returns what it found, and whether the
        /// memo made it unnecessary.
        fn check(&mut self) -> (Option<usize>, bool) {
            let skipped_before = self.skipped();
            let mining_cache = self.mining_cache();
            let found = find_obstruction(
                self.memo.as_mut(),
                &self.world_lock,
                &self.executing_path,
                &self.opts,
                &mining_cache,
                self.inventory_changed,
                &CustomPathfinderState::default(),
                LONG,
            );
            assert_eq!(
                found,
                check_as_before(
                    &self.world_lock,
                    &self.executing_path,
                    &self.opts,
                    &self.mining_cache()
                ),
            );
            let was_skipped = self.skipped().is_some_and(|skipped| skipped > 0)
                && self.skipped() == skipped_before.map(|skipped| skipped + 1);
            (found, was_skipped)
        }

        /// The bot reaches the next node of its path.
        fn reach_next_node(&mut self) {
            let reached = self.executing_path.path.pop_front().unwrap();
            self.executing_path.last_reached_node = reached.movement.target;
        }
    }

    #[test]
    fn a_check_is_skipped_until_something_it_depends_on_changes() {
        for allow_mining in [false, true] {
            let mut checks = Checks::new(allow_mining, moves::default_move);
            assert_eq!(checks.check(), (None, false));
            assert_eq!(checks.check(), (None, true));
            assert_eq!(checks.check(), (None, true));

            // blocks of sections that the check didn't read: high above the
            // path, and in the chunk past the nodes it looks at
            checks.set_block(BlockPos::new(2, 200, 5), BlockKind::Stone);
            checks.set_block(BlockPos::new(2, 71, 45), BlockKind::Stone);
            assert_eq!(checks.check(), (None, true));

            // a block next to the path that changes nothing: looked at again
            checks.set_block(BlockPos::new(0, 73, 3), BlockKind::Stone);
            assert_eq!(checks.check(), (None, false));
            assert_eq!(checks.check(), (None, true));

            // a wall across the floor, at the path's tenth node
            for x in 0..5 {
                for y in 71..74 {
                    checks.set_block(BlockPos::new(x, y, 10), BlockKind::Bedrock);
                }
            }
            assert_eq!(checks.check(), (Some(9), false));
            assert_eq!(checks.check(), (Some(9), false));
            for x in 0..5 {
                for y in 71..74 {
                    checks.set_block(BlockPos::new(x, y, 10), BlockState::AIR);
                }
            }
            assert_eq!(checks.check(), (None, false));
            assert_eq!(checks.check(), (None, true));

            // a hole in the floor under the fifth node
            checks.set_block(BlockPos::new(2, 70, 5), BlockState::AIR);
            assert_eq!(checks.check(), (Some(4), false));
            checks.set_block(BlockPos::new(2, 70, 5), BlockKind::Stone);
            assert_eq!(checks.check(), (None, false));
            assert_eq!(checks.check(), (None, true));

            // the inventory matters if its tools can be mined with
            checks.inventory_changed = Tick::new(2);
            assert_eq!(checks.check(), (None, !allow_mining));
            assert_eq!(checks.check(), (None, true));

            // the next node: another start, and other edges
            checks.reach_next_node();
            assert_eq!(checks.check(), (None, false));
            assert_eq!(checks.check(), (None, true));

            // other moves
            checks.opts.successors_fn = moves::basic::basic_move;
            assert_eq!(checks.check(), (None, false));
            assert_eq!(checks.check(), (None, true));
            checks.opts.allow_mining = !allow_mining;
            let (_, was_skipped) = checks.check();
            assert!(!was_skipped);
            checks.opts = opts(allow_mining, moves::default_move);
            checks.check();

            // the chunk with the nodes from z 16 on is unloaded
            let unloaded = ChunkPos { x: 0, z: 1 };
            checks
                ._chunks
                .set(&unloaded, None, &mut checks.world_lock.write().chunks);
            let first_in_chunk = 16 - 1 - checks.executing_path.last_reached_node.z as usize;
            assert_eq!(checks.check(), (Some(first_in_chunk), false));
        }
    }

    /// The old path was put back from the last node of the patch, which the
    /// patch already ends at: the path had that node twice, as a move from
    /// the node to itself.
    #[test]
    fn a_patch_joins_the_old_path_after_its_last_node() {
        let targets = |executing_path: &ExecutingPath| -> Vec<BlockPos> {
            executing_path
                .path
                .iter()
                .map(|edge| edge.movement.target)
                .collect()
        };
        let patched = |patch_nodes: RangeInclusive<usize>| {
            let mut checks = Checks::new(false, moves::default_move);
            let before = targets(&checks.executing_path);
            patch_path(
                patch_nodes,
                &mut checks.executing_path,
                &mut Pathfinder::default(),
                &checks.inventory,
                Entity::PLACEHOLDER,
                checks.world_lock.clone(),
                CustomPathfinderState::default(),
                checks.opts.clone(),
            );
            assert!(!checks.executing_path.is_path_partial);
            (before, targets(&checks.executing_path))
        };

        // from the start, in the middle, and up to the last node
        for patch_nodes in [0..=10, 5..=15, 30..=39] {
            let (before, after) = patched(patch_nodes.clone());
            // the floor is clear, so the patch is the path that was there
            assert_eq!(after, before, "{patch_nodes:?}");
            assert!(
                after.windows(2).all(|pair| pair[0] != pair[1]),
                "{patch_nodes:?}: a node twice in {after:?}"
            );
        }
    }

    /// The blocks that the bot gave up are part of the mining costs, so a
    /// check that was made before one was given up says nothing.
    #[test]
    fn a_check_is_made_again_when_a_block_is_given_up() {
        let mut checks = Checks::new(true, moves::default_move);
        assert_eq!(checks.check(), (None, false));
        assert_eq!(checks.check(), (None, true));

        checks.unbreakable.push(BlockPos::new(2, 71, 12));
        assert_eq!(checks.check(), (None, false));
        assert_eq!(checks.check(), (None, true));

        // a block lands on the path. It could be mined through at a cost
        // (which obstructs the path as it was planned)...
        let on_path = BlockPos::new(2, 71, 20);
        checks.set_block(on_path, BlockKind::Stone);
        let (found, _) = checks.check();
        assert_eq!(found, Some(19));
        // ...and it still obstructs it once it was given up
        checks.unbreakable.push(on_path);
        let (found, was_skipped) = checks.check();
        assert_eq!((found, was_skipped), (Some(19), false));
    }

    #[test]
    fn a_full_check_is_made_at_least_once_a_second() {
        let mut checks = Checks::new(false, moves::default_move);
        assert_eq!(checks.check(), (None, false));
        for tick in 1..=100 {
            let (found, was_skipped) = checks.check();
            assert_eq!(found, None);
            assert_eq!(was_skipped, tick % 20 != 0, "tick {tick}");
        }
    }

    /// The default moves, as a function of its own (it counts its calls, so
    /// that it can't be compiled into the same code as `default_move`).
    fn custom_move(ctx: &mut MovesCtx, pos: RelBlockPos) {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        CALLS.fetch_add(1, Ordering::Relaxed);
        moves::default_move(ctx, pos);
    }

    #[test]
    fn custom_moves_and_entities_without_a_memo_are_checked_every_tick() {
        assert!(moves::is_built_in(PathfinderOpts::new().successors_fn));
        assert!(!moves::is_built_in(custom_move));

        let mut checks = Checks::new(false, custom_move);
        for _ in 0..3 {
            assert_eq!(checks.check(), (None, false));
        }
        assert!(checks.skipped().is_none(), "a memo of custom moves");

        let mut checks = Checks::new(false, moves::default_move);
        checks.memo = None;
        for _ in 0..3 {
            assert_eq!(checks.check(), (None, false));
        }
    }

    #[test]
    fn a_check_that_ran_out_of_time_is_not_remembered() {
        let mut checks = Checks::new(false, moves::default_move);
        let mining_cache = checks.mining_cache();
        let found = find_obstruction(
            checks.memo.as_mut(),
            &checks.world_lock,
            &checks.executing_path,
            &checks.opts,
            &mining_cache,
            checks.inventory_changed,
            &CustomPathfinderState::default(),
            Duration::ZERO,
        );
        assert_eq!(found, None);
        assert!(checks.skipped().is_none());
        assert_eq!(checks.check(), (None, false));
    }

    /// A few hundred ticks of blocks changing on, next to and far from the
    /// path while the bot walks it: every tick's check finds what the check
    /// as it was finds.
    #[test]
    fn checks_with_a_memo_find_what_checks_without_one_found() {
        let mut random = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = |below: u64| {
            // xorshift64
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            random % below
        };
        let blocks = [
            BlockState::AIR,
            BlockKind::Stone.into(),
            BlockKind::Gravel.into(),
            BlockKind::Water.into(),
            BlockKind::OakSlab.into(),
            BlockKind::Bedrock.into(),
        ];

        for allow_mining in [false, true] {
            let mut checks = Checks::new(allow_mining, moves::default_move);
            let (mut skipped, mut obstructed) = (0, 0);
            // the blocks that were changed on or next to the path, with what
            // was there
            let mut changed = Vec::new();
            for _ in 0..400 {
                match next(20) {
                    // a block on or next to the path, also ahead of the
                    // nodes that the check looks at
                    0..=7 => {
                        let from_z = checks.executing_path.last_reached_node.z;
                        let pos = BlockPos::new(
                            1 + next(3) as i32,
                            70 + next(3) as i32,
                            (from_z + next(30) as i32).min(47),
                        );
                        let block = blocks[next(blocks.len() as u64) as usize];
                        changed.push((pos, checks.set_block(pos, block)));
                    }
                    // a block that no check reads
                    8..=10 => {
                        let pos = BlockPos::new(next(16) as i32, 150 + next(100) as i32, 40);
                        checks.set_block(pos, BlockKind::Stone);
                    }
                    11 if checks.executing_path.path.len() > 2 => checks.reach_next_node(),
                    12 => checks.inventory_changed = Tick::new(next(1000) as u32),
                    // a tick on which nothing changes
                    _ => {}
                }

                let (found, was_skipped) = checks.check();
                skipped += usize::from(was_skipped);
                if found.is_some() {
                    obstructed += 1;
                    // the bot would get a new path. here the blocks go back
                    // until the one in the way is gone, so that the path is
                    // walked on.
                    loop {
                        let (pos, block) = changed.pop().expect("a block obstructs the path");
                        checks.set_block(pos, block);
                        if checks.check().0.is_none() {
                            break;
                        }
                    }
                }
            }
            assert!(skipped > 100, "{skipped} checks were skipped");
            assert!(obstructed > 15, "{obstructed} obstructions");
        }
    }
}
