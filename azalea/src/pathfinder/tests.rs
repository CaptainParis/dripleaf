use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use azalea_block::BlockState;
use azalea_core::position::{BlockPos, ChunkPos};
use azalea_inventory::Menu;
use azalea_registry::builtin::BlockKind;
use azalea_world::{Chunk, ChunkStorage, PartialChunkStorage, World};
use bevy_ecs::entity::Entity;
use parking_lot::RwLock;

use super::{
    CalculatePathCtx, ExecutingPath, GotoEvent,
    astar::{self, NODES_PER_CHECK, PathfinderTimeout},
    calculate_path, call_successors_fn_into,
    custom_state::{CustomPathfinderState, CustomPathfinderStateRef},
    execute::patching::ObstructionCheckMemo,
    goals::{BlockPosGoal, Goal},
    mining::MiningCache,
    moves::{self, ExecuteCtx, MoveData, MovesCtx, default_is_reached},
    positions::RelBlockPos,
    simulation::{SimulatedPlayerBundle, Simulation},
    world::CachedWorld,
};
use crate::pathfinder::goto_event::PathfinderOpts;

fn setup_blockposgoal_simulation(
    partial_chunks: &mut PartialChunkStorage,
    start_pos: BlockPos,
    end_pos: BlockPos,
    solid_blocks: &[BlockPos],
) -> Simulation {
    let mut simulation = setup_simulation_world(partial_chunks, start_pos, solid_blocks, &[]);

    // you can uncomment this while debugging tests to get trace logs
    // simulation.app.add_plugins(bevy_log::LogPlugin {
    //     level: bevy_log::Level::TRACE,
    //     filter: "".to_owned(),
    //     ..Default::default()
    // });

    simulation.app.world_mut().write_message(GotoEvent::new(
        simulation.entity,
        BlockPosGoal(end_pos),
        PathfinderOpts {
            successors_fn: moves::default_move,
            allow_mining: false,
            retry_on_no_path: true,
            min_timeout: PathfinderTimeout::Nodes(1_000_000),
            max_timeout: PathfinderTimeout::Nodes(5_000_000),
        },
    ));
    simulation
}

fn setup_simulation_world(
    partial_chunks: &mut PartialChunkStorage,
    start_pos: BlockPos,
    solid_blocks: &[BlockPos],
    extra_blocks: &[(BlockPos, BlockState)],
) -> Simulation {
    let mut chunk_positions = HashSet::new();
    for block_pos in solid_blocks {
        chunk_positions.insert(ChunkPos::from(block_pos));
    }
    for (block_pos, _) in extra_blocks {
        chunk_positions.insert(ChunkPos::from(block_pos));
    }

    let mut chunks = ChunkStorage::default();
    for chunk_pos in chunk_positions {
        partial_chunks.set(&chunk_pos, Some(Chunk::default()), &mut chunks);
    }
    for block_pos in solid_blocks {
        chunks.set_block_state(*block_pos, BlockKind::Stone.into());
    }
    for (block_pos, block_state) in extra_blocks {
        chunks.set_block_state(*block_pos, *block_state);
    }

    let player = SimulatedPlayerBundle::new(start_pos.center_bottom());
    Simulation::new(chunks, player)
}

pub fn assert_simulation_reaches(simulation: &mut Simulation, ticks: usize, end_pos: BlockPos) {
    wait_until_bot_starts_moving(simulation);
    for _ in 0..ticks {
        simulation.tick();
    }
    assert_eq!(BlockPos::from(simulation.position()), end_pos);
}

pub fn wait_until_bot_starts_moving(simulation: &mut Simulation) {
    let start_pos = simulation.position();
    let start_time = Instant::now();
    while simulation.position() == start_pos
        && !simulation.is_mining()
        && start_time.elapsed() < Duration::from_millis(5000)
    {
        simulation.tick();
        thread::yield_now();
    }
}

#[test]
fn test_simple_forward() {
    let mut partial_chunks = PartialChunkStorage::default();
    let mut simulation = setup_blockposgoal_simulation(
        &mut partial_chunks,
        BlockPos::new(0, 71, 0),
        BlockPos::new(0, 71, 1),
        &[BlockPos::new(0, 70, 0), BlockPos::new(0, 70, 1)],
    );
    assert_simulation_reaches(&mut simulation, 20, BlockPos::new(0, 71, 1));
}

/// Over 32767 chunks out (2b2t bases sit a million blocks out) the
/// pathfinder's section positions used to wrap and it found no path at all.
#[test]
fn test_walk_a_million_blocks_out() {
    for (x, z) in [
        (1_059_242, 261_160),
        (-1_059_242, -261_160),
        (600_000, -600_000),
    ] {
        let mut partial_chunks = PartialChunkStorage::default();
        partial_chunks.update_view_center(ChunkPos::from(&BlockPos::new(x, 70, z)));
        let mut simulation = setup_blockposgoal_simulation(
            &mut partial_chunks,
            BlockPos::new(x, 71, z),
            BlockPos::new(x + 3, 71, z + 1),
            &[
                BlockPos::new(x, 70, z),
                BlockPos::new(x + 1, 70, z),
                BlockPos::new(x + 2, 70, z),
                BlockPos::new(x + 2, 70, z + 1),
                BlockPos::new(x + 3, 70, z + 1),
            ],
        );
        assert_simulation_reaches(&mut simulation, 60, BlockPos::new(x + 3, 71, z + 1));
    }
}

