#![doc = include_str!("../README.md")]
#![feature(trait_alias)]

pub mod client_movement;
pub mod clip;
pub mod collision;
pub mod fireworks;
pub mod fluids;
pub mod player;
pub mod predict;
pub mod travel;

use std::collections::HashSet;

use azalea_block::{BlockState, properties};
use azalea_core::{
    math,
    position::{BlockPos, Vec3},
    tick::GameTick,
};
use azalea_entity::{
    ActiveEffects, Attributes, HasClientLoaded, Jumping, LocalEntity, LookDirection, OnClimbable,
    Physics, PlayerAbilities, Pose, Position,
    dimensions::EntityDimensions,
    metadata::{FallFlying, Sprinting},
    move_relative,
};
use azalea_registry::builtin::{BlockKind, MobEffect};
use azalea_world::{World, WorldName, Worlds};
use bevy_app::{App, Plugin, Update};
use bevy_ecs::prelude::*;
use clip::box_traverse_blocks;
use collision::{BLOCK_SHAPE, VoxelShape, move_colliding};

use crate::{
    client_movement::ClientMovementState,
    collision::{MoveCtx, entity_collisions::update_last_bounding_box},
};

/// A Bevy [`SystemSet`] for running physics that makes entities do things.
#[derive(Clone, Debug, Eq, Hash, PartialEq, SystemSet)]
pub struct PhysicsSystems;

pub struct PhysicsPlugin;
impl Plugin for PhysicsPlugin {
    fn build(&self, app: &mut App) {
        // a frozen local player doesn't move by itself
        app.configure_sets(GameTick, PhysicsSystems.run_if(azalea_entity::not_frozen));
        app.add_systems(
            GameTick,
            (
                fluids::update_in_water_state_and_do_fluid_pushing,
                update_old_position,
                fluids::update_swimming,
                ai_step,
                travel::travel,
                apply_effects_from_blocks,
            )
                .chain()
                .in_set(PhysicsSystems)
                .after(azalea_entity::update_in_loaded_chunk),
        )
        // we want this to happen after packets are handled but before physics
        .add_systems(
            Update,
            update_last_bounding_box.after(azalea_entity::update_bounding_box),
        );
    }
}

/// Applies air resistance and handles jumping.
///
/// Happens before [`travel::travel`].
#[allow(clippy::type_complexity)]
pub fn ai_step(
    mut query: Query<
        (
            &mut Physics,
            Option<&Jumping>,
            &Position,
            &LookDirection,
            &Sprinting,
            &ActiveEffects,
            &WorldName,
            &ClientMovementState,
            Option<&FallFlying>,
        ),
        (With<LocalEntity>, With<HasClientLoaded>),
    >,
    worlds: Res<Worlds>,
) {
    for (
        mut physics,
        jumping,
        position,
        look_direction,
        sprinting,
        active_effects,
        world_name,
        client_movement,
        fall_flying,
    ) in &mut query
    {
        let jumping = jumping == Some(&Jumping(true));
        // the world is read only for a jump from the ground
        let world_lock = if jumping {
            worlds.get(world_name)
        } else {
            None
        };
        let world = world_lock.as_ref().map(|l| l.read());
        ai_step_one(
            &mut physics,
            jumping,
            *position,
            *look_direction,
            *sprinting,
            active_effects,
            world.as_deref(),
            client_movement.trying_to_crouch,
            fall_flying.is_some_and(|fall_flying| **fall_flying),
        );
    }
}

