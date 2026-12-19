use std::{borrow::Cow, ops::ControlFlow, sync::LazyLock};

use azalea_block::{BlockState, properties};
use azalea_core::{
    cursor3d::{Cursor3d, CursorIteration, CursorIterationType},
    math::EPSILON,
    position::{BlockPos, ChunkPos, ChunkSectionPos, Vec3},
};
use azalea_registry::builtin::BlockKind;
use azalea_world::World;
use bevy_ecs::entity::Entity;
use smallvec::SmallVec;

use super::{
    BLOCK_SHAPE, Shapes,
    large_shapes::has_large_collision_shape,
    shape::{BoxShape, MovedCoords},
};
use crate::{
    chunk_window::{BlockSource, ChunkWindow, WindowBlocks},
    collision::{Aabb, BlockWithShape, Collider, VoxelShape, box_shape},
};

static FALLING_POWDER_SNOW_SHAPE: LazyLock<VoxelShape> =
    LazyLock::new(|| box_shape(0., 0., 0., 1., 0.9f32 as f64, 1.));
/// `ScaffoldingBlock.UNSTABLE_SHAPE_BOTTOM`: the two-pixel floor of a bottom
/// scaffolding.
static UNSTABLE_SCAFFOLDING_FLOOR_SHAPE: LazyLock<VoxelShape> =
    LazyLock::new(|| box_shape(0., 0., 0., 1., 0.125, 1.));

/// How many colliders a list makes room for at its first one. A box on the
/// ground among blocks rarely meets more.
const COLLIDERS_RESERVE: usize = 16;

/// The shapes of the blocks that collide with `aabb`, each as a shape of its
/// own. Collision code uses [`collect_block_colliders`], which doesn't
/// allocate one per block.
pub fn get_block_collisions(
    world: &World,
    aabb: &Aabb,
    context: &EntityCollisionContext,
) -> Vec<VoxelShape> {
    let mut colliders = Vec::new();
    collect_block_colliders(world, aabb, context, &mut colliders);
    colliders.iter().map(Collider::to_voxel_shape).collect()
}

/// Add the blocks that collide with `aabb` to `colliders`, in the order of
/// vanilla's `BlockCollisions`.
pub fn collect_block_colliders(
    world: &World,
    aabb: &Aabb,
    context: &EntityCollisionContext,
    colliders: &mut Vec<Collider>,
) {
    for_each_block_collider(world, aabb, context, |_, collider| {
        if colliders.capacity() == 0 {
            colliders.reserve(COLLIDERS_RESERVE);
        }
        colliders.push(collider);
        ControlFlow::Continue(())
    });
}

/// Add the blocks that collide with `aabb` to a stack-allocated [`SmallVec`].
pub(crate) fn collect_block_colliders_into(
    world: &World,
    aabb: &Aabb,
    context: &EntityCollisionContext,
    colliders: &mut SmallVec<[Collider; 16]>,
) {
    for_each_block_collider(world, aabb, context, |_, collider| {
        colliders.push(collider);
        ControlFlow::Continue(())
    });
}

/// Vanilla `CollisionGetter.findSupportingBlock`: of the blocks whose
/// collision shape meets `aabb`, the one whose centre is nearest `position`;
/// on a tie the greater by vanilla's `BlockPos.compareTo` (y, then z, then x).
pub fn find_supporting_block(
    world: &World,
    position: Vec3,
    aabb: &Aabb,
    context: &EntityCollisionContext,
) -> Option<BlockPos> {
    let mut best: Option<(BlockPos, f64)> = None;
    for_each_block_collider(world, aabb, context, |p, _| {
        // `Vec3i.distToCenterSqr`
        let (dx, dy, dz) = (
            p.x as f64 + 0.5 - position.x,
            p.y as f64 + 0.5 - position.y,
            p.z as f64 + 0.5 - position.z,
        );
        let d = dx * dx + dy * dy + dz * dz;
        let replace = match best {
            None => true,
            Some((b, bd)) => d < bd || (d == bd && (b.y, b.z, b.x) < (p.y, p.z, p.x)),
        };
        if replace {
            best = Some((p, d));
        }
        ControlFlow::Continue(())
    });
    best.map(|(p, _)| p)
}

pub fn any_block_collision(world: &World, aabb: &Aabb, context: &EntityCollisionContext) -> bool {
    // every collider is a shape that isn't empty: a full block, a box that
    // the entity box overlaps, or a shape with a cell in the entity box
    for_each_block_collider(world, aabb, context, |_, _| ControlFlow::Break(()))
}

