use std::f32::consts::SQRT_2;

use azalea_block::{BlockState, properties};
use azalea_client::{SprintDirection, WalkDirection};
use azalea_core::{
    direction::CardinalDirection,
    position::{BlockPos, Vec3},
};
use azalea_registry::builtin::BlockKind;

use super::{Edge, ExecuteCtx, IsReachedCtx, MoveData, MovesCtx, default_is_reached};
use crate::pathfinder::{
    astar, costs::*, moves::BARITONE_COMPAT, player_pos_to_block_pos, positions::RelBlockPos,
};

pub fn basic_move(ctx: &mut MovesCtx, node: RelBlockPos) {
    forward_move(ctx, node);
    ascend_move(ctx, node);
    descend_move(ctx, node);
    diagonal_move(ctx, node);
    downward_move(ctx, node);
    swim_vertical_move(ctx, node);
}

fn forward_move(ctx: &mut MovesCtx, pos: RelBlockPos) {
    let mut base_cost = SPRINT_ONE_BLOCK_COST;
    // it's for us cheaper to have the water cost be applied when leaving the
    // water rather than when entering
    let currently_in_water = ctx.world.is_block_water(pos);
    if currently_in_water {
        if BARITONE_COMPAT {
            base_cost = WALK_ONE_BLOCK_COST;
        } else {
            base_cost = WALK_ONE_IN_WATER_COST;
        }
    }

    for dir in CardinalDirection::iter() {
        let offset = RelBlockPos::new(dir.x(), 0, dir.z());

        let new_pos = pos + offset;

        let break_cost = if currently_in_water && ctx.world.is_block_water(new_pos) {
            // swimming on: the head is in the air, in water, or in a block
            // to break
            cost_for_head_in_water(ctx, new_pos.up(1))
        } else {
            // walking, or wading out of water that is one block deep onto
            // land at the same height
            ctx.world.cost_for_standing(new_pos, ctx.mining_cache)
        };
        if break_cost == f32::INFINITY {
            continue;
        }

        let cost = base_cost + break_cost;

        ctx.edges.push(Edge {
            movement: astar::Movement {
                target: new_pos,
                data: MoveData {
                    execute: &execute_forward_move,
                    is_reached: &default_is_reached,
                },
            },
            cost,
        })
    }
}

/// The cost of having the head at `pos` while swimming: a penalty in water
/// (the bot holds its breath there, so the surface is preferred), or else
/// the cost of breaking the block.
fn cost_for_head_in_water(ctx: &MovesCtx, pos: RelBlockPos) -> f32 {
    if ctx.world.is_block_water(pos) {
        SUBMERGED_PENALTY
    } else {
        ctx.world.cost_for_breaking_block(pos, ctx.mining_cache)
    }
}

/// Whether a swimmer's head fits at `pos`: in the air or in water.
fn is_head_room_in_water(ctx: &MovesCtx, pos: RelBlockPos) -> bool {
    ctx.world.is_block_passable(pos) || ctx.world.is_block_water(pos)
}

fn execute_forward_move(mut ctx: ExecuteCtx) {
    let center = ctx.target.center();
    ctx.jump_if_in_water();

    if ctx.mine_while_at_start(ctx.target.up(1)) {
        return;
    }
    if ctx.mine_while_at_start(ctx.target) {
        return;
    }

    ctx.look_at(center);
    ctx.sprint(SprintDirection::Forward);
}

