use azalea_block::fluid_state::{FluidKind, FluidState};
use azalea_core::{
    direction::Direction,
    position::{BlockPos, Vec3},
};
use azalea_entity::{
    FluidOnEyes, Frozen, HasClientLoaded, LocalEntity, Physics, PlayerAbilities, Position,
    metadata::{Sprinting, Swimming},
};
use azalea_registry::builtin::BlockKind;
use azalea_world::{World, WorldName, Worlds};
use bevy_ecs::prelude::*;

use crate::{
    chunk_window::{BlockSource, ChunkWindow},
    client_movement::ClientMovementState,
    collision::legacy_blocks_motion,
};

#[allow(clippy::type_complexity)]
pub fn update_in_water_state_and_do_fluid_pushing(
    mut query: Query<
        (&mut Physics, &WorldName, Option<&PlayerAbilities>),
        (With<LocalEntity>, With<HasClientLoaded>, Without<Frozen>),
    >,
    worlds: Res<Worlds>,
) {
    for (mut physics, world_name, abilities) in &mut query {
        let Some(world_lock) = worlds.get(world_name) else {
            continue;
        };
        let world = world_lock.read();

        // right now doing registries.dimension_type() clones the entire
        // registry which is very inefficient, so for now we're doing
        // this instead
        let is_ultrawarm = world
            .registries
            .dimension_type
            .get(world_name)
            .and_then(|i| i.ultrawarm)
            .unwrap_or_default();

        update_in_water_state_and_do_fluid_pushing_one(
            &mut physics,
            &world,
            is_ultrawarm,
            abilities.is_some_and(|a| a.flying),
        );
    }
}

/// Remember whether the eyes were in water before this tick looks again
/// (`Player.updateIsUnderwater`, at the start of `Player.tick`).
#[allow(clippy::type_complexity)]
pub fn update_was_underwater(
    mut query: Query<
        (&mut ClientMovementState, &FluidOnEyes),
        (With<LocalEntity>, With<HasClientLoaded>, Without<Frozen>),
    >,
) {
    for (mut movement, fluid_on_eyes) in &mut query {
        let underwater = **fluid_on_eyes == FluidKind::Water;
        if movement.was_underwater != underwater {
            movement.was_underwater = underwater;
        }
    }
}

/// `Player.updateSwimming` for the local players: the swimming flag follows
/// the sprint in water.
#[allow(clippy::type_complexity)]
pub fn update_swimming(
    mut query: Query<
        (
            &mut Swimming,
            &Sprinting,
            &Physics,
            &Position,
            &ClientMovementState,
            &WorldName,
            Option<&PlayerAbilities>,
        ),
        (With<LocalEntity>, With<HasClientLoaded>, Without<Frozen>),
    >,
    worlds: Res<Worlds>,
) {
    for (mut swimming, sprinting, physics, position, movement, world_name, abilities) in &mut query
    {
        let Some(world_lock) = worlds.get(world_name) else {
            continue;
        };
        let new_swimming = crate::player::update_swimming(&crate::player::SwimmingEnv {
            world: &world_lock.read(),
            position: **position,
            swimming: **swimming,
            sprinting: **sprinting,
            in_water: physics.is_in_water(),
            underwater: movement.was_underwater,
            flying: abilities.is_some_and(|a| a.flying),
        });
        if **swimming != new_swimming {
            **swimming = new_swimming;
        }
    }
}

/// The fluid part of `Entity.baseTick` for one player. A `flying` player
/// (`Player.isPushedByFluid`) is in the fluid but isn't pushed by its flow.
pub(crate) fn update_in_water_state_and_do_fluid_pushing_one(
    physics: &mut Physics,
    world: &World,
    is_ultrawarm: bool,
    flying: bool,
) {
    // reset the heights since they're going to be set in
    // update_in_water_state_and_do_water_current_pushing
    physics.water_fluid_height = 0.;
    physics.lava_fluid_height = 0.;

    let lava_push_factor = if is_ultrawarm {
        0.007
    } else {
        0.0023333333333333335
    };

    let water_touching =
        update_fluid_height_and_do_fluid_pushing(physics, world, lava_push_factor, !flying);

    if water_touching {
        physics.reset_fall_distance();
        physics.was_touching_water = true;
        physics.clear_fire();
    } else {
        physics.was_touching_water = false;
    }
}

