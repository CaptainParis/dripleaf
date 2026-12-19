#![doc = include_str!("../README.md")]
#![feature(trait_alias)]

mod chunk_window;
pub mod client_movement;
pub mod clip;
pub mod collision;
pub mod fireworks;
pub mod fluids;
pub mod player;
pub mod predict;
pub mod travel;

use azalea_block::{BlockState, properties};
use azalea_core::{
    aabb::Aabb,
    math,
    position::{BlockPos, Vec3},
    tick::GameTick,
};
use azalea_entity::{
    ActiveEffects, Attributes, EntityGeometryUpdateSystems, Frozen, HasClientLoaded, Jumping,
    LocalEntity, LookDirection, OnClimbable, Physics, PlayerAbilities, Position,
    dimensions::EntityDimensions,
    metadata::{FallFlying, Sprinting},
    move_relative,
};
use azalea_registry::builtin::{BlockKind, MobEffect};
use azalea_world::{World, WorldName, Worlds};
use bevy_app::{App, Plugin, Update};
use bevy_ecs::prelude::*;
use clip::for_each_box_traversed_block;
use collision::move_colliding;

use crate::{
    chunk_window::{BlockSource, ChunkWindow},
    client_movement::ClientMovementState,
    collision::{MoveCtx, entity_collisions::update_last_bounding_box},
};

/// A Bevy [`SystemSet`] for running physics that makes entities do things.
///
/// It holds the [`TickPhase`]s from [`TickPhase::FluidTick`] to
/// [`TickPhase::BlockEffects`].
#[derive(Clone, Debug, Eq, Hash, PartialEq, SystemSet)]
pub struct PhysicsSystems;

/// The parts of a local player's `GameTick`, which run in this order (the
/// order of a vanilla client's `LocalPlayer.tick`). A system that moves a
/// player or reads what the move left belongs to one of them, so that the
/// order of a tick never depends on how the scheduler sorts unrelated
/// systems.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, SystemSet)]
pub enum TickPhase {
    /// `Entity.baseTick`: the fluids the player is in and their push, the
    /// fluid at the eyes, the swimming flag.
    FluidTick,
    /// `LocalPlayer.aiStep`: the keys, the crouch and sprint rules, the
    /// glide start.
    LocalAiStep,
    /// `LivingEntity.aiStep` up to the move: the jump.
    LivingAiStep,
    /// `LivingEntity.travel`: the move.
    Travel,
    /// `Entity.applyEffectsFromBlocks`: the blocks stepped on and moved
    /// through.
    BlockEffects,
    /// `Player.updatePlayerPose`, then the dimensions and the bounding box
    /// of the new pose ([`EntityGeometryUpdateSystems`]).
    PoseAndGeometry,
    /// The packets that tell the server about the move (`sendPosition` and
    /// what `LocalPlayer.tick` sends before it).
    SendMovement,
    /// What ticks after the local player (attached firework rockets).
    PostMovement,
}

