mod blocks;
mod discrete_voxel_shape;
pub mod entity_collisions;
mod mergers;
mod shape;
mod shape_offset;
pub mod world_collisions;

use std::sync::LazyLock;

use azalea_block::{BlockState, fluid_state::FluidState};
use azalea_core::{
    aabb::Aabb,
    direction::Axis,
    math::{self, EPSILON},
    position::{BlockPos, Vec3},
};
use azalea_entity::{
    Attributes, Jumping, LookDirection, OnClimbable, Physics, PlayerAbilities, Pose,
    dimensions::EntityDimensions, metadata::Sprinting,
};
use azalea_registry::builtin::BlockKind;
use azalea_world::{ChunkStorage, World};
pub use blocks::BlockWithShape;
pub use discrete_voxel_shape::*;
use entity_collisions::{EntityColliders, get_entity_collisions};
pub use shape::*;
use tracing::warn;

use self::world_collisions::{EntityCollisionContext, get_block_collisions};
use crate::{client_movement::ClientMovementState, travel::no_collision};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MoverType {
    Own,
    Player,
    Piston,
    ShulkerBox,
    Shulker,
}

// Entity.collide
fn collide(ctx: &MoveCtx, movement: Vec3) -> Vec3 {
    if movement.length_squared() == 0.0 {
        return movement;
    }
    let entity_bounding_box = ctx.physics.bounding_box;
    let entity_collisions = get_entity_collisions(
        ctx.world,
        &entity_bounding_box.expand_towards(movement),
        ctx.colliders,
    );
    let world = ctx.world;
    let context = collision_context(ctx, entity_bounding_box.min.y);
    let collided_delta = collide_bounding_box(
        movement,
        &entity_bounding_box,
        world,
        &entity_collisions,
        &context,
    );

    let x_collision = movement.x != collided_delta.x;
    let y_collision = movement.y != collided_delta.y;
    let z_collision = movement.z != collided_delta.z;
    let bl4 = y_collision && movement.y < 0.;

    let max_up_step = get_max_up_step(ctx.attributes);
    if max_up_step > 0. && (bl4 || ctx.physics.on_ground()) && (x_collision || z_collision) {
        let aabb2 = if bl4 {
            entity_bounding_box.move_relative(Vec3::new(0., collided_delta.y, 0.))
        } else {
            entity_bounding_box
        };
        let mut aabb3 = aabb2.expand_towards(Vec3::new(movement.x, max_up_step as f64, movement.z));
        if !bl4 {
            aabb3 = aabb3.expand_towards(Vec3::new(0., -1.0E-5_f32 as f64, 0.));
        }
        let list2 = collect_colliders(ctx.world, &entity_collisions, &aabb3, &context);
        let f = collided_delta.y as f32;
        let mut candidates: Vec<f32> = Vec::new();
        for shape in &list2 {
            for &d in shape.get_coords(Axis::Y) {
                let h = (d - aabb2.min.y) as f32;
                if h < 0. || h == f {
                    continue;
                }
                if h > max_up_step {
                    break;
                }
                if !candidates.iter().any(|c| c.to_bits() == h.to_bits()) {
                    candidates.push(h);
                }
            }
        }
        candidates.sort_by(f32::total_cmp);
        for g in candidates {
            let r = collide_with_shapes(Vec3::new(movement.x, g as f64, movement.z), aabb2, &list2);
            if r.horizontal_distance_squared() > collided_delta.horizontal_distance_squared() {
                let d = entity_bounding_box.min.y - aabb2.min.y;
                return Vec3::new(r.x, r.y - d, r.z);
            }
        }
    }

    collided_delta
}

pub struct MoveCtx<'a> {
    pub mover_type: MoverType,
    pub world: &'a World,
    pub position: &'a mut Vec3,
    pub physics: &'a mut Physics,
    pub colliders: &'a dyn EntityColliders,
    pub physics_state: Option<&'a ClientMovementState>,
    pub attributes: &'a Attributes,
    pub abilities: Option<&'a PlayerAbilities>,
    pub dimensions: &'a EntityDimensions,
    /// Gliding with an elytra this tick (vanilla `isFallFlying`).
    pub fall_flying: bool,

    pub direction: LookDirection,
    pub sprinting: Sprinting,
    pub on_climbable: OnClimbable,
    pub pose: Option<Pose>,
    pub jumping: Jumping,
    pub leather_boots: bool,
}

