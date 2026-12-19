//! The collision code as it was before the allocation-free walk, kept for
//! the differential tests next to it. Every function here is the old one
//! with its body unchanged; a method of a type that still exists became a
//! function taking that type.
//!
//! - [`IndexMerger`] with its lists on the heap, and the joins that used it.
//! - The moved [`VoxelShape`] that the walk built for every colliding block,
//!   and its `collide`.
//! - The walk itself ([`get_block_collisions`], [`find_supporting_block`],
//!   [`any_block_collision`]), which looked up every block on the faces and
//!   edges of its box and cloned the palette of each section outside the first
//!   chunk.
//! - `Entity.collide` over a list of those shapes.

use std::{
    borrow::Cow,
    cmp::{self, Ordering},
    sync::{Arc, LazyLock},
};

use azalea_block::{BlockState, properties};
use azalea_core::{
    cursor3d::{Cursor3d, CursorIteration, CursorIterationType},
    direction::{Axis, AxisCycle},
    math::{EPSILON, binary_search},
    position::{
        BlockPos, ChunkBlockPos, ChunkPos, ChunkSectionBlockPos, ChunkSectionPos, Vec3, Vec3i,
    },
};
use azalea_registry::builtin::BlockKind;
use azalea_world::{Chunk, World, palette::PalettedContainer};
use parking_lot::RwLock;

use crate::collision::{
    Aabb, ArrayVoxelShape, BLOCK_SHAPE, BitSetDiscreteVoxelShape, BlockWithShape, CubeVoxelShape,
    DiscreteVoxelShape, EMPTY_SHAPE, MoveCtx, VoxelShape, collision_context, get_max_up_step,
    world_collisions::EntityCollisionContext,
};

// ---- mergers.rs

#[derive(Debug)]
pub enum IndexMerger {
    Identical {
        coords: Box<[f64]>,
    },
    NonOverlapping {
        lower: Box<[f64]>,
        upper: Box<[f64]>,
        swap: bool,
    },
    Indirect {
        result: Box<[f64]>,
        first_indices: Box<[isize]>,
        second_indices: Box<[isize]>,
        result_length: usize,
    },
}

impl IndexMerger {
    pub fn get_list(&self) -> Box<[f64]> {
        match self {
            IndexMerger::Identical { coords } => coords.clone(),
            IndexMerger::NonOverlapping { lower, upper, .. } => (0..self.size())
                .map(|i| {
                    if i < lower.len() {
                        // network-safe: i < lower.len() checked
                        lower[i]
                    } else {
                        // network-safe: i < size() = lower.len() + upper.len()
                        upper[i - lower.len()]
                    }
                })
                .collect(),
            IndexMerger::Indirect {
                result,
                result_length,
                ..
            } => {
                if *result_length <= 1 {
                    Box::new([])
                } else {
                    // network-safe: result_length <= result.len(): new_indirect
                    // adds at most one entry per index step
                    result[..*result_length].into()
                }
            }
        }
    }
    pub fn for_merged_indexes(&self, mut consumer: impl IndexConsumer) -> bool {
        match self {
            IndexMerger::Identical { coords } => {
                for coord in 0..(coords.len() - 1) {
                    if !consumer(coord as i32, coord as i32, coord as i32) {
                        return false;
                    }
                }
                true
            }
            IndexMerger::NonOverlapping { lower, upper, swap } => {
                if *swap {
                    for_non_swapped_indexes(lower, upper, move |var1x, var2, var3| {
                        consumer(var2, var1x, var3)
                    })
                } else {
                    for_non_swapped_indexes(lower, upper, consumer)
                }
            }
            IndexMerger::Indirect {
                first_indices,
                second_indices,
                result_length,
                ..
            } => {
                let var2 = result_length - 1;

                for var3 in 0..var2 {
                    // network-safe: indexes are -1..len of their coords, var3 <
                    // result_length <= the arrays' length
                    if !consumer(
                        first_indices[var3].try_into().unwrap(),
                        // network-safe: the same
                        second_indices[var3].try_into().unwrap(),
                        // network-safe: the same
                        var3.try_into().unwrap(),
                    ) {
                        return false;
                    }
                }

                true
            }
        }
    }
    pub fn size(&self) -> usize {
        match self {
            IndexMerger::Identical { coords } => coords.len(),
            IndexMerger::NonOverlapping { lower, upper, .. } => lower.len() + upper.len(),
            IndexMerger::Indirect { result_length, .. } => *result_length,
        }
    }

