pub mod patching;
pub mod simulation;

use std::{cmp, time::Duration};

use azalea_block::BlockState;
use azalea_client::{
    StartSprintEvent, StartWalkEvent,
    interact::pick::HitResultComponent,
    local_player::WorldHolder,
    mining::{Mining, MiningSystems, StartMiningBlockEvent, StopMiningBlockEvent},
    movement::LastSentLookDirection,
};
use azalea_core::{
    position::{BlockPos, Vec3},
    tick::GameTick,
};
use azalea_entity::{Physics, Position, dimensions::EntityDimensions, inventory::Inventory};
use azalea_physics::{
    PhysicsSystems, client_movement::ClientMovementState, get_block_pos_below_that_affects_movement,
};
use azalea_world::{WorldName, Worlds};
use bevy_app::{App, Plugin};
use bevy_ecs::prelude::*;
use tracing::{debug, info, trace, warn};

use crate::{
    bot::{JumpEvent, LookAtEvent},
    ecs::{
        entity::Entity,
        query::Without,
        system::{Commands, Query, Res},
    },
    pathfinder::{
        ExecutingPath, GotoEvent, Pathfinder, PathfinderSystems,
        astar::PathfinderTimeout,
        custom_state::CustomPathfinderState,
        debug::debug_render_path_with_particles,
        execute::simulation::SimulatingPathState,
        moves::{Aim, ExecuteCtx, IsReachedCtx},
        player_pos_to_block_pos, release_walk,
    },
};

/// What the execution of a path keeps count of, for the checks that end
/// something that would otherwise go on forever.
///
/// It's required by [`ExecutingPath`], and stays on the entity between paths.
#[derive(Component, Debug, Default)]
pub struct ExecutionProgress {
    mining: Option<MiningAttempt>,
    /// Whether a longer path was already asked for because the path being
    /// executed nears its end. Cleared when a queued path replaces it.
    recalculated_near_end: bool,
}

/// The blocks that the bot has tried to break from one node, and for how
/// long.
#[derive(Debug)]
struct MiningAttempt {
    from_node: BlockPos,
    /// Every block tried from the node. The last is the one being tried.
    blocks: Vec<BlockPos>,
    ticks: u32,
    /// The sum of what each of `blocks` may take.
    allowed_ticks: u32,
}

impl ExecutionProgress {
    /// The bot spends this tick on breaking `block` from `from_node`, which
    /// may take `allowed_ticks`.
    ///
    /// The ticks of a node are counted together, and a block adds its
    /// allowance once: a block that the server puts back (a protected one)
    /// is tried again and again, with other blocks of the move in between,
    /// and none of that may start the count over.
    pub(crate) fn note_mining_attempt(
        &mut self,
        from_node: BlockPos,
        block: BlockPos,
        allowed_ticks: u32,
    ) {
        let attempt = match &mut self.mining {
            Some(attempt) if attempt.from_node == from_node => attempt,
            _ => self.mining.insert(MiningAttempt {
                from_node,
                blocks: Vec::new(),
                ticks: 0,
                allowed_ticks: 0,
            }),
        };
        attempt.ticks = attempt.ticks.saturating_add(1);
        if let Some(index) = attempt.blocks.iter().position(|&tried| tried == block) {
            // keep the block being tried last
            let last = attempt.blocks.len() - 1;
            attempt.blocks.swap(index, last);
        } else {
            attempt.blocks.push(block);
            attempt.allowed_ticks = attempt.allowed_ticks.saturating_add(allowed_ticks);
        }
    }

    /// The block that the bot is trying to break, if the blocks of its node
    /// have taken longer than they may.
    pub(crate) fn stalled_mining_block(&self) -> Option<BlockPos> {
        let attempt = self.mining.as_ref()?;
        if attempt.ticks <= attempt.allowed_ticks {
            return None;
        }
        attempt.blocks.last().copied()
    }
}

pub struct DefaultPathfinderExecutionPlugin;
impl Plugin for DefaultPathfinderExecutionPlugin {
    fn build(&self, _app: &mut App) {}