pub(crate) fn collision_context(ctx: &MoveCtx, entity_bottom: f64) -> EntityCollisionContext {
    let sneaking = ctx.physics_state.is_some_and(|s| s.trying_to_crouch);
    entity_collision_context(
        entity_bottom,
        sneaking,
        ctx.leather_boots,
        ctx.physics.fall_distance,
    )
}

pub(crate) fn entity_collision_context(
    entity_bottom: f64,
    sneaking: bool,
    leather_boots: bool,
    fall_distance: f64,
) -> EntityCollisionContext {
    EntityCollisionContext {
        entity_bottom,
        can_walk_on_powder_snow: leather_boots && !sneaking,
        fall_distance,
    }
}

/// A block's speed factor (vanilla `Block.getSpeedFactor`).
fn speed_factor_of(block: BlockState) -> f32 {
    match BlockKind::from(block) {
        BlockKind::SoulSand | BlockKind::HoneyBlock => 0.4,
        _ => 1.0,
    }
}

/// Vanilla `LivingEntity.getBlockSpeedFactor`: the feet block's factor
/// unless it is 1 (and the feet block is not water or a bubble column), then
/// the block 0.500001 below the feet's; lerped towards 1 by
/// `movement_efficiency`. The block below is in the supporting block's
/// column (`Physics::main_supporting_block_pos`), as vanilla's.
pub(crate) fn block_speed_factor(
    world: &World,
    position: Vec3,
    physics: &Physics,
    attributes: &Attributes,
) -> f32 {
    let feet = world
        .get_block_state(BlockPos::from(position))
        .unwrap_or_default();
    let mut f = speed_factor_of(feet);
    if f == 1.0
        && !matches!(
            BlockKind::from(feet),
            BlockKind::Water | BlockKind::BubbleColumn
        )
    {
        let below = world
            .get_block_state(crate::block_pos_below_that_affects_movement(
                world, position, physics,
            ))
            .unwrap_or_default();
        f = speed_factor_of(below);
    }
    let efficiency = attributes.movement_efficiency.calculate() as f32;
    // Mth.lerp(delta, start, end) = start + delta * (end - start)
    f + efficiency * (1.0 - f)
}

/// The longest move one tick collides over.
///
/// Collision walks every block cell of the swept box, so cost grows with the
/// move. Vanilla 1.21.4 gives at most about 6.75 blocks a tick from one source
/// (entity motion is clamped to 3.9 per axis). 32 leaves room for stacked
/// sources and bounds the box to about 7000 cells on a diagonal.
pub const MAX_MOVE_PER_TICK: f64 = 32.;

