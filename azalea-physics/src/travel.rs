use azalea_block::{BlockState, fluid_state::FluidState};
use azalea_core::{
    aabb::Aabb,
    position::{BlockPos, Vec3},
};
use azalea_entity::{
    ActiveEffects, Attributes, Frozen, HasClientLoaded, Jumping, LocalEntity, LookDirection,
    OnClimbable, Physics, PlayerAbilities, Pose, Position,
    dimensions::EntityDimensions,
    inventory::Inventory,
    metadata::{FallFlying, Sprinting, Swimming},
    move_relative, view_vector,
};
use azalea_registry::builtin::MobEffect;
use azalea_world::{World, WorldName, Worlds};
use bevy_ecs::prelude::*;

use crate::{
    client_movement::ClientMovementState,
    collision::{
        MoveCtx, MoverType, collision_context,
        entity_collisions::{
            AabbQuery, CollidableEntityQuery, EcsColliders, EntityColliders, any_entity_collision,
        },
        move_colliding,
        world_collisions::{EntityCollisionContext, any_block_collision},
    },
    handle_relative_friction_and_calculate_movement,
};

/// Move the entity with the given acceleration while handling friction,
/// gravity, collisions, and some other stuff.
#[allow(clippy::type_complexity)]
pub fn travel(
    mut query: Query<
        (
            Entity,
            &Attributes,
            &WorldName,
            &OnClimbable,
            &Jumping,
            Option<&ClientMovementState>,
            Option<&Sprinting>,
            Option<&Pose>,
            Option<&PlayerAbilities>,
            &mut Physics,
            &mut LookDirection,
            &mut Position,
            Option<&FallFlying>,
            &EntityDimensions,
            // nested: a query takes at most 15 items
            (
                Option<&Inventory>,
                Option<&Swimming>,
                Option<&ActiveEffects>,
            ),
        ),
        (With<LocalEntity>, With<HasClientLoaded>, Without<Frozen>),
    >,
    worlds: Res<Worlds>,
    aabb_query: AabbQuery,
    collidable_entity_query: CollidableEntityQuery,
) {
    for (
        entity,
        attributes,
        world_name,
        on_climbable,
        jumping,
        physics_state,
        sprinting,
        pose,
        abilities,
        mut physics,
        direction,
        mut position,
        fall_flying,
        dimensions,
        (inventory, swimming, effects),
    ) in &mut query
    {
        let Some(world_lock) = worlds.get(world_name) else {
            continue;
        };
        let world = world_lock.read();

        let sprinting = *sprinting.unwrap_or(&Sprinting(false));

        let colliders = EcsColliders {
            source_entity: Some(entity),
            aabb_query: &aabb_query,
            collidable_entity_query: &collidable_entity_query,
        };
        // a copy, written back only when it moved (change detection)
        let mut new_position = **position;
        let mut ctx = MoveCtx {
            mover_type: MoverType::Own,
            world: &world,
            position: &mut new_position,
            physics: &mut physics,
            colliders: &colliders,
            physics_state,
            attributes,
            abilities,
            dimensions,
            fall_flying: fall_flying.is_some_and(|fall_flying| **fall_flying),
            swimming: swimming.is_some_and(|swimming| **swimming),
            effects,
            direction: *direction,
            sprinting,
            on_climbable: *on_climbable,
            pose: pose.copied(),
            jumping: *jumping,
            leather_boots: inventory.is_some_and(Inventory::has_leather_boots),
        };

        travel_one(&mut ctx);
        if new_position != **position {
            **position = new_position;
        }
    }
}

/// `Player.travel` for one player: the look steers a swimmer up and down,
/// creative flight keeps most of its vertical speed, and the rest is
/// `LivingEntity.travel`.
pub(crate) fn travel_one(ctx: &mut MoveCtx) {
    let flying = ctx.flying();
    // `Player.isSwimming`
    if ctx.swimming && !flying {
        let look_y = view_vector(ctx.direction).y;
        let pull = if look_y < -0.2 { 0.085 } else { 0.06 };
        // up only with the jump key or while there's fluid above the head
        // (so not out of the surface)
        let p = *ctx.position;
        if look_y <= 0.
            || *ctx.jumping
            || !ctx
                .world
                .get_fluid_state(BlockPos::from(Vec3::new(p.x, p.y + 1.0 - 0.1, p.z)))
                .unwrap_or_default()
                .is_empty()
        {
            ctx.physics.velocity.y += (look_y - ctx.physics.velocity.y) * pull;
        }
    }

    if flying {
        let y = ctx.physics.velocity.y;
        living_travel(ctx);
        ctx.physics.velocity.y = y * 0.6;
    } else {
        living_travel(ctx);
    }
}