    pub fn new_indirect(coords1: &[f64], coords2: &[f64], var3: bool, var4: bool) -> Self {
        let mut var5 = f64::NAN;
        let coords1_len = coords1.len();
        let coords2_len = coords2.len();
        let number_of_indices = coords1_len + coords2_len;
        let mut result = Box::<[f64]>::from(vec![0.; number_of_indices]);
        let mut first_indices = Box::<[isize]>::from(vec![0; number_of_indices]);
        let mut second_indices = Box::<[isize]>::from(vec![0; number_of_indices]);
        let var10 = !var3;
        let var11 = !var4;
        let mut var12 = 0;
        let mut coords1_index = 0;
        let mut coords2_index = 0;

        loop {
            let mut iterating_coords1: bool;
            loop {
                let at_end_of_coords1 = coords1_index >= coords1_len;
                let at_end_of_coords2 = coords2_index >= coords2_len;
                if at_end_of_coords1 && at_end_of_coords2 {
                    let result_length = cmp::max(1, var12);
                    return Self::Indirect {
                        result,
                        first_indices,
                        second_indices,
                        result_length,
                    };
                }

                // network-safe: coords1_index < coords1_len (not at its end),
                // and coords2_index only read when not at its end
                iterating_coords1 = !at_end_of_coords1
                    && (at_end_of_coords2
                        || coords1[coords1_index] < coords2[coords2_index] + EPSILON);
                if iterating_coords1 {
                    coords1_index += 1;
                    if !var10 || coords2_index != 0 && !at_end_of_coords2 {
                        break;
                    }
                } else {
                    coords2_index += 1;
                    if !var11 || coords1_index != 0 && !at_end_of_coords1 {
                        break;
                    }
                }
            }

            let var18: isize = (coords1_index as isize) - 1;
            let var19: isize = (coords2_index as isize) - 1;
            let var20 = if iterating_coords1 {
                // network-safe: coords1_index was just incremented, so var18 >=
                // 0 and < coords1_len
                coords1[usize::try_from(var18).unwrap()]
            } else {
                // network-safe: coords2_index was just incremented, so var19 >=
                // 0 and < coords2_len
                coords2[usize::try_from(var19).unwrap()]
            };
            match var5.partial_cmp(&(var20 - EPSILON)) {
                None | Some(Ordering::Less) => {
                    // network-safe: var12 < coords1_len + coords2_len: at most
                    // one entry per index step
                    result[var12] = var20;
                    // network-safe: the same
                    first_indices[var12] = var18;
                    // network-safe: the same
                    second_indices[var12] = var19;
                    var12 += 1;
                    var5 = var20;
                }
                _ => {
                    // network-safe: var12 >= 1: the first step takes the first
                    // branch (var5 starts NaN)
                    first_indices[var12 - 1] = var18;
                    // network-safe: the same
                    second_indices[var12 - 1] = var19;
                }
            }
        }
    }
}

pub trait IndexConsumer = FnMut(i32, i32, i32) -> bool;

fn for_non_swapped_indexes(lower: &[f64], upper: &[f64], mut consumer: impl IndexConsumer) -> bool {
    let var2 = lower.len();
    for var3 in 0..var2 {
        // network-safe: var3 < lower.len(), a small shape size
        if !consumer(var3.try_into().unwrap(), -1, var3.try_into().unwrap()) {
            return false;
        }
    }
    let var3 = upper.len() - 1;
    for var4 in 0..var3 {
        // network-safe: small shape sizes
        if !consumer(
            (var2 - 1).try_into().unwrap(),
            // network-safe: the same
            var4.try_into().unwrap(),
            // network-safe: the same
            (var2 + var4).try_into().unwrap(),
        ) {
            return false;
        }
    }
    true
}