#[test]
fn test_double_diagonal_with_walls() {
    let mut partial_chunks = PartialChunkStorage::default();
    let mut simulation = setup_blockposgoal_simulation(
        &mut partial_chunks,
        BlockPos::new(0, 71, 0),
        BlockPos::new(2, 71, 2),
        &[
            BlockPos::new(0, 70, 0),
            BlockPos::new(1, 70, 1),
            BlockPos::new(2, 70, 2),
            BlockPos::new(1, 72, 0),
            BlockPos::new(2, 72, 1),
        ],
    );
    assert_simulation_reaches(&mut simulation, 30, BlockPos::new(2, 71, 2));
}

#[test]
fn test_jump_with_sideways_momentum() {
    let mut partial_chunks = PartialChunkStorage::default();
    let mut simulation = setup_blockposgoal_simulation(
        &mut partial_chunks,
        BlockPos::new(0, 71, 3),
        BlockPos::new(5, 76, 0),
        &[
            BlockPos::new(0, 70, 3),
            BlockPos::new(0, 70, 2),
            BlockPos::new(0, 70, 1),
            BlockPos::new(0, 70, 0),
            BlockPos::new(1, 71, 0),
            BlockPos::new(2, 72, 0),
            BlockPos::new(3, 73, 0),
            BlockPos::new(4, 74, 0),
            BlockPos::new(5, 75, 0),
        ],
    );
    assert_simulation_reaches(&mut simulation, 120, BlockPos::new(5, 76, 0));
}

#[test]
fn test_parkour_2_block_gap() {
    let mut partial_chunks = PartialChunkStorage::default();
    let mut simulation = setup_blockposgoal_simulation(
        &mut partial_chunks,
        BlockPos::new(0, 71, 0),
        BlockPos::new(0, 71, 3),
        &[BlockPos::new(0, 70, 0), BlockPos::new(0, 70, 3)],
    );
    assert_simulation_reaches(&mut simulation, 40, BlockPos::new(0, 71, 3));
}

#[test]
fn test_descend_and_parkour_2_block_gap() {
    let mut partial_chunks = PartialChunkStorage::default();
    let mut simulation = setup_blockposgoal_simulation(
        &mut partial_chunks,
        BlockPos::new(0, 71, 0),
        BlockPos::new(3, 67, 4),
        &[
            BlockPos::new(0, 70, 0),
            BlockPos::new(0, 69, 1),
            BlockPos::new(0, 68, 2),
            BlockPos::new(0, 67, 3),
            BlockPos::new(0, 66, 4),
            BlockPos::new(3, 66, 4),
        ],
    );
    assert_simulation_reaches(&mut simulation, 100, BlockPos::new(3, 67, 4));
}

#[test]
fn test_small_descend_and_parkour_2_block_gap() {
    let mut partial_chunks = PartialChunkStorage::default();
    let mut simulation = setup_blockposgoal_simulation(
        &mut partial_chunks,
        BlockPos::new(0, 71, 0),
        BlockPos::new(0, 70, 5),
        &[
            BlockPos::new(0, 70, 0),
            BlockPos::new(0, 70, 1),
            BlockPos::new(0, 69, 2),
            BlockPos::new(0, 69, 5),
        ],
    );
    assert_simulation_reaches(&mut simulation, 40, BlockPos::new(0, 70, 5));
}

#[test]
fn test_quickly_descend() {
    let mut partial_chunks = PartialChunkStorage::default();
    let mut simulation = setup_blockposgoal_simulation(
        &mut partial_chunks,
        BlockPos::new(0, 71, 0),
        BlockPos::new(0, 68, 3),
        &[
            BlockPos::new(0, 70, 0),
            BlockPos::new(0, 69, 1),
            BlockPos::new(0, 68, 2),
            BlockPos::new(0, 67, 3),
        ],
    );
    assert_simulation_reaches(&mut simulation, 60, BlockPos::new(0, 68, 3));
}

#[test]
fn test_2_gap_ascend_thrice() {
    let mut partial_chunks = PartialChunkStorage::default();
    let mut simulation = setup_blockposgoal_simulation(
        &mut partial_chunks,
        BlockPos::new(0, 71, 0),
        BlockPos::new(3, 74, 0),
        &[
            BlockPos::new(0, 70, 0),
            BlockPos::new(0, 71, 3),
            BlockPos::new(3, 72, 3),
            BlockPos::new(3, 73, 0),
        ],
    );
    assert_simulation_reaches(&mut simulation, 60, BlockPos::new(3, 74, 0));
}

#[test]
fn test_consecutive_3_gap_parkour() {
    let mut partial_chunks = PartialChunkStorage::default();
    let mut simulation = setup_blockposgoal_simulation(
        &mut partial_chunks,
        BlockPos::new(0, 71, 0),
        BlockPos::new(4, 71, 12),
        &[
            BlockPos::new(0, 70, 0),
            BlockPos::new(0, 70, 4),
            BlockPos::new(0, 70, 8),
            BlockPos::new(0, 70, 12),
            BlockPos::new(4, 70, 12),
        ],
    );
    assert_simulation_reaches(&mut simulation, 80, BlockPos::new(4, 71, 12));
}

#[test]
fn test_jumps_with_more_sideways_momentum() {
    let mut partial_chunks = PartialChunkStorage::default();
    let mut simulation = setup_blockposgoal_simulation(
        &mut partial_chunks,
        BlockPos::new(0, 71, 0),
        BlockPos::new(4, 74, 9),
        &[
            BlockPos::new(0, 70, 0),
            BlockPos::new(0, 70, 1),
            BlockPos::new(0, 70, 2),
            BlockPos::new(0, 71, 3),
            BlockPos::new(0, 72, 6),
            BlockPos::new(0, 73, 9),
            // this is the point where the bot might fall if it has too much
            // momentum
            BlockPos::new(2, 73, 9),
            BlockPos::new(4, 73, 9),
        ],
    );
    assert_simulation_reaches(&mut simulation, 80, BlockPos::new(4, 74, 9));
}