/// Move an entity by a given delta, checking for collisions.
///
/// In Mojmap, this is `Entity.move`.
///
/// A non-finite component of the move means no move along that axis. It is also
/// dropped from the velocity, because a NaN there never decays and the body
/// would hover. A move longer than [`MAX_MOVE_PER_TICK`] is scaled down to it
/// with its direction kept, and a finite velocity is left as it is. Both matter
/// for the sneak edge guard (`maybe_back_off_from_edge`), which walks a
/// move back 0.05 at a time. On 1e30 (where `x - 0.05 == x`), inf or NaN it
/// never ended. Vanilla's own loop spins on these too.
pub fn move_colliding(ctx: &mut MoveCtx, mut movement: Vec3) {
    let finite = |v: f64| if v.is_finite() { v } else { 0. };
    movement = Vec3::new(finite(movement.x), finite(movement.y), finite(movement.z));
    let v = ctx.physics.velocity;
    ctx.physics.velocity = Vec3::new(finite(v.x), finite(v.y), finite(v.z));
    let len_sq = movement.length_squared();
    if len_sq > MAX_MOVE_PER_TICK * MAX_MOVE_PER_TICK {
        // `len_sq` may be inf for finite components near f64::MAX: scale in two
        // steps
        let m = movement.x.abs().max(movement.y.abs()).max(movement.z.abs());
        // network-safe: float division never panics; m > 0 here (the move is
        // longer than 32)
        let unit = Vec3::new(movement.x / m, movement.y / m, movement.z / m);
        // network-safe: float division never panics; unit.length() >= 1 (one
        // component is +-1)
        let k = MAX_MOVE_PER_TICK / unit.length();
        movement = Vec3::new(unit.x * k, unit.y * k, unit.z * k);
    }

    // TODO: do all these

    // if self.no_physics {
    //     return;
    // };

    // if (var1 == MoverType.PISTON) {
    //     var2 = this.limitPistonMovement(var2);
    //     if (var2.equals(Vec3.ZERO)) {
    //        return;
    //     }
    // }

    // vanilla: a block the entity was inside (cobweb) scales this move once
    let stuck = ctx.physics.stuck_speed_multiplier;
    if stuck.length_squared() > EPSILON {
        movement = Vec3::new(
            movement.x * stuck.x,
            movement.y * stuck.y,
            movement.z * stuck.z,
        );
        ctx.physics.stuck_speed_multiplier = Vec3::ZERO;
        ctx.physics.velocity = Vec3::ZERO;
    }

    movement = maybe_back_off_from_edge(ctx, movement);
    let collide_result = collide(ctx, movement);
    let supporting_context = collision_context(ctx, ctx.position.y + collide_result.y);

    let move_distance_sqr = collide_result.length_squared();

    let position = &mut ctx.position;
    let physics = &mut *ctx.physics;
    let world = ctx.world;

    if move_distance_sqr > EPSILON || movement.length_squared() - move_distance_sqr < EPSILON {
        // TODO: fall damage

        let new_pos = {
            Vec3 {
                x: position.x + collide_result.x,
                y: position.y + collide_result.y,
                z: position.z + collide_result.z,
            }
        };

        if new_pos != **position {
            **position = new_pos;
        }
    }

    let x_collision = !math::equal(movement.x, collide_result.x);
    let z_collision = !math::equal(movement.z, collide_result.z);
    let horizontal_collision = x_collision || z_collision;
    physics.horizontal_collision = horizontal_collision;

    let vertical_collision = movement.y != collide_result.y;
    physics.vertical_collision = vertical_collision;
    let on_ground = vertical_collision && movement.y < 0.;
    physics.set_on_ground(on_ground);
    // vanilla `checkSupportingBlock(onGround, movement)`, on the box at the
    // new position (vanilla's setPos rebuilt it)
    if on_ground {
        let b = ctx.dimensions.make_bounding_box(**position);
        let below = Aabb {
            min: Vec3::new(b.min.x, b.min.y - 1.0E-6, b.min.z),
            max: Vec3::new(b.max.x, b.min.y, b.max.z),
        };
        let mut found =
            world_collisions::find_supporting_block(world, **position, &below, &supporting_context);
        if found.is_some() || physics.on_ground_no_blocks {
            physics.main_supporting_block_pos = found;
        } else {
            let back = Vec3::new(-collide_result.x, 0., -collide_result.z);
            found = world_collisions::find_supporting_block(
                world,
                **position,
                &Aabb {
                    min: below.min + back,
                    max: below.max + back,
                },
                &supporting_context,
            );
            physics.main_supporting_block_pos = found;
        }
        physics.on_ground_no_blocks = found.is_none();
    } else {
        physics.on_ground_no_blocks = false;
        physics.main_supporting_block_pos = None;
    }

    // TODO: minecraft checks for a "minor" horizontal collision here

    check_fall_damage(physics, collide_result.y);

    // if self.isRemoved() { return; }

    if horizontal_collision {
        let delta_movement = &physics.velocity;
        physics.velocity = Vec3 {
            x: if x_collision { 0. } else { delta_movement.x },
            y: delta_movement.y,
            z: if z_collision { 0. } else { delta_movement.z },
        }
    }

    if vertical_collision {
        // blockBelow.updateEntityAfterFallOn(this.level, this);
        // the default implementation of updateEntityAfterFallOn sets the y
        // movement to 0
        physics.velocity.y = 0.;
    }

    if on_ground {
        // blockBelow.stepOn(this.level, blockPosBelow, blockStateBelow,
        // this);
    }

    // sounds

    // vanilla `getBlockSpeedFactor` (soul sand), after the move; `Player`'s
    // is 1 while flying or gliding
    let flying = ctx.abilities.is_some_and(|a| a.flying);
    let f = if flying || ctx.fall_flying {
        1.0
    } else {
        block_speed_factor(world, **position, physics, ctx.attributes) as f64
    };
    physics.velocity = Vec3::new(
        physics.velocity.x * f,
        physics.velocity.y,
        physics.velocity.z * f,
    );

    // if (this.level.getBlockStatesIfLoaded(this.
    // getBoundingBox().deflate(1.0E-6D)).noneMatch((var0) -> {
    //    return var0.is(BlockTags.FIRE) || var0.is(Blocks.LAVA);
    // })) {
    //    if (this.remainingFireTicks <= 0) {
    //       this.setRemainingFireTicks(-this.getFireImmuneTicks());
    //    }

    //    if (this.wasOnFire && (this.isInPowderSnow ||
    // this.isInWaterRainOrBubble())) {       this.
    // playEntityOnFireExtinguishedSound();    }
    // }

    // if (this.isOnFire() && (this.isInPowderSnow ||
    // this.isInWaterRainOrBubble())) {    this.setRemainingFireTicks(-this.
    // getFireImmuneTicks()); }
}