pub struct PhysicsPlugin;
impl Plugin for PhysicsPlugin {
    fn build(&self, app: &mut App) {
        app.configure_sets(
            GameTick,
            (
                (
                    TickPhase::FluidTick,
                    TickPhase::LocalAiStep,
                    TickPhase::LivingAiStep,
                    TickPhase::Travel,
                    TickPhase::BlockEffects,
                )
                    .chain()
                    .in_set(PhysicsSystems),
                (
                    PhysicsSystems,
                    TickPhase::PoseAndGeometry,
                    TickPhase::SendMovement,
                    TickPhase::PostMovement,
                )
                    .chain(),
                PhysicsSystems.after(azalea_entity::update_in_loaded_chunk),
                EntityGeometryUpdateSystems.in_set(TickPhase::PoseAndGeometry),
            ),
        )
        // A frozen local player doesn't move by itself: each of these systems
        // skips it (`Without<Frozen>`). The filter is per player, so the
        // other players of a swarm keep moving.
        .add_systems(
            GameTick,
            (
                (
                    update_old_position,
                    fluids::update_was_underwater,
                    fluids::update_in_water_state_and_do_fluid_pushing,
                )
                    .chain()
                    // the eyes are looked at after the push and before the
                    // swimming flag, as in `Entity.baseTick`
                    .before(azalea_entity::update_fluid_on_eyes)
                    .in_set(TickPhase::FluidTick),
                fluids::update_swimming
                    .after(azalea_entity::update_fluid_on_eyes)
                    .in_set(TickPhase::FluidTick),
                ai_step.in_set(TickPhase::LivingAiStep),
                travel::travel.in_set(TickPhase::Travel),
                apply_effects_from_blocks.in_set(TickPhase::BlockEffects),
            ),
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
            &Attributes,
            Option<&PlayerAbilities>,
        ),
        (With<LocalEntity>, With<HasClientLoaded>, Without<Frozen>),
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
        attributes,
        abilities,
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
            &LivingAiStep {
                jumping,
                position: *position,
                look_direction: *look_direction,
                sprinting: *sprinting,
                active_effects,
                world: world.as_deref(),
                trying_to_crouch: client_movement.trying_to_crouch,
                fall_flying: fall_flying.is_some_and(|fall_flying| **fall_flying),
                attributes,
                abilities,
            },
        );
    }
}

/// What [`ai_step_one`] reads.
pub(crate) struct LivingAiStep<'a> {
    pub jumping: bool,
    pub position: Position,
    pub look_direction: LookDirection,
    pub sprinting: Sprinting,
    pub active_effects: &'a ActiveEffects,
    /// Needed only when `jumping`; without it there's no jump from the
    /// ground (an entity whose world isn't loaded doesn't jump).
    pub world: Option<&'a World>,
    pub trying_to_crouch: bool,
    pub fall_flying: bool,
    pub attributes: &'a Attributes,
    pub abilities: Option<&'a PlayerAbilities>,
}