/// `LivingEntity.travel`.
fn living_travel(ctx: &mut MoveCtx) {
    // `Player.isAffectedByFluids`: creative flight moves through a fluid as
    // through air. (vanilla also asks `canStandOnFluid`, never true for a
    // player.)
    if (ctx.physics.is_in_water() || ctx.physics.is_in_lava()) && !ctx.flying() {
        travel_in_fluid(ctx);
    } else if ctx.fall_flying {
        travel_fall_flying(ctx);
    } else {
        travel_in_air(ctx);
    }
}

/// The usual movement when we're not in water or using an elytra.
fn travel_in_air(ctx: &mut MoveCtx) {
    let block_pos_below =
        crate::block_pos_below_that_affects_movement(ctx.world, *ctx.position, ctx.physics);

    let block_below = ctx
        .world
        .chunks
        .get_block_state(block_pos_below)
        .unwrap_or(BlockState::AIR);

    let block_friction = block_below.behavior().friction;
    let inertia = if ctx.physics.on_ground() {
        block_friction * 0.91
    } else {
        0.91
    };

    // this applies the current delta
    let mut movement = handle_relative_friction_and_calculate_movement(ctx, block_friction);

    if let Some(levitation) = ctx
        .effects
        .and_then(|effects| effects.get_level(MobEffect::Levitation))
    {
        // Levitation takes the place of gravity
        movement.y += (0.05 * (levitation + 1) as f64 - movement.y) * 0.2;
    } else {
        movement.y -= get_effective_gravity(ctx);
    }

    // if (this.shouldDiscardFriction()) {
    //     this.setDeltaMovement(movement.x, yMovement, movement.z);
    // } else {
    //     this.setDeltaMovement(movement.x * (double)inertia, yMovement *
    // 0.9800000190734863D, movement.z * (double)inertia); }

    ctx.physics.velocity = Vec3 {
        x: movement.x * inertia as f64,
        y: movement.y * 0.9800000190734863f64,
        z: movement.z * inertia as f64,
    };
}

fn travel_in_fluid(ctx: &mut MoveCtx) {
    let moving_down = ctx.physics.velocity.y <= 0.;
    let y = ctx.position.y;
    let gravity = get_effective_gravity(ctx);

    let acceleration = Vec3::new(
        ctx.physics.x_acceleration as f64,
        ctx.physics.y_acceleration as f64,
        ctx.physics.z_acceleration as f64,
    );

    if ctx.physics.was_touching_water {
        let mut water_movement_speed = if *ctx.sprinting { 0.9 } else { 0.8 };
        let mut speed = 0.02;
        let mut water_efficiency_modifier =
            ctx.attributes.water_movement_efficiency.calculate() as f32;
        if !ctx.physics.on_ground() {
            water_efficiency_modifier *= 0.5;
        }

        if water_efficiency_modifier > 0. {
            water_movement_speed += (0.54600006 - water_movement_speed) * water_efficiency_modifier;
            speed += (ctx.attributes.movement_speed.calculate() as f32 - speed)
                * water_efficiency_modifier;
        }

        if ctx
            .effects
            .is_some_and(|effects| effects.get_level(MobEffect::DolphinsGrace).is_some())
        {
            water_movement_speed = 0.96;
        }

        move_relative(ctx.physics, ctx.direction, speed, acceleration);
        move_colliding(ctx, ctx.physics.velocity);

        let mut new_velocity = ctx.physics.velocity;
        if ctx.physics.horizontal_collision && crate::on_climbable_now(ctx) {
            // underwater ladders
            new_velocity.y = 0.2;
        }
        new_velocity.x *= water_movement_speed as f64;
        new_velocity.y *= 0.8;
        new_velocity.z *= water_movement_speed as f64;
        ctx.physics.velocity =
            get_fluid_falling_adjusted_movement(gravity, moving_down, new_velocity, ctx.sprinting);
    } else {
        move_relative(ctx.physics, ctx.direction, 0.02, acceleration);
        move_colliding(ctx, ctx.physics.velocity);

        if ctx.physics.lava_fluid_height <= fluid_jump_threshold() {
            ctx.physics.velocity.x *= 0.5;
            ctx.physics.velocity.y *= 0.8;
            ctx.physics.velocity.z *= 0.5;
            let new_velocity = get_fluid_falling_adjusted_movement(
                gravity,
                moving_down,
                ctx.physics.velocity,
                ctx.sprinting,
            );
            ctx.physics.velocity = new_velocity;
        } else {
            ctx.physics.velocity *= 0.5;
        }

        if gravity != 0.0 {
            ctx.physics.velocity.y -= gravity / 4.0;
        }
    }

    let velocity = ctx.physics.velocity;
    let context = collision_context(ctx, ctx.physics.bounding_box.min.y);
    if ctx.physics.horizontal_collision
        && is_free(
            ctx.world,
            ctx.colliders,
            ctx.physics.bounding_box,
            velocity.up(0.6).down(ctx.position.y).up(y),
            &context,
        )
    {
        ctx.physics.velocity.y = 0.3;
    }
}