fn ascend_move(ctx: &mut MovesCtx, pos: RelBlockPos) {
    // the block we're standing on must be solid (so we don't try to ascend from
    // a bottom slab to a normal block in a way that's not possible)

    let is_unusual_shape = !ctx.world.is_block_solid(pos.down(1));
    let mut stair_facing = None;

    if is_unusual_shape && !ctx.world.is_block_water(pos) {
        // this is potentially expensive but it's rare enough that it shouldn't
        // matter much
        let block_below = ctx.world.get_block_state(pos.down(1));

        if !is_low_block_to_jump_from(block_below) {
            let Some(found_stair_facing) = validate_stair_and_get_facing(block_below) else {
                // return if it's not a stair or it's not facing the right way
                // (like, if it's upside down or something)
                return;
            };

            stair_facing = Some(found_stair_facing);
        }
    }

    let break_cost_1 = ctx
        .world
        .cost_for_breaking_block(pos.up(2), ctx.mining_cache);
    if break_cost_1 == f32::INFINITY {
        return;
    }

    let base_cost =
        f32::max(WALK_ONE_BLOCK_COST, *JUMP_ONE_BLOCK_COST) + JUMP_PENALTY + break_cost_1;

    for dir in CardinalDirection::iter() {
        if let Some(stair_facing) = stair_facing
            && Some(stair_facing) != facing_toward(dir.x().into(), dir.z().into())
        {
            continue;
        }

        let offset = RelBlockPos::new(dir.x(), 1, dir.z());

        let break_cost_2 = ctx.world.cost_for_standing(pos + offset, ctx.mining_cache);
        if break_cost_2 == f32::INFINITY {
            continue;
        }

        let cost = base_cost + break_cost_2;

        ctx.edges.push(Edge {
            movement: astar::Movement {
                target: pos + offset,
                data: MoveData {
                    execute: &execute_ascend_move,
                    is_reached: &ascend_is_reached,
                },
            },
            cost,
        })
    }
}
fn execute_ascend_move(mut ctx: ExecuteCtx) {
    let ExecuteCtx {
        target,
        start,
        position,
        physics,
        ..
    } = ctx;

    ctx.jump_if_in_water();

    if ctx.mine_while_at_start(start.up(2)) {
        return;
    }
    if ctx.mine_while_at_start(target) {
        return;
    }
    if ctx.mine_while_at_start(target.up(1)) {
        return;
    }

    let target_center = target.center();

    ctx.look_at(target_center);
    ctx.walk(WalkDirection::Forward);

    // these checks are to make sure we don't fall if our velocity is too high
    // in the wrong direction

    let x_axis = target.x - start.x; // -1, 0, or 1
    let z_axis = target.z - start.z; // -1, 0, or 1

    let x_axis_abs = x_axis.abs(); // either 0 or 1
    let z_axis_abs = z_axis.abs(); // either 0 or 1

    let (flat_distance_to_next, side_distance) = distances_to_target(start, target, position);

    let lateral_motion =
        x_axis_abs as f64 * physics.velocity.z + z_axis_abs as f64 * physics.velocity.x;
    if lateral_motion.abs() > 0.1 {
        return;
    }

    if flat_distance_to_next > 1.2 || side_distance > 0.2 {
        return;
    }

    // if the target block is a stair that's facing in the direction we're
    // going, we shouldn't jump
    let block_below_target = ctx.get_block_state(target.down(1));
    if let Some(stair_facing) = validate_stair_and_get_facing(block_below_target)
        && Some(stair_facing) == facing_toward(x_axis, z_axis)
    {
        return;
    }

    if player_pos_to_block_pos(position) == start {
        // only jump if the target is more than 0.5 blocks above us
        if target.y as f64 - position.y > 0.5 {
            ctx.jump();
        }
    }
}
/// How far `position` is from the middle of `target`, for a move of one
/// block along x or z from `start`: along the move (positive before the
/// target, whichever way the move goes), and to its side.
fn distances_to_target(start: BlockPos, target: BlockPos, position: Vec3) -> (f64, f64) {
    let x_axis = (target.x - start.x) as f64;
    let z_axis = (target.z - start.z) as f64;
    let to_center = target.center() - position;

    // (The distance along was multiplied by the absolute axes, which made it
    // negative going west or north: the check that holds a jump back until
    // the bot is near never held there.)
    let along = x_axis * to_center.x + z_axis * to_center.z;
    let to_side = z_axis.abs() * to_center.x.abs() + x_axis.abs() * to_center.z.abs();
    (along, to_side)
}