/// `LivingEntity.aiStep` (and the part of `LocalPlayer.aiStep` before it) for
/// one player. `world` is needed only when `jumping`; without it there's no
/// jump from the ground (an entity whose world isn't loaded doesn't jump).
#[allow(clippy::too_many_arguments)]
pub(crate) fn ai_step_one(
    physics: &mut Physics,
    jumping: bool,
    position: Position,
    look_direction: LookDirection,
    sprinting: Sprinting,
    active_effects: &ActiveEffects,
    world: Option<&World>,
    trying_to_crouch: bool,
    fall_flying: bool,
) {
    // vanilla does movement interpolation here, doesn't really matter much
    // for a bot though

    if physics.no_jump_delay > 0 {
        physics.no_jump_delay -= 1;
    }

    // LocalPlayer.aiStep does this before calling LivingEntity.aiStep, so
    // before the small velocities are zeroed
    if trying_to_crouch && physics.is_in_water() {
        go_down_in_water(physics);
    }

    // 1.21.4 LivingEntity.aiStep zeroes each axis on its own, for every
    // entity (players included)
    if physics.velocity.x.abs() < 0.003 {
        physics.velocity.x = 0.;
    }
    if physics.velocity.y.abs() < 0.003 {
        physics.velocity.y = 0.;
    }
    if physics.velocity.z.abs() < 0.003 {
        physics.velocity.z = 0.;
    }

    if jumping {
        let fluid_height = if physics.is_in_lava() {
            physics.lava_fluid_height
        } else if physics.is_in_water() {
            physics.water_fluid_height
        } else {
            0.
        };

        let in_water = physics.is_in_water() && fluid_height > 0.;
        let fluid_jump_threshold = travel::fluid_jump_threshold();

        if !in_water || physics.on_ground() && fluid_height <= fluid_jump_threshold {
            if !physics.is_in_lava() || physics.on_ground() && fluid_height <= fluid_jump_threshold
            {
                if (physics.on_ground() || in_water && fluid_height <= fluid_jump_threshold)
                    && physics.no_jump_delay == 0
                {
                    if let Some(world) = world {
                        jump_from_ground(
                            physics,
                            position,
                            look_direction,
                            sprinting,
                            world,
                            active_effects,
                        );
                    }
                    physics.no_jump_delay = 10;
                }
            } else {
                jump_in_liquid(physics);
            }
        } else {
            jump_in_liquid(physics);
        }
    } else {
        physics.no_jump_delay = 0;
    }

    // LivingEntity.aiStep, for every entity
    physics.x_acceleration *= 0.98;
    physics.z_acceleration *= 0.98;

    if fall_flying && physics.velocity.y > -0.5 && physics.fall_distance > 1.0 {
        physics.fall_distance = 1.0;
    }
    if active_effects.get_level(MobEffect::SlowFalling).is_some()
        || active_effects.get_level(MobEffect::Levitation).is_some()
    {
        physics.reset_fall_distance();
    }

    // TODO: freezing, pushEntities, drowning damage (in their own systems,
    // after `travel`)
}

fn jump_in_liquid(physics: &mut Physics) {
    physics.velocity.y += 0.04f32 as f64;
}

fn go_down_in_water(physics: &mut Physics) {
    physics.velocity.y -= 0.04f32 as f64;
}

// in minecraft, this is done as part of aiStep immediately after travel
#[allow(clippy::type_complexity)]
pub fn apply_effects_from_blocks(
    mut query: Query<
        (
            &mut Physics,
            &Position,
            &EntityDimensions,
            &WorldName,
            Option<&PlayerAbilities>,
            Option<&ActiveEffects>,
        ),
        (With<LocalEntity>, With<HasClientLoaded>),
    >,
    worlds: Res<Worlds>,
) {
    for (mut physics, position, dimensions, world_name, abilities, active_effects) in &mut query {
        let flying = abilities.is_some_and(|a| a.flying);
        let Some(world_lock) = worlds.get(world_name) else {
            continue;
        };
        let world = world_lock.read();
        apply_effects_from_blocks_one(
            &mut physics,
            **position,
            dimensions,
            &world,
            flying,
            active_effects,
        );
    }
}

/// `Entity.applyEffectsFromBlocks` for one player (the blocks it moved
/// through this tick).
pub(crate) fn apply_effects_from_blocks_one(
    physics: &mut Physics,
    position: Vec3,
    dimensions: &EntityDimensions,
    world: &World,
    flying: bool,
    effects: Option<&ActiveEffects>,
) {
    // if !is_affected_by_blocks {
    //     continue
    // }

    // if (this.onGround()) {
    //     BlockPos var3 = this.getOnPosLegacy();
    //     BlockState var4 = this.level().getBlockState(var3);
    //     var4.getBlock().stepOn(this.level(), var3, var4, this);
    //  }

    // minecraft adds more entries to the list when the code is running on
    // the server
    let movement_this_tick = [EntityMovement {
        from: physics.old_position,
        to: position,
    }];

    check_inside_blocks(
        physics,
        dimensions,
        world,
        &movement_this_tick,
        flying,
        effects,
    );
}

