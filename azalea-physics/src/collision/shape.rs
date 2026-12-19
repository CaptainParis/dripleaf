use std::{cmp, sync::LazyLock};

use azalea_core::{
    direction::{Axis, AxisCycle, Direction},
    hit_result::BlockHitResult,
    math::{EPSILON, binary_search},
    position::{BlockPos, Vec3, Vec3i},
};

use super::mergers::IndexMerger;
use crate::collision::{Aabb, BitSetDiscreteVoxelShape, DiscreteVoxelShape};

pub struct Shapes;

pub static BLOCK_SHAPE: LazyLock<VoxelShape> = LazyLock::new(|| {
    let mut shape = BitSetDiscreteVoxelShape::new(1, 1, 1);
    shape.fill(0, 0, 0);
    VoxelShape::Cube(CubeVoxelShape::new(DiscreteVoxelShape::BitSet(shape)))
});

/// How [`box_shape`] represents a box.
pub(crate) enum BoxKind {
    /// Thinner than [`EPSILON`] on every axis: [`EMPTY_SHAPE`].
    Empty,
    /// Not on a grid of the unit cube: one cell, with the box's own
    /// coordinates. This is every box that isn't inside the block at the
    /// origin, so nearly every entity box.
    Free,
    /// In the unit cube, on a grid of `1 << bits` cells an axis.
    Grid {
        x_bits: i32,
        y_bits: i32,
        z_bits: i32,
    },
}

pub(crate) fn box_kind(
    min_x: f64,
    min_y: f64,
    min_z: f64,
    max_x: f64,
    max_y: f64,
    max_z: f64,
) -> BoxKind {
    // we don't check for the numbers being out of bounds because some blocks
    // are weird and are outside 0-1

    if max_x - min_x < EPSILON && max_y - min_y < EPSILON && max_z - min_z < EPSILON {
        return BoxKind::Empty;
    }

    let x_bits = find_bits(min_x, max_x);
    let y_bits = find_bits(min_y, max_y);
    let z_bits = find_bits(min_z, max_z);

    if x_bits < 0 || y_bits < 0 || z_bits < 0 {
        return BoxKind::Free;
    }
    BoxKind::Grid {
        x_bits,
        y_bits,
        z_bits,
    }
}