#[must_use]
pub fn ascend_is_reached(
    IsReachedCtx {
        position, target, ..
    }: IsReachedCtx,
) -> bool {
    let block_pos = BlockPos::from(position);
    if block_pos == target {
        return true;
    }
    // On the step of a stair or on a slab under the target: at least half a
    // block up in the block below it. A bot whose feet are on the floor of
    // that block is a whole block under the target (walking beneath a
    // staircase that the path climbs later), which used to count as reached
    // and skipped the path ahead.
    block_pos == target.down(1) && position.y - block_pos.y as f64 >= 0.5
}

/// The side that a stair rises toward, if `block_state` is a stair on the
/// floor that a bot can walk up from the opposite side.
///
/// A trapdoor has a half and a facing too, so the shape is what tells a
/// stair. An outer corner rises over a quarter of the block only, which
/// isn't walked up like a stair.
fn validate_stair_and_get_facing(block_state: BlockState) -> Option<properties::FacingCardinal> {
    let top_bottom = block_state.property::<properties::TopBottom>();
    if top_bottom != Some(properties::TopBottom::Bottom) {
        return None;
    }
    if !matches!(
        block_state.property::<properties::StairShape>()?,
        properties::StairShape::Straight
            | properties::StairShape::InnerLeft
            | properties::StairShape::InnerRight
    ) {
        return None;
    }

    block_state.property::<properties::FacingCardinal>()
}

/// The facing of a stair that rises toward a move of one block along x or z
/// (north is -z).
fn facing_toward(x: i32, z: i32) -> Option<properties::FacingCardinal> {
    match (x, z) {
        (0, -1) => Some(properties::FacingCardinal::North),
        (1, 0) => Some(properties::FacingCardinal::East),
        (0, 1) => Some(properties::FacingCardinal::South),
        (-1, 0) => Some(properties::FacingCardinal::West),
        _ => None,
    }
}

/// Whether a jump from this block reaches a block up, though the block isn't
/// a full block high (which is what the pathfinder calls solid). Honey is as
/// low but halves the jump.
fn is_low_block_to_jump_from(block_state: BlockState) -> bool {
    matches!(
        BlockKind::from(block_state),
        BlockKind::SoulSand | BlockKind::Mud
    )
}