fn update_fluid_height_and_do_fluid_pushing(
    physics: &mut Physics,
    world: &World,
    lava_push_factor: f64,
    pushed_by_fluid: bool,
) -> bool {
    let checking_liquids_aabb = physics.bounding_box.deflate_all(0.001);

    let min_x = checking_liquids_aabb.min.x.floor() as i32;
    let min_y = checking_liquids_aabb.min.y.floor() as i32;
    let min_z = checking_liquids_aabb.min.z.floor() as i32;

    let max_x = checking_liquids_aabb.max.x.ceil() as i32;
    let max_y = checking_liquids_aabb.max.y.ceil() as i32;
    let max_z = checking_liquids_aabb.max.z.ceil() as i32;

    #[derive(Default)]
    struct Acc {
        delta: Vec3,
        count: i32,
        min_height_touching: f64,
        touching: bool,
    }
    let mut water = Acc::default();
    let mut lava = Acc::default();

    // The loop reads the box's blocks and the block above each. The flow of
    // a fluid block reads the four blocks beside it, and the ones above and
    // below those. So every read is at most one block outside the box along
    // x and z, and all of them go through `blocks`, which holds the chunks'
    // read locks for the loop (see `chunk_window` for why none may go to the
    // world).
    let window = ChunkWindow::new(
        &world.chunks,
        BlockPos::new(min_x.saturating_sub(1), min_y, min_z.saturating_sub(1)),
        BlockPos::new(max_x, max_y, max_z),
    );
    let blocks = window.read(&world.chunks);

    for cur_x in min_x..max_x {
        for cur_y in min_y..max_y {
            for cur_z in min_z..max_z {
                let cur_pos = BlockPos::new(cur_x, cur_y, cur_z);
                let Some(fluid_at_cur_pos) = blocks.fluid_state(cur_pos) else {
                    continue;
                };
                let acc = match fluid_at_cur_pos.kind {
                    FluidKind::Water => &mut water,
                    FluidKind::Lava => &mut lava,
                    _ => continue,
                };
                // `FluidState.getHeight(level, pos)`: a fluid under more of
                // the same fluid fills its block
                let fluid_above = blocks.fluid_state(cur_pos.up(1)).unwrap_or_default();
                let fluid_max_y =
                    (cur_y as f32 + fluid_at_cur_pos.height_below(&fluid_above)) as f64;
                if fluid_max_y < checking_liquids_aabb.min.y {
                    continue;
                }
                acc.touching = true;
                acc.min_height_touching = f64::max(
                    fluid_max_y - checking_liquids_aabb.min.y,
                    acc.min_height_touching,
                );
                if !pushed_by_fluid {
                    continue;
                }
                let mut additional_player_delta_for_fluid =
                    fluid_flow(&fluid_at_cur_pos, &blocks, cur_pos);
                if acc.min_height_touching < 0.4 {
                    additional_player_delta_for_fluid *= acc.min_height_touching;
                };

                acc.delta += additional_player_delta_for_fluid;
                acc.count += 1;
            }
        }
    }
    drop(blocks);

    let water_touching = water.touching;
    apply_fluid_push(physics, water.delta, water.count, 0.014);
    physics.water_fluid_height = water.min_height_touching;
    apply_fluid_push(physics, lava.delta, lava.count, lava_push_factor);
    physics.lava_fluid_height = lava.min_height_touching;

    water_touching
}

fn apply_fluid_push(
    physics: &mut Physics,
    mut additional_player_delta: Vec3,
    num_fluids_being_touched: i32,
    fluid_push_factor: f64,
) {
    if additional_player_delta.length() > 0. {
        // network-safe: float division (f64 and f32 don't panic)
        additional_player_delta /= num_fluids_being_touched as f64;

        // if entity_kind != EntityKind::Player {
        //     additional_player_delta = additional_player_delta.normalize();
        // }

        let player_delta = physics.velocity;
        additional_player_delta *= fluid_push_factor;
        const MIN_PUSH: f64 = 0.003;
        const MIN_PUSH_LENGTH: f64 = MIN_PUSH * 1.5;

        if player_delta.x.abs() < MIN_PUSH
            && player_delta.z.abs() < MIN_PUSH
            && additional_player_delta.length() < MIN_PUSH_LENGTH
        {
            additional_player_delta = additional_player_delta.normalize() * MIN_PUSH_LENGTH;
        }

        physics.velocity += additional_player_delta;
    }
}

// FlowingFluid.getFlow
pub fn get_fluid_flow(fluid: &FluidState, world: &World, pos: BlockPos) -> Vec3 {
    fluid_flow(fluid, world, pos)
}