fn check_fall_damage(physics: &mut Physics, delta_y: f64) {
    if !physics.is_in_water() && delta_y < 0. {
        physics.fall_distance -= delta_y as f32 as f64;
    }

    if physics.on_ground() {
        // vanilla calls block.fallOn here but it's not relevant for us

        physics.fall_distance = 0.;
    }
}

fn maybe_back_off_from_edge(move_ctx: &mut MoveCtx, mut movement: Vec3) -> Vec3 {
    let is_staying_on_ground_surface = move_ctx.physics_state.is_some_and(|s| s.trying_to_crouch);
    let max_up_step = get_max_up_step(move_ctx.attributes);

    let fall_ctx = CanFallAtLeastCtx {
        physics: move_ctx.physics,
        world: move_ctx.world,
        colliders: move_ctx.colliders,
        context: collision_context(move_ctx, move_ctx.physics.bounding_box.min.y),
    };

    let Some(abilities) = move_ctx.abilities else {
        return movement;
    };

    let is_backing_off = !abilities.flying
        && movement.y <= 0.
        && matches!(move_ctx.mover_type, MoverType::Own | MoverType::Player)
        && is_staying_on_ground_surface
        && is_above_ground(&fall_ctx, max_up_step);
    if !is_backing_off {
        return movement;
    }

    let min_movement = 0.05;
    let min_movement_x = movement.x.signum() * min_movement;
    let min_movement_z = movement.z.signum() * min_movement;

    while movement.x != 0. && can_fall_at_least(&fall_ctx, movement.x, 0., max_up_step as f64) {
        if movement.x.abs() <= min_movement {
            movement.x = 0.;
            break;
        }

        movement.x -= min_movement_x
    }
    while movement.z != 0. && can_fall_at_least(&fall_ctx, 0., movement.z, max_up_step as f64) {
        if movement.z.abs() <= min_movement {
            movement.z = 0.;
            break;
        }

        movement.z -= min_movement_z
    }
    while movement.x != 0.0
        && movement.z != 0.0
        && can_fall_at_least(&fall_ctx, movement.x, movement.z, max_up_step as f64)
    {
        if movement.x.abs() <= min_movement {
            movement.x = 0.;
        } else {
            movement.x -= min_movement_x;
        }
        if movement.z.abs() <= min_movement {
            movement.z = 0.;
        } else {
            movement.z -= min_movement_z;
        }
    }

    movement
}

fn get_max_up_step(attributes: &Attributes) -> f32 {
    // this would be different if we were riding an entity
    attributes.step_height.calculate() as f32
}

fn is_above_ground(ctx: &CanFallAtLeastCtx, max_up_step: f32) -> bool {
    ctx.physics.on_ground()
        && ctx.physics.fall_distance < max_up_step as f64
        && !can_fall_at_least(ctx, 0., 0., max_up_step as f64 - ctx.physics.fall_distance)
}

pub struct CanFallAtLeastCtx<'a> {
    physics: &'a Physics,
    world: &'a World,
    colliders: &'a dyn EntityColliders,
    context: EntityCollisionContext,
}

fn can_fall_at_least(
    ctx: &CanFallAtLeastCtx,
    delta_x: f64,
    delta_z: f64,
    max_up_step: f64,
) -> bool {
    let aabb = ctx.physics.bounding_box;
    let aabb = Aabb {
        min: Vec3 {
            x: aabb.min.x + EPSILON + delta_x,
            y: aabb.min.y - max_up_step - EPSILON,
            z: aabb.min.z + EPSILON + delta_z,
        },
        max: Vec3 {
            x: aabb.max.x - EPSILON + delta_x,
            y: aabb.min.y,
            z: aabb.max.z - EPSILON + delta_z,
        },
    };
    no_collision(ctx.world, ctx.colliders, &aabb, &ctx.context)
}