fn check_inside_blocks(
    physics: &mut Physics,
    dimensions: &EntityDimensions,
    world: &World,
    movements: &[EntityMovement],
    flying: bool,
    effects: Option<&ActiveEffects>,
) -> Vec<BlockState> {
    let mut blocks_inside = Vec::new();
    // vanilla's `visitedBlocks`: each position once across the movements
    // (every bubble column cell in the box pushes)
    let mut visited_blocks = HashSet::<BlockPos>::new();

    for movement in movements {
        let bounding_box_at_target = dimensions
            .make_bounding_box(movement.to)
            .deflate_all(1.0E-5);

        for traversed_block in
            box_traverse_blocks(movement.from, movement.to, &bounding_box_at_target)
        {
            // if (!this.isAlive()) {
            //     return;
            // }

            let traversed_block_state = world.get_block_state(traversed_block).unwrap_or_default();
            if traversed_block_state.is_air() {
                continue;
            }
            if !visited_blocks.insert(traversed_block) {
                continue;
            }

            /*
            VoxelShape var12 = traversedBlockState.getEntityInsideCollisionShape(this.level(), traversedBlock);
            if (var12 != Shapes.block() && !this.collidedWithShapeMovingFrom(from, to, traversedBlock, var12)) {
               continue;
            }

            traversedBlockState.entityInside(this.level(), traversedBlock, this);
            this.onInsideBlock(traversedBlockState);
            */

            // this is different for end portal frames and tripwire hooks, i
            // don't think it actually matters for a client though
            let entity_inside_collision_shape = &*BLOCK_SHAPE;

            if entity_inside_collision_shape != &*BLOCK_SHAPE
                && !collided_with_shape_moving_from(
                    movement.from,
                    movement.to,
                    traversed_block,
                    entity_inside_collision_shape,
                    dimensions,
                )
            {
                continue;
            }

            handle_entity_inside_block(
                &InsideBlock {
                    world,
                    flying,
                    effects,
                },
                traversed_block_state,
                traversed_block,
                physics,
                movement.to,
                dimensions,
            );

            blocks_inside.push(traversed_block_state);
        }
    }

    blocks_inside
}

fn collided_with_shape_moving_from(
    from: Vec3,
    to: Vec3,
    traversed_block: BlockPos,
    entity_inside_collision_shape: &VoxelShape,
    dimensions: &EntityDimensions,
) -> bool {
    let bounding_box_from = dimensions.make_bounding_box(from);
    let delta = to - from;
    bounding_box_from.collided_along_vector(
        delta,
        &entity_inside_collision_shape
            .move_relative(traversed_block.to_vec3_floored())
            .to_aabbs(),
    )
}

struct InsideBlock<'a> {
    world: &'a World,
    flying: bool,
    effects: Option<&'a ActiveEffects>,
}