fn descend_move(ctx: &mut MovesCtx, pos: RelBlockPos) {
    for dir in CardinalDirection::iter() {
        let dir_delta = RelBlockPos::new(dir.x(), 0, dir.z());
        let new_horizontal_position = pos + dir_delta;

        let break_cost_1 = ctx
            .world
            .cost_for_passing(new_horizontal_position, ctx.mining_cache);
        if break_cost_1 == f32::INFINITY {
            continue;
        }

        let mut fall_distance = ctx.world.fall_distance(new_horizontal_position);
        if fall_distance as usize >= FALL_N_BLOCKS_COST.len() - 2 {
            // into the void (`u32::MAX`), or further than there are costs
            // for (the fall can get two blocks longer below)
            continue;
        }

        // Water under the fall: the bot ends in it, a block further down
        // than the air it falls through, from any height (water takes the
        // whole fall). It was only looked for right under the edge.
        let into_water = ctx
            .world
            .is_block_water(new_horizontal_position.down(fall_distance as i32 + 1));
        if into_water {
            fall_distance += 1;
        } else if fall_distance == 0 || fall_distance > 3 {
            continue;
        }

        let new_position = new_horizontal_position.down(fall_distance as i32);

        // only mine if we're descending 1 block
        let mut break_cost_2;
        if into_water {
            break_cost_2 = ctx
                .world
                .cost_for_breaking_block(new_position.up(1), ctx.mining_cache);
            if break_cost_2 == f32::INFINITY {
                continue;
            }
            break_cost_2 += ENTER_WATER_PENALTY;
        } else if fall_distance == 1 {
            break_cost_2 = ctx.world.cost_for_standing(new_position, ctx.mining_cache);
            if break_cost_2 == f32::INFINITY {
                continue;
            }
        } else {
            // check whether we can stand on the target position
            if !ctx.world.is_standable(new_position) {
                continue;
            }
            break_cost_2 = 0.;
        }

        if BARITONE_COMPAT && fall_distance > 1 {
            fall_distance += 1;
        }

        let cost = WALK_OFF_BLOCK_COST
            + f32::max(
                *FALL_N_BLOCKS_COST
                    .get(fall_distance as usize)
                    .expect("already checked bounds on fall distance"),
                CENTER_AFTER_FALL_COST,
            )
            + break_cost_1
            + break_cost_2;

        ctx.edges.push(Edge {
            movement: astar::Movement {
                target: new_position,
                data: MoveData {
                    execute: &execute_descend_move,
                    is_reached: &descend_is_reached,
                },
            },
            cost,
        })
    }
}
pub fn execute_descend_move(mut ctx: ExecuteCtx) {
    let ExecuteCtx {
        target,
        start,
        position,
        ..
    } = ctx;

    for i in (0..=(start.y - target.y + 1)).rev() {
        if ctx.mine_while_at_start(target.up(i)) {
            return;
        }
    }

    // after a fall into water, come back up to the block that the fall
    // ends in
    ctx.jump_if_in_water();

    let start_center = start.center();
    let center = target.center();

    let horizontal_distance_from_target = (center - position).horizontal_distance_squared().sqrt();
    let horizontal_distance_from_start = (start.center() - position)
        .horizontal_distance_squared()
        .sqrt();

    let dest_ahead = Vec3::new(
        start_center.x + (center.x - start_center.x) * 1.5,
        center.y,
        start_center.z + (center.z - start_center.z) * 1.5,
    );

    if (BlockPos::from(position).horizontal_distance_squared_to(target) > 0.)
        || horizontal_distance_from_target > 0.25
    {
        if horizontal_distance_from_start < 1.25 {
            // this basically just exists to avoid doing spins while we're
            // falling
            ctx.look_at(dest_ahead);
            ctx.walk(WalkDirection::Forward);
        } else {
            ctx.look_at(center);
            ctx.walk(WalkDirection::Forward);
        }
    } else {
        ctx.walk(WalkDirection::None);
    }
}
#[must_use]
pub fn descend_is_reached(
    IsReachedCtx {
        target,
        start,
        position,
        physics,
        ..
    }: IsReachedCtx,
) -> bool {
    // one block past the target, for a bot that overshoots it. (This was
    // twice the way from the start, which is the same for a descent of one
    // block across and two blocks too far for one of two.)
    let dest_ahead = BlockPos::new(
        target.x + (target.x - start.x).signum(),
        target.y,
        target.z + (target.z - start.z).signum(),
    );

    if player_pos_to_block_pos(position) == target
        || player_pos_to_block_pos(position) == dest_ahead
    {
        if (position.y - target.y as f64) < 0.5 {
            return true;
        }
    } else if player_pos_to_block_pos(position).up(1) == target && physics.on_ground() {
        return true;
    }
    false
}