/// [`get_fluid_flow`] over any source of blocks. It reads the four blocks
/// beside `pos`, and the ones above and below those.
fn fluid_flow(fluid: &FluidState, world: &impl BlockSource, pos: BlockPos) -> Vec3 {
    let mut z_flow: f64 = 0.;
    let mut x_flow: f64 = 0.;

    let cur_fluid_height = fluid.height();

    for direction in Direction::HORIZONTAL {
        let adjacent_block_pos = pos.offset_with_direction(direction);

        let adjacent_block_state = world.block_state(adjacent_block_pos).unwrap_or_default();
        let adjacent_fluid_state = FluidState::from(adjacent_block_state);

        if !fluid.affects_flow(&adjacent_fluid_state) {
            continue;
        };
        let mut adjacent_fluid_height = adjacent_fluid_state.height();
        let mut adjacent_height_difference: f32 = 0.;

        if adjacent_fluid_height == 0. {
            if !legacy_blocks_motion(adjacent_block_state) {
                let block_pos_below_adjacent = adjacent_block_pos.down(1);
                let fluid_below_adjacent = world
                    .fluid_state(block_pos_below_adjacent)
                    .unwrap_or_default();

                if fluid.affects_flow(&fluid_below_adjacent) {
                    adjacent_fluid_height = fluid_below_adjacent.height();
                    if adjacent_fluid_height > 0. {
                        adjacent_height_difference =
                            cur_fluid_height - (adjacent_fluid_height - 0.8888889);
                    }
                }
            }
        } else if adjacent_fluid_height > 0. {
            adjacent_height_difference = cur_fluid_height - adjacent_fluid_height;
        }

        if adjacent_height_difference != 0. {
            x_flow += (direction.x() as f32 * adjacent_height_difference) as f64;
            z_flow += (direction.z() as f32 * adjacent_height_difference) as f64;
        }
    }

    let mut flow = Vec3::new(x_flow, 0., z_flow);

    // a falling fluid beside a wall pulls down
    if fluid.falling {
        for direction in Direction::HORIZONTAL {
            let adjacent_block_pos = pos.offset_with_direction(direction);
            if is_solid_face(fluid, world, adjacent_block_pos, direction)
                || is_solid_face(fluid, world, adjacent_block_pos.up(1), direction)
            {
                flow = flow.normalize() + Vec3::new(0., -6., 0.);
                break;
            }
        }
    }

    flow.normalize()
}

/// `FlowingFluid.isSolidFace` for a horizontal `direction`: the block at
/// `pos` holds none of this fluid, isn't ice, and has a sturdy face on that
/// side.
fn is_solid_face(
    fluid: &FluidState,
    world: &impl BlockSource,
    pos: BlockPos,
    direction: Direction,
) -> bool {
    let block_state = world.block_state(pos).unwrap_or_default();
    let fluid_there = FluidState::from(block_state);
    if !fluid_there.is_empty() && fluid_there.kind == fluid.kind {
        return false;
    }
    // vanilla's `IceBlock` and its subclass (frosted ice); packed and blue
    // ice are plain blocks
    if matches!(
        BlockKind::from(block_state),
        BlockKind::Ice | BlockKind::FrostedIce
    ) {
        return false;
    }
    crate::collision::is_face_sturdy(block_state, direction)
}

/// The fluid check against the one it replaced, which read every block
/// through the world (and so locked and unlocked the block's chunk for each).
#[cfg(test)]
mod differential {
    use azalea_entity::{Pose, dimensions::calculate_dimensions};
    use azalea_registry::builtin::EntityKind;

    use super::*;
    use crate::collision::differential::{PALETTE, Rng, entity_box, test_world};