// ---- shape.rs

pub fn box_shape(
    min_x: f64,
    min_y: f64,
    min_z: f64,
    max_x: f64,
    max_y: f64,
    max_z: f64,
) -> OldShape {
    // we don't check for the numbers being out of bounds because some blocks
    // are weird and are outside 0-1

    if max_x - min_x < EPSILON && max_y - min_y < EPSILON && max_z - min_z < EPSILON {
        return OldShape(EMPTY_SHAPE.clone());
    }

    let x_bits = find_bits(min_x, max_x);
    let y_bits = find_bits(min_y, max_y);
    let z_bits = find_bits(min_z, max_z);

    if x_bits < 0 || y_bits < 0 || z_bits < 0 {
        return OldShape(VoxelShape::Array(ArrayVoxelShape::new(
            BLOCK_SHAPE.shape().to_owned(),
            [min_x, max_x].into(),
            [min_y, max_y].into(),
            [min_z, max_z].into(),
        )));
    }
    if x_bits == 0 && y_bits == 0 && z_bits == 0 {
        return OldShape(BLOCK_SHAPE.clone());
    }

    let x_bits = 1 << x_bits;
    let y_bits = 1 << y_bits;
    let z_bits = 1 << z_bits;
    let shape = BitSetDiscreteVoxelShape::with_filled_bounds(
        x_bits,
        y_bits,
        z_bits,
        Vec3i {
            x: (min_x * x_bits as f64).round() as i32,
            y: (min_y * y_bits as f64).round() as i32,
            z: (min_z * z_bits as f64).round() as i32,
        },
        Vec3i {
            x: (max_x * x_bits as f64).round() as i32,
            y: (max_y * y_bits as f64).round() as i32,
            z: (max_z * z_bits as f64).round() as i32,
        },
    );
    OldShape(VoxelShape::Cube(CubeVoxelShape::new(
        DiscreteVoxelShape::BitSet(shape),
    )))
}

fn find_bits(min: f64, max: f64) -> i32 {
    if min < -EPSILON || max > 1. + EPSILON {
        return -1;
    }
    for bits in 0..=3 {
        let shifted_bits = 1 << bits;
        let min = min * shifted_bits as f64;
        let max = max * shifted_bits as f64;
        let min_ok = (min - min.round()).abs() < EPSILON * shifted_bits as f64;
        let max_ok = (max - max.round()).abs() < EPSILON * shifted_bits as f64;
        if min_ok && max_ok {
            return bits;
        }
    }
    -1
}

pub struct Shapes;

impl Shapes {
    pub fn collide(
        axis: Axis,
        entity_box: &Aabb,
        collision_boxes: &[OldShape],
        mut movement: f64,
    ) -> f64 {
        for shape in collision_boxes {
            if movement.abs() < EPSILON {
                return 0.;
            }
            movement = shape.collide(axis, entity_box, movement);
        }
        movement
    }