fn diagonal_move(ctx: &mut MovesCtx, pos: RelBlockPos) {
    let mut base_cost = SPRINT_ONE_BLOCK_COST;

    let currently_in_water = ctx.world.is_block_water(pos);
    if currently_in_water {
        if BARITONE_COMPAT {
            base_cost = WALK_ONE_BLOCK_COST;
        } else {
            base_cost = WALK_ONE_IN_WATER_COST;
        }
    }

    // add 0.001 as a tie-breaker to avoid unnecessarily going diagonal
    base_cost = base_cost.mul_add(SQRT_2, 0.001);

    for dir in CardinalDirection::iter() {
        let right = dir.right();
        let offset = RelBlockPos::new(dir.x() + right.x(), 0, dir.z() + right.z());
        let left_pos = RelBlockPos::new(pos.x + dir.x(), pos.y, pos.z + dir.z());
        let right_pos = RelBlockPos::new(pos.x + right.x(), pos.y, pos.z + right.z());

        let mut cost = base_cost;

        let left_passable;
        let right_passable;

        if currently_in_water {
            left_passable =
                ctx.world.is_block_water(left_pos) && is_head_room_in_water(ctx, left_pos.up(1));
            if !left_passable {
                // don't bother hugging corners while in water
                continue;
            }
            right_passable =
                ctx.world.is_block_water(right_pos) && is_head_room_in_water(ctx, right_pos.up(1));
            if !right_passable {
                continue;
            }
        } else {
            left_passable = ctx.world.is_passable(left_pos);
            right_passable = ctx.world.is_passable(right_pos);
            if !left_passable && !right_passable {
                continue;
            }
            // The bot cuts the corner of both sides. A side that it can't
            // pass through has to be a wall to slide along: not lava, fire,
            // a cactus, a berry bush or powder snow (which it would touch or
            // sink into), and not a fence, a wall or another block that
            // isn't a full one (which it catches on).
            if (!left_passable && !is_wall_or_open(ctx, left_pos))
                || (!right_passable && !is_wall_or_open(ctx, right_pos))
            {
                continue;
            }
        }

        let new_position = pos + offset;
        if currently_in_water {
            if !ctx.world.is_block_water(new_position)
                || !is_head_room_in_water(ctx, new_position.up(1))
            {
                continue;
            }
            if ctx.world.is_block_water(new_position.up(1)) {
                cost += SUBMERGED_PENALTY;
            }
        } else if !ctx.world.is_standable(new_position) {
            continue;
        }

        if !left_passable || !right_passable {
            if !BARITONE_COMPAT {
                // add a bit of cost because it'll probably be hugging a wall
                // here
                cost += WALK_ONE_BLOCK_COST / 2.;
            } else {
                cost = WALK_ONE_BLOCK_COST * (SQRT_2 - 0.001) * SQRT_2;
            }
        }

        ctx.edges.push(Edge {
            movement: astar::Movement {
                target: new_position,
                data: MoveData {
                    execute: &execute_diagonal_move,
                    is_reached: &default_is_reached,
                },
            },
            cost,
        })
    }
}
/// Whether each of the two blocks of the column at `pos` (feet and head) is
/// either open or a full block: a side that a diagonal move can go along.
fn is_wall_or_open(ctx: &MovesCtx, pos: RelBlockPos) -> bool {
    [pos, pos.up(1)]
        .into_iter()
        .all(|block| ctx.world.is_block_passable(block) || ctx.world.is_block_solid(block))
}

fn execute_diagonal_move(mut ctx: ExecuteCtx) {
    let target_center = ctx.target.center();

    ctx.jump_if_in_water();

    ctx.look_at(target_center);
    ctx.sprint(SprintDirection::Forward);
}

/// Go directly down, usually by mining.
fn downward_move(ctx: &mut MovesCtx, pos: RelBlockPos) {
    // make sure we land on a solid block after breaking the one below us
    if !ctx.world.is_block_solid(pos.down(2)) {
        return;
    }

    let break_cost = ctx
        .world
        .cost_for_breaking_block(pos.down(1), ctx.mining_cache);
    if break_cost == f32::INFINITY {
        return;
    }

    let cost = FALL_N_BLOCKS_COST[1] + break_cost;

    ctx.edges.push(Edge {
        movement: astar::Movement {
            target: pos.down(1),
            data: MoveData {
                execute: &execute_downward_move,
                is_reached: &default_is_reached,
            },
        },
        cost,
    })
}
fn execute_downward_move(mut ctx: ExecuteCtx) {
    let ExecuteCtx {
        target, position, ..
    } = ctx;

    let target_center = target.center();

    let horizontal_distance_from_target = (target_center - position)
        .horizontal_distance_squared()
        .sqrt();

    if horizontal_distance_from_target > 0.25 {
        ctx.look_at(target_center);
        ctx.walk(WalkDirection::Forward);
    } else if ctx.mine_while_at_start(target) {
        // it stands still to mine, or walks back to the middle of the start
        // first. (A stop here used to cancel that walk, and a bot that
        // wasn't in the middle stood there forever.)
    } else if BlockPos::from(position) != target {
        ctx.look_at(target_center);
        ctx.walk(WalkDirection::Forward);
    } else {
        ctx.walk(WalkDirection::None);
    }
}

