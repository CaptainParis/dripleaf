use azalea_core::{
    aabb::Aabb,
    direction::{Axis, AxisCycle},
    position::{BlockPos, Vec3},
};

use super::{
    AxisCollider, BLOCK_SHAPE, EMPTY_SHAPE, VoxelShape,
    shape::{AabbGrid, BoxKind, GridShape, MovedShape, UnitCubeAt, box_kind, collide_x},
};

/// A shape in world coordinates that a mover collides with.
///
/// Nearly every collider of a move is a full block or a block's shape at the
/// block's position. Those two are kept as what they are made of, and read in
/// place, so that a collision check doesn't build (and allocate) a moved
/// [`VoxelShape`] for each. Every variant collides as the moved shape would,
/// with the same `f64` operations ([`Self::to_voxel_shape`] is that shape).
#[derive(Clone, Debug, PartialEq)]
pub enum Collider {
    /// A full block: [`BLOCK_SHAPE`] moved to the block's position.
    UnitCube(BlockPos),
    /// A shape that lives for the program (a block's shape) moved by a
    /// delta (the block's position).
    OffsetStatic(&'static VoxelShape, Vec3),
    /// A single world-space box (such as a collidable entity's box), read in
    /// place.
    Aabb(Aabb),
    /// Any other shape, as it is: an entity's box, or a block's shape that
    /// was moved twice (a random offset, then the block's position).
    Shape(Box<VoxelShape>),
}

enum CoordsIter<'a> {
    Slice {
        iter: std::slice::Iter<'a, f64>,
        delta: Option<f64>,
    },
    Pair {
        values: [f64; 2],
        idx: u8,
        len: u8,
    },
}

impl Iterator for CoordsIter<'_> {
    type Item = f64;

    fn next(&mut self) -> Option<f64> {
        match self {
            Self::Slice { iter, delta } => iter.next().map(|&coord| match delta {
                Some(delta) => super::shape::moved_coord(coord, *delta),
                // not `coord + 0.`, which would turn a -0.0 into 0.0
                None => coord,
            }),
            Self::Pair { values, idx, len } => {
                if *idx >= *len {
                    return None;
                }
                let val = values.get(*idx as usize).copied()?;
                *idx += 1;
                Some(val)
            }
        }
    }
}

impl Collider {
    /// Build a [`Collider`] for an entity [`Aabb`], avoiding heap allocation
    /// for empty or un-gridded boxes (the common case outside `[0, 1]^3`).
    pub(crate) fn from_aabb(aabb: Aabb) -> Self {
        match box_kind(
            aabb.min.x, aabb.min.y, aabb.min.z, aabb.max.x, aabb.max.y, aabb.max.z,
        ) {
            BoxKind::Free => Self::Aabb(aabb),
            BoxKind::Empty => Self::OffsetStatic(&EMPTY_SHAPE, Vec3::ZERO),
            BoxKind::Grid { .. } => Self::from(VoxelShape::from(aabb)),
        }
    }

    /// The coordinates of the shape's grid lines on `axis`, lowest first.
    pub fn coords(&self, axis: Axis) -> impl Iterator<Item = f64> + '_ {
        match self {
            Collider::UnitCube(pos) => CoordsIter::Slice {
                iter: UnitCubeAt::COORDS.iter(),
                delta: Some(UnitCubeAt(*pos).delta(axis)),
            },
            // an empty shape stays the empty shape when it is moved
            Collider::OffsetStatic(shape, _) if shape.is_empty() => CoordsIter::Slice {
                iter: shape.get_coords(axis).iter(),
                delta: None,
            },
            Collider::OffsetStatic(shape, delta) => CoordsIter::Slice {
                iter: shape.get_coords(axis).iter(),
                delta: Some(axis.choose(delta.x, delta.y, delta.z)),
            },
            Collider::Aabb(aabb) => {
                if AabbGrid(*aabb).is_empty() {
                    CoordsIter::Pair {
                        values: [0., 0.],
                        idx: 0,
                        len: 1,
                    }
                } else {
                    CoordsIter::Pair {
                        values: [
                            axis.choose(aabb.min.x, aabb.min.y, aabb.min.z),
                            axis.choose(aabb.max.x, aabb.max.y, aabb.max.z),
                        ],
                        idx: 0,
                        len: 2,
                    }
                }
            }
            Collider::Shape(shape) => CoordsIter::Slice {
                iter: shape.get_coords(axis).iter(),
                delta: None,
            },
        }
    }

    /// The shape as a [`VoxelShape`] of its own, for a caller that needs one.
    /// This allocates.
    pub fn to_voxel_shape(&self) -> VoxelShape {
        match self {
            Collider::UnitCube(pos) => BLOCK_SHAPE.move_relative(pos.to_vec3_floored()),
            Collider::OffsetStatic(shape, delta) => shape.move_relative(*delta),
            Collider::Aabb(aabb) => VoxelShape::from(aabb),
            Collider::Shape(shape) => (**shape).clone(),
        }
    }
}

impl AxisCollider for Collider {
    fn collide(&self, axis: Axis, entity_box: &Aabb, movement: f64) -> f64 {
        let axis_cycle = AxisCycle::between(axis, Axis::X);
        match self {
            Collider::UnitCube(pos) => {
                collide_x(&UnitCubeAt(*pos), axis_cycle, entity_box, movement)
            }
            Collider::OffsetStatic(shape, delta) => collide_x(
                &MovedShape {
                    shape,
                    delta: *delta,
                },
                axis_cycle,
                entity_box,
                movement,
            ),
            Collider::Aabb(aabb) => collide_x(&AabbGrid(*aabb), axis_cycle, entity_box, movement),
            Collider::Shape(shape) => shape.collide_x(axis_cycle, entity_box, movement),
        }
    }
}

impl From<VoxelShape> for Collider {
    fn from(shape: VoxelShape) -> Self {
        Collider::Shape(Box::new(shape))
    }
}