pub fn box_shape(
    min_x: f64,
    min_y: f64,
    min_z: f64,
    max_x: f64,
    max_y: f64,
    max_z: f64,
) -> VoxelShape {
    let (x_bits, y_bits, z_bits) = match box_kind(min_x, min_y, min_z, max_x, max_y, max_z) {
        BoxKind::Empty => return EMPTY_SHAPE.clone(),
        BoxKind::Free => {
            return VoxelShape::Array(ArrayVoxelShape::new(
                BLOCK_SHAPE.shape().to_owned(),
                [min_x, max_x].into(),
                [min_y, max_y].into(),
                [min_z, max_z].into(),
            ));
        }
        BoxKind::Grid {
            x_bits,
            y_bits,
            z_bits,
        } => (x_bits, y_bits, z_bits),
    };
    if x_bits == 0 && y_bits == 0 && z_bits == 0 {
        return BLOCK_SHAPE.clone();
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
    VoxelShape::Cube(CubeVoxelShape::new(DiscreteVoxelShape::BitSet(shape)))
}

pub static EMPTY_SHAPE: LazyLock<VoxelShape> = LazyLock::new(|| {
    VoxelShape::Array(ArrayVoxelShape::new(
        DiscreteVoxelShape::BitSet(BitSetDiscreteVoxelShape::new(0, 0, 0)),
        [0.].into(),
        [0.].into(),
        [0.].into(),
    ))
});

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

impl Shapes {
    pub fn or(a: VoxelShape, b: VoxelShape) -> VoxelShape {
        Self::join(a, b, |a, b| a || b)
    }

    pub fn collide<C: AxisCollider>(
        axis: Axis,
        entity_box: &Aabb,
        collision_boxes: &[C],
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

    pub fn join(a: VoxelShape, b: VoxelShape, op: fn(bool, bool) -> bool) -> VoxelShape {
        Self::join_unoptimized(a, b, op).optimize()
    }

    pub fn join_unoptimized(
        a: VoxelShape,
        b: VoxelShape,
        op: fn(bool, bool) -> bool,
    ) -> VoxelShape {
        if op(false, false) {
            // network-safe: op is one of our fixed boolean functions (or, and,
            // only_first, ...), never true for (false, false)
            panic!("Illegal operation");
        };
        // if (a == b) {
        //     return if op(true, true) { a } else { empty_shape() };
        // }
        let op_true_false = op(true, false);
        let op_false_true = op(false, true);
        if a.is_empty() {
            return if op_false_true {
                b
            } else {
                EMPTY_SHAPE.clone()
            };
        }
        if b.is_empty() {
            return if op_true_false {
                a
            } else {
                EMPTY_SHAPE.clone()
            };
        }
        let var5 = Self::create_index_merger(
            1,
            a.get_coords(Axis::X),
            b.get_coords(Axis::X),
            op_true_false,
            op_false_true,
        );
        // network-safe: shape structure: sizes and indexes come from the static
        // block shapes and box_shape (one cell, or at most 8 an axis) and joins
        // of them; server values only move the f64 coordinates
        let var6 = Self::create_index_merger(
            (var5.size() - 1).try_into().unwrap(),
            a.get_coords(Axis::Y),
            b.get_coords(Axis::Y),
            op_true_false,
            op_false_true,
        );
        // network-safe: shape structure: sizes and indexes come from the static
        // block shapes and box_shape (one cell, or at most 8 an axis) and joins
        // of them; server values only move the f64 coordinates
        let var7 = Self::create_index_merger(
            ((var5.size() - 1) * (var6.size() - 1)).try_into().unwrap(),
            a.get_coords(Axis::Z),
            b.get_coords(Axis::Z),
            op_true_false,
            op_false_true,
        );
        let var8 = BitSetDiscreteVoxelShape::join(a.shape(), b.shape(), &var5, &var6, &var7, op);

        VoxelShape::Array(ArrayVoxelShape::new(
            DiscreteVoxelShape::BitSet(var8),
            var5.get_list().into(),
            var6.get_list().into(),
            var7.get_list().into(),
        ))
    }

    /// Check if the op is true anywhere when joining the two shapes
    /// vanilla calls this joinIsNotEmpty (join_is_not_empty).
    pub fn matches_anywhere(
        a: &VoxelShape,
        b: &VoxelShape,
        op: impl Fn(bool, bool) -> bool,
    ) -> bool {
        debug_assert!(!op(false, false));
        let a_is_empty = a.is_empty();
        let b_is_empty = b.is_empty();
        if a_is_empty || b_is_empty {
            return op(!a_is_empty, !b_is_empty);
        }
        if a == b {
            return op(true, true);
        }

        Self::non_empty_views_match_anywhere(a.view(), b.view(), op)
    }

    /// [`Self::matches_anywhere`] for shapes given by their parts, so a
    /// moved shape or an entity box doesn't have to be built first.
    ///
    /// It has no shortcut for equal shapes. That one only saves work: two
    /// equal shapes that aren't empty get three identical mergers and the
    /// same indexes on both sides, which gives `op(true, true)` at their
    /// first full cell and `op(false, false)` (false) elsewhere.
    pub(crate) fn views_match_anywhere(
        a: ShapeView,
        b: ShapeView,
        op: impl Fn(bool, bool) -> bool,
    ) -> bool {
        debug_assert!(!op(false, false));
        let a_is_empty = a.is_empty();
        let b_is_empty = b.is_empty();
        if a_is_empty || b_is_empty {
            return op(!a_is_empty, !b_is_empty);
        }
        Self::non_empty_views_match_anywhere(a, b, op)
    }

    fn non_empty_views_match_anywhere(
        a: ShapeView,
        b: ShapeView,
        op: impl Fn(bool, bool) -> bool,
    ) -> bool {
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
            a.coords(Axis::X),
            b.coords(Axis::X),
            op_true_false,
            op_false_true,
        );
        let y_merger = Self::create_index_merger(
            (x_merger.size() - 1) as i32,
            a.coords(Axis::Y),
            b.coords(Axis::Y),
            op_true_false,
            op_false_true,
        );
        let z_merger = Self::create_index_merger(
            ((x_merger.size() - 1) * (y_merger.size() - 1)) as i32,
            a.coords(Axis::Z),
            b.coords(Axis::Z),
            op_true_false,
            op_false_true,
        );

        Self::matches_anywhere_with_mergers(x_merger, y_merger, z_merger, a.shape, b.shape, op)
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

    pub fn create_index_merger<'a>(
        _var0: i32,
        coords1: &'a [f64],
        coords2: &'a [f64],
        var3: bool,
        var4: bool,
    ) -> IndexMerger<'a> {
        let var5 = coords1.len() - 1;
        let var6 = coords2.len() - 1;

        // network-safe: coords always have at least one entry (CubeVoxelShape:
        // 0..=size; ArrayVoxelShape: min and max)
        if coords1[var5] < coords2[0] - EPSILON {
            IndexMerger::NonOverlapping {
                lower: coords1,
                upper: coords2,
                swap: false,
            }
        // network-safe: the same
        } else if coords2[var6] < coords1[0] - EPSILON {
            IndexMerger::NonOverlapping {
                lower: coords2,
                upper: coords1,
                swap: true,
            }
        } else if var5 == var6 && coords1 == coords2 {
            IndexMerger::Identical { coords: coords1 }
        } else {
            IndexMerger::new_indirect(coords1, coords2, var3, var4)
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum VoxelShape {
    Array(ArrayVoxelShape),
    Cube(CubeVoxelShape),
}

/// A shape's grid and the coordinates of its grid lines, borrowed: what a
/// join reads of a shape.
///
/// A [`VoxelShape`] gives one ([`VoxelShape::view`]). So do the parts of a
/// shape that was never built: a block's shape with its coordinates moved to
/// the block ([`MovedCoords`]), or an entity box ([`BoxShape`]).
#[derive(Clone, Copy)]
pub(crate) struct ShapeView<'a> {
    shape: &'a DiscreteVoxelShape,
    xs: &'a [f64],
    ys: &'a [f64],
    zs: &'a [f64],
}

impl<'a> ShapeView<'a> {
    fn coords(&self, axis: Axis) -> &'a [f64] {
        axis.choose(self.xs, self.ys, self.zs)
    }

    fn is_empty(&self) -> bool {
        self.shape.is_empty()
    }

    fn min(&self, axis: Axis) -> f64 {
        let first_full = self.shape.first_full(axis);
        if first_full >= self.shape.size(axis) as i32 {
            f64::INFINITY
        } else {
            // network-safe: 0 <= first_full < size checked above; coords have
            // size + 1 entries
            self.coords(axis)[first_full as usize]
        }
    }
    fn max(&self, axis: Axis) -> f64 {
        let last_full = self.shape.last_full(axis);
        if last_full <= 0 {
            f64::NEG_INFINITY
        } else {
            // network-safe: 0 < last_full <= size (checked above, and a
            // shape's bounds are inside its grid); coords have size + 1 entries
            self.coords(axis)[last_full as usize]
        }
    }
}

/// A coordinate of a shape moved by `delta` along its axis.
///
/// Every moved shape gets its coordinates here, whether it is built
/// ([`VoxelShape::move_relative`]) or only read ([`MovedCoords`],
/// [`MovedShape`], [`UnitCubeAt`]), so they are the same `f64`s.
#[inline]
pub(crate) fn moved_coord(coord: f64, delta: f64) -> f64 {
    coord + delta
}

fn moved_coords<const N: usize>(coords: &[f64], delta: f64) -> CompactArray<f64, N> {
    coords.iter().map(|&c| moved_coord(c, delta)).collect()
}

/// The most coordinates an axis of a block's shape has for [`MovedCoords`] to
/// stay on the stack. The longest in 1.21.4 is the anvil's, with 11.
const MOVED_INLINE: usize = 12;

/// The coordinates of a shape moved by a delta, as
/// [`VoxelShape::move_relative`] gives them, without the moved shape: the
/// grid is the unmoved shape's.
pub(crate) struct MovedCoords {
    xs: CompactArray<f64, MOVED_INLINE>,
    ys: CompactArray<f64, MOVED_INLINE>,
    zs: CompactArray<f64, MOVED_INLINE>,
}

impl MovedCoords {
    pub(crate) fn new(shape: &VoxelShape, delta: Vec3) -> Self {
        Self {
            xs: moved_coords(shape.get_coords(Axis::X), delta.x),
            ys: moved_coords(shape.get_coords(Axis::Y), delta.y),
            zs: moved_coords(shape.get_coords(Axis::Z), delta.z),
        }
    }

    /// The view of `shape` (the one given to [`Self::new`]) moved by the
    /// delta.
    pub(crate) fn view<'a>(&'a self, shape: &'a VoxelShape) -> ShapeView<'a> {
        ShapeView {
            shape: shape.shape(),
            xs: self.xs.as_slice(),
            ys: self.ys.as_slice(),
            zs: self.zs.as_slice(),
        }
    }
}

/// The shape of a box, as `VoxelShape::from(&Aabb)` gives it, without a heap
/// allocation for a [`BoxKind::Free`] box.
pub(crate) enum BoxShape {
    /// [`BoxKind::Free`]: the one cell of [`BLOCK_SHAPE`]'s grid between the
    /// box's own coordinates.
    Free {
        xs: [f64; 2],
        ys: [f64; 2],
        zs: [f64; 2],
    },
    Built(VoxelShape),
}

impl BoxShape {
    pub(crate) fn new(aabb: &Aabb) -> Self {
        let (min, max) = (aabb.min, aabb.max);
        match box_kind(min.x, min.y, min.z, max.x, max.y, max.z) {
            BoxKind::Free => Self::Free {
                xs: [min.x, max.x],
                ys: [min.y, max.y],
                zs: [min.z, max.z],
            },
            BoxKind::Empty | BoxKind::Grid { .. } => Self::Built(VoxelShape::from(aabb)),
        }
    }

    pub(crate) fn view(&self) -> ShapeView<'_> {
        match self {
            Self::Free { xs, ys, zs } => ShapeView {
                shape: BLOCK_SHAPE.shape(),
                xs,
                ys,
                zs,
            },
            Self::Built(shape) => shape.view(),
        }
    }
}