    fn finish(&self, app: &mut App) {
        if app.is_plugin_added::<simulation::SimulationPathfinderExecutionPlugin>() {
            info!("pathfinder simulation executor plugin is enabled, disabling default executor.");
            return;
        }

        app.add_systems(
            GameTick,
            (
                timeout_movement,
                patching::check_for_path_obstruction,
                check_node_reached,
                tick_execute_path,
                recalculate_near_end_of_path,
                recalculate_if_has_goal_but_no_path,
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

#[allow(clippy::type_complexity)]
pub fn tick_execute_path(
    mut commands: Commands,
    mut query: Query<(
        Entity,
        &Pathfinder,
        &mut ExecutingPath,
        &mut ExecutionProgress,
        &Position,
        &Physics,
        &mut ClientMovementState,
        Option<&Mining>,
        &WorldHolder,
        &Inventory,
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
        position,
        physics,
        mut movement,
        mining,
        world_holder,
        inventory,
        (dimensions, sent_look_direction, hit_result),
    ) in &mut query
    {
        executing_path.ticks_since_last_node_reached += 1;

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
                movement: &mut movement,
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
}

/// Whether the moves of the path being executed may break blocks: what the
/// goto that planned it allowed. (A path planned without mining has no block
/// to break, but a block can land on it later.) A stop clears the options
/// while the last move ends; that move may still break what it was planned
/// to.
pub(crate) fn can_mine(pathfinder: &Pathfinder) -> bool {
    pathfinder
        .opts
        .as_ref()
        .is_none_or(|opts| opts.allow_mining)
}

pub fn check_node_reached(
    mut query: Query<(
        Entity,
        &mut Pathfinder,
        &mut ExecutingPath,
        &mut ExecutionProgress,
        &Position,
        &Physics,
        &WorldName,
    )>,
    mut walk_events: MessageWriter<StartWalkEvent>,
    mut movement: Query<&mut ClientMovementState>,
    mut commands: Commands,
    worlds: Res<Worlds>,
) {
    for (entity, mut pathfinder, mut executing_path, mut progress, position, physics, world_name) in
        &mut query
    {
        let Some(world) = worlds.get(world_name) else {
            warn!("entity is pathfinding but not in a valid world");
            continue;
        };

        'skip: loop {
            // we check if the goal was reached *before* actually executing the
            // movement so we don't unnecessarily execute a movement when it
            // wasn't necessary

            // see if we already reached any future nodes and can skip ahead
            let mut reached = None;
            for i in (0..executing_path.path.len().min(60)).rev() {
                let movement = &executing_path.path[i].movement;
                let is_reached_ctx = IsReachedCtx {
                    target: movement.target,
                    // the node that this move starts from. (Every move was
                    // given the last node the bot reached, so a move further
                    // down the path that looks at its start, like a descent,
                    // could take another place for its target.)
                    start: match i.checked_sub(1) {
                        Some(previous) => executing_path.path[previous].movement.target,
                        None => executing_path.last_reached_node,
                    },
                    position: **position,
                    physics,
                };
                let extra_check = if i == executing_path.path.len() - 1
                    // only do the extra check if we don't have a new path immediately queued up
                    && executing_path.is_empty_queued_path()
                {
                    // be extra strict about the velocity and centering if we're
                    // on the last node so we don't fall off

                    let x_difference_from_center = position.x - (movement.target.x as f64 + 0.5);
                    let z_difference_from_center = position.z - (movement.target.z as f64 + 0.5);

                    let block_pos_below = get_block_pos_below_that_affects_movement(*position);

                    let block_below = {
                        let world = world.read();
                        world
                            .chunks
                            .get_block_state(block_pos_below)
                            .unwrap_or(BlockState::AIR)
                    };

                    // friction for normal blocks is 0.6, for ice it's 0.98
                    let block_friction = block_below.behavior().friction as f64;

                    // if the block has the default friction, this will multiply
                    // by 1 for blocks like ice, it'll multiply by a higher
                    // number
                    let scaled_velocity = physics.velocity * (0.4 / (1. - block_friction));

                    let x_predicted_offset = (x_difference_from_center + scaled_velocity.x).abs();
                    let z_predicted_offset = (z_difference_from_center + scaled_velocity.z).abs();

                    // this is to make sure we don't fall off immediately after
                    // finishing the path
                    (physics.on_ground() || physics.is_in_water())
                        && player_pos_to_block_pos(**position) == movement.target
                        // adding the delta like this isn't a perfect solution but it helps to make
                        // sure we don't keep going if our delta is high
                        && x_predicted_offset < 0.2
                        && z_predicted_offset < 0.2
                } else {
                    true
                };

                if (movement.data.is_reached)(is_reached_ctx) && extra_check {
                    reached = Some((i, movement.target));
                    break;
                }
            }

            if let Some((i, movement_target)) = reached {
                executing_path.path.drain(..=i).count();
                executing_path.last_reached_node = movement_target;
                executing_path.ticks_since_last_node_reached = 0;
                trace!("reached node {}", movement_target);

                if let Some(new_path) = executing_path.queued_path.take() {
                    debug!(
                        "swapped path to {:?}",
                        new_path.iter().take(10).collect::<Vec<_>>()
                    );
                    executing_path.path = new_path;
                    // a new path may be extended once as it nears its end
                    progress.recalculated_near_end = false;

                    if executing_path.path.is_empty() {
                        info!("the path we just swapped to was empty, so reached end of path");
                        release_walk(entity, &mut movement, &mut walk_events);
                        commands.entity(entity).remove::<ExecutingPath>();
                        break;
                    }

                    // run the function again since we just swapped
                    continue 'skip;
                }

                if executing_path.path.is_empty() {
                    debug!("pathfinder path is now empty");
                    release_walk(entity, &mut movement, &mut walk_events);
                    commands.entity(entity).remove::<ExecutingPath>();
                    if let Some(goal) = pathfinder.goal.clone()
                        && goal.success(movement_target)
                    {
                        info!("goal was reached!");
                        pathfinder.goal = None;
                        pathfinder.opts = None;
                        pathfinder.unbreakable.clear();
                    }
                }

                break;
            }
            break;
        }
    }
}

#[allow(clippy::type_complexity)]
pub fn timeout_movement(
    mut query: Query<(
        Entity,
        &mut Pathfinder,
        &mut ExecutingPath,
        &mut ExecutionProgress,
        &Position,
        Option<&Mining>,
        &WorldName,
        &Inventory,
        Option<&CustomPathfinderState>,
        Option<&mut SimulatingPathState>,
    )>,
    worlds: Res<Worlds>,
    mut walk_events: MessageWriter<StartWalkEvent>,
    mut stop_mining_events: MessageWriter<StopMiningBlockEvent>,
    mut movement: Query<&mut ClientMovementState>,
    mut commands: Commands,
) {
    for (
        entity,
        mut pathfinder,
        mut executing_path,
        mut progress,
        position,
        mining,
        world_name,
        inventory,
        custom_state,
        simulating_path_state,
    ) in &mut query
    {
        // with no goal (a stop waiting for the current move to end, or the
        // goal reached) there is nothing to patch toward: a move that times
        // out or goes off the path ends the path here. Patching used to
        // drop the stop's empty queued path and plan along the old path,
        // so a bot that couldn't move when it was stopped (frozen) walked
        // on afterwards.
        let stopping = pathfinder.goal.is_none() || pathfinder.opts.is_none();
        let mut give_up = |executing_path: &mut ExecutingPath| {
            debug!("pathfinder timeout with no goal, ending the path");
            executing_path.path.clear();
            executing_path.queued_path = None;
            release_walk(entity, &mut movement, &mut walk_events);
            commands.entity(entity).remove::<ExecutingPath>();
        };
        if !executing_path.path.is_empty() {
            let (start, end) = if let Some(s) = &simulating_path_state
                && let SimulatingPathState::Simulated(simulating_path_state) = &**s
            {
                (simulating_path_state.start, simulating_path_state.target)
            } else {
                (
                    executing_path.last_reached_node,
                    executing_path.path[0].movement.target,
                )
            };

            let (start, end) = (start.center_bottom(), end.center_bottom());
            // TODO: use an actual 2d point-line distance formula here instead
            // of the 3d one lol
            let xz_distance =
                point_line_distance_3d(&position.with_y(0.), &(start.with_y(0.), end.with_y(0.)));
            let y_distance = point_line_distance_1d(position.y, (start.y, end.y));

            let xz_tolerance = 3.;
            // longer moves have more y tolerance (in case we're climbing a hill
            // or smth in a single movement)
            let y_tolerance = start.horizontal_distance_to(end) / 2. + 1.5;

            if xz_distance > xz_tolerance || y_distance > y_tolerance {
                warn!(
                    "pathfinder went too far from path (xz_distance={xz_distance}/{xz_tolerance}, y_distance={y_distance}/{y_tolerance}, line is {start} to {end}, point at {}), trying to patch!",
                    **position
                );

                if let Some(mut simulating_path_state) = simulating_path_state {
                    // don't keep executing the simulation
                    *simulating_path_state = SimulatingPathState::Fail;
                }
                if stopping {
                    give_up(&mut executing_path);
                    continue;
                }

                patch_path_from_timeout(
                    entity,
                    &mut executing_path,
                    &mut pathfinder,
                    &worlds,
                    position,
                    world_name,
                    custom_state,
                    inventory,
                );
                continue;
            }
        }

        // A block that the bot has been at for longer than it may take is
        // given up: the server puts it back (a protected block), or nothing
        // of it can be seen. The planner then counts it as unbreakable.
        // (Mining used to hold the timeout below off for as long as it went
        // on, so the bot dug at such a block forever.)
        if let Some(block) = progress.stalled_mining_block() {
            warn!("pathfinder couldn't break {block} in time, giving the block up");
            progress.mining = None;
            stop_mining_events.write(StopMiningBlockEvent { entity });
            if stopping {
                give_up(&mut executing_path);
                continue;
            }
            pathfinder.give_up_block(block);
            if !executing_path.path.is_empty() {
                patch_path_from_timeout(
                    entity,
                    &mut executing_path,
                    &mut pathfinder,
                    &worlds,
                    position,
                    world_name,
                    custom_state,
                    inventory,
                );
            }
            continue;
        }

        // don't timeout if we're mining
        if let Some(mining) = mining {
            // also make sure we're close enough to the block that's being mined
            if mining.pos.distance_squared_to(position.into()) < 6_f64.powi(2) {
                // also reset the ticks_since_last_node_reached so we don't
                // timeout after we finish mining
                executing_path.ticks_since_last_node_reached = 0;
                continue;
            }
        }

        let mut timeout = 2 * 20;

        if simulating_path_state.is_some() {
            // longer timeout if we're following a simulated path from the other
            // execution engine
            timeout = 5 * 20;
        }

        if executing_path.ticks_since_last_node_reached > timeout
            && !pathfinder.is_calculating
            && !executing_path.path.is_empty()
        {
            if stopping {
                give_up(&mut executing_path);
                continue;
            }
            warn!("pathfinder timeout, trying to patch path");

            patch_path_from_timeout(
                entity,
                &mut executing_path,
                &mut pathfinder,
                &worlds,
                position,
                world_name,
                custom_state,
                inventory,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn patch_path_from_timeout(
    entity: Entity,
    executing_path: &mut ExecutingPath,
    pathfinder: &mut Pathfinder,
    worlds: &Worlds,
    position: &Position,
    world_name: &WorldName,
    custom_state: Option<&CustomPathfinderState>,
    inventory: &Inventory,
) {
    executing_path.queued_path = None;
    let cur_pos = player_pos_to_block_pos(**position);
    executing_path.last_reached_node = cur_pos;

    let world_lock = worlds
        .get(world_name)
        .expect("Entity tried to pathfind but the entity isn't in a valid world");
    let Some(opts) = pathfinder.opts.clone() else {
        warn!(
            "pathfinder was going to patch path because of timeout, but pathfinder.opts was None"
        );
        return;
    };

    let custom_state = custom_state.cloned().unwrap_or_default();

    // try to fix the path without recalculating everything.
    // (though, it'll still get fully recalculated by
    // `recalculate_near_end_of_path` if the new path is too short)
    patching::patch_path(
        0..=cmp::min(20, executing_path.path.len() - 1),
        executing_path,
        pathfinder,
        inventory,
        entity,
        world_lock,
        custom_state,
        opts,
    );
    // reset last_node_reached_at so we don't immediately try to patch again
    executing_path.ticks_since_last_node_reached = 0
}

/// A path that doesn't reach its goal is extended when it is down to this
/// many nodes, once, and then whenever it is down to its last few.
const EXTEND_PATH_AT_LEN: usize = 50;

pub fn recalculate_near_end_of_path(
    mut query: Query<(
        Entity,
        &mut Pathfinder,
        &ExecutingPath,
        &mut ExecutionProgress,
    )>,
    mut walk_events: MessageWriter<StartWalkEvent>,
    mut movement: Query<&mut ClientMovementState>,
    mut goto_events: MessageWriter<GotoEvent>,
    mut commands: Commands,
) {
    for (entity, mut pathfinder, executing_path, mut progress) in &mut query {
        let Some(opts) = pathfinder.opts.clone() else {
            continue;
        };

        // Start recalculating if the path ends soon. A path can skip nodes,
        // so "soon" is a length that it is at or under (it used to be a
        // length of exactly 50, which a skip jumps over), and
        // `recalculated_near_end` keeps it to once per path.
        let len = executing_path.path.len();
        let at_end = len < 5;
        let nears_end = len <= EXTEND_PATH_AT_LEN && !progress.recalculated_near_end;
        if !(at_end || nears_end)
            || pathfinder.is_calculating
            || !executing_path.is_path_partial
            // don't recalculate if we're already planning on switching to a different path
            || executing_path.queued_path.is_some()
        {
            continue;
        }

        let Some(goal) = pathfinder.goal.clone() else {
            if executing_path.path.is_empty() {
                // idk when this can happen but stop moving just in case
                release_walk(entity, &mut movement, &mut walk_events);
            }
            continue;
        };

        debug!("Recalculating path because it's empty or ends soon");

        let min_timeout = if at_end {
            PathfinderTimeout::Time(Duration::from_secs(1))
        } else {
            // we have quite some time until the node is reached,
            // soooo we might as well burn some cpu cycles to get a
            // good path
            PathfinderTimeout::Time(Duration::from_secs(5))
        };
        // the timeout is for this search only: the options that the goto was
        // given stay as they are
        goto_events.write(GotoEvent::recalculation(
            entity,
            goal,
            opts,
            Some(min_timeout),
        ));
        pathfinder.is_calculating = true;
        progress.recalculated_near_end = true;

        if executing_path.path.is_empty() {
            release_walk(entity, &mut movement, &mut walk_events);
            commands.entity(entity).remove::<ExecutingPath>();
        }
    }
}

pub fn recalculate_if_has_goal_but_no_path(
    mut query: Query<(Entity, &mut Pathfinder), Without<ExecutingPath>>,
    mut goto_events: MessageWriter<GotoEvent>,
) {
    for (entity, mut pathfinder) in &mut query {
        if pathfinder.goal.is_some()
            && !pathfinder.is_calculating
            && let Some(goal) = pathfinder.goal.as_ref().cloned()
            && let Some(opts) = pathfinder.opts.clone()
        {
            debug!("Recalculating path because it has a goal but no ExecutingPath");
            goto_events.write(GotoEvent::recalculation(entity, goal, opts, None));
            pathfinder.is_calculating = true;
        }
    }
}

// based on https://stackoverflow.com/a/36425155
/// Returns the distance of a point from a line.
///
/// This is used in the pathfinder for checking if the bot is too far from the
/// current path.
pub fn point_line_distance_3d(point: &Vec3, (start, end): &(Vec3, Vec3)) -> f64 {
    let start_to_end = end - start;
    let start_to_point = point - start;

    if start_to_point.dot(start_to_end) <= 0. {
        return start_to_point.length();
    }

    let end_to_point = point - end;
    if end_to_point.dot(start_to_end) >= 0. {
        return end_to_point.length();
    }

    start_to_end.cross(start_to_point).length() / start_to_end.length()
}
pub fn point_line_distance_1d(point: f64, (start, end): (f64, f64)) -> f64 {
    let min = start.min(end);
    let max = start.max(end);
    if point < min {
        min - point
    } else if point > max {
        point - max
    } else {
        0.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pathfinder::goto_event::PathfinderOpts;

    #[test]
    fn the_blocks_of_a_node_share_one_count_of_ticks() {
        let node = BlockPos::new(0, 70, 0);
        let (top, bottom) = (BlockPos::new(1, 71, 0), BlockPos::new(1, 70, 0));
        let mut progress = ExecutionProgress::default();
        assert_eq!(progress.stalled_mining_block(), None);

        // a block that may take 10 ticks
        for _ in 0..10 {
            progress.note_mining_attempt(node, top, 10);
            assert_eq!(progress.stalled_mining_block(), None);
        }
        progress.note_mining_attempt(node, top, 10);
        assert_eq!(progress.stalled_mining_block(), Some(top));

        // the next block of the move adds what it may take
        let mut progress = ExecutionProgress::default();
        for _ in 0..8 {
            progress.note_mining_attempt(node, top, 10);
        }
        for _ in 0..12 {
            progress.note_mining_attempt(node, bottom, 10);
            assert_eq!(progress.stalled_mining_block(), None);
        }
        // a block that came back adds nothing: the server put it back, and
        // going back and forth between the two never starts the count over
        progress.note_mining_attempt(node, top, 10);
        assert_eq!(progress.stalled_mining_block(), Some(top));
        progress.note_mining_attempt(node, bottom, 10);
        assert_eq!(progress.stalled_mining_block(), Some(bottom));

        // from another node the count starts again
        progress.note_mining_attempt(node.up(1), top, 10);
        assert_eq!(progress.stalled_mining_block(), None);
    }

    #[test]
    fn a_path_mines_if_its_goto_allowed_mining() {
        let with = |allow_mining: bool| Pathfinder {
            opts: Some(PathfinderOpts::new().allow_mining(allow_mining)),
            ..Default::default()
        };
        assert!(can_mine(&with(true)));
        assert!(!can_mine(&with(false)));
    }
}