#[test]
fn test_mine_through_non_colliding_block() {
    let mut partial_chunks = PartialChunkStorage::default();

    let mut simulation = setup_simulation_world(
        &mut partial_chunks,
        BlockPos::new(0, 72, 1),
        &[BlockPos::new(0, 71, 1)],
        &[
            (BlockPos::new(0, 71, 0), BlockKind::SculkVein.into()),
            (BlockPos::new(0, 70, 0), BlockKind::GrassBlock.into()),
            // this is an extra check to make sure that we don't accidentally
            // break the block below (since tnt will break instantly)
            (BlockPos::new(0, 69, 0), BlockKind::Tnt.into()),
        ],
    );

    simulation.app.world_mut().write_message(GotoEvent::new(
        simulation.entity,
        BlockPosGoal(BlockPos::new(0, 70, 0)),
        PathfinderOpts::new()
            .min_timeout(PathfinderTimeout::Nodes(1_000_000))
            .max_timeout(PathfinderTimeout::Nodes(5_000_000)),
    ));

    assert_simulation_reaches(&mut simulation, 200, BlockPos::new(0, 70, 0));
}

/// A straight floor from z=0 to z=40 and a goto to its end (the chunks
/// live as long as `partial_chunks`).
fn long_walk(partial_chunks: &mut PartialChunkStorage) -> Simulation {
    let floor: Vec<BlockPos> = (0..=40).map(|z| BlockPos::new(0, 70, z)).collect();
    setup_blockposgoal_simulation(
        partial_chunks,
        BlockPos::new(0, 71, 0),
        BlockPos::new(0, 71, 40),
        &floor,
    )
}

fn stop(simulation: &mut Simulation, force: bool) {
    simulation
        .app
        .world_mut()
        .write_message(super::StopPathfindingEvent {
            entity: simulation.entity,
            force,
        });
}

/// A stop while the bot can't move (an attach freezes it) used to keep the
/// path: the frozen bot timed out on its node, the timeout patch dropped the
/// pending stop (the empty queued path) and re-planned along the old path,
/// and once unfrozen the bot walked on to the old goal.
#[test]
fn a_stop_while_frozen_survives_no_timeout_patch() {
    let mut chunks = PartialChunkStorage::default();
    let mut simulation = long_walk(&mut chunks);
    wait_until_bot_starts_moving(&mut simulation);
    for _ in 0..5 {
        simulation.tick();
    }
    simulation
        .app
        .world_mut()
        .entity_mut(simulation.entity)
        .insert(azalea_entity::Frozen);
    stop(&mut simulation, false);
    // well past the 2 s node timeout
    for _ in 0..120 {
        simulation.tick();
    }
    let at = simulation.position();
    simulation
        .app
        .world_mut()
        .entity_mut(simulation.entity)
        .remove::<azalea_entity::Frozen>();
    for _ in 0..80 {
        simulation.tick();
    }
    let moved = simulation.position().distance_to(at);
    assert!(moved < 2., "walked on {moved} blocks after the stop");
    let p = simulation.component::<super::Pathfinder>();
    assert!(p.goal.is_none() && p.opts.is_none() && !p.is_calculating);
}

/// A stop while the first path is still being computed (no
/// `ExecutingPath` yet) cleared nothing: the goal stayed, `is_calculating`
/// stayed true with its task gone, and the client never counted the goto as
/// over.
#[test]
fn a_stop_while_calculating_clears_the_goal() {
    let mut chunks = PartialChunkStorage::default();
    let mut simulation = long_walk(&mut chunks);
    // the goto and the stop in the same update
    stop(&mut simulation, false);
    simulation.tick();
    for _ in 0..40 {
        simulation.tick();
    }
    let p = simulation.component::<super::Pathfinder>();
    assert!(p.goal.is_none(), "goal kept");
    assert!(!p.is_calculating, "still calculating");
    assert!(simulation.get_component::<super::ExecutingPath>().is_none());
    assert!(
        simulation
            .position()
            .distance_to(BlockPos::new(0, 71, 0).center_bottom())
            < 0.5,
        "walked"
    );
}

/// The search of a short path can finish between the system that starts it
/// and the one that polls it. A stop sent with the goto then found the path
/// already there, took it for a move to finish, and the bot walked its first
/// node.
#[test]
fn a_stop_in_the_update_that_finds_the_first_path_leaves_no_path() {
    let mut chunks = PartialChunkStorage::default();
    let floor: Vec<BlockPos> = (0..=40).map(|z| BlockPos::new(0, 70, z)).collect();
    let start = BlockPos::new(0, 71, 0);
    let mut simulation = setup_simulation_world(&mut chunks, start, &floor, &[]);
    // the bot gets its pathfinder
    simulation.tick();

    let found = calculate_path(CalculatePathCtx {
        entity: simulation.entity,
        start,
        goal: Arc::new(BlockPosGoal(BlockPos::new(0, 71, 40))),
        world_lock: simulation.world.clone(),
        goto_id_atomic: simulation.component::<super::Pathfinder>().goto_id,
        mining_cache: MiningCache::new(None),
        custom_state: CustomPathfinderState::default(),
        opts: PathfinderOpts::new(),
    })
    .expect("the search isn't outdated");
    assert!(found.path.as_ref().is_some_and(|path| path.len() == 40));
    // the path arrives and the stop is handled in one update
    simulation.app.world_mut().write_message(found);
    stop(&mut simulation, false);

    for _ in 0..40 {
        simulation.tick();
    }
    assert!(simulation.get_component::<super::ExecutingPath>().is_none());
    assert!(
        simulation.position().distance_to(start.center_bottom()) < 0.01,
        "walked to {:?}",
        simulation.position()
    );
}

