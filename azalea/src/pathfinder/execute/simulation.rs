//! An alternative execution engine for the pathfinder that attempts to skip
//! nodes in the path by running simulations.
//!
//! See [`SimulationPathfinderExecutionPlugin`] for more information.

use std::{borrow::Cow, cell::RefCell, sync::Arc, time::Instant};

use azalea_client::{
    ClientMovementState, SprintDirection, StartSprintEvent, StartWalkEvent,
    interact::pick::HitResultComponent,
    local_player::WorldHolder,
    mining::{Mining, MiningSystems, StartMiningBlockEvent},
    movement::LastSentLookDirection,
};
use azalea_core::{position::BlockPos, tick::GameTick};
use azalea_entity::{
    Attributes, LookDirection, Physics, Position, dimensions::EntityDimensions,
    inventory::Inventory,
};
use azalea_physics::PhysicsSystems;
use azalea_world::World;
use bevy_app::{App, Plugin};
use bevy_ecs::{prelude::*, system::SystemState};
use parking_lot::RwLock;
use tracing::{debug, trace};

use crate::{
    WalkDirection,
    bot::{JumpEvent, LookAtEvent, direction_looking_at},
    ecs::{
        entity::Entity,
        system::{Commands, Query},
    },
    pathfinder::{
        ExecutingPath, Pathfinder, PathfinderSystems,
        debug::debug_render_path_with_particles,
        execute::{ExecutionProgress, can_mine},
        moves::{Aim, ExecuteCtx, IsReachedCtx},
        simulation::{SimulatedPlayerBundle, Simulation},
    },
};

/// An alternative execution engine for the pathfinder that attempts to skip
/// nodes in the path by running simulations.
///
/// This allows it to smooth the path and sprint-jump without failing jumps or
/// looking unnatural. However, this comes at the cost of execution being more
/// expensive and potentially less stable.
///
/// To use it, simply add [`SimulationPathfinderExecutionPlugin`] as a plugin.
///
/// ```
/// use azalea::{
///     pathfinder::execute::simulation::SimulationPathfinderExecutionPlugin, swarm::prelude::*,
/// };
///
/// let builder = SwarmBuilder::new().add_plugins(SimulationPathfinderExecutionPlugin);
/// // ...
/// ```
///
/// [`DefaultPathfinderExecutionPlugin`]: super::DefaultPathfinderExecutionPlugin
pub struct SimulationPathfinderExecutionPlugin;
impl Plugin for SimulationPathfinderExecutionPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            GameTick,
            (
                super::timeout_movement,
                super::patching::check_for_path_obstruction,
                super::check_node_reached,
                tick_execute_path,
                super::recalculate_near_end_of_path,
                super::recalculate_if_has_goal_but_no_path,
            )
                .chain()
                .after(PhysicsSystems)
                .after(azalea_client::movement::send_position)
                .after(azalea_physics::fireworks::boost_from_attached_fireworks)
                .after(MiningSystems)
                .after(debug_render_path_with_particles)
                .in_set(PathfinderSystems),
        );
    }
}

#[derive(Clone, Component, Debug)]
pub enum SimulatingPathState {
    Fail,
    Simulated(SimulatingPathOpts),
}
#[derive(Clone, Debug)]
pub struct SimulatingPathOpts {
    pub start: BlockPos,
    pub target: BlockPos,
    pub jumping: bool,
    pub jump_until_target_distance: f64,
    pub jump_after_start_distance: f64,
    pub sprinting: bool,
    pub y_rot: f32,
}
impl SimulatingPathState {
    pub fn as_simulated(&self) -> Option<&SimulatingPathOpts> {
        match self {
            Self::Fail => None,
            Self::Simulated(s) => Some(s),
        }
    }
}