fn collect_colliders(
    world: &World,
    entity_collisions: &[VoxelShape],
    aabb: &Aabb,
    context: &EntityCollisionContext,
) -> Vec<VoxelShape> {
    let mut collision_boxes: Vec<VoxelShape> = Vec::with_capacity(entity_collisions.len() + 1);

    if !entity_collisions.is_empty() {
        collision_boxes.extend_from_slice(entity_collisions);
    }

    // TODO: world border

    collision_boxes.extend(get_block_collisions(world, aabb, context));
    collision_boxes
}

fn collide_bounding_box(
    movement: Vec3,
    entity_bounding_box: &Aabb,
    world: &World,
    entity_collisions: &[VoxelShape],
    context: &EntityCollisionContext,
) -> Vec3 {
    let collision_boxes = collect_colliders(
        world,
        entity_collisions,
        &entity_bounding_box.expand_towards(movement),
        context,
    );
    collide_with_shapes(movement, *entity_bounding_box, &collision_boxes)
}

fn collide_with_shapes(
    mut movement: Vec3,
    mut entity_box: Aabb,
    collision_boxes: &[VoxelShape],
) -> Vec3 {
    if collision_boxes.is_empty() {
        return movement;
    }

    if movement.y != 0. {
        movement.y = Shapes::collide(Axis::Y, &entity_box, collision_boxes, movement.y);
        if movement.y != 0. {
            entity_box = entity_box.move_relative(Vec3::new(0., movement.y, 0.));
        }
    }

    // whether the player is moving more in the z axis than x
    // this is done to fix a movement bug, minecraft does this too
    let more_z_movement = movement.x.abs() < movement.z.abs();

    if more_z_movement && movement.z != 0. {
        movement.z = Shapes::collide(Axis::Z, &entity_box, collision_boxes, movement.z);
        if movement.z != 0. {
            entity_box = entity_box.move_relative(Vec3::new(0., 0., movement.z));
        }
    }

    if movement.x != 0. {
        movement.x = Shapes::collide(Axis::X, &entity_box, collision_boxes, movement.x);
        if movement.x != 0. {
            entity_box = entity_box.move_relative(Vec3::new(movement.x, 0., 0.));
        }
    }

    if !more_z_movement && movement.z != 0. {
        movement.z = Shapes::collide(Axis::Z, &entity_box, collision_boxes, movement.z);
    }

    movement
}

/// Get the [`VoxelShape`] for the given fluid state.
///
/// The world and position are required so it can check if the block above is
/// also the same fluid type.
pub fn fluid_shape(fluid: &FluidState, world: &ChunkStorage, pos: BlockPos) -> &'static VoxelShape {
    if fluid.amount == 9 {
        let fluid_state_above = world.get_fluid_state(pos.up(1)).unwrap_or_default();
        if fluid_state_above.kind == fluid.kind {
            return &BLOCK_SHAPE;
        }
    }
    if fluid.amount > 9 {
        warn!("Tried to calculate shape for fluid with height > 9: {fluid:?} at {pos}");
        return &EMPTY_SHAPE;
    }

    // pre-calculate these in a LazyLock so this function can return a
    // reference instead

    static FLUID_SHAPES: LazyLock<[VoxelShape; 10]> = LazyLock::new(|| {
        [
            calculate_shape_for_fluid(0),
            calculate_shape_for_fluid(1),
            calculate_shape_for_fluid(2),
            calculate_shape_for_fluid(3),
            calculate_shape_for_fluid(4),
            calculate_shape_for_fluid(5),
            calculate_shape_for_fluid(6),
            calculate_shape_for_fluid(7),
            calculate_shape_for_fluid(8),
            calculate_shape_for_fluid(9),
        ]
    });

    // network-safe: amount is at most 8 (FluidState::from: 8, or 8 - level
    // saturating), the table has 10
    &FLUID_SHAPES[fluid.amount as usize]
}
fn calculate_shape_for_fluid(amount: u8) -> VoxelShape {
    box_shape(0.0, 0.0, 0.0, 1.0, (f32::from(amount) / 9.0) as f64, 1.0)
}

/// Whether the block is treated as "motion blocking".
///
/// This is marked as deprecated in Minecraft.
pub fn legacy_blocks_motion(block: BlockState) -> bool {
    if block == BlockState::AIR {
        // fast path
        return false;
    }

    let registry_block = BlockKind::from(block);
    legacy_calculate_solid(block)
        && registry_block != BlockKind::Cobweb
        && registry_block != BlockKind::BambooSapling
}