/// `LivingEntity.aiStep` (and the part of `LocalPlayer.aiStep` before it) for
/// one player.
pub(crate) fn ai_step_one(physics: &mut Physics, env: &LivingAiStep) {
    // vanilla does movement interpolation here, doesn't really matter much
    // for a bot though

    if physics.no_jump_delay > 0 {
        physics.no_jump_delay -= 1;
    }

    // `Player.isAffectedByFluids`: creative flight ignores the fluid
    let flying = env.abilities.is_some_and(|a| a.flying);

    // LocalPlayer.aiStep does these before calling LivingEntity.aiStep, so
    // before the small velocities are zeroed
    if env.trying_to_crouch && physics.is_in_water() && !flying {
        go_down_in_water(physics);
    }
    if let Some(abilities) = env.abilities
        && abilities.flying
    {
        // up with the jump key and down with the sneak key
        let direction = env.jumping as i8 - env.trying_to_crouch as i8;
        if direction != 0 {
            physics.velocity.y += (direction as f32 * abilities.flying_speed * 3.) as f64;
        }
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

    if env.jumping && !flying {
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
                    if let Some(world) = env.world {
                        jump_from_ground(
                            physics,
                            env.position,
                            env.look_direction,
                            env.sprinting,
                            world,
                            env.active_effects,
                            env.attributes,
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

    if env.fall_flying && physics.velocity.y > -0.5 && physics.fall_distance > 1.0 {
        physics.fall_distance = 1.0;
    }
    if env
        .active_effects
        .get_level(MobEffect::SlowFalling)
        .is_some()
        || env
            .active_effects
            .get_level(MobEffect::Levitation)
            .is_some()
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
            Option<&ClientMovementState>,
        ),
        (With<LocalEntity>, With<HasClientLoaded>, Without<Frozen>),
    >,
    worlds: Res<Worlds>,
) {
    for (mut physics, position, dimensions, world_name, abilities, active_effects, movement) in
        &mut query
    {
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
            movement.is_some_and(|m| m.trying_to_crouch),
        );
    }
}

/// `Entity.applyEffectsFromBlocks` for one player: the block it stands on,
/// then the blocks it moved through this tick.
pub(crate) fn apply_effects_from_blocks_one(
    physics: &mut Physics,
    position: Vec3,
    dimensions: &EntityDimensions,
    world: &World,
    flying: bool,
    effects: Option<&ActiveEffects>,
    sneaking: bool,
) {
    // if !is_affected_by_blocks {
    //     continue
    // }

    if physics.on_ground() {
        // `Block.stepOn` of the block 0.2 below the feet (`getOnPosLegacy`)
        let stepped_on = world
            .get_block_state(on_pos_supported(
                world,
                position,
                physics.main_supporting_block_pos,
                0.2,
            ))
            .unwrap_or_default();
        step_on(BlockKind::from(stepped_on), physics, sneaking);
    }

    check_inside_blocks(
        physics,
        dimensions,
        world,
        physics.old_position,
        position,
        flying,
        effects,
    );
}

/// `Block.stepOn`, for the blocks whose own changes the mover's velocity.
fn step_on(block: BlockKind, physics: &mut Physics, sneaking: bool) {
    // `SlimeBlock.stepOn`: a slow walk on slime (not a bounce, and not while
    // stepping carefully) is slowed more the slower it is vertically
    if block == BlockKind::SlimeBlock {
        let vertical_speed = physics.velocity.y.abs();
        if vertical_speed < 0.1 && !sneaking {
            let slowdown = 0.4 + vertical_speed * 0.2;
            physics.velocity.x *= slowdown;
            physics.velocity.z *= slowdown;
        }
    }
}

fn check_inside_blocks(
    physics: &mut Physics,
    dimensions: &EntityDimensions,
    world: &World,
    from: Vec3,
    to: Vec3,
    flying: bool,
    effects: Option<&ActiveEffects>,
) {
    let bounding_box_at_target = dimensions.make_bounding_box(to).deflate_all(1.0E-5);

    let delta = to - from;
    if delta.length_squared() < (0.99999_f32 * 0.99999) as f64 {
        let window = ChunkWindow::new(
            &world.chunks,
            BlockPos::from(bounding_box_at_target.min),
            BlockPos::from(bounding_box_at_target.max),
        );
        let blocks = window.read(&world.chunks);
        visit_inside_blocks(
            &blocks,
            from,
            to,
            &bounding_box_at_target,
            physics,
            dimensions,
            flying,
            effects,
        );
    } else {
        visit_inside_blocks(
            world,
            from,
            to,
            &bounding_box_at_target,
            physics,
            dimensions,
            flying,
            effects,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn visit_inside_blocks(
    blocks: &dyn BlockSource,
    from: Vec3,
    to: Vec3,
    bounding_box_at_target: &Aabb,
    physics: &mut Physics,
    dimensions: &EntityDimensions,
    flying: bool,
    effects: Option<&ActiveEffects>,
) {
    let ctx = InsideBlock {
        blocks,
        flying,
        effects,
    };
    for_each_box_traversed_block(from, to, bounding_box_at_target, |traversed_block| {
        let traversed_block_state = blocks.block_state(traversed_block).unwrap_or_default();
        if traversed_block_state.is_air() {
            return;
        }

        handle_entity_inside_block(
            &ctx,
            traversed_block_state,
            traversed_block,
            physics,
            to,
            dimensions,
        );
    });
}

struct InsideBlock<'a> {
    blocks: &'a dyn BlockSource,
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
                    ctx.blocks
                        .block_state(BlockPos::from(position))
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
            let block_above = ctx.blocks.block_state(block_pos.up(1)).unwrap_or_default();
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

pub fn jump_from_ground(
    physics: &mut Physics,
    position: Position,
    look_direction: LookDirection,
    sprinting: Sprinting,
    world: &World,
    active_effects: &ActiveEffects,
    attributes: &Attributes,
) {
    let base_jump = jump_power(world, position, physics, attributes);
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
pub fn update_old_position(mut query: Query<(&mut Physics, &Position), Without<Frozen>>) {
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
// `!(f <= 0.5)` is how vanilla writes it, and it differs from `f > 0.5` for a
// NaN offset
#[allow(clippy::neg_cmp_op_on_partial_ord)]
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
        get_friction_influenced_speed(
            ctx.physics,
            ctx.attributes,
            block_friction,
            ctx.sprinting,
            ctx.abilities,
        ),
        Vec3::new(
            ctx.physics.x_acceleration as f64,
            ctx.physics.y_acceleration as f64,
            ctx.physics.z_acceleration as f64,
        ),
    );

    let velocity = ctx.physics.velocity;
    ctx.physics.velocity = handle_on_climbable(
        velocity,
        OnClimbable(*ctx.on_climbable && !ctx.flying()),
        Position::new(*ctx.position),
        ctx.world,
        ctx.sneaking(),
        ctx.physics,
    );

    move_colliding(ctx, ctx.physics.velocity);

    // ladders: vanilla asks `onClimbable()` again here, at the position
    // after the move (a flying player or a spectator isn't on one)
    if ctx.physics.horizontal_collision || *ctx.jumping {
        let feet = BlockPos::from(*ctx.position);
        if on_climbable_now(ctx)
            || ctx.leather_boots
                && BlockKind::from(ctx.world.get_block_state(feet).unwrap_or_default())
                    == BlockKind::PowderSnow
        {
            ctx.physics.velocity.y = 0.2;
        }
    }

    ctx.physics.velocity
}

/// `Player.onClimbable` where the player is now, for the checks that vanilla
/// makes after the move of a tick. A flying player isn't on a climbable (and
/// a spectator always flies).
pub(crate) fn on_climbable_now(ctx: &MoveCtx) -> bool {
    !ctx.flying() && azalea_entity::on_climbable_at(ctx.world, BlockPos::from(*ctx.position))
}

/// `LivingEntity.handleOnClimbable`: on a ladder the speed is limited, and
/// holding sneak (`isSuppressingSlidingDownLadder`) stops the slide down,
/// except on scaffolding.
fn handle_on_climbable(
    velocity: Vec3,
    on_climbable: OnClimbable,
    position: Position,
    world: &World,
    sneaking: bool,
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
        && sneaking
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

/// `LivingEntity.getFrictionInfluencedSpeed`: on the ground the walking
/// speed against the block's friction, in the air `Player.getFlyingSpeed`.
fn get_friction_influenced_speed(
    physics: &Physics,
    attributes: &Attributes,
    friction: f32,
    sprinting: Sprinting,
    abilities: Option<&PlayerAbilities>,
) -> f32 {
    if physics.on_ground() {
        let speed = attributes.movement_speed.calculate() as f32;
        // network-safe: float division (f64 and f32 don't panic)
        speed * (0.21600002f32 / (friction * friction * friction))
    } else if let Some(abilities) = abilities
        && abilities.flying
    {
        // creative flight
        if *sprinting {
            abilities.flying_speed * 2.
        } else {
            abilities.flying_speed
        }
    } else if *sprinting {
        0.025999999f32
    } else {
        0.02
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

/// `LivingEntity.getJumpPower` without the Jump Boost: the `jump_strength`
/// attribute (0.42 by default) by the block's jump factor.
fn jump_power(
    world: &World,
    position: Position,
    physics: &Physics,
    attributes: &Attributes,
) -> f32 {
    attributes.jump_strength.calculate() as f32 * block_jump_factor(world, position, physics)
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
            apply_effects_from_blocks_one(&mut physics, pos, &dims, world, false, None, false);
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