#[allow(clippy::type_complexity)]
pub fn tick_execute_path(
    mut commands: Commands,
    mut query: Query<(
        Entity,
        &Pathfinder,
        &mut ExecutingPath,
        &mut ExecutionProgress,
        &mut LookDirection,
        &Position,
        &Physics,
        &mut ClientMovementState,
        Option<&Mining>,
        &WorldHolder,
        &Attributes,
        &Inventory,
        Option<&SimulatingPathState>,
        (
            &EntityDimensions,
            Option<&LastSentLookDirection>,
            Option<&HitResultComponent>,
        ),
    )>,
    mut look_at_events: MessageWriter<LookAtEvent>,
    mut sprint_events: MessageWriter<StartSprintEvent>,
    mut walk_events: MessageWriter<StartWalkEvent>,
    mut jump_events: MessageWriter<JumpEvent>,
    mut start_mining_events: MessageWriter<StartMiningBlockEvent>,
) {
    for (
        entity,
        pathfinder,
        mut executing_path,
        mut progress,
        mut look_direction,
        position,
        physics,
        mut physics_state,
        mining,
        world_holder,
        attributes,
        inventory,
        mut simulating_path_state,
        (dimensions, sent_look_direction, hit_result),
    ) in &mut query
    {
        executing_path.ticks_since_last_node_reached += 1;

        if executing_path.ticks_since_last_node_reached == 1 {
            if let Some(SimulatingPathState::Simulated(s)) = simulating_path_state {
                // only reset the state if we just reached the end of the
                // simulation path (for performance)
                if s.target == executing_path.last_reached_node
                    // or if the current simulation target isn't in the path, reset too
                    || !executing_path
                        .path
                        .iter()
                        .any(|e| e.movement.target == s.target)
                {
                    simulating_path_state = None;
                }
            } else {
                simulating_path_state = None;
            }
        }

        let simulating_path_state = if let Some(simulating_path_state) = simulating_path_state {
            Cow::Borrowed(simulating_path_state)
        } else {
            let start = Instant::now();

            let new_state = run_simulations(
                &executing_path,
                world_holder,
                SimulatedPlayerBundle {
                    position: *position,
                    physics: physics.clone(),
                    physics_state: physics_state.clone(),
                    look_direction: *look_direction,
                    attributes: attributes.clone(),
                    inventory: inventory.clone(),
                },
            );
            debug!("found sim in {:?}: {new_state:?}", start.elapsed());
            commands.entity(entity).insert(new_state.clone());
            Cow::Owned(new_state)
        };

        match &*simulating_path_state {
            SimulatingPathState::Fail => {
                if let Some(edge) = executing_path.path.front() {
                    let mut ctx = ExecuteCtx {
                        entity,
                        target: edge.movement.target,
                        position: **position,
                        start: executing_path.last_reached_node,
                        physics,
                        is_currently_mining: mining.is_some(),
                        can_mine: can_mine(pathfinder),
                        world: world_holder.shared.clone(),
                        menu: &inventory.inventory_menu,
                        movement: &mut physics_state,
                        aim: Aim::new(dimensions, sent_look_direction, hit_result),
                        progress: &mut progress,

                        commands: &mut commands,
                        look_at_events: &mut look_at_events,
                        sprint_events: &mut sprint_events,
                        walk_events: &mut walk_events,
                        jump_events: &mut jump_events,
                        start_mining_events: &mut start_mining_events,
                    };
                    ctx.on_tick_start();
                    trace!(
                        "executing move, position: {}, last_reached_node: {}",
                        **position, executing_path.last_reached_node
                    );
                    (edge.movement.data.execute)(ctx);
                }
            }
            SimulatingPathState::Simulated(SimulatingPathOpts {
                start,
                target,
                jumping,
                jump_until_target_distance,
                jump_after_start_distance,
                sprinting,
                y_rot,
            }) => {
                // only the yaw is the simulation's. (The pitch used to be
                // set to exactly 0 on every tick of a simulated stretch.)
                let x_rot = look_direction.x_rot();
                look_direction.update(LookDirection::new(*y_rot, x_rot));

                if *sprinting {
                    sprint_events.write(StartSprintEvent {
                        entity,
                        direction: SprintDirection::Forward,
                    });
                } else if physics_state.was_sprinting {
                    // have to let go for a tick to be able to start walking
                    walk_events.write(StartWalkEvent {
                        entity,
                        direction: WalkDirection::None,
                    });
                } else {
                    walk_events.write(StartWalkEvent {
                        entity,
                        direction: WalkDirection::Forward,
                    });
                }
                if *jumping
                    && target.center().horizontal_distance_squared_to(**position)
                        > jump_until_target_distance.powi(2)
                    && start.center().horizontal_distance_squared_to(**position)
                        > jump_after_start_distance.powi(2)
                {
                    jump_events.write(JumpEvent { entity });
                }
            }
        }

        //
    }
}