/// Walk the blocks around `aabb` as vanilla's `BlockCollisions` does, and
/// give `visit` each block whose collision shape meets the box, with its
/// position. The walk ends when `visit` breaks; returns whether it did.
///
/// The chunks of the walk are read-locked while it runs
/// ([`crate::chunk_window`]), so `visit` must not read the world.
fn for_each_block_collider(
    world: &World,
    aabb: &Aabb,
    context: &EntityCollisionContext,
    mut visit: impl FnMut(BlockPos, Collider) -> ControlFlow<()>,
) -> bool {
    let mut state = BlockCollisionsState::new(world, aabb, context);
    let window = ChunkWindow::new(&world.chunks, state.origin, state.end);
    let blocks = window.read(&world.chunks);
    while let Some(item) = state.cursor.next() {
        let pos = item.pos;
        if let Some(collider) = state.collider_at(item, &blocks)
            && visit(pos, collider).is_break()
        {
            return true;
        }
    }
    false
}

pub struct BlockCollisionsState<'a> {
    pub world: &'a World,
    pub aabb: &'a Aabb,
    pub cursor: Cursor3d,

    /// The corners of the cursor's box.
    origin: BlockPos,
    end: BlockPos,
    /// `aabb` as a shape, for the blocks that aren't a full cube: made at the
    /// first of them.
    entity_shape: Option<BoxShape>,
    context: &'a EntityCollisionContext,
}

impl<'a> BlockCollisionsState<'a> {
    /// The collider of the block at `item`, if its collision shape meets the
    /// box (`BlockCollisions.computeNext` for one position of the cursor).
    fn collider_at(&mut self, item: CursorIteration, blocks: &WindowBlocks) -> Option<Collider> {
        if item.iteration_type == CursorIterationType::Corner {
            return None;
        }

        let block_state = blocks.block_state(item.pos).unwrap_or(BlockState::AIR);

        if block_state.is_air() {
            // fast path since we can't collide with air
            return None;
        }

        // TODO: if self.only_suffocating_blocks, return if the block isn't
        // suffocating

        // A block beside the box (on a face of the cursor's box) reaches the
        // box only if its shape is larger than its cell, and one diagonally
        // beside it (on an edge) only if it is a moving piston, whose shape
        // can be larger on two axes.
        let block_kind = BlockKind::from(block_state);
        match item.iteration_type {
            CursorIterationType::Face if !has_large_collision_shape(block_state) => return None,
            CursorIterationType::Edge if block_kind != BlockKind::MovingPiston => return None,
            _ => {}
        }

        // blocks whose collision shape depends on the entity
        // (`CollisionContext`)
        if block_kind == BlockKind::PowderSnow {
            // `PowderSnowBlock.getCollisionShape`
            let shape = if self.context.fall_distance > 2.5 {
                &*FALLING_POWDER_SNOW_SHAPE
            } else if self.context.can_walk_on_powder_snow
                && self.context.is_above(item.pos, 1.)
                && !self.context.descending
            {
                &*BLOCK_SHAPE
            } else {
                return None;
            };
            return self.box_shape_collider(shape, item.pos);
        }
        if block_kind == BlockKind::Scaffolding {
            // `ScaffoldingBlock.getCollisionShape`: the frame for an entity
            // standing on top that isn't sneaking down through it, the floor
            // of an unsupported bottom scaffolding for an entity above that
            // floor, and nothing otherwise
            if !(self.context.is_above(item.pos, 1.) && !self.context.descending) {
                let unstable_bottom = block_state
                    .property::<properties::ScaffoldingDistance>()
                    .is_some_and(|distance| distance != properties::ScaffoldingDistance::_0)
                    && block_state
                        .property::<properties::Bottom>()
                        .unwrap_or_default();
                if unstable_bottom && self.context.is_above(item.pos, 0.) {
                    return self.box_shape_collider(&UNSTABLE_SCAFFOLDING_FLOOR_SHAPE, item.pos);
                }
                return None;
            }
        }

        // if it's a full block do a faster collision check
        if block_state.is_collision_shape_full() {
            if !self.aabb.intersects_aabb(&Aabb {
                min: item.pos.to_vec3_floored(),
                max: (item.pos + 1).to_vec3_floored(),
            }) {
                return None;
            }

            return Some(Collider::UnitCube(item.pos));
        }

        let delta = item.pos.to_vec3_floored();
        match block_state.collision_shape(item.pos) {
            Cow::Borrowed(shape) => {
                if shape.is_empty() {
                    return None;
                }
                let moved = MovedCoords::new(shape, delta);
                // if the entity shape and block shape don't collide, continue
                Shapes::views_match_anywhere(
                    moved.view(shape),
                    self.entity_shape().view(),
                    |a, b| a && b,
                )
                .then_some(Collider::OffsetStatic(shape, delta))
            }
            // a shape with a random offset: moved to its place in the block,
            // and from there to the block
            Cow::Owned(shape) => {
                let shape = shape.move_relative(delta);
                Shapes::views_match_anywhere(shape.view(), self.entity_shape().view(), |a, b| {
                    a && b
                })
                .then(|| Collider::from(shape))
            }
        }
    }