/// Swim straight up or down, from water to water.
fn swim_vertical_move(ctx: &mut MovesCtx, pos: RelBlockPos) {
    if !ctx.world.is_block_water(pos) {
        return;
    }

    // up: the feet go where the head was, and the head needs room above it
    let above = pos.up(1);
    if ctx.world.is_block_water(above) && is_head_room_in_water(ctx, above.up(1)) {
        let mut cost = WALK_ONE_IN_WATER_COST;
        if ctx.world.is_block_water(above.up(1)) {
            cost += SUBMERGED_PENALTY;
        }
        ctx.edges.push(Edge {
            movement: astar::Movement {
                target: above,
                data: MoveData {
                    execute: &execute_swim_vertical_move,
                    is_reached: &default_is_reached,
                },
            },
            cost,
        });
    }

    // down: the head ends where the feet were, in water
    let below = pos.down(1);
    if ctx.world.is_block_water(below) {
        ctx.edges.push(Edge {
            movement: astar::Movement {
                target: below,
                data: MoveData {
                    execute: &execute_swim_vertical_move,
                    is_reached: &default_is_reached,
                },
            },
            cost: WALK_ONE_IN_WATER_COST + SUBMERGED_PENALTY,
        });
    }
}
fn execute_swim_vertical_move(mut ctx: ExecuteCtx) {
    let target_center = ctx.target.center();

    // rise by holding jump, sink by letting go
    ctx.jump_if_in_water();

    let horizontal_distance_from_target = (target_center - ctx.position)
        .horizontal_distance_squared()
        .sqrt();
    if horizontal_distance_from_target > 0.25 {
        // stay in the column
        ctx.look_at(target_center);
        ctx.walk(WalkDirection::Forward);
    } else {
        ctx.walk(WalkDirection::None);
    }
}

#[cfg(test)]
mod tests {
    use azalea_block::blocks;
    use azalea_entity::{Physics, dimensions::EntityDimensions};
    use azalea_registry::builtin::EntityKind;

    use super::*;

    fn physics_at(position: Vec3, on_ground: bool) -> Physics {
        let mut physics = Physics::new(&EntityDimensions::from(EntityKind::Player), position);
        physics.set_on_ground(on_ground);
        physics
    }

    /// A path that passes under a staircase and climbs it later has a node
    /// right over the bot's head. The ascent to it counted as reached from
    /// the floor of the block under it, and the nodes between were skipped.
    #[test]
    fn an_ascent_is_not_reached_from_the_floor_under_its_target() {
        let target = BlockPos::new(0, 71, 0);
        let reached = |position: Vec3| {
            ascend_is_reached(IsReachedCtx {
                target,
                start: BlockPos::new(0, 70, 1),
                position,
                physics: &physics_at(position, true),
            })
        };
        // in the target
        assert!(reached(Vec3::new(0.5, 71., 0.5)));
        // on the step of a stair or on a slab under it
        assert!(reached(Vec3::new(0.5, 70.5, 0.5)));
        // on the floor a block under it, or below a low step
        assert!(!reached(Vec3::new(0.5, 70., 0.5)));
        assert!(!reached(Vec3::new(0.5, 70.4375, 0.5)));
        // somewhere else
        assert!(!reached(Vec3::new(0.5, 71., 1.5)));
    }