/// What the simulated moves after a candidate are run with (see
/// [`run_one_simulation`]).
type FollowupParams = (
    Commands<'static, 'static>,
    Query<
        'static,
        'static,
        (
            &'static Position,
            &'static Physics,
            Option<&'static Mining>,
            &'static Inventory,
            &'static mut ClientMovementState,
            &'static EntityDimensions,
        ),
    >,
    MessageWriter<'static, LookAtEvent>,
    MessageWriter<'static, StartSprintEvent>,
    MessageWriter<'static, StartWalkEvent>,
    MessageWriter<'static, JumpEvent>,
    MessageWriter<'static, StartMiningBlockEvent>,
);

/// A [`Simulation`] that is kept between runs of the executor, with the
/// system state of its follow-up moves.
///
/// Building one makes a Bevy `App` with the physics, movement and mining
/// plugins, which used to be done every time a bot needed a new stretch to
/// simulate. Now it is done once per thread that runs the executor (see
/// [`SIMULATOR`]), and the chunks are copied again only when they may have
/// changed.
struct Simulator {
    sim: Simulation,
    followup: SystemState<FollowupParams>,
    chunks_stamp: ChunksStamp,
}

/// What the chunks of a [`Simulator`] were copied from: the world, and its
/// write count and number of chunks at that time.
///
/// The copy shares the chunks themselves, so block changes show in it. What
/// it can miss is a chunk that was loaded since, and that moves the write
/// count. A chunk that was unloaded is a dead entry in the copy, which reads
/// as not loaded.
type ChunksStamp = (usize, u64, usize);

fn chunks_stamp(world: &Arc<RwLock<World>>) -> ChunksStamp {
    let chunks = &world.read().chunks;
    (
        Arc::as_ptr(world) as usize,
        chunks.block_writes(),
        chunks.len(),
    )
}

thread_local! {
    /// The simulator of this thread. An `App` isn't `Send`, so it can't be a
    /// resource that systems on any thread take; a thread that runs the
    /// executor builds its own the first time.
    static SIMULATOR: RefCell<Option<Simulator>> = const { RefCell::new(None) };
}

impl Simulator {
    /// The simulator in `slot`, with the chunks of `world`.
    fn with_chunks_of<'a>(
        slot: &'a mut Option<Simulator>,
        world: &Arc<RwLock<World>>,
        player: &SimulatedPlayerBundle,
    ) -> &'a mut Simulator {
        let stamp = chunks_stamp(world);
        let simulator = slot.get_or_insert_with(|| {
            let mut sim = Simulation::new(world.read().chunks.clone(), player.clone());
            let followup = SystemState::new(sim.app.world_mut());
            Simulator {
                sim,
                followup,
                chunks_stamp: stamp,
            }
        });
        if simulator.chunks_stamp != stamp {
            simulator.sim.set_chunks(world.read().chunks.clone());
            simulator.chunks_stamp = stamp;
        }
        simulator
    }
}

fn run_simulations(
    executing_path: &ExecutingPath,
    world_holder: &WorldHolder,
    player: SimulatedPlayerBundle,
) -> SimulatingPathState {
    SIMULATOR.with_borrow_mut(|slot| {
        let simulator = Simulator::with_chunks_of(slot, &world_holder.shared, &player);
        run_simulations_in(simulator, executing_path, player)
    })
}