    /// Check if the op is true anywhere when joining the two shapes
    /// vanilla calls this joinIsNotEmpty (join_is_not_empty).
    pub fn matches_anywhere(a: &OldShape, b: &OldShape, op: impl Fn(bool, bool) -> bool) -> bool {
        debug_assert!(!op(false, false));
        let a_is_empty = a.is_empty();
        let b_is_empty = b.is_empty();
        if a_is_empty || b_is_empty {
            return op(!a_is_empty, !b_is_empty);
        }
        if a == b {
            return op(true, true);
        }

        let op_true_false = op(true, false);
        let op_false_true = op(false, true);

        for axis in [Axis::X, Axis::Y, Axis::Z] {
            if a.max(axis) < b.min(axis) - EPSILON {
                return op_true_false || op_false_true;
            }
            if b.max(axis) < a.min(axis) - EPSILON {
                return op_true_false || op_false_true;
            }
        }

        let x_merger = Self::create_index_merger(
            1,
            a.get_coords(Axis::X),
            b.get_coords(Axis::X),
            op_true_false,
            op_false_true,
        );
        let y_merger = Self::create_index_merger(
            (x_merger.size() - 1) as i32,
            a.get_coords(Axis::Y),
            b.get_coords(Axis::Y),
            op_true_false,
            op_false_true,
        );
        let z_merger = Self::create_index_merger(
            ((x_merger.size() - 1) * (y_merger.size() - 1)) as i32,
            a.get_coords(Axis::Z),
            b.get_coords(Axis::Z),
            op_true_false,
            op_false_true,
        );

        Self::matches_anywhere_with_mergers(x_merger, y_merger, z_merger, a.shape(), b.shape(), op)
    }

    pub fn matches_anywhere_with_mergers(
        merged_x: IndexMerger,
        merged_y: IndexMerger,
        merged_z: IndexMerger,
        shape1: &DiscreteVoxelShape,
        shape2: &DiscreteVoxelShape,
        op: impl Fn(bool, bool) -> bool,
    ) -> bool {
        !merged_x.for_merged_indexes(|x, x2, _x3| {
            merged_y.for_merged_indexes(|y, y2, _y3| {
                merged_z.for_merged_indexes(|z, z2, _z3| {
                    !op(
                        shape1.is_full_wide(Vec3i::new(x, y, z)),
                        shape2.is_full_wide(Vec3i::new(x2, y2, z2)),
                    )
                })
            })
        })
    }

    pub fn create_index_merger(
        _var0: i32,
        coords1: &[f64],
        coords2: &[f64],
        var3: bool,
        var4: bool,
    ) -> IndexMerger {
        let var5 = coords1.len() - 1;
        let var6 = coords2.len() - 1;

        // network-safe: coords always have at least one entry (CubeVoxelShape:
        // 0..=size; ArrayVoxelShape: min and max)
        if coords1[var5] < coords2[0] - EPSILON {
            IndexMerger::NonOverlapping {
                lower: coords1.into(),
                upper: coords2.into(),
                swap: false,
            }
        // network-safe: the same
        } else if coords2[var6] < coords1[0] - EPSILON {
            IndexMerger::NonOverlapping {
                lower: coords2.into(),
                upper: coords1.into(),
                swap: true,
            }
        } else if var5 == var6 && coords1 == coords2 {
            IndexMerger::Identical {
                coords: coords1.into(),
            }
        } else {
            IndexMerger::new_indirect(coords1, coords2, var3, var4)
        }
    }
}

/// A [`VoxelShape`] with the old methods. The methods that the new code
/// changed are defined here with their old bodies; the accessors that it
/// didn't touch are passed on by name, so a call can't end up in new code
/// unseen.
#[derive(Clone, Debug, PartialEq)]
pub struct OldShape(pub VoxelShape);