    /// The block past the target, for a bot that overshoots, was taken from
    /// twice the way from the start: for the descent across two blocks that
    /// is two blocks past the target, and the block next to it was missed.
    #[test]
    fn a_descent_is_reached_one_block_past_its_target() {
        let reached = |start: BlockPos, target: BlockPos, x: f64| {
            let position = Vec3::new(x, target.y as f64, 0.5);
            descend_is_reached(IsReachedCtx {
                target,
                start,
                position,
                physics: &physics_at(position, true),
            })
        };
        // one across: at the target and a block past it
        let (start, target) = (BlockPos::new(0, 71, 0), BlockPos::new(1, 70, 0));
        assert!(reached(start, target, 1.5));
        assert!(reached(start, target, 2.5));
        assert!(!reached(start, target, 3.5));
        // two across (the descent over a gap): the same
        let target = BlockPos::new(2, 70, 0);
        assert!(reached(start, target, 2.5));
        assert!(reached(start, target, 3.5));
        assert!(!reached(start, target, 4.5));
        assert!(!reached(start, target, 1.5));
        // and going west
        let target = BlockPos::new(-2, 70, 0);
        assert!(reached(start, target, -1.5));
        assert!(reached(start, target, -2.5));
        assert!(!reached(start, target, -3.5));
    }

    /// The distance along the move was negative going west or north, so the
    /// check that holds the jump back until the bot is near never held.
    #[test]
    fn the_distance_to_an_ascent_is_positive_before_it_in_every_direction() {
        let start = BlockPos::new(5, 70, 5);
        for (x, z) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            let target = BlockPos::new(5 + x, 71, 5 + z);
            // at the middle of the start, a block before the target
            let (along, to_side) = distances_to_target(start, target, start.center());
            assert_eq!((along, to_side), (1., 0.), "({x}, {z})");
            // a block further back and 0.3 to the side
            let back = start.center() - Vec3::new(x as f64, 0., z as f64)
                + Vec3::new(z as f64 * 0.3, 0., x as f64 * 0.3);
            let (along, to_side) = distances_to_target(start, target, back);
            assert!((along - 2.).abs() < 1e-9, "({x}, {z}): {along}");
            assert!((to_side - 0.3).abs() < 1e-9, "({x}, {z}): {to_side}");
            // past the middle of the target
            let (along, _) = distances_to_target(start, target, target.center() * 2. - back);
            assert!(along < 0., "({x}, {z}): {along}");
        }
    }

    #[test]
    fn a_stair_faces_the_way_it_rises() {
        use properties::{FacingCardinal, StairShape, TopBottom};

        // north is -z, south is +z
        assert_eq!(facing_toward(0, -1), Some(FacingCardinal::North));
        assert_eq!(facing_toward(0, 1), Some(FacingCardinal::South));
        assert_eq!(facing_toward(1, 0), Some(FacingCardinal::East));
        assert_eq!(facing_toward(-1, 0), Some(FacingCardinal::West));
        assert_eq!(facing_toward(1, 1), None);
        assert_eq!(facing_toward(0, 0), None);

        let stair = |half, shape| -> BlockState {
            blocks::OakStairs {
                facing: FacingCardinal::East,
                half,
                shape,
                waterlogged: false,
            }
            .into()
        };
        assert_eq!(
            validate_stair_and_get_facing(stair(TopBottom::Bottom, StairShape::Straight)),
            Some(FacingCardinal::East)
        );
        assert_eq!(
            validate_stair_and_get_facing(stair(TopBottom::Bottom, StairShape::InnerLeft)),
            Some(FacingCardinal::East)
        );
        // upside down, or the outer corner of a staircase
        assert_eq!(
            validate_stair_and_get_facing(stair(TopBottom::Top, StairShape::Straight)),
            None
        );
        assert_eq!(
            validate_stair_and_get_facing(stair(TopBottom::Bottom, StairShape::OuterRight)),
            None
        );
        // not a stair, though it has a half and a facing
        let trapdoor = blocks::OakTrapdoor {
            facing: FacingCardinal::East,
            half: TopBottom::Bottom,
            open: false,
            powered: false,
            waterlogged: false,
        };
        assert_eq!(validate_stair_and_get_facing(trapdoor.into()), None);
        assert_eq!(validate_stair_and_get_facing(BlockKind::Stone.into()), None);
    }
}