    /// `update_fluid_height_and_do_fluid_pushing` as it was.
    fn old_update_fluid_height_and_do_fluid_pushing(
        physics: &mut Physics,
        world: &World,
        lava_push_factor: f64,
        pushed_by_fluid: bool,
    ) -> bool {
        let checking_liquids_aabb = physics.bounding_box.deflate_all(0.001);

        let min_x = checking_liquids_aabb.min.x.floor() as i32;
        let min_y = checking_liquids_aabb.min.y.floor() as i32;
        let min_z = checking_liquids_aabb.min.z.floor() as i32;

        let max_x = checking_liquids_aabb.max.x.ceil() as i32;
        let max_y = checking_liquids_aabb.max.y.ceil() as i32;
        let max_z = checking_liquids_aabb.max.z.ceil() as i32;

        #[derive(Default)]
        struct Acc {
            delta: Vec3,
            count: i32,
            min_height_touching: f64,
            touching: bool,
        }
        let mut water = Acc::default();
        let mut lava = Acc::default();

        for cur_x in min_x..max_x {
            for cur_y in min_y..max_y {
                for cur_z in min_z..max_z {
                    let cur_pos = BlockPos::new(cur_x, cur_y, cur_z);
                    let Some(fluid_at_cur_pos) = world.get_fluid_state(cur_pos) else {
                        continue;
                    };
                    let acc = match fluid_at_cur_pos.kind {
                        FluidKind::Water => &mut water,
                        FluidKind::Lava => &mut lava,
                        _ => continue,
                    };
                    let fluid_above = world.get_fluid_state(cur_pos.up(1)).unwrap_or_default();
                    let fluid_max_y =
                        (cur_y as f32 + fluid_at_cur_pos.height_below(&fluid_above)) as f64;
                    if fluid_max_y < checking_liquids_aabb.min.y {
                        continue;
                    }
                    acc.touching = true;
                    acc.min_height_touching = f64::max(
                        fluid_max_y - checking_liquids_aabb.min.y,
                        acc.min_height_touching,
                    );
                    if !pushed_by_fluid {
                        continue;
                    }
                    let mut additional_player_delta_for_fluid =
                        old_get_fluid_flow(&fluid_at_cur_pos, world, cur_pos);
                    if acc.min_height_touching < 0.4 {
                        additional_player_delta_for_fluid *= acc.min_height_touching;
                    };

                    acc.delta += additional_player_delta_for_fluid;
                    acc.count += 1;
                }
            }
        }

        let water_touching = water.touching;
        apply_fluid_push(physics, water.delta, water.count, 0.014);
        physics.water_fluid_height = water.min_height_touching;
        apply_fluid_push(physics, lava.delta, lava.count, lava_push_factor);
        physics.lava_fluid_height = lava.min_height_touching;

        water_touching
    }

    /// `get_fluid_flow` as it was.
    fn old_get_fluid_flow(fluid: &FluidState, world: &World, pos: BlockPos) -> Vec3 {
        let mut z_flow: f64 = 0.;
        let mut x_flow: f64 = 0.;

        let cur_fluid_height = fluid.height();

        for direction in Direction::HORIZONTAL {
            let adjacent_block_pos = pos.offset_with_direction(direction);

            let adjacent_block_state = world
                .get_block_state(adjacent_block_pos)
                .unwrap_or_default();
            let adjacent_fluid_state = FluidState::from(adjacent_block_state);

            if !fluid.affects_flow(&adjacent_fluid_state) {
                continue;
            };
            let mut adjacent_fluid_height = adjacent_fluid_state.height();
            let mut adjacent_height_difference: f32 = 0.;

            if adjacent_fluid_height == 0. {
                if !legacy_blocks_motion(adjacent_block_state) {
                    let block_pos_below_adjacent = adjacent_block_pos.down(1);
                    let fluid_below_adjacent = world
                        .get_fluid_state(block_pos_below_adjacent)
                        .unwrap_or_default();

                    if fluid.affects_flow(&fluid_below_adjacent) {
                        adjacent_fluid_height = fluid_below_adjacent.height();
                        if adjacent_fluid_height > 0. {
                            adjacent_height_difference =
                                cur_fluid_height - (adjacent_fluid_height - 0.8888889);
                        }
                    }
                }
            } else if adjacent_fluid_height > 0. {
                adjacent_height_difference = cur_fluid_height - adjacent_fluid_height;
            }

            if adjacent_height_difference != 0. {
                x_flow += (direction.x() as f32 * adjacent_height_difference) as f64;
                z_flow += (direction.z() as f32 * adjacent_height_difference) as f64;
            }
        }

        let mut flow = Vec3::new(x_flow, 0., z_flow);

        if fluid.falling {
            for direction in Direction::HORIZONTAL {
                let adjacent_block_pos = pos.offset_with_direction(direction);
                if old_is_solid_face(fluid, world, adjacent_block_pos, direction)
                    || old_is_solid_face(fluid, world, adjacent_block_pos.up(1), direction)
                {
                    flow = flow.normalize() + Vec3::new(0., -6., 0.);
                    break;
                }
            }
        }

        flow.normalize()
    }