/// A shape that a mover's box can be stopped by along an axis.
pub trait AxisCollider {
    /// How far of `movement` along `axis` the box can go before this shape
    /// stops it (vanilla's `VoxelShape.collide`).
    fn collide(&self, axis: Axis, entity_box: &Aabb, movement: f64) -> f64;
}

impl AxisCollider for VoxelShape {
    fn collide(&self, axis: Axis, entity_box: &Aabb, movement: f64) -> f64 {
        VoxelShape::collide(self, axis, entity_box, movement)
    }
}

/// What [`collide_x`] reads of a shape: its grid, and where the grid's lines
/// are.
pub(crate) trait GridShape {
    fn is_empty(&self) -> bool;
    /// The number of cells along `axis`.
    fn size(&self, axis: Axis) -> u32;
    fn is_full_wide_axis_cycle(&self, axis_cycle: AxisCycle, pos: Vec3i) -> bool;
    /// The coordinate of grid line `index` (0 to the size) on `axis`.
    fn coord(&self, axis: Axis, index: usize) -> f64;
    /// The cell that `coord` is in on `axis`: -1 before the first line, the
    /// size from the last line on.
    fn find_index(&self, axis: Axis, coord: f64) -> i32 {
        find_index_by_search(self.size(axis), coord, |index| self.coord(axis, index))
    }
}