/// 1.21.4 LivingEntity.travelFallFlying: updateFallFlyingMovement, then move.
///
/// Unlike 1.21.5+, there's no early exit when on a climbable block.
fn travel_fall_flying(ctx: &mut MoveCtx) {
    let look = ctx.direction;
    let look_angle = view_vector(look);

    let lean_angle = look.x_rot().to_radians();

    let look_horizontal_length = (look_angle.x * look_angle.x + look_angle.z * look_angle.z).sqrt();
    let move_horizontal_length = ctx.physics.velocity.horizontal_distance();
    let gravity = get_effective_gravity(ctx);

    // vanilla convert to double first, we match vanilla here
    let lift_force = f64::from(lean_angle).cos().powi(2);

    let mut movement = ctx.physics.velocity;

    movement.y += gravity * (-1.0 + lift_force * 0.75);
    if movement.y < 0.0 && look_horizontal_length > 0.0 {
        let convert = movement.y * -0.1 * lift_force;
        // network-safe: float division (f64 and f32 don't panic)
        movement += Vec3::new(
            look_angle.x * convert / look_horizontal_length,
            convert,
            // network-safe: float division (f64 and f32 don't panic)
            look_angle.z * convert / look_horizontal_length,
        );
    }

    if lean_angle < 0.0 && look_horizontal_length > 0.0 {
        let convert = move_horizontal_length * -azalea_core::math::sin(lean_angle) as f64 * 0.04;
        // network-safe: float division (f64 and f32 don't panic)
        movement += Vec3::new(
            -look_angle.x * convert / look_horizontal_length,
            convert * 3.2,
            // network-safe: float division (f64 and f32 don't panic)
            -look_angle.z * convert / look_horizontal_length,
        );
    }

    if look_horizontal_length > 0.0 {
        // network-safe: float division (f64 and f32 don't panic)
        movement += Vec3::new(
            (look_angle.x / look_horizontal_length * move_horizontal_length - movement.x) * 0.1,
            0.0,
            // network-safe: float division (f64 and f32 don't panic)
            (look_angle.z / look_horizontal_length * move_horizontal_length - movement.z) * 0.1,
        );
    }

    ctx.physics.velocity = movement.multiply(0.99f32 as f64, 0.98f32 as f64, 0.99f32 as f64);

    move_colliding(ctx, ctx.physics.velocity);
}

fn get_fluid_falling_adjusted_movement(
    gravity: f64,
    moving_down: bool,
    new_velocity: Vec3,
    sprinting: Sprinting,
) -> Vec3 {
    if gravity != 0. && !*sprinting {
        let new_y_velocity = if moving_down
            && (new_velocity.y - 0.005).abs() >= 0.003
            && f64::abs(new_velocity.y - gravity / 16.0) < 0.003
        {
            -0.003
        } else {
            new_velocity.y - gravity / 16.0
        };

        Vec3 {
            x: new_velocity.x,
            y: new_y_velocity,
            z: new_velocity.z,
        }
    } else {
        new_velocity
    }
}

fn is_free(
    world: &World,
    colliders: &dyn EntityColliders,
    bounding_box: Aabb,
    delta: Vec3,
    context: &EntityCollisionContext,
) -> bool {
    let bounding_box = bounding_box.move_relative(delta);

    no_collision(world, colliders, &bounding_box, context)
        && !contains_any_liquid(world, bounding_box)
}

/// `CollisionGetter.noCollision`.
pub fn no_collision(
    world: &World,
    colliders: &dyn EntityColliders,
    aabb: &Aabb,
    context: &EntityCollisionContext,
) -> bool {
    if any_block_collision(world, aabb, context) {
        return false;
    }

    !any_entity_collision(world, aabb, colliders)
}

fn contains_any_liquid(world: &World, bounding_box: Aabb) -> bool {
    let min = bounding_box.min.to_block_pos_floor();
    let max = bounding_box.max.to_block_pos_ceil();

    for x in min.x..max.x {
        for y in min.y..max.y {
            for z in min.z..max.z {
                let block_state = world
                    .chunks
                    .get_block_state(BlockPos::new(x, y, z))
                    .unwrap_or_default();
                if !FluidState::from(block_state).is_empty() {
                    return true;
                }
            }
        }
    }

    false
}

/// `LivingEntity.getEffectiveGravity`: the `gravity` attribute (0.08 by
/// default), and at most 0.01 while falling with Slow Falling.
fn get_effective_gravity(ctx: &MoveCtx) -> f64 {
    // TODO: the NoGravity entity flag
    let gravity = ctx.attributes.gravity.calculate();
    let slow_falling = ctx.physics.velocity.y <= 0.
        && ctx
            .effects
            .is_some_and(|effects| effects.get_level(MobEffect::SlowFalling).is_some());
    if slow_falling {
        gravity.min(0.01)
    } else {
        gravity
    }
}

pub fn fluid_jump_threshold() -> f64 {
    // this is 0.0 for entities with an eye height lower than 0.4, but that's
    // not implemented since it's usually not relevant for players (unless the
    // player was shrunk)
    0.4
}
