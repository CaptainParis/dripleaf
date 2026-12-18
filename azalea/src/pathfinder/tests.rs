use std::{
    collections::HashSet,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use azalea_block::BlockState;
use azalea_core::position::{BlockPos, ChunkPos};
use azalea_registry::builtin::BlockKind;
use azalea_world::{Chunk, ChunkStorage, PartialChunkStorage};

use super::{
    GotoEvent,
    astar::PathfinderTimeout,
    goals::BlockPosGoal,
    moves,
    simulation::{SimulatedPlayerBundle, Simulation},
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

    simulation.app.world_mut().write_message(GotoEvent {
        entity: simulation.entity,
        goal: Arc::new(BlockPosGoal(end_pos)),
        opts: PathfinderOpts {
            successors_fn: moves::default_move,
            allow_mining: false,
            retry_on_no_path: true,
            min_timeout: PathfinderTimeout::Nodes(1_000_000),
            max_timeout: PathfinderTimeout::Nodes(5_000_000),
        },
    });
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

    simulation.app.world_mut().write_message(GotoEvent {
        entity: simulation.entity,
        goal: Arc::new(BlockPosGoal(BlockPos::new(0, 70, 0))),
        opts: PathfinderOpts::new()
            .min_timeout(PathfinderTimeout::Nodes(1_000_000))
            .max_timeout(PathfinderTimeout::Nodes(5_000_000)),
    });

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