impl OldShape {
    pub fn shape(&self) -> &DiscreteVoxelShape {
        self.0.shape()
    }
    pub fn get_coords(&self, axis: Axis) -> &[f64] {
        self.0.get_coords(axis)
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn get(&self, axis: Axis, index: usize) -> f64 {
        self.0.get(axis, index)
    }

    fn min(&self, axis: Axis) -> f64 {
        let first_full = self.shape().first_full(axis);
        if first_full >= self.shape().size(axis) as i32 {
            f64::INFINITY
        } else {
            // network-safe: 0 <= first_full < size checked above
            self.get(axis, first_full.try_into().unwrap())
        }
    }
    fn max(&self, axis: Axis) -> f64 {
        let last_full = self.shape().last_full(axis);
        if last_full <= 0 {
            f64::NEG_INFINITY
        } else {
            // network-safe: last_full > 0 checked above
            self.get(axis, last_full.try_into().unwrap())
        }
    }

    #[must_use]
    pub fn move_relative(&self, delta: Vec3) -> OldShape {
        move_relative(&self.0, delta)
    }

    pub fn find_index(&self, axis: Axis, coord: f64) -> i32 {
        match &self.0 {
            VoxelShape::Cube(_) => self.cube_find_index(axis, coord),
            _ => {
                let upper_limit = (self.shape().size(axis) + 1) as i32;
                binary_search(0, upper_limit, |t| coord < self.get(axis, t as usize)) - 1
            }
        }
    }

    pub fn collide(&self, axis: Axis, entity_box: &Aabb, movement: f64) -> f64 {
        self.collide_x(AxisCycle::between(axis, Axis::X), entity_box, movement)
    }
    pub fn collide_x(&self, axis_cycle: AxisCycle, entity_box: &Aabb, mut movement: f64) -> f64 {
        if self.shape().is_empty() {
            return movement;
        }
        if movement.abs() < EPSILON {
            return 0.;
        }

        let inverse_axis_cycle = axis_cycle.inverse();

        let x_axis = inverse_axis_cycle.cycle(Axis::X);
        let y_axis = inverse_axis_cycle.cycle(Axis::Y);
        let z_axis = inverse_axis_cycle.cycle(Axis::Z);

        let max_x = entity_box.max(&x_axis);
        let min_x = entity_box.min(&x_axis);

        let x_min_index = self.find_index(x_axis, min_x + EPSILON);
        let x_max_index = self.find_index(x_axis, max_x - EPSILON);

        let y_min_index = cmp::max(
            0,
            self.find_index(y_axis, entity_box.min(&y_axis) + EPSILON),
        );
        let y_max_index = cmp::min(
            self.shape().size(y_axis) as i32,
            self.find_index(y_axis, entity_box.max(&y_axis) - EPSILON) + 1,
        );

        let z_min_index = cmp::max(
            0,
            self.find_index(z_axis, entity_box.min(&z_axis) + EPSILON),
        );
        let z_max_index = cmp::min(
            self.shape().size(z_axis) as i32,
            self.find_index(z_axis, entity_box.max(&z_axis) - EPSILON) + 1,
        );

        if movement > 0. {
            for x in x_max_index + 1..(self.shape().size(x_axis) as i32) {
                for y in y_min_index..y_max_index {
                    for z in z_min_index..z_max_index {
                        if self
                            .shape()
                            .is_full_wide_axis_cycle(inverse_axis_cycle, Vec3i { x, y, z })
                        {
                            let var23 = self.get(x_axis, x as usize) - max_x;
                            if var23 >= -EPSILON {
                                movement = f64::min(movement, var23);
                            }
                            return movement;
                        }
                    }
                }
            }
        } else if movement < 0. && x_min_index > 0 {
            for x in (0..x_min_index).rev() {
                for y in y_min_index..y_max_index {
                    for z in z_min_index..z_max_index {
                        if self
                            .shape()
                            .is_full_wide_axis_cycle(inverse_axis_cycle, Vec3i { x, y, z })
                        {
                            let var23 = self.get(x_axis, (x + 1) as usize) - min_x;
                            if var23 <= EPSILON {
                                movement = f64::max(movement, var23);
                            }
                            return movement;
                        }
                    }
                }
            }
        }

        movement
    }

    pub fn bounds(&self) -> Aabb {
        // network-safe: the only caller (legacy_calculate_solid) checks
        // is_empty first, on a static block shape
        assert!(!self.is_empty(), "Can't get bounds for empty shape");
        Aabb {
            min: Vec3::new(self.min(Axis::X), self.min(Axis::Y), self.min(Axis::Z)),
            max: Vec3::new(self.max(Axis::X), self.max(Axis::Y), self.max(Axis::Z)),
        }
    }

    /// `CubeVoxelShape::find_index`.
    fn cube_find_index(&self, axis: Axis, coord: f64) -> i32 {
        let n = self.shape().size(axis);
        f64::floor(f64::clamp(coord * (n as f64), -1f64, n as f64)) as i32
    }
}

/// `VoxelShape::move_relative`, for a shape that isn't an [`OldShape`] (a
/// block's).
#[must_use]
pub fn move_relative(shape: &VoxelShape, delta: Vec3) -> OldShape {
    if shape.shape().is_empty() {
        return OldShape(EMPTY_SHAPE.clone());
    }

    OldShape(VoxelShape::Array(ArrayVoxelShape::new(
        shape.shape().to_owned(),
        shape
            .get_coords(Axis::X)
            .iter()
            .map(|c| c + delta.x)
            .collect(),
        shape
            .get_coords(Axis::Y)
            .iter()
            .map(|c| c + delta.y)
            .collect(),
        shape
            .get_coords(Axis::Z)
            .iter()
            .map(|c| c + delta.z)
            .collect(),
    )))
}

impl From<&Aabb> for OldShape {
    fn from(aabb: &Aabb) -> Self {
        box_shape(
            aabb.min.x, aabb.min.y, aabb.min.z, aabb.max.x, aabb.max.y, aabb.max.z,
        )
    }
}

// ---- world_collisions.rs

static FALLING_POWDER_SNOW_SHAPE: LazyLock<OldShape> =
    LazyLock::new(|| box_shape(0., 0., 0., 1., 0.9f32 as f64, 1.));
/// `ScaffoldingBlock.UNSTABLE_SHAPE_BOTTOM`: the two-pixel floor of a bottom
/// scaffolding.
static UNSTABLE_SCAFFOLDING_FLOOR_SHAPE: LazyLock<OldShape> =
    LazyLock::new(|| box_shape(0., 0., 0., 1., 0.125, 1.));
/// `BLOCK_SHAPE`, with the old methods.
static OLD_BLOCK_SHAPE: LazyLock<OldShape> = LazyLock::new(|| OldShape(BLOCK_SHAPE.clone()));

pub fn get_block_collisions(
    world: &World,
    aabb: &Aabb,
    context: &EntityCollisionContext,
) -> Vec<OldShape> {
    let mut state = BlockCollisionsState::new(world, aabb, context);
    let mut block_collisions = Vec::new();

    let initial_chunk_pos = ChunkPos::from(state.cursor.origin());
    let initial_chunk = world.chunks.get(&initial_chunk_pos);
    let initial_chunk = initial_chunk.as_deref().map(RwLock::read);

    while let Some(item) = state.cursor.next() {
        state.compute_next(
            item,
            &mut block_collisions,
            initial_chunk_pos,
            initial_chunk.as_deref(),
        );
    }

    block_collisions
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
    let mut state = BlockCollisionsState::new(world, aabb, context);
    let mut shapes = Vec::new();
    let initial_chunk_pos = ChunkPos::from(state.cursor.origin());
    let initial_chunk = world.chunks.get(&initial_chunk_pos);
    let initial_chunk = initial_chunk.as_deref().map(RwLock::read);
    let mut best: Option<(BlockPos, f64)> = None;
    while let Some(item) = state.cursor.next() {
        let p = item.pos;
        state.compute_next(
            item,
            &mut shapes,
            initial_chunk_pos,
            initial_chunk.as_deref(),
        );
        if shapes.is_empty() {
            continue;
        }
        shapes.clear();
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
    }
    best.map(|(p, _)| p)
}

pub fn any_block_collision(world: &World, aabb: &Aabb, context: &EntityCollisionContext) -> bool {
    let mut state = BlockCollisionsState::new(world, aabb, context);
    let mut shape = Vec::new();

    let initial_chunk_pos = ChunkPos::from(state.cursor.origin());
    let initial_chunk = world.chunks.get(&initial_chunk_pos);
    let initial_chunk = initial_chunk.as_deref().map(RwLock::read);

    while let Some(item) = state.cursor.next() {
        state.compute_next(
            item,
            &mut shape,
            initial_chunk_pos,
            initial_chunk.as_deref(),
        );
        if shape.iter().any(|s| !s.is_empty()) {
            return true;
        }
        shape.clear();
    }

    false
}

pub struct BlockCollisionsState<'a> {
    pub world: &'a World,
    pub aabb: &'a Aabb,
    pub entity_shape: Option<OldShape>,
    pub cursor: Cursor3d,