/// `force_stop`, for a caller with the world in hand (the attach at its
/// handover): no goal, path, queued path or path task left, and the walk
/// keys up.
#[test]
fn force_stop_clears_everything_at_once() {
    let mut chunks = PartialChunkStorage::default();
    let mut simulation = long_walk(&mut chunks);
    wait_until_bot_starts_moving(&mut simulation);
    let entity = simulation.entity;
    assert!(super::force_stop(simulation.app.world_mut(), entity));
    let p = simulation.component::<super::Pathfinder>();
    assert!(p.goal.is_none() && p.opts.is_none() && !p.is_calculating);
    assert!(simulation.get_component::<super::ExecutingPath>().is_none());
    assert_eq!(
        simulation
            .component::<azalea_physics::client_movement::ClientMovementState>()
            .move_direction,
        crate::WalkDirection::None
    );
    let at = simulation.position();
    for _ in 0..80 {
        simulation.tick();
    }
    assert!(simulation.position().distance_to(at) < 1.5);
    assert!(
        !super::force_stop(simulation.app.world_mut(), entity),
        "idle"
    );
}

/// A wall that goes up ahead of the bot is found by the check of the next
/// tick, after ticks on which the check had nothing new to look at.
#[test]
fn a_wall_ahead_is_found_on_the_tick_after_it_goes_up() {
    let mut chunks = PartialChunkStorage::default();
    let mut simulation = long_walk(&mut chunks);
    wait_until_bot_starts_moving(&mut simulation);

    let mut skipped_a_check = false;
    for _ in 0..8 {
        simulation.tick();
        let memo = simulation
            .app
            .world()
            .get::<ObstructionCheckMemo>(simulation.entity)
            .expect("a bot that executes a path has a memo");
        skipped_a_check |= memo.skipped_checks().is_some_and(|skipped| skipped > 0);
    }
    assert!(skipped_a_check);

    let path = simulation.component::<ExecutingPath>();
    let wall_z = path.last_reached_node.z + 15;
    assert!(
        path.path.iter().any(|edge| edge.movement.target.z > wall_z),
        "the path goes through where the wall will be"
    );
    for y in 71..=73 {
        let chunks = &simulation.world.read().chunks;
        chunks.set_block_state(BlockPos::new(0, y, wall_z), BlockKind::Bedrock.into());
    }

    simulation.tick();
    let path = simulation.component::<ExecutingPath>();
    assert!(path.is_path_partial);
    assert!(
        path.path.iter().all(|edge| edge.movement.target.z < wall_z),
        "{:?}",
        path.path
    );
}

/// A goal that is never reached, and no hint of where it is.
#[derive(Debug)]
struct Nowhere;
impl Goal for Nowhere {
    fn heuristic(&self, _: BlockPos) -> f32 {
        0.
    }
    fn success(&self, _: BlockPos) -> bool {
        false
    }
}

/// An edge to the node above, which a search can follow for as long as it
/// likes.
fn push_edge_up(ctx: &mut MovesCtx, pos: RelBlockPos) {
    fn execute_nothing(_: ExecuteCtx) {}
    ctx.edges.push(astar::Edge {
        movement: astar::Movement {
            target: pos.up(1),
            data: MoveData {
                execute: &execute_nothing,
                is_reached: &default_is_reached,
            },
        },
        cost: 1.,
    });
}

/// A search for [`Nowhere`] with `successors_fn`, without a timeout.
fn search_for_nowhere(
    successors_fn: moves::SuccessorsFn,
    goto_id: Arc<AtomicUsize>,
    custom_state: CustomPathfinderState,
) -> CalculatePathCtx {
    CalculatePathCtx {
        entity: Entity::PLACEHOLDER,
        start: BlockPos::new(0, 0, 0),
        goal: Arc::new(Nowhere),
        world_lock: Arc::new(RwLock::new(World::from(ChunkStorage::default()))),
        goto_id_atomic: goto_id,
        mining_cache: MiningCache::new(None),
        custom_state,
        opts: PathfinderOpts::new()
            .successors_fn(successors_fn)
            .min_timeout(PathfinderTimeout::Nodes(usize::MAX))
            .max_timeout(PathfinderTimeout::Nodes(usize::MAX)),
    }
}

/// A search whose path is outdated (a newer goto or a stop took the id) used
/// to run on to its timeout, and its path was thrown away then.
#[test]
fn a_search_ends_within_1024_nodes_of_a_newer_goto() {
    static EXPANDED: AtomicUsize = AtomicUsize::new(0);
    // the line ends after this many nodes, for a search that doesn't stop
    const LINE: usize = 2_000_000;
    fn line_up(ctx: &mut MovesCtx, pos: RelBlockPos) {
        if EXPANDED.fetch_add(1, Ordering::Relaxed) < LINE {
            push_edge_up(ctx, pos);
        }
    }

    let goto_id = Arc::new(AtomicUsize::new(0));
    let ctx = search_for_nowhere(line_up, goto_id.clone(), CustomPathfinderState::default());
    let search = thread::spawn(move || calculate_path(ctx));

    while EXPANDED.load(Ordering::Relaxed) < 5000 {
        thread::yield_now();
    }
    goto_id.fetch_add(1, Ordering::SeqCst);
    let expanded_at_goto = EXPANDED.load(Ordering::Relaxed);

    let found = search.join().unwrap();
    assert!(found.is_none(), "an outdated path");
    let expanded_after_goto = EXPANDED.load(Ordering::Relaxed) - expanded_at_goto;
    assert!(
        expanded_after_goto <= NODES_PER_CHECK,
        "{expanded_after_goto}"
    );
}

