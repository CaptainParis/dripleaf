use azalea_block::fluid_state::{FluidKind, FluidState};
use azalea_core::{
    direction::Direction,
    position::{BlockPos, Vec3},
};
use azalea_entity::{HasClientLoaded, LocalEntity, Physics, Position};
use azalea_world::{World, WorldName, Worlds};
use bevy_ecs::prelude::*;

use crate::collision::legacy_blocks_motion;

#[allow(clippy::type_complexity)]
pub fn update_in_water_state_and_do_fluid_pushing(
    mut query: Query<
        (&mut Physics, &Position, &WorldName),
        (With<LocalEntity>, With<HasClientLoaded>),
    >,
    worlds: Res<Worlds>,
) {
    for (mut physics, _position, world_name) in &mut query {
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
            .get(&**world_name)
            .and_then(|i| i.ultrawarm)
            .unwrap_or_default();

        update_in_water_state_and_do_fluid_pushing_one(&mut physics, &world, is_ultrawarm);
    }
}

/// The fluid part of `Entity.baseTick` for one player.
pub(crate) fn update_in_water_state_and_do_fluid_pushing_one(
    physics: &mut Physics,
    world: &World,
    is_ultrawarm: bool,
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

    let water_touching = update_fluid_height_and_do_fluid_pushing(physics, world, lava_push_factor);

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
                let fluid_max_y = (cur_y as f32 + fluid_at_cur_pos.height()) as f64;
                if fluid_max_y < checking_liquids_aabb.min.y {
                    continue;
                }
                acc.touching = true;
                acc.min_height_touching = f64::max(
                    fluid_max_y - checking_liquids_aabb.min.y,
                    acc.min_height_touching,
                );
                let mut additional_player_delta_for_fluid =
                    get_fluid_flow(&fluid_at_cur_pos, world, cur_pos);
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

    let flow = Vec3::new(x_flow, 0., z_flow);

    flow.normalize()
}