    fn entity_shape(&mut self) -> &BoxShape {
        self.entity_shape
            .get_or_insert_with(|| BoxShape::new(self.aabb))
    }

    /// The collider of a one-box `shape` of the block at `pos`, if the
    /// entity box overlaps it (the box of the shape, not the whole block
    /// cell).
    fn box_shape_collider(&self, shape: &'static VoxelShape, pos: BlockPos) -> Option<Collider> {
        let delta = pos.to_vec3_floored();
        self.aabb
            .intersects_aabb(&shape.moved_bounds(delta))
            .then_some(Collider::OffsetStatic(shape, delta))
    }

    pub fn new(world: &'a World, aabb: &'a Aabb, context: &'a EntityCollisionContext) -> Self {
        // saturating, unlike Java. A position the server set can be far
        // outside i32. The cast saturates like Java's (int) cast in Mth.floor,
        // and then `- 1` overflowed. Vanilla's int `- 1` and `+ 1` wrap there
        // (min - 1 becomes i32::MAX), which turns the box inside out. We keep
        // the box at the i32 edge instead. Either way no chunk is loaded there,
        // since |x| or |z| near 2^31 is beyond the 30 000 000 world border and
        // every chunk position, so both find no blocks. Cursor3d bounds the
        // volume.
        let origin = BlockPos {
            x: ((aabb.min.x - EPSILON).floor() as i32).saturating_sub(1),
            y: ((aabb.min.y - EPSILON).floor() as i32).saturating_sub(1),
            z: ((aabb.min.z - EPSILON).floor() as i32).saturating_sub(1),
        };

        let end = BlockPos {
            x: ((aabb.max.x + EPSILON).floor() as i32).saturating_add(1),
            y: ((aabb.max.y + EPSILON).floor() as i32).saturating_add(1),
            z: ((aabb.max.z + EPSILON).floor() as i32).saturating_add(1),
        };

        let cursor = Cursor3d::new(origin, end);

        Self {
            world,
            aabb,
            cursor,

            origin,
            end,
            entity_shape: None,
            context,
        }
    }
}

/// What a block's collision shape may depend on (vanilla's
/// `EntityCollisionContext`).
#[derive(Clone, Default)]
pub struct EntityCollisionContext {
    /// The Y of the entity's feet.
    pub entity_bottom: f64,
    /// The entity is holding sneak (`Entity.isDescending`): it sinks through
    /// scaffolding and powder snow.
    pub descending: bool,
    /// The entity wears leather boots.
    pub can_walk_on_powder_snow: bool,
    pub fall_distance: f64,
}

impl EntityCollisionContext {
    /// Vanilla's `isAbove` for a shape that ends `top` above the floor of the
    /// block at `pos`: whether the entity's feet are at or over that height.
    pub fn is_above(&self, pos: BlockPos, top: f64) -> bool {
        self.entity_bottom > pos.y as f64 + top - 1.0E-5f32 as f64
    }
}