/// The custom state is locked once for a search, not once for each node. A
/// thread that waits to write it is let in between two checks of the
/// timeouts.
#[test]
fn a_writer_of_the_custom_state_is_let_in_every_1024_nodes() {
    struct Written;
    static EXPANDED: AtomicUsize = AtomicUsize::new(0);
    /// The number of the first node that was expanded with the state
    /// written.
    static FIRST_WITH_STATE: AtomicUsize = AtomicUsize::new(usize::MAX);
    // the line ends this many nodes after the state was written
    const AFTER: usize = 3000;
    // or after this many nodes, if it never is
    const LINE: usize = 2_000_000;
    fn line_up_until_written(ctx: &mut MovesCtx, pos: RelBlockPos) {
        let expanded = EXPANDED.fetch_add(1, Ordering::Relaxed) + 1;
        let ends = if ctx.custom_state.get::<Written>().is_some() {
            let _ = FIRST_WITH_STATE.compare_exchange(
                usize::MAX,
                expanded,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
            expanded >= FIRST_WITH_STATE.load(Ordering::Relaxed) + AFTER
        } else {
            expanded >= LINE
        };
        if !ends {
            push_edge_up(ctx, pos);
        }
    }

    let custom_state = CustomPathfinderState::default();
    let ctx = search_for_nowhere(
        line_up_until_written,
        Default::default(),
        custom_state.clone(),
    );
    let search = thread::spawn(move || calculate_path(ctx));

    while EXPANDED.load(Ordering::Relaxed) < 3000 {
        thread::yield_now();
    }
    // the search holds its read lock from one node to the next
    assert!(custom_state.0.try_write().is_none());
    custom_state.0.write().insert(Written);

    let found = search.join().unwrap().expect("no newer goto");
    assert!(found.is_partial);
    let first_with_state = FIRST_WITH_STATE.load(Ordering::Relaxed);
    assert_ne!(first_with_state, usize::MAX, "written after the search");
    // it was written right after a check, which is made after every 1024
    // nodes
    assert_eq!(first_with_state % NODES_PER_CHECK, 1);
    assert_eq!(EXPANDED.load(Ordering::Relaxed), first_with_state + AFTER);
    // and the lock is free once the path is calculated
    assert!(custom_state.0.try_write().is_some());
}

/// Hills of stone with gravel and pools of water on them, over three by
/// three chunks. Returns the world and a block to stand on in each of two
/// opposite corners.
fn hills(partial_chunks: &mut PartialChunkStorage) -> (Arc<RwLock<World>>, BlockPos, BlockPos) {
    hills_of(partial_chunks, 3)
}
fn hills_of(
    partial_chunks: &mut PartialChunkStorage,
    side: i32,
) -> (Arc<RwLock<World>>, BlockPos, BlockPos) {
    let mut chunks = ChunkStorage::default();
    for x in 0..side {
        for z in 0..side {
            partial_chunks.set(&ChunkPos { x, z }, Some(Chunk::default()), &mut chunks);
        }
    }
    let height = |x: i32, z: i32| {
        let random = (x as u32).wrapping_mul(0x9e37_79b1) ^ (z as u32).wrapping_mul(0x85eb_ca6b);
        let random = (random ^ (random >> 15)).wrapping_mul(0x2c1b_3c6d) >> 8;
        // terraces, with a boulder here and there (but not in the corners,
        // where the path starts and ends)
        let terrace = (x / 5 + z / 7) % 3;
        let is_corner = (x < 6 && z < 6) || (x > side * 16 - 7 && z > side * 16 - 7);
        if is_corner {
            return (terrace, u32::MAX);
        }
        (terrace + i32::from(random % 9 == 0) * 2, random >> 4)
    };
    for x in 0..side * 16 {
        for z in 0..side * 16 {
            let (height, random) = height(x, z);
            for y in 60..=64 + height {
                chunks.set_block_state(BlockPos::new(x, y, z), BlockKind::Stone.into());
            }
            let on_top = match random % 23 {
                0 | 1 => BlockKind::Gravel,
                2 => BlockKind::Water,
                // u32::MAX too: nothing in a corner
                _ => continue,
            };
            chunks.set_block_state(BlockPos::new(x, 65 + height, z), on_top.into());
        }
    }
    let stand_at = |x: i32, z: i32| {
        let mut pos = BlockPos::new(x, 65, z);
        while !chunks.get_block_state(pos).unwrap().is_air() {
            pos = pos.up(1);
        }
        pos
    };
    let (start, end) = (stand_at(3, 3), stand_at(side * 16 - 4, side * 16 - 4));
    (Arc::new(RwLock::new(chunks.into())), start, end)
}

/// The paths over [`hills`], found with and without mining, are the paths
/// that the search found when it kept a whole edge for each node: the same
/// nodes, moves and costs.
#[test]
fn paths_over_hills_are_the_ones_found_when_whole_edges_were_kept() {
    let mut partial_chunks = PartialChunkStorage::default();
    let (world_lock, start, end) = hills(&mut partial_chunks);
    let goal = BlockPosGoal(end);
    let never = PathfinderTimeout::Nodes(usize::MAX);

    let mut complete = 0;
    for can_mine in [false, true] {
        let search = |as_before: bool| {
            let cached_world = CachedWorld::new(world_lock.clone(), start);
            let mining_cache = MiningCache::new(
                can_mine.then(|| Menu::Player(azalea_inventory::Player::default())),
            );
            let custom_state = CustomPathfinderStateRef::default();
            let heuristic = |n: RelBlockPos| goal.heuristic(n.apply(start));
            let successors = |pos, out: &mut Vec<_>| {
                call_successors_fn_into(
                    &cached_world,
                    &mining_cache,
                    &custom_state,
                    moves::default_move,
                    pos,
                    out,
                );
            };
            let success = |n: RelBlockPos| goal.success(n.apply(start));
            let origin = RelBlockPos::get_origin(start);
            if as_before {
                astar::tests::a_star_edges_before(
                    origin, heuristic, successors, success, never, never,
                )
            } else {
                astar::a_star_edges(origin, heuristic, successors, success, never, never, || {
                    false
                })
            }
        };
        let (before, after) = (search(true), search(false));
        astar::tests::assert_same_edges(&after.0, &before.0);
        assert_eq!(after.1, before.1);
        assert_eq!(after.2.to_bits(), before.2.to_bits());
        assert!(before.0.len() > 20, "{} edges", before.0.len());
        complete += usize::from(!before.1);
    }
    assert_eq!(complete, 2, "no path over the hills");
}

/// Edges that do nothing, up from the origin: a path for the systems that
/// only look at how long it is.
fn edges_up(len: i32) -> std::collections::VecDeque<astar::Edge<BlockPos, MoveData>> {
    fn stand_still(_: ExecuteCtx) {}
    (1..=len)
        .map(|y| astar::Edge {
            movement: astar::Movement {
                target: BlockPos::new(0, y, 0),
                data: MoveData {
                    execute: &stand_still,
                    is_reached: &default_is_reached,
                },
            },
            cost: 1.,
        })
        .collect()
}

/// The search for a longer path started at a length of exactly 50, which a
/// bot that skips a node jumps over; it wrote its timeout into the options
/// of the goto; and the first bot without options ended it for every bot
/// after it.
#[test]
fn a_partial_path_is_extended_once_as_it_nears_its_end() {
    use azalea_physics::client_movement::ClientMovementState;
    use bevy_ecs::{message::Messages, system::RunSystemOnce};

    use super::{Pathfinder, execute::recalculate_near_end_of_path};

    let mut ecs = bevy_ecs::world::World::new();
    ecs.init_resource::<Messages<GotoEvent>>();
    ecs.init_resource::<Messages<azalea_client::StartWalkEvent>>();

    let users_timeout = PathfinderTimeout::Nodes(123);
    let mut bot = |len: i32, has_opts: bool| {
        ecs.spawn((
            Pathfinder {
                goal: Some(Arc::new(Nowhere)),
                opts: has_opts.then(|| PathfinderOpts::new().min_timeout(users_timeout)),
                ..Default::default()
            },
            ExecutingPath {
                path: edges_up(len),
                queued_path: None,
                last_reached_node: BlockPos::default(),
                ticks_since_last_node_reached: 0,
                is_path_partial: true,
            },
            ClientMovementState::default(),
        ))
        .id()
    };
    // a bot that is stopping, ahead of the others in the loop
    let _stopping = bot(40, false);
    // one that skipped from over 50 nodes to under, one at 50, one not there
    // yet
    let skipped = bot(40, true);
    let at_50 = bot(50, true);
    let _long = bot(51, true);

    let searches = |ecs: &mut bevy_ecs::world::World| -> Vec<GotoEvent> {
        ecs.run_system_once(recalculate_near_end_of_path).unwrap();
        ecs.resource_mut::<Messages<GotoEvent>>().drain().collect()
    };

    let started = searches(&mut ecs);
    assert_eq!(
        started.iter().map(|goto| goto.entity).collect::<Vec<_>>(),
        [skipped, at_50]
    );
    for goto in &started {
        // time to search well, for this search only
        assert_eq!(
            goto.min_timeout_of_this_search,
            Some(PathfinderTimeout::Time(Duration::from_secs(5)))
        );
        assert_eq!(goto.opts.min_timeout, users_timeout);
    }
    for entity in [skipped, at_50] {
        let mut pathfinder = ecs.get_mut::<Pathfinder>(entity).unwrap();
        assert!(pathfinder.is_calculating);
        assert_eq!(pathfinder.opts.as_ref().unwrap().min_timeout, users_timeout);
        // the search ends without a longer path
        pathfinder.is_calculating = false;
    }

    // once per path
    assert!(searches(&mut ecs).is_empty());

    // until it is down to its last nodes, where it's asked for again with
    // little time
    ecs.get_mut::<ExecutingPath>(skipped)
        .unwrap()
        .path
        .truncate(4);
    let started = searches(&mut ecs);
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].entity, skipped);
    assert_eq!(
        started[0].min_timeout_of_this_search,
        Some(PathfinderTimeout::Time(Duration::from_secs(1)))
    );
}