    context: &'a EntityCollisionContext,

    cached_sections: Vec<(ChunkSectionPos, PalettedContainer<BlockState>)>,
    cached_block_shapes: Vec<(BlockState, &'static VoxelShape)>,
}

impl<'a> BlockCollisionsState<'a> {
    fn compute_next(
        &mut self,
        item: CursorIteration,
        block_collisions: &mut Vec<OldShape>,
        initial_chunk_pos: ChunkPos,
        initial_chunk: Option<&Chunk>,
    ) {
        if item.iteration_type == CursorIterationType::Corner {
            return;
        }

        let item_chunk_pos = ChunkPos::from(item.pos);
        let block_state: BlockState = if item_chunk_pos == initial_chunk_pos {
            initial_chunk
                .and_then(|chunk| {
                    chunk.get_block_state(&ChunkBlockPos::from(item.pos), self.world.chunks.min_y())
                })
                .unwrap_or(BlockState::AIR)
        } else {
            self.get_block_state(item.pos)
        };

        if block_state.is_air() {
            // fast path since we can't collide with air
            return;
        }

        // TODO: if self.only_suffocating_blocks, return if the block isn't
        // suffocating

        // blocks whose collision shape depends on the entity
        // (`CollisionContext`)
        let block_kind = BlockKind::from(block_state);
        if block_kind == BlockKind::PowderSnow {
            // `PowderSnowBlock.getCollisionShape`
            let shape = if self.context.fall_distance > 2.5 {
                &*FALLING_POWDER_SNOW_SHAPE
            } else if self.context.can_walk_on_powder_snow
                && self.context.is_above(item.pos, 1.)
                && !self.context.descending
            {
                &*OLD_BLOCK_SHAPE
            } else {
                return;
            };
            self.push_box_shape(shape, item.pos, block_collisions);
            return;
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
                    self.push_box_shape(
                        &UNSTABLE_SCAFFOLDING_FLOOR_SHAPE,
                        item.pos,
                        block_collisions,
                    );
                }
                return;
            }
        }