/// This basically gets all the chunks that an entity colliding with
/// that bounding box could be in.
///
/// This is forEachAccessibleNonEmptySection in vanilla Minecraft because they
/// sort entities into sections instead of just chunks. In theory this might be
/// a performance loss for Azalea. If this ever turns out to be a bottleneck,
/// then maybe you should try having it do that instead.
pub fn for_entities_in_chunks_colliding_with(
    world: &World,
    aabb: &Aabb,
    mut consumer: impl FnMut(ChunkPos, &[Entity]),
) {
    let min_section = ChunkSectionPos::from(aabb.min - Vec3::new(2., 4., 2.));
    let max_section = ChunkSectionPos::from(aabb.max + Vec3::new(2., 0., 2.));

    let min_chunk = ChunkPos::from(min_section);
    let max_chunk = ChunkPos::from(max_section);

    // A box from a huge server-set position or velocity can span billions of
    // chunks. For boxes over LARGE_BOX_CHUNKS, go through the chunks that have
    // entities instead, as vanilla's section storage does, so the cost is
    // bounded either way. Ordinary boxes cover a few chunks and take the walk
    // below.
    //
    // Both paths yield chunks in the walk's order (x, then z). Callers can see
    // the order: pick_entity keeps the first of equally close entities and the
    // last of those containing the eye. So the order must not depend on the
    // box size or on the map's iteration order.
    const LARGE_BOX_CHUNKS: i64 = 1024;
    let area = (max_chunk.x as i64 - min_chunk.x as i64 + 1).max(0)
        * (max_chunk.z as i64 - min_chunk.z as i64 + 1).max(0);
    if area > LARGE_BOX_CHUNKS && area > world.entities_by_chunk.len() as i64 {
        let mut in_box = world
            .entities_by_chunk
            .iter()
            .filter(|(chunk_pos, _)| {
                (min_chunk.x..=max_chunk.x).contains(&chunk_pos.x)
                    && (min_chunk.z..=max_chunk.z).contains(&chunk_pos.z)
            })
            .collect::<Vec<_>>();
        in_box.sort_unstable_by_key(|(chunk_pos, _)| (chunk_pos.x, chunk_pos.z));
        for (&chunk_pos, entities) in in_box {
            consumer(chunk_pos, entities);
        }
        return;
    }

    for chunk_x in min_chunk.x..=max_chunk.x {
        for chunk_z in min_chunk.z..=max_chunk.z {
            let chunk_pos = ChunkPos::new(chunk_x, chunk_z);
            if let Some(entities) = world.entities_by_chunk.get(&chunk_pos) {
                consumer(chunk_pos, entities);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    // found by fuzzing (a timeout): a box over a huge range of chunks walked
    // every chunk position
    #[test]
    fn entity_lookup_over_a_huge_box_is_bounded() {
        let mut world = World::default();
        world
            .entities_by_chunk
            .insert(ChunkPos::new(3, -4), [Entity::PLACEHOLDER].into());
        let aabb = Aabb {
            min: Vec3::new(-1e9, 0., -1e9),
            max: Vec3::new(1e9, 10., 1e9),
        };
        let start = Instant::now();
        let mut seen = Vec::new();
        for_entities_in_chunks_colliding_with(&world, &aabb, |pos, _| seen.push(pos));
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_eq!(seen, vec![ChunkPos::new(3, -4)]);

        // a small box still finds what's in range, and only that
        let aabb = Aabb {
            min: Vec3::new(40., 0., -70.),
            max: Vec3::new(60., 10., -60.),
        };
        let mut seen = Vec::new();
        for_entities_in_chunks_colliding_with(&world, &aabb, |pos, _| seen.push(pos));
        assert_eq!(seen, vec![ChunkPos::new(3, -4)]);
        let far = Aabb {
            min: Vec3::new(400., 0., 400.),
            max: Vec3::new(401., 1., 401.),
        };
        let mut seen = Vec::new();
        for_entities_in_chunks_colliding_with(&world, &far, |pos, _| seen.push(pos));
        assert!(seen.is_empty());
    }

    // found by fuzzing (a panic): a position past i32 saturated in the cast,
    // then `- 1` overflowed
    #[test]
    fn block_collisions_at_a_position_past_i32_dont_overflow() {
        let world = World::default();
        let aabb = Aabb {
            min: Vec3::new(-1e300, -1e300, -1e300),
            max: Vec3::new(1e300, 1e300, 1e300),
        };
        let _ = BlockCollisionsState::new(&world, &aabb, &EntityCollisionContext::default());
    }

    // the order the chunks are given in is the same for any box size and
    // doesn't come from the map's iteration order
    #[test]
    fn entity_lookup_order_is_the_walk_order_for_any_box() {
        let mut world = World::default();
        let mut chunks = Vec::new();
        for x in -3_i32..=3 {
            for z in -3..=3 {
                if (x * 7 + z * 3).rem_euclid(4) == 0 {
                    chunks.push(ChunkPos::new(x, z));
                }
            }
        }
        for (i, &c) in chunks.iter().enumerate() {
            world
                .entities_by_chunk
                .insert(c, [Entity::from_raw_u32(i as u32 + 1).unwrap()].into());
        }
        let walk_order = {
            let mut c = chunks.clone();
            c.sort_by_key(|c| (c.x, c.z));
            c
        };
        // small (sparse world: more chunk positions than chunks with
        // entities), and huge (the map is walked)
        for half in [50., 1e9] {
            let aabb = Aabb {
                min: Vec3::new(-half, 0., -half),
                max: Vec3::new(half, 10., half),
            };
            let mut seen = Vec::new();
            for_entities_in_chunks_colliding_with(&world, &aabb, |pos, _| seen.push(pos));
            assert_eq!(seen, walk_order, "half size {half}");
        }
    }
}