// BlockBehavior.entityInside
fn handle_entity_inside_block(
    ctx: &InsideBlock,
    block: BlockState,
    block_pos: BlockPos,
    physics: &mut Physics,
    position: Vec3,
    dimensions: &EntityDimensions,
) {
    let registry_block = BlockKind::from(block);
    match registry_block {
        // vanilla `WebBlock.entityInside` then `makeStuckInBlock` (which
        // `Player` skips while flying)
        BlockKind::Cobweb if !ctx.flying => {
            physics.reset_fall_distance();
            physics.stuck_speed_multiplier = if ctx
                .effects
                .is_some_and(|effects| effects.get_level(MobEffect::Weaving).is_some())
            {
                Vec3::new(0.5, 0.25, 0.5)
            } else {
                Vec3::new(0.25, 0.05f32 as f64, 0.25)
            };
        }
        BlockKind::SweetBerryBush if !ctx.flying => {
            physics.reset_fall_distance();
            physics.stuck_speed_multiplier = Vec3::new(0.8f32 as f64, 0.75, 0.8f32 as f64);
        }
        BlockKind::PowderSnow
            if !ctx.flying
                && BlockKind::from(
                    ctx.world
                        .get_block_state(BlockPos::from(position))
                        .unwrap_or_default(),
                ) == BlockKind::PowderSnow =>
        {
            physics.reset_fall_distance();
            physics.stuck_speed_multiplier = Vec3::new(0.9f32 as f64, 1.5, 0.9f32 as f64);
        }
        BlockKind::HoneyBlock => {
            slide_on_honey(physics, position, dimensions, block_pos);
        }
        BlockKind::BubbleColumn => {
            let block_above = ctx
                .world
                .get_block_state(block_pos.up(1))
                .unwrap_or_default();
            // vanilla `BlockState.isAir` (air, cave air, void air)
            let is_block_above_empty = matches!(
                BlockKind::from(block_above),
                BlockKind::Air | BlockKind::CaveAir | BlockKind::VoidAir
            );
            // network-safe: BlockKind::BubbleColumn checked above; every bubble
            // column state has Drag
            let drag_down = block
                .property::<properties::Drag>()
                .expect("drag property should always be present on bubble columns");
            let velocity = &mut physics.velocity;

            if is_block_above_empty {
                let new_y = if drag_down {
                    f64::max(-0.9, velocity.y - 0.03)
                } else {
                    f64::min(1.8, velocity.y + 0.1)
                };
                velocity.y = new_y;
            } else {
                let new_y = if drag_down {
                    f64::max(-0.3, velocity.y - 0.03)
                } else {
                    f64::min(0.7, velocity.y + 0.06)
                };
                velocity.y = new_y;
                physics.reset_fall_distance();
            }
        }
        _ => {}
    }
}

/// Vanilla `HoneyBlock.entityInside`.
fn slide_on_honey(
    physics: &mut Physics,
    position: Vec3,
    dimensions: &EntityDimensions,
    block_pos: BlockPos,
) {
    if physics.on_ground() || position.y > block_pos.y as f64 + 0.9375 - 1.0E-7 {
        return;
    }
    let old_y = physics.velocity.y / 0.9800000190734863 + 0.08;
    if old_y >= -0.08 {
        return;
    }
    let side_limit = 0.4375 + (dimensions.width / 2.0) as f64;
    let against_side = (block_pos.x as f64 + 0.5 - position.x).abs() + 1.0E-7 > side_limit
        || (block_pos.z as f64 + 0.5 - position.z).abs() + 1.0E-7 > side_limit;
    if !against_side {
        return;
    }
    if old_y < -0.13 {
        // network-safe: float division (f64 doesn't panic)
        let horizontal_scale = -0.05 / old_y;
        physics.velocity.x *= horizontal_scale;
        physics.velocity.z *= horizontal_scale;
    }
    physics.velocity.y = (-0.05 - 0.08) * 0.9800000190734863;
    physics.reset_fall_distance();
}

pub struct EntityMovement {
    pub from: Vec3,
    pub to: Vec3,
}

pub fn jump_from_ground(
    physics: &mut Physics,
    position: Position,
    look_direction: LookDirection,
    sprinting: Sprinting,
    world: &World,
    active_effects: &ActiveEffects,
) {
    let base_jump = jump_power(world, position, physics);
    let jump_power = base_jump + jump_boost_power(active_effects);
    if jump_power <= 1.0E-5 {
        return;
    }

    let old_delta_movement = physics.velocity;
    physics.velocity = Vec3 {
        x: old_delta_movement.x,
        y: f64::max(jump_power as f64, old_delta_movement.y),
        z: old_delta_movement.z,
    };
    if *sprinting {
        // sprint jumping gives some extra velocity
        let y_rot = look_direction.y_rot() * 0.017453292;
        physics.velocity += Vec3 {
            x: (-math::sin(y_rot) * 0.2) as f64,
            y: 0.,
            z: (math::cos(y_rot) * 0.2) as f64,
        };
    }

    physics.has_impulse = true;
}

/// Store each entity's position as its old position.
///
/// An old position that didn't change isn't written. A write would mark
/// `Physics` as changed, and `update_last_bounding_box` runs for every
/// entity with a changed `Physics`, so it would run for still entities too.
pub fn update_old_position(mut query: Query<(&mut Physics, &Position)>) {
    for (mut physics, position) in &mut query {
        if physics.old_position != **position {
            physics.set_old_pos(*position);
        }
    }
}