        // if it's a full block do a faster collision check
        if block_state.is_collision_shape_full() {
            if !self.aabb.intersects_aabb(&Aabb {
                min: item.pos.to_vec3_floored(),
                max: (item.pos + 1).to_vec3_floored(),
            }) {
                return;
            }

            block_collisions.push(OLD_BLOCK_SHAPE.move_relative(item.pos.to_vec3_floored()));
            return;
        }

        let block_shape = self.get_block_shape(block_state, item.pos);

        let block_shape = move_relative(&block_shape, item.pos.to_vec3_floored());
        let entity_shape = self
            .entity_shape
            .get_or_insert_with(|| OldShape::from(self.aabb));
        // if the entity shape and block shape don't collide, continue
        if !Shapes::matches_anywhere(&block_shape, entity_shape, |a, b| a && b) {
            return;
        }

        block_collisions.push(block_shape);
    }

    /// Push a one-box `shape` of the block at `pos` if the entity box
    /// overlaps it (the box of the shape, not the whole block cell).
    fn push_box_shape(
        &self,
        shape: &OldShape,
        pos: BlockPos,
        block_collisions: &mut Vec<OldShape>,
    ) {
        let shape = shape.move_relative(pos.to_vec3_floored());
        if self.aabb.intersects_aabb(&shape.bounds()) {
            block_collisions.push(shape);
        }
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
            entity_shape: None,
            cursor,

            context,

            cached_sections: Vec::new(),
            cached_block_shapes: Vec::new(),
        }
    }

    fn get_chunk(&self, block_x: i32, block_z: i32) -> Option<Arc<RwLock<Chunk>>> {
        let chunk_x = ChunkSectionPos::block_to_section_coord(block_x);
        let chunk_z = ChunkSectionPos::block_to_section_coord(block_z);
        let chunk_pos = ChunkPos::new(chunk_x, chunk_z);

        // TODO: minecraft caches chunk here
        // ```
        // int chunkX = SectionPos.blockToSectionCoord(blockX);
        // int chunkZ = SectionPos.blockToSectionCoord(blockZ);
        // long chunkPosLong = ChunkPos.asLong(chunkX, chunkZ);
        // if (this.cachedBlockGetter != null && this.cachedBlockGetterPos == var5) {
        //     return this.cachedBlockGetter;
        // } else {
        //    BlockGetter var7 = this.collisionGetter.getChunkForCollisions(chunkX, chunkZ);
        //    this.cachedBlockGetter = var7;
        //    this.cachedBlockGetterPos =
        //    chunkPosLong;
        //    return var7;
        // }
        // ```

        self.world.chunks.get(&chunk_pos)
    }

    fn get_block_state(&mut self, block_pos: BlockPos) -> BlockState {
        if block_pos.y < self.world.chunks.min_y() {
            // below the world
            return BlockState::AIR;
        }

        let section_pos = ChunkSectionPos::from(block_pos);
        let section_block_pos = ChunkSectionBlockPos::from(block_pos);

        for (cached_section_pos, cached_states) in &self.cached_sections {
            if section_pos == *cached_section_pos {
                return cached_states.get(section_block_pos);
            }
        }

        let chunk = self.get_chunk(block_pos.x, block_pos.z);
        let Some(chunk) = chunk else {
            return BlockState::AIR;
        };
        let chunk = chunk.read();

        let sections = &chunk.sections;
        let section_index =
            azalea_world::chunk::section_index(block_pos.y, self.world.chunks.min_y()) as usize;

        let Some(section) = sections.get(section_index) else {
            return BlockState::AIR;
        };

        self.cached_sections
            .push((section_pos, section.states().clone()));

        section.get_block_state(section_block_pos)
    }

    fn get_block_shape(
        &mut self,
        block_state: BlockState,
        pos: BlockPos,
    ) -> Cow<'static, VoxelShape> {
        // TODO (2026-05-06): does this cache still help? i'm pretty sure
        // getting shapes has been optimized since this cache was implemented
        for (cached_block_state, cached_shape) in &self.cached_block_shapes {
            if block_state == *cached_block_state {
                return Cow::Borrowed(cached_shape);
            }
        }

        let shape = block_state.collision_shape(pos);
        // if it has a random offset then we can't cache them, and it'll be a
        // Cow::Owned
        if let Cow::Borrowed(shape) = shape {
            self.cached_block_shapes.push((block_state, shape));
        }

        shape
    }
}

// ---- mod.rs

/// `get_entity_collisions`, which built each shape with the old `box_shape`.
fn old_entity_collisions(ctx: &MoveCtx, aabb: &Aabb) -> Vec<OldShape> {
    if aabb.size() < 1.0E-7 {
        return vec![];
    }

    ctx.colliders
        .colliding(ctx.world, &aabb.inflate_all(1.0E-7))
        .into_iter()
        .map(|aabb| OldShape::from(&aabb))
        .collect()
}

// Entity.collide
pub fn collide(ctx: &MoveCtx, movement: Vec3) -> Vec3 {
    if movement.length_squared() == 0.0 {
        return movement;
    }
    let entity_bounding_box = ctx.physics.bounding_box;
    let entity_collisions =
        old_entity_collisions(ctx, &entity_bounding_box.expand_towards(movement));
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

fn collect_colliders(
    world: &World,
    entity_collisions: &[OldShape],
    aabb: &Aabb,
    context: &EntityCollisionContext,
) -> Vec<OldShape> {
    let mut collision_boxes: Vec<OldShape> = Vec::with_capacity(entity_collisions.len() + 1);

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
    entity_collisions: &[OldShape],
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
    collision_boxes: &[OldShape],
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