/// A search that the pathfinder starts by itself has a timeout of its own,
/// and leaves the options of the goto as they were given.
#[test]
fn a_recalculation_keeps_the_options_of_the_goto() {
    let mut chunks = PartialChunkStorage::default();
    let mut simulation = long_walk(&mut chunks);
    wait_until_bot_starts_moving(&mut simulation);

    let pathfinder = simulation.component::<super::Pathfinder>();
    let opts = pathfinder.opts.unwrap();
    assert_eq!(opts.min_timeout, PathfinderTimeout::Nodes(1_000_000));
    simulation
        .app
        .world_mut()
        .write_message(GotoEvent::recalculation(
            simulation.entity,
            pathfinder.goal.unwrap(),
            opts,
            Some(PathfinderTimeout::Time(Duration::from_secs(5))),
        ));
    simulation.tick();
    let opts = simulation.component::<super::Pathfinder>().opts.unwrap();
    assert_eq!(opts.min_timeout, PathfinderTimeout::Nodes(1_000_000));
}

/// A goto to where the bot already is ended nothing: the path of the goto
/// before it went on, to a goal that the pathfinder no longer had.
#[test]
fn a_goto_to_where_the_bot_is_ends_the_path_it_was_on() {
    use std::sync::atomic::Ordering;

    let mut chunks = PartialChunkStorage::default();
    let mut simulation = long_walk(&mut chunks);
    wait_until_bot_starts_moving(&mut simulation);
    for _ in 0..5 {
        simulation.tick();
    }
    assert!(simulation.get_component::<ExecutingPath>().is_some());
    let goto_id = simulation.component::<super::Pathfinder>().goto_id;
    let id_before = goto_id.load(Ordering::SeqCst);

    let here = super::player_pos_to_block_pos(simulation.position());
    simulation.app.world_mut().write_message(GotoEvent::new(
        simulation.entity,
        BlockPosGoal(here),
        PathfinderOpts::new(),
    ));
    simulation.run_update_schedule();

    assert!(simulation.get_component::<ExecutingPath>().is_none());
    let world = simulation.app.world();
    assert!(world.get::<super::ComputePath>(simulation.entity).is_none());
    let pathfinder = simulation.component::<super::Pathfinder>();
    assert!(pathfinder.goal.is_none() && pathfinder.opts.is_none());
    assert!(!pathfinder.is_calculating);
    // a search that is still running is outdated
    assert!(goto_id.load(Ordering::SeqCst) > id_before);
    // and the walk key is up before the next tick
    assert_eq!(
        simulation
            .component::<azalea_physics::client_movement::ClientMovementState>()
            .move_direction,
        crate::WalkDirection::None
    );

    for _ in 0..60 {
        simulation.tick();
    }
    let moved = simulation.position().distance_to(here.center_bottom());
    assert!(moved < 1.5, "walked on {moved} blocks");
    assert!(simulation.get_component::<ExecutingPath>().is_none());
}