/// Vanilla `Entity.getOnPos(f)` for `f` above 1.0E-5: the supporting block's
/// column (`Physics::main_supporting_block_pos`; the block itself if it is a
/// wall, a fence gate, or for `f` at most 0.5 a fence), else the feet's, at
/// `floor(y - f)`.
pub fn on_pos_supported(
    world: &World,
    position: Vec3,
    supporting: Option<BlockPos>,
    f: f32,
) -> BlockPos {
    let y = (position.y - f as f64).floor() as i32;
    match supporting {
        Some(p) => {
            let kind = BlockKind::from(world.get_block_state(p).unwrap_or_default());
            use azalea_registry::tags::blocks::{FENCE_GATES, FENCES, WALLS};
            if (!(f <= 0.5) || !FENCES.contains(&kind))
                && !WALLS.contains(&kind)
                && !FENCE_GATES.contains(&kind)
            {
                BlockPos::new(p.x, y, p.z)
            } else {
                p
            }
        }
        None => BlockPos::new(position.x.floor() as i32, y, position.z.floor() as i32),
    }
}

/// Vanilla `getBlockPosBelowThatAffectsMyMovement` (`getOnPos(0.500001F)`).
pub fn block_pos_below_that_affects_movement(
    world: &World,
    position: Vec3,
    physics: &Physics,
) -> BlockPos {
    on_pos_supported(world, position, physics.main_supporting_block_pos, 0.500001)
}

/// [`block_pos_below_that_affects_movement`] without the supporting block.
pub fn get_block_pos_below_that_affects_movement(position: Position) -> BlockPos {
    BlockPos::new(
        position.x.floor() as i32,
        // vanilla `getOnPos(0.500001F)` (without the supporting block)
        (position.y - 0.500001f32 as f64).floor() as i32,
        position.z.floor() as i32,
    )
}

fn handle_relative_friction_and_calculate_movement(ctx: &mut MoveCtx, block_friction: f32) -> Vec3 {
    move_relative(
        ctx.physics,
        ctx.direction,
        get_friction_influenced_speed(ctx.physics, ctx.attributes, block_friction, ctx.sprinting),
        Vec3::new(
            ctx.physics.x_acceleration as f64,
            ctx.physics.y_acceleration as f64,
            ctx.physics.z_acceleration as f64,
        ),
    );

    let velocity = ctx.physics.velocity;
    ctx.physics.velocity = handle_on_climbable(
        velocity,
        ctx.on_climbable,
        Position::new(*ctx.position),
        ctx.world,
        ctx.pose,
        ctx.physics,
    );

    move_colliding(ctx, ctx.physics.velocity);

    // ladders
    if ctx.physics.horizontal_collision || *ctx.jumping {
        let block_at_feet: BlockKind = ctx
            .world
            .chunks
            .get_block_state(BlockPos::from(Position::new(*ctx.position)))
            .unwrap_or_default()
            .into();

        if *ctx.on_climbable || block_at_feet == BlockKind::PowderSnow && ctx.leather_boots {
            ctx.physics.velocity.y = 0.2;
        }
    }

    ctx.physics.velocity
}

fn handle_on_climbable(
    velocity: Vec3,
    on_climbable: OnClimbable,
    position: Position,
    world: &World,
    pose: Option<Pose>,
    physics: &mut Physics,
) -> Vec3 {
    if !*on_climbable {
        return velocity;
    }

    physics.reset_fall_distance();

    const CLIMBING_SPEED: f64 = 0.15_f32 as f64;

    let x = f64::clamp(velocity.x, -CLIMBING_SPEED, CLIMBING_SPEED);
    let z = f64::clamp(velocity.z, -CLIMBING_SPEED, CLIMBING_SPEED);
    let mut y = f64::max(velocity.y, -CLIMBING_SPEED);

    // sneaking on ladders/vines
    if y < 0.0
        && pose == Some(Pose::Crouching)
        && BlockKind::from(
            world
                .chunks
                .get_block_state(position.into())
                .unwrap_or_default(),
        ) != BlockKind::Scaffolding
    {
        y = 0.;
    }

    Vec3 { x, y, z }
}