    /// `is_solid_face` as it was.
    fn old_is_solid_face(
        fluid: &FluidState,
        world: &World,
        pos: BlockPos,
        direction: Direction,
    ) -> bool {
        let block_state = world.get_block_state(pos).unwrap_or_default();
        let fluid_there = FluidState::from(block_state);
        if !fluid_there.is_empty() && fluid_there.kind == fluid.kind {
            return false;
        }
        if matches!(
            BlockKind::from(block_state),
            BlockKind::Ice | BlockKind::FrostedIce
        ) {
            return false;
        }
        crate::collision::is_face_sturdy(block_state, direction)
    }

    fn bits(v: Vec3) -> [u64; 3] {
        [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()]
    }

    // Fluid heights, the push and the flow are what they were, bit for bit:
    // worlds of water and lava at every level (falling too), waterlogged
    // blocks, ice and every other block, with boxes over chunk borders,
    // sections, unloaded chunks and the world's top and bottom.
    #[test]
    fn fluid_pushing_is_unchanged() {
        let mut rng = Rng::new(11);
        let (mut cases, mut touching, mut pushed) = (0u64, 0u64, 0u64);
        let (mut flows, mut flowing) = (0u64, 0u64);
        for _ in 0..12 {
            let fluid_one_in = rng.range(2, 5) as u64;
            let test = test_world(|_| {
                if rng.chance(fluid_one_in) {
                    Some(rng.pick(&PALETTE.fluid))
                } else if rng.chance(5) {
                    Some(PALETTE.block(&mut rng))
                } else if rng.chance(40) {
                    Some(rng.pick(&[BlockKind::Ice, BlockKind::FrostedIce]).into())
                } else {
                    None
                }
            });
            let world = &test.world;
            for _ in 0..3000 {
                let aabb = entity_box(&mut rng);
                let dimensions = calculate_dimensions(EntityKind::Player, Pose::Standing);
                let mut new = Physics::new(&dimensions, aabb.min);
                new.bounding_box = aabb;
                let start = match rng.below(4) {
                    0 => Vec3::ZERO,
                    1 => Vec3::new(rng.nudge() * 1.0e4, 0., rng.nudge() * 1.0e4),
                    _ => Vec3::new(rng.unit() - 0.5, rng.unit() - 0.5, rng.unit() - 0.5),
                };
                new.velocity = start;
                let mut old = new.clone();
                let lava_push_factor = rng.pick(&[0.007, 0.0023333333333333335]);
                let pushed_by_fluid = !rng.chance(4);

                let new_touching = update_fluid_height_and_do_fluid_pushing(
                    &mut new,
                    world,
                    lava_push_factor,
                    pushed_by_fluid,
                );
                let old_touching = old_update_fluid_height_and_do_fluid_pushing(
                    &mut old,
                    world,
                    lava_push_factor,
                    pushed_by_fluid,
                );
                assert_eq!(new_touching, old_touching, "{aabb:?}");
                assert_eq!(bits(new.velocity), bits(old.velocity), "{aabb:?}");
                assert_eq!(
                    (
                        new.water_fluid_height.to_bits(),
                        new.lava_fluid_height.to_bits()
                    ),
                    (
                        old.water_fluid_height.to_bits(),
                        old.lava_fluid_height.to_bits()
                    ),
                    "{aabb:?}"
                );
                assert_eq!(format!("{new:?}"), format!("{old:?}"), "{aabb:?}");
                cases += 1;
                touching += u64::from(new.water_fluid_height > 0. || new.lava_fluid_height > 0.);
                pushed += u64::from(bits(new.velocity) != bits(start));

                // the flow of one block, anywhere near the blocks
                let pos = BlockPos::from(aabb.min);
                for pos in [pos, pos.up(1), pos.north(1), pos.east(1)] {
                    let Some(fluid) = world.get_fluid_state(pos) else {
                        continue;
                    };
                    let flow = get_fluid_flow(&fluid, world, pos);
                    assert_eq!(
                        bits(flow),
                        bits(old_get_fluid_flow(&fluid, world, pos)),
                        "{pos:?}"
                    );
                    flows += 1;
                    flowing += u64::from(flow != Vec3::ZERO);
                }
            }
        }
        // the inputs do reach the code: boxes in fluid, pushes, flows
        assert_eq!(cases, 36_000);
        assert!(touching > cases / 10, "{touching}");
        assert!(pushed > cases / 20, "{pushed}");
        assert!(flowing > flows / 20, "{flowing} of {flows}");
    }
}