/// `VoxelShape.findIndex`: a binary search over the grid lines.
#[inline]
fn find_index_by_search(size: u32, coord: f64, line: impl Fn(usize) -> f64) -> i32 {
    let upper_limit = (size + 1) as i32;
    binary_search(0, upper_limit, |t| coord < line(t as usize)) - 1
}

impl GridShape for VoxelShape {
    fn is_empty(&self) -> bool {
        self.shape().is_empty()
    }
    fn size(&self, axis: Axis) -> u32 {
        self.shape().size(axis)
    }
    fn is_full_wide_axis_cycle(&self, axis_cycle: AxisCycle, pos: Vec3i) -> bool {
        self.shape().is_full_wide_axis_cycle(axis_cycle, pos)
    }
    fn coord(&self, axis: Axis, index: usize) -> f64 {
        self.get(axis, index)
    }
    fn find_index(&self, axis: Axis, coord: f64) -> i32 {
        VoxelShape::find_index(self, axis, coord)
    }
}

/// A shape moved by a delta, read in place: what
/// [`VoxelShape::move_relative`] would build.
///
/// A moved shape is an array shape whatever the unmoved one was, so its
/// cells are found by search ([`GridShape::find_index`]'s default) and not by
/// a cube shape's division.
pub(crate) struct MovedShape<'a> {
    pub(crate) shape: &'a VoxelShape,
    pub(crate) delta: Vec3,
}

impl GridShape for MovedShape<'_> {
    fn is_empty(&self) -> bool {
        self.shape.shape().is_empty()
    }
    fn size(&self, axis: Axis) -> u32 {
        self.shape.shape().size(axis)
    }
    fn is_full_wide_axis_cycle(&self, axis_cycle: AxisCycle, pos: Vec3i) -> bool {
        self.shape.shape().is_full_wide_axis_cycle(axis_cycle, pos)
    }
    fn coord(&self, axis: Axis, index: usize) -> f64 {
        moved_coord(
            self.shape.get(axis, index),
            axis.choose(self.delta.x, self.delta.y, self.delta.z),
        )
    }
}

/// [`BLOCK_SHAPE`] moved to a block position, read in place: one full cell
/// between the block's coordinates and those plus one.
pub(crate) struct UnitCubeAt(pub(crate) BlockPos);

/// A single axis-aligned box read in place as a one-cell [`GridShape`].
pub(crate) struct AabbGrid(pub(crate) Aabb);

impl GridShape for AabbGrid {
    fn is_empty(&self) -> bool {
        self.0.max.x - self.0.min.x < EPSILON
            && self.0.max.y - self.0.min.y < EPSILON
            && self.0.max.z - self.0.min.z < EPSILON
    }
    fn size(&self, _axis: Axis) -> u32 {
        1
    }
    fn is_full_wide_axis_cycle(&self, _axis_cycle: AxisCycle, pos: Vec3i) -> bool {
        pos == Vec3i::ZERO
    }
    fn coord(&self, axis: Axis, index: usize) -> f64 {
        let point = if index == 0 { &self.0.min } else { &self.0.max };
        axis.choose(point.x, point.y, point.z)
    }
}

impl UnitCubeAt {
    /// The unmoved coordinates on every axis: [`BLOCK_SHAPE`]'s.
    pub(crate) const COORDS: [f64; 2] = [0., 1.];