// private float getFrictionInfluencedSpeed(float friction) {
//     return this.onGround ? this.getSpeed() * (0.21600002F / (friction *
// friction * friction)) : this.flyingSpeed; }
fn get_friction_influenced_speed(
    physics: &Physics,
    attributes: &Attributes,
    friction: f32,
    sprinting: Sprinting,
) -> f32 {
    // TODO: have speed & flying_speed fields in entity
    if physics.on_ground() {
        let speed = attributes.movement_speed.calculate() as f32;
        // network-safe: float division (f64 and f32 don't panic)
        speed * (0.21600002f32 / (friction * friction * friction))
    } else {
        // entity.flying_speed
        if *sprinting { 0.025999999f32 } else { 0.02 }
    }
}

fn jump_factor_of(block: BlockState) -> f32 {
    match BlockKind::from(block) {
        BlockKind::HoneyBlock => 0.5,
        _ => block.behavior().jump_factor,
    }
}

/// Returns the what the entity's jump should be multiplied by based on the
/// block they're standing on.
fn block_jump_factor(world: &World, position: Position, physics: &Physics) -> f32 {
    let block_at_pos = world.chunks.get_block_state(position.into());
    let block_below = world
        .chunks
        .get_block_state(block_pos_below_that_affects_movement(
            world, *position, physics,
        ));

    let block_at_pos_jump_factor = if let Some(block) = block_at_pos {
        jump_factor_of(block)
    } else {
        1.
    };
    if block_at_pos_jump_factor != 1. {
        return block_at_pos_jump_factor;
    }

    if let Some(block) = block_below {
        jump_factor_of(block)
    } else {
        1.
    }
}

// protected float getJumpPower() {
//     return 0.42F * this.getBlockJumpFactor();
// }
// public double getJumpBoostPower() {
//     return this.hasEffect(MobEffects.JUMP) ? (double)(0.1F *
// (float)(this.getEffect(MobEffects.JUMP).getAmplifier() + 1)) : 0.0D; }
fn jump_power(world: &World, position: Position, physics: &Physics) -> f32 {
    0.42 * block_jump_factor(world, position, physics)
}

fn jump_boost_power(active_effects: &ActiveEffects) -> f32 {
    active_effects
        .get_level(MobEffect::JumpBoost)
        .map(|level| 0.1 * (level + 1) as f32)
        .unwrap_or(0.)
}

#[cfg(test)]
mod bubble_column_tests {
    use azalea_block::blocks;
    use azalea_core::position::ChunkPos;
    use azalea_entity::{Physics, Pose, dimensions::calculate_dimensions};
    use azalea_registry::builtin::EntityKind;
    use azalea_world::{Chunk, ChunkStorage, World};

    use super::*;

    // vanilla `Entity.checkInsideBlocks` visits each position once, so each
    // bubble column cell in the player's box pushes: two inner cells +0.06
    // each, the top cell (air above) +0.1; a sign above is not air
    #[test]
    fn every_bubble_column_cell_in_the_box_pushes() {
        let mut world = World::from(ChunkStorage::new(384, -64));
        let _keep = world.chunks.upsert(ChunkPos::new(0, 0), Chunk::default());
        let up: BlockState = blocks::BubbleColumn { drag: false }.into();
        for y in 60..=66 {
            world.chunks.set_block_state(BlockPos::new(2, y, 2), up);
        }
        let dims = calculate_dimensions(EntityKind::Player, Pose::Standing);
        let push = |world: &World, feet: f64| {
            let pos = Vec3::new(2.5, feet, 2.5);
            let mut physics = Physics::new(&dims, pos);
            physics.set_old_pos(azalea_entity::Position::new(pos));
            apply_effects_from_blocks_one(&mut physics, pos, &dims, world, false, None);
            physics.velocity.y
        };
        // feet at 62.5: cells 62, 63, 64 (all with a column cell above)
        assert_eq!(push(&world, 62.5), 0.06 + 0.06 + 0.06);
        // feet at 65.5: cells 65 and 66, 66 the top (air above)
        assert_eq!(push(&world, 65.5), 0.06 + 0.1);
        world
            .chunks
            .set_block_state(BlockPos::new(2, 67, 2), BlockKind::OakSign.into());
        assert_eq!(push(&world, 65.5), 0.06 + 0.06);
    }
}