pub fn legacy_calculate_solid(block: BlockState) -> bool {
    // force_solid has to be checked before anything else
    if let Some(solid) = block.behavior().force_solid {
        return solid;
    }

    let shape = block.base_collision_shape();
    if shape.is_empty() {
        return false;
    }
    let bounds = shape.bounds();
    bounds.size() >= 0.7291666666666666 || bounds.get_size(Axis::Y) >= 1.0
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use azalea_core::position::ChunkPos;
    use azalea_entity::dimensions::calculate_dimensions;
    use azalea_registry::builtin::EntityKind;
    use azalea_world::Chunk;
    use parking_lot::RwLock;

    use super::{entity_collisions::NoEntityColliders, *};

    fn world_with(blocks: &[(i32, i32, i32, BlockState)]) -> (World, Vec<Arc<RwLock<Chunk>>>) {
        let mut world = World::default();
        let keep = vec![world.chunks.upsert(ChunkPos::new(0, 0), Chunk::default())];
        for &(x, y, z, b) in blocks {
            world.chunks.set_block_state(BlockPos::new(x, y, z), b);
        }
        (world, keep)
    }

    fn ground(y: i32) -> Vec<(i32, i32, i32, BlockState)> {
        let stone: BlockState = BlockKind::Stone.into();
        (-1..=2).map(|x| (x, y, 0, stone)).collect()
    }

    fn run(world: &World, pos: Vec3, on_ground: bool, movement: Vec3) -> Vec3 {
        let dimensions = calculate_dimensions(EntityKind::Player, Pose::Standing);
        let mut physics = Physics::new(&dimensions, pos);
        physics.set_on_ground(on_ground);
        let mut attributes = Attributes::new(EntityKind::Player);
        attributes.step_height.base = 1.0;
        let mut position = pos;
        let colliders = NoEntityColliders;
        let ctx = MoveCtx {
            mover_type: MoverType::Own,
            world,
            position: &mut position,
            physics: &mut physics,
            colliders: &colliders,
            physics_state: None,
            attributes: &attributes,
            abilities: None,
            dimensions: &dimensions,
            fall_flying: false,
            direction: LookDirection::default(),
            sprinting: Sprinting(false),
            on_climbable: OnClimbable(false),
            pose: None,
            jumping: Jumping(false),
            leather_boots: false,
        };
        collide(&ctx, movement)
    }

    #[test]
    fn steps_up_full_block_on_ground() {
        let stone: BlockState = BlockKind::Stone.into();
        let mut blocks = ground(63);
        blocks.push((1, 64, 0, stone));
        let (world, _keep) = world_with(&blocks);
        let delta = run(
            &world,
            Vec3::new(0.5, 64., 0.5),
            true,
            Vec3::new(0.3, -0.25, 0.),
        );
        assert_eq!(delta, Vec3::new(0.3, 1.0, 0.));
    }

    #[test]
    fn steps_up_slab_on_ground() {
        let slab: BlockState = azalea_block::blocks::StoneSlab {
            kind: azalea_block::properties::SlabKind::Bottom,
            waterlogged: false,
        }
        .into();
        let mut blocks = ground(63);
        blocks.push((1, 64, 0, slab));
        let (world, _keep) = world_with(&blocks);
        let delta = run(
            &world,
            Vec3::new(0.5, 64., 0.5),
            true,
            Vec3::new(0.3, -0.25, 0.),
        );
        assert_eq!(delta, Vec3::new(0.3, 0.5, 0.));
    }

    #[test]
    fn jump_beside_head_height_block_gives_no_step() {
        let stone: BlockState = BlockKind::Stone.into();
        let mut blocks = ground(63);
        blocks.push((1, 65, 0, stone));
        let (world, _keep) = world_with(&blocks);
        let delta = run(
            &world,
            Vec3::new(0.5, 64., 0.5),
            true,
            Vec3::new(0.3, 0.42, 0.),
        );
        assert_eq!(delta.y, 0.42);
        assert_eq!(delta.z, 0.);
        assert!((delta.x - 0.2).abs() < 1e-6, "x delta {delta:?}");
    }

    #[test]
    fn falling_onto_ledge_edge_steps_up() {
        let stone: BlockState = BlockKind::Stone.into();
        let mut blocks = ground(62);
        blocks.push((1, 63, 0, stone));
        let (world, _keep) = world_with(&blocks);
        let delta = run(
            &world,
            Vec3::new(0.5, 63.5, 0.5),
            false,
            Vec3::new(0.3, -0.75, 0.),
        );
        assert_eq!(delta, Vec3::new(0.3, 0.5, 0.));
    }
}