/// The end of a path sent the release of the walk key as an event, which is
/// handled an update later (and dropped for a frozen bot). It's set on the
/// movement state on the tick the path ends.
#[test]
fn the_walk_key_is_up_on_the_tick_a_path_ends() {
    let mut chunks = PartialChunkStorage::default();
    let floor: Vec<BlockPos> = (0..=3).map(|z| BlockPos::new(0, 70, z)).collect();
    let mut simulation = setup_blockposgoal_simulation(
        &mut chunks,
        BlockPos::new(0, 71, 0),
        BlockPos::new(0, 71, 3),
        &floor,
    );
    wait_until_bot_starts_moving(&mut simulation);
    assert!(simulation.get_component::<ExecutingPath>().is_some());
    for _ in 0..100 {
        simulation.tick();
        if simulation.get_component::<ExecutingPath>().is_none() {
            assert_eq!(
                simulation
                    .component::<azalea_physics::client_movement::ClientMovementState>()
                    .move_direction,
                crate::WalkDirection::None
            );
            assert!(simulation.component::<super::Pathfinder>().goal.is_none());
            return;
        }
    }
    panic!("the path never ended");
}

/// What the moves of a path were run with, for
/// [`the_moves_of_a_path_mine_only_if_its_goto_allowed_it`].
static SEEN_CAN_MINE: parking_lot::Mutex<Vec<bool>> = parking_lot::Mutex::new(Vec::new());

/// The moves were told they may mine whatever the goto said, so a path that
/// was planned without mining broke a block that landed on it.
#[test]
fn the_moves_of_a_path_mine_only_if_its_goto_allowed_it() {
    fn record_can_mine(ctx: ExecuteCtx) {
        SEEN_CAN_MINE.lock().push(ctx.can_mine);
    }
    fn one_block_south(ctx: &mut MovesCtx, pos: RelBlockPos) {
        ctx.edges.push(astar::Edge {
            movement: astar::Movement {
                target: RelBlockPos::new(pos.x, pos.y, pos.z + 1),
                data: MoveData {
                    execute: &record_can_mine,
                    is_reached: &default_is_reached,
                },
            },
            cost: 1.,
        });
    }

    for allow_mining in [false, true] {
        let mut chunks = PartialChunkStorage::default();
        let start = BlockPos::new(0, 71, 0);
        let mut simulation =
            setup_simulation_world(&mut chunks, start, &[BlockPos::new(0, 70, 0)], &[]);
        SEEN_CAN_MINE.lock().clear();
        simulation.app.world_mut().write_message(GotoEvent::new(
            simulation.entity,
            BlockPosGoal(BlockPos::new(0, 71, 3)),
            PathfinderOpts::new()
                .successors_fn(one_block_south)
                .allow_mining(allow_mining),
        ));
        let started = Instant::now();
        while SEEN_CAN_MINE.lock().len() < 3 {
            assert!(started.elapsed() < Duration::from_secs(5), "no path");
            simulation.tick();
            thread::yield_now();
        }
        let seen = std::mem::take(&mut *SEEN_CAN_MINE.lock());
        assert!(seen.iter().all(|&seen| seen == allow_mining), "{seen:?}");

        // a stop clears the options while the last move ends: that move may
        // still break what it was planned to
        let stopped = super::Pathfinder::default();
        assert!(super::execute::can_mine(&stopped));
    }
}

/// A bot on its way west through a wall of two blocks of dirt.
fn dig_west(partial_chunks: &mut PartialChunkStorage) -> (Simulation, [BlockPos; 2]) {
    let floor: Vec<BlockPos> = (-3..=0).map(|x| BlockPos::new(x, 70, 0)).collect();
    let wall = [BlockPos::new(-1, 72, 0), BlockPos::new(-1, 71, 0)];
    let dirt = BlockState::from(BlockKind::Dirt);
    let mut simulation = setup_simulation_world(
        partial_chunks,
        BlockPos::new(0, 71, 0),
        &floor,
        &[(wall[0], dirt), (wall[1], dirt)],
    );
    simulation.app.world_mut().write_message(GotoEvent::new(
        simulation.entity,
        BlockPosGoal(BlockPos::new(-3, 71, 0)),
        PathfinderOpts::new()
            .min_timeout(PathfinderTimeout::Nodes(100_000))
            .max_timeout(PathfinderTimeout::Nodes(100_000)),
    ));
    (simulation, wall)
}