fn run_simulations_in(
    sim: &mut Simulator,
    executing_path: &ExecutingPath,
    player: SimulatedPlayerBundle,
) -> SimulatingPathState {
    let swimming = player.physics.is_in_water();

    // note that we can't skip more than 50 nodes without causing issues with
    // the executing_path_limit in goto_listener
    for nodes_ahead in [20, 15, 10, 5, 4, 3, 2, 1, 0] {
        if nodes_ahead + 1 >= executing_path.path.len() {
            // don't simulate to the last node since it has stricter checks
            continue;
        }

        let mut results = Vec::new();

        if let Some(simulating_to) = executing_path.path.get(nodes_ahead) {
            let y_rot =
                direction_looking_at(*player.position, simulating_to.movement.target.center())
                    .y_rot();

            for candidate in candidates(swimming, nodes_ahead) {
                let state = SimulatingPathOpts {
                    start: BlockPos::from(player.position),
                    target: simulating_to.movement.target,
                    jumping: candidate.jumping,
                    jump_until_target_distance: candidate.jump_until_target_distance,
                    jump_after_start_distance: candidate.jump_after_start_distance,
                    sprinting: candidate.sprinting,
                    y_rot,
                };
                let sim_res = run_one_simulation(
                    sim,
                    player.clone(),
                    state.clone(),
                    executing_path,
                    nodes_ahead,
                    if swimming {
                        (nodes_ahead * 12) + 20
                    } else {
                        (nodes_ahead * 4) + 20
                    },
                );
                if sim_res.success {
                    results.push((state, sim_res.ticks));
                }
            }
        }

        if !results.is_empty() {
            let fastest = results.iter().min_by_key(|r| r.1).unwrap().0.clone();
            return SimulatingPathState::Simulated(fastest);
        }
    }

    SimulatingPathState::Fail
}

/// One way of moving to a node that a simulation tries.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Candidate {
    jumping: bool,
    jump_until_target_distance: f64,
    jump_after_start_distance: f64,
    sprinting: bool,
}

/// The ways of moving `nodes_ahead` nodes down the path that are tried, in
/// the order they are tried in.
fn candidates(swimming: bool, nodes_ahead: usize) -> Vec<Candidate> {
    let mut candidates = Vec::new();
    for jump_until_target_distance in [0., 1., 3.] {
        for jump_after_start_distance in [0., 0.5] {
            for jumping in [true, false] {
                if !jumping && (jump_until_target_distance != 0. || jump_after_start_distance != 0.)
                {
                    continue;
                }

                // this loop is left here in case you wanna try
                // re-enabling walking, but it doesn't seem that useful
                for sprinting in [true] {
                    if !sprinting && nodes_ahead > 2 {
                        continue;
                    }
                    if swimming {
                        if !sprinting
                            || jump_until_target_distance > 0.
                            || jump_after_start_distance > 0.
                        {
                            continue;
                        }
                    } else if jumping && jump_until_target_distance == 0. {
                        // On land a jump is let go some way before the
                        // target. (This used to skip the candidate that
                        // doesn't jump too, the only one with a distance of
                        // 0, so a bot on land never sprinted without
                        // jumping.)
                        continue;
                    }

                    candidates.push(Candidate {
                        jumping,
                        jump_until_target_distance,
                        jump_after_start_distance,
                        sprinting,
                    });
                }
            }
        }
    }
    candidates
}

