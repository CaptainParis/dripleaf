use std::{borrow::Cow, collections::HashSet};

use azalea_block::{
    BlockState,
    fluid_state::{FluidKind, FluidState},
};
use azalea_core::{
    aabb::Aabb,
    cursor3d::Cursor3d,
    direction::{Axis, Direction},
    hit_result::BlockHitResult,
    math::{self, EPSILON, lerp},
    position::{BlockPos, Vec3},
};
use azalea_registry::{builtin::BlockKind, tags};
use azalea_world::ChunkStorage;

use crate::collision::{BlockWithShape, EMPTY_SHAPE, VoxelShape};

#[derive(Clone, Debug)]
pub struct ClipContext {
    pub from: Vec3,
    pub to: Vec3,
    pub block_shape_type: BlockShapeType,
    pub fluid_pick_type: FluidPickType,
    // pub collision_context: EntityCollisionContext,
}
impl ClipContext {
    /// Get the shape of given block, using the type of shape set in
    /// [`Self::block_shape_type`].
    pub fn block_shape(&self, block_state: BlockState, pos: BlockPos) -> Cow<'static, VoxelShape> {
        // minecraft passes in the world and blockpos to this function but it's
        // not actually necessary. it is for fluid_shape though
        match self.block_shape_type {
            BlockShapeType::Collider => block_state.collision_shape(pos),
            BlockShapeType::Outline => block_state.outline_shape(pos),
            BlockShapeType::Visual => block_state.collision_shape(pos),
            BlockShapeType::FallDamageResetting => {
                if tags::blocks::FALL_DAMAGE_RESETTING.contains(&BlockKind::from(block_state)) {
                    block_state.collision_shape(pos)
                } else {
                    Cow::Borrowed(&EMPTY_SHAPE)
                }
            }
        }
    }

    pub fn fluid_shape(
        &self,
        fluid_state: FluidState,
        world: &ChunkStorage,
        pos: BlockPos,
    ) -> &VoxelShape {
        if self.fluid_pick_type.can_pick(&fluid_state) {
            crate::collision::fluid_shape(&fluid_state, world, pos)
        } else {
            &EMPTY_SHAPE
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum BlockShapeType {
    /// The shape that's used for collision.
    Collider,
    /// The block outline that renders when your cursor is over a block.
    Outline,
    /// Used by entities when considering their line of sight.
    ///
    /// TODO: visual block shape isn't implemented (it'll just return the
    /// collider shape), that's correct for most blocks though
    Visual,
    FallDamageResetting,
}
#[derive(Clone, Copy, Debug)]
pub enum FluidPickType {
    None,
    SourceOnly,
    Any,
    Water,
}
impl FluidPickType {
    pub fn can_pick(&self, fluid_state: &FluidState) -> bool {
        match self {
            Self::None => false,
            Self::SourceOnly => fluid_state.amount == 8 && !fluid_state.falling,
            Self::Any => fluid_state.kind != FluidKind::Empty,
            Self::Water => fluid_state.kind == FluidKind::Water,
        }
    }
}

pub fn clip(chunk_storage: &ChunkStorage, context: ClipContext) -> BlockHitResult {
    traverse_blocks(
        context.from,
        context.to,
        context,
        |ctx, block_pos| {
            let block_state = chunk_storage.get_block_state(block_pos).unwrap_or_default();
            let fluid_state = FluidState::from(block_state);

            let block_shape = ctx.block_shape(block_state, block_pos);
            let interaction_clip = block_shape.clip(ctx.from, ctx.to, block_pos);
            let fluid_shape = ctx.fluid_shape(fluid_state, chunk_storage, block_pos);
            let fluid_clip = fluid_shape.clip(ctx.from, ctx.to, block_pos);

            let distance_to_interaction = interaction_clip
                .as_ref()
                .map(|hit| ctx.from.distance_squared_to(hit.location))
                .unwrap_or(f64::MAX);
            let distance_to_fluid = fluid_clip
                .as_ref()
                .map(|hit| ctx.from.distance_squared_to(hit.location))
                .unwrap_or(f64::MAX);

            if distance_to_interaction <= distance_to_fluid {
                interaction_clip
            } else {
                fluid_clip
            }
        },
        |context| {
            let vec = context.from - context.to;
            BlockHitResult::miss(context.to, Direction::nearest(vec))
        },
    )
}

pub fn traverse_blocks<C, T>(
    from: Vec3,
    to: Vec3,
    context: C,
    get_hit_result: impl Fn(&C, BlockPos) -> Option<T>,
    get_miss_result: impl Fn(&C) -> T,
) -> T {
    if from == to {
        return get_miss_result(&context);
    }

    let right_after_end = Vec3 {
        x: lerp(-EPSILON, to.x, from.x),
        y: lerp(-EPSILON, to.y, from.y),
        z: lerp(-EPSILON, to.z, from.z),
    };

    let right_before_start = Vec3 {
        x: lerp(-EPSILON, from.x, to.x),
        y: lerp(-EPSILON, from.y, to.y),
        z: lerp(-EPSILON, from.z, to.z),
    };

    let mut current_block = BlockPos::from(right_before_start);
    if let Some(data) = get_hit_result(&context, current_block) {
        return data;
    }

    let vec = right_after_end - right_before_start;
    // a ray through non-finite coordinates never reaches its end (NaN
    // compares false), and one between far-apart positions would walk every
    // block on the way; a ray crosses at most |dx| + |dy| + |dz| + 3 blocks
    if !(vec.x.is_finite() && vec.y.is_finite() && vec.z.is_finite()) {
        return get_miss_result(&context);
    }
    let mut steps_left = (vec.x.abs() + vec.y.abs() + vec.z.abs()).min(1e6) as u32 + 4;

    let vec_sign = Vec3 {
        x: math::sign(vec.x),
        y: math::sign(vec.y),
        z: math::sign(vec.z),
    };

    #[rustfmt::skip]
    let percentage_step = Vec3 {
        // network-safe: float division (f64 and f32 don't panic)
        x: if vec_sign.x == 0. { f64::MAX } else { vec_sign.x / vec.x },
        // network-safe: float division (f64 and f32 don't panic)
        y: if vec_sign.y == 0. { f64::MAX } else { vec_sign.y / vec.y },
        // network-safe: float division (f64 and f32 don't panic)
        z: if vec_sign.z == 0. { f64::MAX } else { vec_sign.z / vec.z },
    };

    let mut percentage = Vec3 {
        x: percentage_step.x
            * if vec_sign.x > 0. {
                1. - math::fract(right_before_start.x)
            } else {
                math::fract(right_before_start.x)
            },
        y: percentage_step.y
            * if vec_sign.y > 0. {
                1. - math::fract(right_before_start.y)
            } else {
                math::fract(right_before_start.y)
            },
        z: percentage_step.z
            * if vec_sign.z > 0. {
                1. - math::fract(right_before_start.z)
            } else {
                math::fract(right_before_start.z)
            },
    };

    loop {
        if percentage.x > 1. && percentage.y > 1. && percentage.z > 1. || steps_left == 0 {
            return get_miss_result(&context);
        }
        steps_left -= 1;

        // wrapping, as Java's int arithmetic in vanilla
        if percentage.x < percentage.y {
            if percentage.x < percentage.z {
                current_block.x = current_block.x.wrapping_add(vec_sign.x as i32);
                percentage.x += percentage_step.x;
            } else {
                current_block.z = current_block.z.wrapping_add(vec_sign.z as i32);
                percentage.z += percentage_step.z;
            }
        } else if percentage.y < percentage.z {
            current_block.y = current_block.y.wrapping_add(vec_sign.y as i32);
            percentage.y += percentage_step.y;
        } else {
            current_block.z = current_block.z.wrapping_add(vec_sign.z as i32);
            percentage.z += percentage_step.z;
        }

        if let Some(data) = get_hit_result(&context, current_block) {
            return data;
        }
    }
}

/// Blocks in the order they were first added, each once (vanilla's
/// `ObjectLinkedOpenHashSet` in `BlockGetter.boxTraverseBlocks`): the order
/// is the order `checkInsideBlocks` applies block effects in, which matters
/// where they clamp (a bubble column's pushes are capped).
#[derive(Debug, Default)]
pub struct TraversedBlocks {
    seen: HashSet<BlockPos>,
    order: Vec<BlockPos>,
}
impl TraversedBlocks {
    pub fn insert(&mut self, pos: BlockPos) {
        if self.seen.insert(pos) {
            self.order.push(pos);
        }
    }
    pub fn into_vec(self) -> Vec<BlockPos> {
        self.order
    }
}

/// Vanilla `BlockGetter.boxTraverseBlocks`: the blocks in `aabb` and those
/// its min corner crossed on the way from `from` to `to`, in vanilla's
/// order (the swept ones first), each once.
pub fn box_traverse_blocks(from: Vec3, to: Vec3, aabb: &Aabb) -> Vec<BlockPos> {
    let mut blocks = Vec::new();
    for_each_box_traversed_block(from, to, aabb, |pos| blocks.push(pos));
    blocks
}

/// Give `visit` the blocks of [`box_traverse_blocks`], in its order.
///
/// A move of less than a block, which is nearly every tick's, visits the
/// blocks of `aabb` as they are walked: there is no list of them and no
/// allocation. A longer move collects its blocks first, since a block that
/// the sweep already gave must not be given again.
pub fn for_each_box_traversed_block(
    from: Vec3,
    to: Vec3,
    aabb: &Aabb,
    mut visit: impl FnMut(BlockPos),
) {
    let delta = to - from;
    let traversed_blocks = Cursor3d::new(BlockPos::from(aabb.min), BlockPos::from(aabb.max));
    if delta.length_squared() < (0.99999_f32 * 0.99999) as f64 {
        for block in traversed_blocks {
            visit(block.pos);
        }
        return;
    }

    let mut traversed_and_collided_blocks = TraversedBlocks::default();
    let target_min_pos = aabb.min;
    let from_min_pos = target_min_pos - delta;
    add_collisions_along_travel(
        &mut traversed_and_collided_blocks,
        from_min_pos,
        target_min_pos,
        *aabb,
    );
    for pos in traversed_blocks.map(|c| c.pos) {
        traversed_and_collided_blocks.insert(pos);
    }
    for pos in traversed_and_collided_blocks.into_vec() {
        visit(pos);
    }
}

pub fn add_collisions_along_travel(
    collisions: &mut TraversedBlocks,
    from: Vec3,
    to: Vec3,
    aabb: Aabb,
) {
    let delta = to - from;
    let mut min_x = from.x.floor() as i32;
    let mut min_y = from.y.floor() as i32;
    let mut min_z = from.z.floor() as i32;
    let direction_x = math::sign_as_int(delta.x);
    let direction_y = math::sign_as_int(delta.y);
    let direction_z = math::sign_as_int(delta.z);
    let step_x = if direction_x == 0 {
        f64::MAX
    } else {
        // network-safe: float division (f64 and f32 don't panic)
        direction_x as f64 / delta.x
    };
    let step_y = if direction_y == 0 {
        f64::MAX
    } else {
        // network-safe: float division (f64 and f32 don't panic)
        direction_y as f64 / delta.y
    };
    let step_z = if direction_z == 0 {
        f64::MAX
    } else {
        // network-safe: float division (f64 and f32 don't panic)
        direction_z as f64 / delta.z
    };
    let mut cur_x = step_x
        * if direction_x > 0 {
            1. - math::fract(from.x)
        } else {
            math::fract(from.x)
        };
    let mut cur_y = step_y
        * if direction_y > 0 {
            1. - math::fract(from.y)
        } else {
            math::fract(from.y)
        };
    let mut cur_z = step_z
        * if direction_z > 0 {
            1. - math::fract(from.z)
        } else {
            math::fract(from.z)
        };
    let mut step_count = 0;

    while cur_x <= 1. || cur_y <= 1. || cur_z <= 1. {
        // wrapping, as Java's int arithmetic in vanilla
        if cur_x < cur_y {
            if cur_x < cur_z {
                min_x = min_x.wrapping_add(direction_x);
                cur_x += step_x;
            } else {
                min_z = min_z.wrapping_add(direction_z);
                cur_z += step_z;
            }
        } else if cur_y < cur_z {
            min_y = min_y.wrapping_add(direction_y);
            cur_y += step_y;
        } else {
            min_z = min_z.wrapping_add(direction_z);
            cur_z += step_z;
        }

        if step_count > 16 {
            break;
        }
        step_count += 1;

        let Some(clip_location) = Aabb::clip_with_from_and_to(
            Vec3::new(min_x as f64, min_y as f64, min_z as f64),
            Vec3::new(
                min_x.wrapping_add(1) as f64,
                min_y.wrapping_add(1) as f64,
                min_z.wrapping_add(1) as f64,
            ),
            from,
            to,
        ) else {
            continue;
        };

        let initial_max_x = clip_location
            .x
            .clamp(min_x as f64 + 1.0E-5, min_x as f64 + 1.0 - 1.0E-5);
        let initial_max_y = clip_location
            .y
            .clamp(min_y as f64 + 1.0E-5, min_y as f64 + 1.0 - 1.0E-5);
        let initial_max_z = clip_location
            .z
            .clamp(min_z as f64 + 1.0E-5, min_z as f64 + 1.0 - 1.0E-5);
        let max_x = (initial_max_x + aabb.get_size(Axis::X)).floor() as i32;
        let max_y = (initial_max_y + aabb.get_size(Axis::Y)).floor() as i32;
        let max_z = (initial_max_z + aabb.get_size(Axis::Z)).floor() as i32;

        for x in min_x..=max_x {
            for y in min_y..=max_y {
                for z in min_z..=max_z {
                    collisions.insert(BlockPos::new(x, y, z));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    // vanilla's order, each block once, the same on every call (a HashSet's
    // iteration order differed between calls)
    #[test]
    fn box_traverse_blocks_keeps_vanilla_order() {
        let p = |x, y, z| BlockPos::new(x, y, z);
        let aabb = Aabb {
            min: Vec3::new(3.7, 64.5, 0.7),
            max: Vec3::new(4.3, 66.0, 1.3),
        };
        // a move under a block: the box alone, x fastest, then y, then z
        // (`BlockPos.betweenClosed`)
        let short = box_traverse_blocks(Vec3::new(3.5, 64.5, 1.), Vec3::new(4., 64.5, 1.), &aabb);
        let mut want = Vec::new();
        for z in 0..=1 {
            for y in 64..=66 {
                for x in 3..=4 {
                    want.push(p(x, y, z));
                }
            }
        }
        assert_eq!(short, want);
        // a longer move: the min corner's sweep first (cells x outer, y, z
        // inner, as `addCollisionsAlongTravel`), then the rest of the box
        let to = Vec3::new(4., 64.8, 1.);
        let long = box_traverse_blocks(Vec3::new(1.3, 64.2, 0.6), to, &aabb);
        #[rustfmt::skip]
        let want = [
            // the sweep (z innermost within each step's cells)
            p(1, 64, 0), p(1, 65, 0), p(2, 64, 0), p(2, 65, 0), p(2, 64, 1), p(2, 65, 1),
            p(3, 64, 0), p(3, 64, 1), p(3, 65, 0), p(3, 65, 1), p(4, 64, 0), p(4, 65, 0),
            // then the box's cells not seen yet, x fastest
            p(3, 66, 0), p(4, 66, 0), p(4, 64, 1), p(4, 65, 1), p(3, 66, 1), p(4, 66, 1),
        ];
        assert_eq!(long, want);
        for _ in 0..32 {
            assert_eq!(
                box_traverse_blocks(Vec3::new(1.3, 64.2, 0.6), to, &aabb),
                long
            );
        }
    }

    /// `box_traverse_blocks` as it was before it gave its blocks to a
    /// visitor.
    fn old_box_traverse_blocks(from: Vec3, to: Vec3, aabb: &Aabb) -> Vec<BlockPos> {
        let delta = to - from;
        let traversed_blocks = Cursor3d::new(BlockPos::from(aabb.min), BlockPos::from(aabb.max));
        if delta.length_squared() < (0.99999_f32 * 0.99999) as f64 {
            return traversed_blocks.map(|c| c.pos).collect();
        }

        let mut traversed_and_collided_blocks = TraversedBlocks::default();
        let target_min_pos = aabb.min;
        let from_min_pos = target_min_pos - delta;
        add_collisions_along_travel(
            &mut traversed_and_collided_blocks,
            from_min_pos,
            target_min_pos,
            *aabb,
        );
        for pos in traversed_blocks.map(|c| c.pos) {
            traversed_and_collided_blocks.insert(pos);
        }
        traversed_and_collided_blocks.into_vec()
    }

    // The visitor gets the blocks of the old list, in its order: for moves
    // of nothing, of less than a block (also right at the length that
    // decides), of several blocks, and of NaN and infinity; with boxes of
    // every size of `entity_box`, at negative coordinates too.
    #[test]
    fn traversed_blocks_are_unchanged() {
        use crate::collision::differential::{Rng, entity_box};

        let mut rng = Rng::new(21);
        let limit = ((0.99999_f32 * 0.99999) as f64).sqrt();
        let (mut cases, mut short, mut long, mut blocks) = (0u64, 0u64, 0u64, 0u64);
        for _ in 0..200_000 {
            let aabb = entity_box(&mut rng);
            let part = |rng: &mut Rng| match rng.below(8) {
                0 => 0.,
                1 => rng.nudge(),
                2 => (rng.unit() - 0.5) * 12.,
                3 => rng.pick(&[1., -1., limit, -limit, 0.99999, -0.99999]) + rng.nudge(),
                _ => (rng.unit() - 0.5) * 1.2,
            };
            let mut delta = Vec3::new(part(&mut rng), part(&mut rng), part(&mut rng));
            if rng.chance(8) {
                // along one axis, where the length is that part exactly
                let keep = rng.below(3);
                delta = Vec3::new(
                    if keep == 0 { delta.x } else { 0. },
                    if keep == 1 { delta.y } else { 0. },
                    if keep == 2 { delta.z } else { 0. },
                );
            }
            if rng.chance(500) {
                delta.x = rng.pick(&[f64::NAN, f64::INFINITY, f64::NEG_INFINITY]);
            }
            let to = Vec3::new(
                (aabb.min.x + aabb.max.x) / 2.,
                aabb.min.y,
                (aabb.min.z + aabb.max.z) / 2.,
            );
            let from = to - delta;

            let old = old_box_traverse_blocks(from, to, &aabb);
            assert_eq!(box_traverse_blocks(from, to, &aabb), old, "{from:?} {to:?}");
            let mut visited = Vec::new();
            for_each_box_traversed_block(from, to, &aabb, |pos| visited.push(pos));
            assert_eq!(visited, old, "{from:?} {to:?}");

            cases += 1;
            blocks += old.len() as u64;
            if (to - from).length_squared() < (0.99999_f32 * 0.99999) as f64 {
                short += 1;
            } else {
                long += 1;
            }
        }
        assert_eq!(cases, 200_000);
        // both ways through the function are taken, and blocks are given
        assert!(short > cases / 4, "{short}");
        assert!(long > cases / 4, "{long}");
        assert!(blocks > cases * 4, "{blocks}");
    }

    // found by fuzzing: block steps past i32::MAX overflowed and panicked
    #[test]
    fn travel_at_the_edge_of_i32_wraps_as_vanilla() {
        let edge = i32::MAX as f64 - 0.5;
        let aabb = Aabb {
            min: Vec3::new(edge, 64., 0.),
            max: Vec3::new(edge + 0.6, 65.8, 0.6),
        };
        let _ = box_traverse_blocks(
            Vec3::new(edge - 3., 64., 0.),
            Vec3::new(edge + 3., 64., 0.),
            &aabb,
        );
        traverse_blocks(
            Vec3::new(edge - 3., 64., 0.),
            Vec3::new(edge + 3., 64., 0.),
            (),
            |_, _| None::<()>,
            |_| (),
        );
    }

    // a ray through NaN, or between far-apart points, ends
    #[test]
    fn traverse_blocks_is_bounded() {
        let start = Instant::now();
        let count = std::cell::Cell::new(0u64);
        traverse_blocks(
            Vec3::new(0., 0., 0.),
            Vec3::new(f64::NAN, 1., 1.),
            (),
            |_, _| {
                count.set(count.get() + 1);
                None::<()>
            },
            |_| (),
        );
        traverse_blocks(
            Vec3::new(-1e12, 0., 0.),
            Vec3::new(1e12, 0., 0.),
            (),
            |_, _| {
                count.set(count.get() + 1);
                None::<()>
            },
            |_| (),
        );
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "{:?}",
            start.elapsed()
        );
        assert!(count.get() <= 2_000_010, "{}", count.get());
    }
}