/// Mining started on the tick of the turn, forced. Mining runs before the
/// rotation is sent, so the server got a dig at a block that the player
/// wasn't facing yet. Now the bot turns, and starts on the tick after, when
/// the crosshair is on the block.
#[test]
fn mining_starts_the_tick_after_the_bot_faces_the_block() {
    use azalea_client::{interact::pick::pick_block, mining::Mining};
    use azalea_entity::{LookDirection, dimensions::EntityDimensions};

    let mut chunks = PartialChunkStorage::default();
    let (mut simulation, wall) = dig_west(&mut chunks);
    let eye_height = f64::from(simulation.component::<EntityDimensions>().eye_height);

    let faces_wall = |simulation: &Simulation, look: LookDirection| {
        let chunks = &simulation.world.read().chunks;
        let eye = simulation.position().up(eye_height);
        let hit = pick_block(look, eye, chunks, 4.5);
        !hit.miss && hit.block_pos == wall[0]
    };

    let started = Instant::now();
    // the tick after which the bot first faced the block
    let mut faced_after_tick = None;
    for tick in 0.. {
        assert!(started.elapsed() < Duration::from_secs(5), "never mined");
        let faced_before = faces_wall(&simulation, simulation.component::<LookDirection>());
        simulation.tick();
        thread::yield_now();

        if let Some(mining) = simulation.get_component::<Mining>() {
            assert!(!mining.force);
            assert_eq!(mining.pos, wall[0]);
            // the block was under the crosshair before this tick
            assert!(faced_before, "mined on the tick of the turn");
            // and no longer than it takes: the turn is applied before the
            // crosshair is updated, so the tick after the turn starts it
            assert_eq!(faced_after_tick, Some(tick - 1));
            break;
        }
        if faced_after_tick.is_none()
            && faces_wall(&simulation, simulation.component::<LookDirection>())
        {
            faced_after_tick = Some(tick);
        }
    }
}

/// A block that the server puts back (a protected one) was mined forever:
/// mining held off the timeout of the node for as long as it went on.
#[test]
fn a_block_that_comes_back_is_given_up() {
    let mut chunks = PartialChunkStorage::default();
    let (mut simulation, wall) = dig_west(&mut chunks);
    let dirt = BlockState::from(BlockKind::Dirt);
    // one tick, and the server puts back whatever was broken
    let tick = |simulation: &mut Simulation| {
        simulation.tick();
        let chunks = &simulation.world.read().chunks;
        for block in wall {
            chunks.set_block_state(block, dirt);
        }
    };

    let started = Instant::now();
    while !simulation.is_mining() {
        assert!(started.elapsed() < Duration::from_secs(5), "never mined");
        tick(&mut simulation);
        thread::yield_now();
    }

    // dirt takes 15 ticks by hand: it may take 30, and 40 more
    let mut gave_up_after = None;
    for ticks in 1..=120 {
        tick(&mut simulation);
        let given_up = simulation.component::<super::Pathfinder>().unbreakable;
        if !given_up.is_empty() {
            assert_eq!(given_up, [wall[0]]);
            gave_up_after = Some(ticks);
            break;
        }
    }
    let gave_up_after = gave_up_after.expect("it mines on");
    assert!(gave_up_after > 60, "gave up after {gave_up_after} ticks");

    // nothing gets through the wall without that block, so nothing is mined
    let mut mined_ticks = 0;
    for _ in 0..200 {
        tick(&mut simulation);
        thread::yield_now();
        mined_ticks += usize::from(simulation.is_mining());
    }
    // (the tick on which the stop is handled)
    assert!(mined_ticks <= 1, "mined for {mined_ticks} more ticks");
    assert_eq!(
        simulation.component::<super::Pathfinder>().unbreakable,
        [wall[0]]
    );
    assert!(
        simulation.position().x > -0.5,
        "{:?}",
        simulation.position()
    );
}

#[test]
fn a_new_path_resets_execution_progress() {
    let mut chunks = PartialChunkStorage::default();
    let mut simulation = long_walk(&mut chunks);
    wait_until_bot_starts_moving(&mut simulation);
    assert!(simulation.get_component::<ExecutingPath>().is_some());
    // Seed stale ExecutionProgress and simulate stopping and starting a new
    // path.
    simulation
        .app
        .world_mut()
        .entity_mut(simulation.entity)
        .insert(super::execute::ExecutionProgress::default());
    {
        let mut progress = simulation
            .app
            .world_mut()
            .get_mut::<super::execute::ExecutionProgress>(simulation.entity)
            .unwrap();
        progress.note_mining_attempt(BlockPos::new(0, 71, 0), BlockPos::new(1, 71, 0), 10);
    }
    simulation
        .app
        .world_mut()
        .write_message(super::StopPathfindingEvent {
            entity: simulation.entity,
            force: true,
        });
    simulation.run_update_schedule();
    assert!(simulation.get_component::<ExecutingPath>().is_none());

    simulation.app.world_mut().write_message(GotoEvent::new(
        simulation.entity,
        BlockPosGoal(BlockPos::new(0, 71, 60)),
        PathfinderOpts::new(),
    ));
    let started = Instant::now();
    while simulation.get_component::<ExecutingPath>().is_none() {
        assert!(started.elapsed() < Duration::from_secs(5), "no new path");
        simulation.tick();
        thread::yield_now();
    }
    assert_eq!(
        simulation
            .app
            .world()
            .get::<super::execute::ExecutionProgress>(simulation.entity)
            .unwrap()
            .stalled_mining_block(),
        None
    );
}