struct SimulationResult {
    success: bool,
    ticks: usize,
}
fn run_one_simulation(
    simulator: &mut Simulator,
    player: SimulatedPlayerBundle,
    state: SimulatingPathOpts,
    executing_path: &ExecutingPath,
    nodes_ahead: usize,
    timeout_ticks: usize,
) -> SimulationResult {
    let simulating_to = &executing_path.path[nodes_ahead];

    let Simulator { sim, followup, .. } = simulator;

    let start = BlockPos::from(player.position);
    sim.reset(player);

    // run an Update to initialize some things, including at least the Bot
    // component (which is needed for jumping)
    sim.run_update_schedule();

    let simulating_to_block = simulating_to.movement.target;

    let mut success = false;
    let mut total_ticks = 0;

    for ticks in 1..=timeout_ticks {
        let position = sim.position();
        let physics = sim.physics();

        if physics.horizontal_collision
            || physics.is_in_lava()
            || (physics.velocity.y < -0.7 && !physics.is_in_water())
        {
            // fail
            break;
        }

        if (simulating_to.movement.data.is_reached)(IsReachedCtx {
            target: simulating_to_block,
            start,
            position,
            physics: &physics,
        }) {
            success = true;
            total_ticks = ticks;
            break;
        }

        let ecs = sim.app.world_mut();

        // the yaw only, as in the real run
        let mut look_direction = ecs.get_mut::<LookDirection>(sim.entity).unwrap();
        let x_rot = look_direction.x_rot();
        look_direction.update(LookDirection::new(state.y_rot, x_rot));

        if state.sprinting {
            ecs.write_message(StartSprintEvent {
                entity: sim.entity,
                direction: SprintDirection::Forward,
            });
        } else if ecs
            .get::<ClientMovementState>(sim.entity)
            .map(|p| p.was_sprinting)
            .unwrap_or_default()
        {
            // have to let go for a tick to be able to start walking
            ecs.write_message(StartWalkEvent {
                entity: sim.entity,
                direction: WalkDirection::None,
            });
        } else {
            ecs.write_message(StartWalkEvent {
                entity: sim.entity,
                direction: WalkDirection::Forward,
            });
        }
        if state.jumping
            && simulating_to_block
                .center()
                .horizontal_distance_squared_to(position)
                > state.jump_until_target_distance.powi(2)
            && start.center().horizontal_distance_squared_to(position)
                > state.jump_after_start_distance.powi(2)
        {
            ecs.write_message(JumpEvent { entity: sim.entity });
        }

        sim.tick();
    }

    if success {
        // now verify that the path is safe by continuing to the next node

        let mut followup_success = false;

        let next_node = &executing_path.path[nodes_ahead + 1];
        for _ in 1..=30 {
            // add ticks here so if we sort by ticks later it'll be more
            // accurate
            total_ticks += 1;

            {
                let (
                    mut commands,
                    mut query,
                    mut look_at_events,
                    mut sprint_events,
                    mut walk_events,
                    mut jump_events,
                    mut start_mining_events,
                ) = followup.get_mut(sim.app.world_mut()).unwrap();

                let (position, physics, mining, inventory, mut movement, dimensions) =
                    query.get_mut(sim.entity).unwrap();

                if physics.horizontal_collision {
                    // if the simulated move made us hit a wall then it's bad
                    break;
                }
                if physics.velocity.y < -0.7 && !physics.is_in_water() {
                    break;
                }

                (next_node.movement.data.execute)(ExecuteCtx {
                    entity: sim.entity,
                    target: next_node.movement.target,
                    start: simulating_to_block,
                    position: **position,
                    physics,
                    is_currently_mining: mining.is_some(),
                    // don't modify the world from the simulation
                    can_mine: false,
                    world: sim.world.clone(),
                    menu: &inventory.inventory_menu,
                    movement: &mut movement,
                    // nothing is mined, so nothing waits for the aim
                    aim: Aim::new(dimensions, None, None),
                    progress: &mut ExecutionProgress::default(),

                    commands: &mut commands,
                    look_at_events: &mut look_at_events,
                    sprint_events: &mut sprint_events,
                    walk_events: &mut walk_events,
                    jump_events: &mut jump_events,
                    start_mining_events: &mut start_mining_events,
                });
                followup.apply(sim.app.world_mut());
            }

            sim.tick();

            if (next_node.movement.data.is_reached)(IsReachedCtx {
                target: next_node.movement.target,
                start: simulating_to_block,
                position: sim.position(),
                physics: &sim.physics(),
            }) {
                followup_success = true;
                break;
            }
        }

        if !followup_success {
            debug!("followup failed");
            success = false;
        }
    }

    SimulationResult {
        success,
        ticks: total_ticks,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use azalea_core::position::{ChunkPos, Vec3};
    use azalea_registry::builtin::BlockKind;
    use azalea_world::{Chunk, ChunkStorage, PartialChunkStorage};
    use bevy_ecs::system::RunSystemOnce;

    use super::*;
    use crate::pathfinder::{
        astar,
        moves::{MoveData, default_is_reached},
    };

    /// On land, the candidates with a jump distance of 0 were all skipped,
    /// and the one that doesn't jump has no other: a bot on land was never
    /// simulated sprinting without a jump.
    #[test]
    fn a_sprint_without_a_jump_is_tried_on_land() {
        let sprint = Candidate {
            jumping: false,
            jump_until_target_distance: 0.,
            jump_after_start_distance: 0.,
            sprinting: true,
        };
        for nodes_ahead in [0, 1, 5, 20] {
            let on_land = candidates(false, nodes_ahead);
            assert_eq!(
                on_land
                    .iter()
                    .filter(|&&candidate| candidate == sprint)
                    .count(),
                1
            );
            // a jump on land is let go before the target
            assert!(
                on_land.iter().all(
                    |candidate| !candidate.jumping || candidate.jump_until_target_distance > 0.
                )
            );
            assert_eq!(on_land.len(), 5, "{on_land:?}");

            // in water: swimming up or not, all the way
            let in_water = candidates(true, nodes_ahead);
            assert_eq!(
                in_water,
                [
                    Candidate {
                        jumping: true,
                        ..sprint
                    },
                    sprint
                ]
            );
        }
    }

    #[derive(Resource)]
    struct BuiltOnce;

    /// A new `App` was built, and the world's chunk map copied, every time a
    /// bot needed a stretch simulated.
    #[test]
    fn the_simulator_is_built_once_and_follows_the_chunks_of_the_world() {
        let stone = BlockKind::Stone.into();
        let mut partial = PartialChunkStorage::default();
        let mut chunks = ChunkStorage::default();
        partial.set(
            &ChunkPos { x: 0, z: 0 },
            Some(Chunk::default()),
            &mut chunks,
        );
        chunks.set_block_state(BlockPos::new(0, 70, 0), stone);
        let world = Arc::new(RwLock::new(World::from(chunks)));
        let player = SimulatedPlayerBundle::new(Vec3::new(0.5, 71., 0.5));

        let mut slot = None;
        let simulator = Simulator::with_chunks_of(&mut slot, &world, &player);
        simulator.sim.app.insert_resource(BuiltOnce);
        let seen = |slot: &Option<Simulator>, pos: BlockPos| {
            let simulator = slot.as_ref().unwrap();
            simulator.sim.world.read().chunks.get_block_state(pos)
        };
        assert_eq!(seen(&slot, BlockPos::new(0, 70, 0)), Some(stone));

        // a block that changes shows as it is: the chunks are shared
        world
            .read()
            .chunks
            .set_block_state(BlockPos::new(1, 70, 0), stone);
        assert_eq!(seen(&slot, BlockPos::new(1, 70, 0)), Some(stone));

        // a chunk that is loaded later is in the next use's copy
        let far = BlockPos::new(50, 70, 0);
        partial.set(
            &ChunkPos::from(far),
            Some(Chunk::default()),
            &mut world.write().chunks,
        );
        world.read().chunks.set_block_state(far, stone);
        assert_eq!(seen(&slot, far), None);
        Simulator::with_chunks_of(&mut slot, &world, &player);
        assert_eq!(seen(&slot, far), Some(stone));

        // another world: its chunks
        let mut other_partial = PartialChunkStorage::default();
        let mut other_chunks = ChunkStorage::default();
        other_partial.set(
            &ChunkPos { x: 0, z: 0 },
            Some(Chunk::default()),
            &mut other_chunks,
        );
        let other_world = Arc::new(RwLock::new(World::from(other_chunks)));
        Simulator::with_chunks_of(&mut slot, &other_world, &player);
        assert_eq!(
            seen(&slot, BlockPos::new(0, 70, 0)),
            Some(BlockKind::Air.into())
        );
        assert_eq!(seen(&slot, far), None);

        // all in the simulation that was built first
        let simulator = slot.as_ref().unwrap();
        assert!(simulator.sim.app.world().contains_resource::<BuiltOnce>());
    }

    /// A straight path south on a floor, about to be executed.
    fn path_south(len: i32) -> ExecutingPath {
        fn stand_still(_: ExecuteCtx) {}
        ExecutingPath {
            path: (1..=len)
                .map(|z| astar::Edge {
                    movement: astar::Movement {
                        target: BlockPos::new(0, 71, z),
                        data: MoveData {
                            execute: &stand_still,
                            is_reached: &default_is_reached,
                        },
                    },
                    cost: 1.,
                })
                .collect::<VecDeque<_>>(),
            queued_path: None,
            last_reached_node: BlockPos::new(0, 71, 0),
            ticks_since_last_node_reached: 0,
            is_path_partial: false,
        }
    }

    fn floor_south(len: i32) -> (PartialChunkStorage, ChunkStorage) {
        let mut partial = PartialChunkStorage::default();
        let mut chunks = ChunkStorage::default();
        for z in 0..=len {
            let pos = BlockPos::new(0, 70, z);
            if chunks.get(&ChunkPos::from(pos)).is_none() {
                partial.set(&ChunkPos::from(pos), Some(Chunk::default()), &mut chunks);
            }
            chunks.set_block_state(pos, BlockKind::Stone.into());
        }
        (partial, chunks)
    }

    /// Stretch after stretch is simulated in one simulation, for one world
    /// and then for another.
    #[test]
    fn stretches_are_simulated_in_the_simulator_that_is_kept() {
        let player = SimulatedPlayerBundle::new(Vec3::new(0.5, 71., 0.5));
        let mut slot = None;

        let (_partial, chunks) = floor_south(30);
        let world = Arc::new(RwLock::new(World::from(chunks)));
        let path = path_south(30);
        for _ in 0..2 {
            let simulator = Simulator::with_chunks_of(&mut slot, &world, &player);
            let state = run_simulations_in(simulator, &path, player.clone());
            let SimulatingPathState::Simulated(found) = state else {
                panic!("no way down a straight floor");
            };
            assert_eq!(found.target, BlockPos::new(0, 71, 21));
            assert!(found.sprinting);
        }

        // a world with a wall across the floor: nothing gets anywhere
        let (_partial, chunks) = floor_south(30);
        for y in 71..=73 {
            chunks.set_block_state(BlockPos::new(0, y, 1), BlockKind::Stone.into());
        }
        let walled = Arc::new(RwLock::new(World::from(chunks)));
        let simulator = Simulator::with_chunks_of(&mut slot, &walled, &player);
        let state = run_simulations_in(simulator, &path, player.clone());
        assert!(matches!(state, SimulatingPathState::Fail), "{state:?}");
    }

    /// The pitch was set to exactly 0 on every tick of a simulated stretch,
    /// whatever the bot was looking at.
    #[test]
    fn a_simulated_stretch_turns_the_bot_without_leveling_its_look() {
        let (_partial, chunks) = floor_south(30);
        let mut simulation =
            Simulation::new(chunks, SimulatedPlayerBundle::new(Vec3::new(0.5, 71., 0.5)));
        // the bot gets its pathfinder
        simulation.tick();
        let ecs = simulation.app.world_mut();
        ecs.entity_mut(simulation.entity).insert((
            ExecutingPath {
                // not the first tick of a node, which simulates again
                ticks_since_last_node_reached: 3,
                ..path_south(30)
            },
            SimulatingPathState::Simulated(SimulatingPathOpts {
                start: BlockPos::new(0, 71, 0),
                target: BlockPos::new(0, 71, 10),
                jumping: false,
                jump_until_target_distance: 0.,
                jump_after_start_distance: 0.,
                sprinting: true,
                y_rot: 90.,
            }),
            LookDirection::new(10., 37.5),
        ));

        ecs.run_system_once(tick_execute_path).unwrap();

        let look = simulation.component::<LookDirection>();
        // (a turn is rounded to steps of the mouse)
        assert!((look.y_rot() - 90.).abs() < 0.2, "{look:?}");
        assert_eq!(look.x_rot(), 37.5);
    }
}