    /// What [`BlockPos::to_vec3_floored`] gives on `axis`: the delta that
    /// [`BLOCK_SHAPE`] is moved by.
    pub(crate) fn delta(&self, axis: Axis) -> f64 {
        axis.choose(self.0.x, self.0.y, self.0.z) as f64
    }
}

impl GridShape for UnitCubeAt {
    fn is_empty(&self) -> bool {
        false
    }
    fn size(&self, _axis: Axis) -> u32 {
        1
    }
    fn is_full_wide_axis_cycle(&self, _axis_cycle: AxisCycle, pos: Vec3i) -> bool {
        // the one cell, which every cycle leaves where it is
        pos == Vec3i::ZERO
    }
    fn coord(&self, axis: Axis, index: usize) -> f64 {
        // `index as f64` is `COORDS[index]` for the two lines a cube has
        moved_coord(index as f64, self.delta(axis))
    }
}

/// `VoxelShape.collideX`: how far of `movement` along the cycled X axis
/// `entity_box` can go before `shape` stops it.
pub(crate) fn collide_x<S: GridShape>(
    shape: &S,
    axis_cycle: AxisCycle,
    entity_box: &Aabb,
    mut movement: f64,
) -> f64 {
    if shape.is_empty() {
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

    let x_min_index = shape.find_index(x_axis, min_x + EPSILON);
    let x_max_index = shape.find_index(x_axis, max_x - EPSILON);

    let y_min_index = cmp::max(
        0,
        shape.find_index(y_axis, entity_box.min(&y_axis) + EPSILON),
    );
    let y_max_index = cmp::min(
        shape.size(y_axis) as i32,
        shape.find_index(y_axis, entity_box.max(&y_axis) - EPSILON) + 1,
    );

    let z_min_index = cmp::max(
        0,
        shape.find_index(z_axis, entity_box.min(&z_axis) + EPSILON),
    );
    let z_max_index = cmp::min(
        shape.size(z_axis) as i32,
        shape.find_index(z_axis, entity_box.max(&z_axis) - EPSILON) + 1,
    );

    if movement > 0. {
        for x in x_max_index + 1..(shape.size(x_axis) as i32) {
            for y in y_min_index..y_max_index {
                for z in z_min_index..z_max_index {
                    if shape.is_full_wide_axis_cycle(inverse_axis_cycle, Vec3i { x, y, z }) {
                        let var23 = shape.coord(x_axis, x as usize) - max_x;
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
                    if shape.is_full_wide_axis_cycle(inverse_axis_cycle, Vec3i { x, y, z }) {
                        let var23 = shape.coord(x_axis, (x + 1) as usize) - min_x;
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

impl VoxelShape {
    fn min(&self, axis: Axis) -> f64 {
        self.view().min(axis)
    }
    fn max(&self, axis: Axis) -> f64 {
        self.view().max(axis)
    }

    pub(crate) fn view(&self) -> ShapeView<'_> {
        ShapeView {
            shape: self.shape(),
            xs: self.get_coords(Axis::X),
            ys: self.get_coords(Axis::Y),
            zs: self.get_coords(Axis::Z),
        }
    }

    pub fn shape(&self) -> &DiscreteVoxelShape {
        match self {
            VoxelShape::Array(s) => s.shape(),
            VoxelShape::Cube(s) => s.shape(),
        }
    }

    #[inline]
    pub fn get_coords(&self, axis: Axis) -> &[f64] {
        match self {
            VoxelShape::Array(s) => s.get_coords(axis),
            VoxelShape::Cube(s) => s.get_coords(axis),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.shape().is_empty()
    }

    #[must_use]
    pub fn move_relative(&self, delta: Vec3) -> VoxelShape {
        if self.shape().is_empty() {
            return EMPTY_SHAPE.clone();
        }

        VoxelShape::Array(ArrayVoxelShape::new(
            self.shape().to_owned(),
            moved_coords(self.get_coords(Axis::X), delta.x),
            moved_coords(self.get_coords(Axis::Y), delta.y),
            moved_coords(self.get_coords(Axis::Z), delta.z),
        ))
    }

    #[inline]
    pub fn get(&self, axis: Axis, index: usize) -> f64 {
        // self.get_coords(axis)[index]
        match self {
            // network-safe: callers pass an index <= the shape's size; coords
            // have size + 1 entries
            VoxelShape::Array(s) => s.get_coords(axis)[index],
            // network-safe: the same
            VoxelShape::Cube(s) => s.get_coords(axis)[index],
            // _ => self.get_coords(axis)[index],
        }
    }

    pub fn find_index(&self, axis: Axis, coord: f64) -> i32 {
        match self {
            VoxelShape::Cube(s) => s.find_index(axis, coord),
            _ => find_index_by_search(self.shape().size(axis), coord, |index| {
                self.get(axis, index)
            }),
        }
    }

    pub fn clip(&self, from: Vec3, to: Vec3, block_pos: BlockPos) -> Option<BlockHitResult> {
        if self.is_empty() {
            return None;
        }
        let vector = to - from;
        if vector.length_squared() < EPSILON {
            return None;
        }
        let right_after_start = from + (vector * 0.001);

        if self.shape().is_full_wide(Vec3i::new(
            self.find_index(Axis::X, right_after_start.x - block_pos.x as f64),
            self.find_index(Axis::Y, right_after_start.y - block_pos.y as f64),
            self.find_index(Axis::Z, right_after_start.z - block_pos.z as f64),
        )) {
            Some(BlockHitResult {
                block_pos,
                direction: Direction::nearest(vector).opposite(),
                location: right_after_start,
                inside: true,
                miss: false,
                world_border: false,
            })
        } else {
            let mut t = 1.0;
            let mut dir = None;
            let offset = block_pos.to_vec3_floored();
            self.for_all_boxes(|min_x, min_y, min_z, max_x, max_y, max_z| {
                let aabb = Aabb {
                    min: Vec3::new(min_x, min_y, min_z),
                    max: Vec3::new(max_x, max_y, max_z),
                }
                .move_relative(offset);
                dir = aabb.clip_step(from, vector, &mut t, dir);
            });
            let dir = dir?;
            Some(BlockHitResult {
                location: from + (vector * t),
                direction: dir,
                block_pos,
                inside: false,
                miss: false,
                world_border: false,
            })
        }
    }

    pub fn collide(&self, axis: Axis, entity_box: &Aabb, movement: f64) -> f64 {
        self.collide_x(AxisCycle::between(axis, Axis::X), entity_box, movement)
    }
    pub fn collide_x(&self, axis_cycle: AxisCycle, entity_box: &Aabb, movement: f64) -> f64 {
        collide_x(self, axis_cycle, entity_box, movement)
    }

    fn optimize(&self) -> VoxelShape {
        let mut shape = EMPTY_SHAPE.clone();
        self.for_all_boxes(|var1x, var3, var5, var7, var9, var11| {
            shape = Shapes::join_unoptimized(
                shape.clone(),
                box_shape(var1x, var3, var5, var7, var9, var11),
                |a, b| a || b,
            );
        });
        shape
    }

    pub fn for_all_boxes(&self, mut consumer: impl FnMut(f64, f64, f64, f64, f64, f64))
    where
        Self: Sized,
    {
        let x_coords = self.get_coords(Axis::X);
        let y_coords = self.get_coords(Axis::Y);
        let z_coords = self.get_coords(Axis::Z);
        self.shape().for_all_boxes(
            |min_x, min_y, min_z, max_x, max_y, max_z| {
                // network-safe: for_all_boxes gives indexes in 0..=size; coords
                // have size + 1 entries
                consumer(
                    x_coords[min_x as usize],
                    // network-safe: the same
                    y_coords[min_y as usize],
                    // network-safe: the same
                    z_coords[min_z as usize],
                    // network-safe: the same
                    x_coords[max_x as usize],
                    // network-safe: the same
                    y_coords[max_y as usize],
                    // network-safe: the same
                    z_coords[max_z as usize],
                );
            },
            true,
        );
    }

    pub fn to_aabbs(&self) -> Vec<Aabb> {
        let mut aabbs = Vec::new();
        self.for_all_boxes(|min_x, min_y, min_z, max_x, max_y, max_z| {
            aabbs.push(Aabb {
                min: Vec3::new(min_x, min_y, min_z),
                max: Vec3::new(max_x, max_y, max_z),
            });
        });
        aabbs
    }

    pub fn bounds(&self) -> Aabb {
        // network-safe: the callers pass static block shapes that aren't
        // empty: legacy_calculate_solid checks is_empty first, and the
        // collision walk (through moved_bounds) passes its own one-box shapes
        assert!(!self.is_empty(), "Can't get bounds for empty shape");
        Aabb {
            min: Vec3::new(self.min(Axis::X), self.min(Axis::Y), self.min(Axis::Z)),
            max: Vec3::new(self.max(Axis::X), self.max(Axis::Y), self.max(Axis::Z)),
        }
    }

    /// The bounds of this shape moved by `delta`
    /// (`self.move_relative(delta).bounds()`), without the moved shape.
    pub(crate) fn moved_bounds(&self, delta: Vec3) -> Aabb {
        let bounds = self.bounds();
        let moved = |point: Vec3| {
            Vec3::new(
                moved_coord(point.x, delta.x),
                moved_coord(point.y, delta.y),
                moved_coord(point.z, delta.z),
            )
        };
        Aabb {
            min: moved(bounds.min),
            max: moved(bounds.max),
        }
    }
}

impl From<&Aabb> for VoxelShape {
    fn from(aabb: &Aabb) -> Self {
        box_shape(
            aabb.min.x, aabb.min.y, aabb.min.z, aabb.max.x, aabb.max.y, aabb.max.z,
        )
    }
}
impl From<Aabb> for VoxelShape {
    fn from(aabb: Aabb) -> Self {
        VoxelShape::from(&aabb)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ArrayVoxelShape {
    shape: DiscreteVoxelShape,

    xs: CompactArray<f64>,
    ys: CompactArray<f64>,
    zs: CompactArray<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CubeVoxelShape {
    shape: DiscreteVoxelShape,

    x_coords: CompactArray<f64>,
    y_coords: CompactArray<f64>,
    z_coords: CompactArray<f64>,
}

impl ArrayVoxelShape {
    pub fn new(
        shape: DiscreteVoxelShape,
        xs: CompactArray<f64>,
        ys: CompactArray<f64>,
        zs: CompactArray<f64>,
    ) -> Self {
        let x_size = shape.size(Axis::X) + 1;
        let y_size = shape.size(Axis::Y) + 1;
        let z_size = shape.size(Axis::Z) + 1;

        // Lengths of point arrays must be consistent with the size of the
        // VoxelShape.
        debug_assert_eq!(x_size, xs.len() as u32);
        debug_assert_eq!(y_size, ys.len() as u32);
        debug_assert_eq!(z_size, zs.len() as u32);

        Self { shape, xs, ys, zs }
    }

    fn shape(&self) -> &DiscreteVoxelShape {
        &self.shape
    }

    #[inline]
    fn get_coords(&self, axis: Axis) -> &[f64] {
        axis.choose(&self.xs, &self.ys, &self.zs).as_slice()
    }
}

impl CubeVoxelShape {
    pub fn new(shape: DiscreteVoxelShape) -> Self {
        let x_coords = Self::calculate_coords(&shape, Axis::X);
        let y_coords = Self::calculate_coords(&shape, Axis::Y);
        let z_coords = Self::calculate_coords(&shape, Axis::Z);

        Self {
            shape,
            x_coords,
            y_coords,
            z_coords,
        }
    }
}

impl CubeVoxelShape {
    fn shape(&self) -> &DiscreteVoxelShape {
        &self.shape
    }

    fn calculate_coords(shape: &DiscreteVoxelShape, axis: Axis) -> CompactArray<f64> {
        let size = shape.size(axis);

        // network-safe: float division (a size of 0 gives NaN, no panic)
        (0..=size).map(|i| i as f64 / size as f64).collect()
    }

    #[inline]
    fn get_coords(&self, axis: Axis) -> &[f64] {
        axis.choose(&self.x_coords, &self.y_coords, &self.z_coords)
            .as_slice()
    }

    fn find_index(&self, axis: Axis, coord: f64) -> i32 {
        let n = self.shape().size(axis);
        f64::floor(f64::clamp(coord * (n as f64), -1f64, n as f64)) as i32
    }
}

/// A short list that is kept inline up to `N` entries, and on the heap past
/// that.
///
/// Shape coordinates are short lists: two an axis for a box, three for a slab
/// or a stair, four for a fence. With four inline, those shapes and their
/// moved copies have no allocation for their coordinates.
#[derive(Clone, Debug)]
pub struct CompactArray<T: Copy + Default, const N: usize = 4>(CompactRepr<T, N>);

/// A list of at most `N` entries is always `Inline`, so equal lists have the
/// same representation.
#[derive(Clone, Debug)]
enum CompactRepr<T, const N: usize> {
    /// The first `len` of `items`; the rest are `T::default()`.
    Inline {
        len: u8,
        items: [T; N],
    },
    Heap(Box<[T]>),
}

impl<T: Copy + Default, const N: usize> CompactArray<T, N> {
    /// `u8::MAX` or `N`, whichever is less: what `Inline`'s `len` can hold.
    const INLINE_CAPACITY: usize = if N < u8::MAX as usize {
        N
    } else {
        u8::MAX as usize
    };

    /// `len` entries of `T::default()`.
    pub(crate) fn filled(len: usize) -> Self {
        if len <= Self::INLINE_CAPACITY {
            Self(CompactRepr::Inline {
                len: len as u8,
                items: [T::default(); N],
            })
        } else {
            Self(CompactRepr::Heap(vec![T::default(); len].into()))
        }
    }

    /// The entries.
    pub fn as_slice(&self) -> &[T] {
        match &self.0 {
            CompactRepr::Heap(slice) => slice,
            // `len` is at most `N` (every constructor), so there always is
            // such a slice
            CompactRepr::Inline { len, items } => items.get(..usize::from(*len)).unwrap_or(&[]),
        }
    }

    pub(crate) fn as_mut_slice(&mut self) -> &mut [T] {
        match &mut self.0 {
            CompactRepr::Heap(slice) => slice,
            // as in `as_slice`
            CompactRepr::Inline { len, items } => {
                items.get_mut(..usize::from(*len)).unwrap_or(&mut [])
            }
        }
    }

    /// The number of entries.
    pub fn len(&self) -> usize {
        match &self.0 {
            CompactRepr::Heap(slice) => slice.len(),
            CompactRepr::Inline { len, .. } => usize::from(*len),
        }
    }

    /// Whether there are no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Lists are equal when their entries are, however they are stored.
impl<T: Copy + Default + PartialEq, const N: usize> PartialEq for CompactArray<T, N> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: Copy + Default, const N: usize> From<&[T]> for CompactArray<T, N> {
    fn from(values: &[T]) -> Self {
        if values.len() > Self::INLINE_CAPACITY {
            return Self(CompactRepr::Heap(values.into()));
        }
        let mut items = [T::default(); N];
        for (item, value) in items.iter_mut().zip(values) {
            *item = *value;
        }
        Self(CompactRepr::Inline {
            len: values.len() as u8,
            items,
        })
    }
}
impl<T: Copy + Default, const N: usize> From<Box<[T]>> for CompactArray<T, N> {
    fn from(values: Box<[T]>) -> Self {
        if values.len() > Self::INLINE_CAPACITY {
            Self(CompactRepr::Heap(values))
        } else {
            Self::from(&*values)
        }
    }
}
impl<T: Copy + Default, const N: usize, const M: usize> From<[T; M]> for CompactArray<T, N> {
    fn from(values: [T; M]) -> Self {
        Self::from(values.as_slice())
    }
}
impl<T: Copy + Default, const N: usize> FromIterator<T> for CompactArray<T, N> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut iter = iter.into_iter();
        let mut items = [T::default(); N];
        let mut len = 0;
        for item in items.iter_mut().take(Self::INLINE_CAPACITY) {
            let Some(value) = iter.next() else { break };
            *item = value;
            len += 1;
        }
        let Some(next) = iter.next() else {
            return Self(CompactRepr::Inline {
                len: len as u8,
                items,
            });
        };
        // more than fit inline (here `len` is `INLINE_CAPACITY`)
        let mut values = Vec::with_capacity(len + 1 + iter.size_hint().0);
        values.extend(items.iter().take(len));
        values.push(next);
        values.extend(iter);
        Self(CompactRepr::Heap(values.into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_block_shape() {
        let shape = &*BLOCK_SHAPE;
        assert_eq!(shape.shape().size(Axis::X), 1);
        assert_eq!(shape.shape().size(Axis::Y), 1);
        assert_eq!(shape.shape().size(Axis::Z), 1);

        assert_eq!(shape.get_coords(Axis::X).len(), 2);
        assert_eq!(shape.get_coords(Axis::Y).len(), 2);
        assert_eq!(shape.get_coords(Axis::Z).len(), 2);
    }

    #[test]
    fn test_box_shape() {
        let shape = box_shape(0., 0., 0., 1., 1., 1.);
        assert_eq!(shape.shape().size(Axis::X), 1);
        assert_eq!(shape.shape().size(Axis::Y), 1);
        assert_eq!(shape.shape().size(Axis::Z), 1);

        assert_eq!(shape.get_coords(Axis::X).len(), 2);
        assert_eq!(shape.get_coords(Axis::Y).len(), 2);
        assert_eq!(shape.get_coords(Axis::Z).len(), 2);
    }

    #[test]
    fn test_top_slab_shape() {
        let shape = box_shape(0., 0.5, 0., 1., 1., 1.);
        assert_eq!(shape.shape().size(Axis::X), 1);
        assert_eq!(shape.shape().size(Axis::Y), 2);
        assert_eq!(shape.shape().size(Axis::Z), 1);

        assert_eq!(shape.get_coords(Axis::X).len(), 2);
        assert_eq!(shape.get_coords(Axis::Y).len(), 3);
        assert_eq!(shape.get_coords(Axis::Z).len(), 2);
    }

    #[test]
    fn test_join_is_not_empty() {
        let shape = box_shape(0., 0., 0., 1., 1., 1.);
        let shape2 = box_shape(0., 0.5, 0., 1., 1., 1.);
        // detect if the shapes intersect at all
        let joined = Shapes::matches_anywhere(&shape, &shape2, |a, b| a && b);
        assert!(joined, "Shapes should intersect");
    }

    #[test]
    fn clip_in_front_of_block() {
        let block_shape = &*BLOCK_SHAPE;
        let block_hit_result = block_shape
            .clip(
                Vec3::new(-0.3, 0.5, 0.),
                Vec3::new(5.3, 0.5, 0.),
                BlockPos::new(0, 0, 0),
            )
            .unwrap();

        assert_eq!(
            block_hit_result,
            BlockHitResult {
                location: Vec3 {
                    x: 0.0,
                    y: 0.5,
                    z: 0.0
                },
                direction: Direction::West,
                block_pos: BlockPos { x: 0, y: 0, z: 0 },
                inside: false,
                world_border: false,
                miss: false
            }
        );
    }
}
