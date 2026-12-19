use crate::{
    direction::{Axis, Direction},
    hit_result::BlockHitResult,
    math::EPSILON,
    position::{BlockPos, Vec3},
};

/// An axis-aligned bounding box.
///
/// In other words, a rectangular prism with a starting and ending point.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

pub struct ClipPointOpts<'a> {
    pub t: &'a mut f64,
    pub approach_dir: Option<Direction>,
    pub delta: Vec3,
    pub begin: f64,

    pub min_x: f64,
    pub min_z: f64,
    pub max_x: f64,
    pub max_z: f64,

    pub result_dir: Direction,
    pub start: Vec3,
}

impl Aabb {
    pub fn contract(&self, amount: Vec3) -> Aabb {
        let mut min = self.min;
        let mut max = self.max;

        if amount.x < 0.0 {
            min.x -= amount.x;
        } else if amount.x > 0.0 {
            max.x -= amount.x;
        }

        if amount.y < 0.0 {
            min.y -= amount.y;
        } else if amount.y > 0.0 {
            max.y -= amount.y;
        }

        if amount.z < 0.0 {
            min.z -= amount.z;
        } else if amount.z > 0.0 {
            max.z -= amount.z;
        }

        Aabb { min, max }
    }

    pub fn expand_towards(&self, other: Vec3) -> Aabb {
        let mut min = self.min;
        let mut max = self.max;

        if other.x < 0.0 {
            min.x += other.x;
        } else if other.x > 0.0 {
            max.x += other.x;
        }

        if other.y < 0.0 {
            min.y += other.y;
        } else if other.y > 0.0 {
            max.y += other.y;
        }

        if other.z < 0.0 {
            min.z += other.z;
        } else if other.z > 0.0 {
            max.z += other.z;
        }

        Aabb { min, max }
    }

    pub fn inflate(&self, amount: Vec3) -> Aabb {
        let min = self.min - amount;
        let max = self.max + amount;

        Aabb { min, max }
    }
    pub fn inflate_all(&self, amount: f64) -> Aabb {
        self.inflate(Vec3::new(amount, amount, amount))
    }

    pub fn intersect(&self, other: &Aabb) -> Aabb {
        let min = self.min.max(other.min);
        let max = self.max.min(other.max);
        Aabb { min, max }
    }

    pub fn minmax(&self, other: &Aabb) -> Aabb {
        let min = self.min.min(other.min);
        let max = self.max.max(other.max);
        Aabb { min, max }
    }

    pub fn move_relative(&self, delta: Vec3) -> Aabb {
        Aabb {
            min: self.min + delta,
            max: self.max + delta,
        }
    }

    pub fn intersects_aabb(&self, other: &Aabb) -> bool {
        self.min.x < other.max.x
            && self.max.x > other.min.x
            && self.min.y < other.max.y
            && self.max.y > other.min.y
            && self.min.z < other.max.z
            && self.max.z > other.min.z
    }
    pub fn intersects_vec3(&self, corner1: Vec3, corner2: Vec3) -> bool {
        let min = corner1.min(corner2);
        let max = corner1.max(corner2);
        self.intersects_aabb(&Aabb { min, max })
    }

    pub fn contains(&self, point: Vec3) -> bool {
        point.x >= self.min.x
            && point.x < self.max.x
            && point.y >= self.min.y
            && point.y < self.max.y
            && point.z >= self.min.z
            && point.z < self.max.z
    }

    pub fn size(&self) -> f64 {
        let x = self.get_size(Axis::X);
        let y = self.get_size(Axis::Y);
        let z = self.get_size(Axis::Z);
        (x + y + z) / 3.0
    }

    #[inline]
    pub fn get_size(&self, axis: Axis) -> f64 {
        axis.choose(
            self.max.x - self.min.x,
            self.max.y - self.min.y,
            self.max.z - self.min.z,
        )
    }

    pub fn deflate(&self, amount: Vec3) -> Aabb {
        self.inflate(Vec3::new(-amount.x, -amount.y, -amount.z))
    }
    pub fn deflate_all(&self, amount: f64) -> Aabb {
        self.deflate(Vec3::new(amount, amount, amount))
    }

    /// Where the segment from `min` to `max` first enters this box, as
    /// vanilla's `AABB.clip`.
    ///
    /// Only a face crossed from outside counts. So this is `None` when the
    /// segment misses the box, and also when it starts inside the box (even
    /// if it leaves it). Vanilla's callers check [`Self::contains`] for the
    /// start themselves (`ProjectileUtil.getEntityHitResult`,
    /// `AABB.collidedAlongVector`), and a caller here must too.
    pub fn clip(&self, min: Vec3, max: Vec3) -> Option<Vec3> {
        let mut t = 1.0;
        let delta = max - min;
        let _dir = Self::get_direction_aabb(self, min, &mut t, None, delta)?;
        Some(min + (delta * t))
    }

    pub fn clip_with_from_and_to(min: Vec3, max: Vec3, from: Vec3, to: Vec3) -> Option<Vec3> {
        let mut t = 1.0;
        let delta = to - from;
        let _dir = Self::get_direction(min, max, from, &mut t, None, delta)?;
        Some(from + (delta * t))
    }

    pub fn clip_iterable(
        boxes: &[Aabb],
        from: Vec3,
        to: Vec3,
        pos: BlockPos,
    ) -> Option<BlockHitResult> {
        let mut t = 1.0;
        let mut dir = None;
        let delta = to - from;

        let offset = pos.to_vec3_floored();
        for aabb in boxes {
            dir = Self::get_direction_aabb(&aabb.move_relative(offset), from, &mut t, dir, delta);
        }
        let dir = dir?;
        Some(BlockHitResult {
            location: from + (delta * t),
            direction: dir,
            block_pos: pos,
            inside: false,
            miss: false,
            world_border: false,
        })
    }

    /// Advance a ray-clip state `(t, dir)` against this box for a ray starting
    /// at `from` with direction `delta = to - from`.
    pub fn clip_step(
        &self,
        from: Vec3,
        delta: Vec3,
        t: &mut f64,
        dir: Option<Direction>,
    ) -> Option<Direction> {
        Self::get_direction_aabb(self, from, t, dir, delta)
    }

    fn get_direction_aabb(
        &self,
        from: Vec3,
        t: &mut f64,
        dir: Option<Direction>,
        delta: Vec3,
    ) -> Option<Direction> {
        Aabb::get_direction(self.min, self.max, from, t, dir, delta)
    }

    fn get_direction(
        min: Vec3,
        max: Vec3,
        from: Vec3,
        t: &mut f64,
        mut dir: Option<Direction>,
        delta: Vec3,
    ) -> Option<Direction> {
        if delta.x > EPSILON {
            dir = Self::clip_point(ClipPointOpts {
                t,
                approach_dir: dir,
                delta,

                begin: min.x,
                min_x: min.y,
                max_x: max.y,
                min_z: min.z,
                max_z: max.z,

                result_dir: Direction::West,
                start: from,
            });
        } else if delta.x < -EPSILON {
            dir = Self::clip_point(ClipPointOpts {
                t,
                approach_dir: dir,
                delta,

                begin: max.x,
                min_x: min.y,
                max_x: max.y,
                min_z: min.z,
                max_z: max.z,

                result_dir: Direction::East,
                start: from,
            });
        }

        if delta.y > EPSILON {
            dir = Self::clip_point(ClipPointOpts {
                t,
                approach_dir: dir,
                delta: Vec3 {
                    x: delta.y,
                    y: delta.z,
                    z: delta.x,
                },
                begin: min.y,
                min_x: min.z,
                max_x: max.z,
                min_z: min.x,
                max_z: max.x,
                result_dir: Direction::Down,
                start: Vec3 {
                    x: from.y,
                    y: from.z,
                    z: from.x,
                },
            });
        } else if delta.y < -EPSILON {
            dir = Self::clip_point(ClipPointOpts {
                t,
                approach_dir: dir,
                delta: Vec3 {
                    x: delta.y,
                    y: delta.z,
                    z: delta.x,
                },
                begin: max.y,
                min_x: min.z,
                max_x: max.z,
                min_z: min.x,
                max_z: max.x,
                result_dir: Direction::Up,
                start: Vec3 {
                    x: from.y,
                    y: from.z,
                    z: from.x,
                },
            });
        }

        if delta.z > EPSILON {
            dir = Self::clip_point(ClipPointOpts {
                t,
                approach_dir: dir,
                delta: Vec3 {
                    x: delta.z,
                    y: delta.x,
                    z: delta.y,
                },
                begin: min.z,
                min_x: min.x,
                max_x: max.x,
                min_z: min.y,
                max_z: max.y,
                result_dir: Direction::North,
                start: Vec3 {
                    x: from.z,
                    y: from.x,
                    z: from.y,
                },
            });
        } else if delta.z < -EPSILON {
            dir = Self::clip_point(ClipPointOpts {
                t,
                approach_dir: dir,
                delta: Vec3 {
                    x: delta.z,
                    y: delta.x,
                    z: delta.y,
                },
                begin: max.z,
                min_x: min.x,
                max_x: max.x,
                min_z: min.y,
                max_z: max.y,
                result_dir: Direction::South,
                start: Vec3 {
                    x: from.z,
                    y: from.x,
                    z: from.y,
                },
            });
        }

        dir
    }

    fn clip_point(opts: ClipPointOpts) -> Option<Direction> {
        // network-safe: f64 division by a zero delta gives inf or NaN, not a
        // panic
        let d = (opts.begin - opts.start.x) / opts.delta.x;
        let e = opts.start.y + d * opts.delta.y;
        let f = opts.start.z + d * opts.delta.z;
        if 0.0 < d
            && d < *opts.t
            && opts.min_x - EPSILON < e
            && e < opts.max_x + EPSILON
            && opts.min_z - EPSILON < f
            && f < opts.max_z + EPSILON
        {
            *opts.t = d;
            Some(opts.result_dir)
        } else {
            opts.approach_dir
        }
    }

    pub fn has_nan(&self) -> bool {
        self.min.x.is_nan()
            || self.min.y.is_nan()
            || self.min.z.is_nan()
            || self.max.x.is_nan()
            || self.max.y.is_nan()
            || self.max.z.is_nan()
    }

    pub fn get_center(&self) -> Vec3 {
        Vec3::new(
            (self.min.x + self.max.x) / 2.0,
            (self.min.y + self.max.y) / 2.0,
            (self.min.z + self.max.z) / 2.0,
        )
    }

    pub fn of_size(center: Vec3, dx: f64, dy: f64, dz: f64) -> Aabb {
        Aabb {
            min: Vec3::new(
                center.x - dx / 2.0,
                center.y - dy / 2.0,
                center.z - dz / 2.0,
            ),
            max: Vec3::new(
                center.x + dx / 2.0,
                center.y + dy / 2.0,
                center.z + dz / 2.0,
            ),
        }
    }

    pub fn max(&self, axis: &Axis) -> f64 {
        axis.choose(self.max.x, self.max.y, self.max.z)
    }
    pub fn min(&self, axis: &Axis) -> f64 {
        axis.choose(self.min.x, self.min.y, self.min.z)
    }

    pub fn collided_along_vector(&self, vector: Vec3, boxes: &[Aabb]) -> bool {
        let center = self.get_center();
        let new_center = center + vector;

        let inflate_by = Vec3::new(
            self.get_size(Axis::X) * 0.5,
            self.get_size(Axis::Y) * 0.5,
            self.get_size(Axis::Z) * 0.5,
        );
        for aabb in boxes {
            let inflated = aabb.inflate(inflate_by);
            if inflated.contains(new_center) || inflated.contains(center) {
                return true;
            }

            if inflated.clip(center, new_center).is_some() {
                return true;
            }
        }

        false
    }
}

impl BlockPos {
    pub fn between_closed_aabb(aabb: &Aabb) -> Vec<BlockPos> {
        BlockPos::between_closed(BlockPos::from(aabb.min), BlockPos::from(aabb.max))
    }

    /// Every block from `min` to `max`, both included.
    ///
    /// Returns nothing if the range is empty or has more than
    /// [`crate::cursor3d::Cursor3d::MAX_VOLUME`] blocks. Boxes come from
    /// server-set positions, so this must not assert or overflow.
    pub fn between_closed(min: BlockPos, max: BlockPos) -> Vec<BlockPos> {
        crate::cursor3d::Cursor3d::new(min, max)
            .map(|c| c.pos)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // corners in any order, as vanilla AABB.intersects(Vec3, Vec3)
    #[test]
    fn intersects_vec3_takes_corners_in_any_order() {
        let b = Aabb {
            min: Vec3::new(0., 0., 0.),
            max: Vec3::new(1., 1., 1.),
        };
        // The sorted box is (0.5, 0.2, 0.2)..(1.5, 1.5, 1.5), which intersects.
        // Taking x for every axis gave y and z from 1.5, which doesn't.
        let (c1, c2) = (Vec3::new(1.5, 0.2, 0.2), Vec3::new(0.5, 1.5, 1.5));
        assert!(b.intersects_vec3(c1, c2));
        assert!(b.intersects_vec3(c2, c1));
        // sorted (2, -2, 0.5)..(3, 0.5, 2): no overlap on x
        let (c1, c2) = (Vec3::new(3., -2., 2.), Vec3::new(2., 0.5, 0.5));
        assert!(!b.intersects_vec3(c1, c2));
        assert!(!b.intersects_vec3(c2, c1));
    }

    /// `AABB.clip` only reports a face entered from outside. The entity
    /// pick and `collided_along_vector` rely on that and check `contains`
    /// for the start, as vanilla does.
    #[test]
    fn clip_is_vanillas_for_a_segment_that_starts_inside() {
        let b = Aabb {
            min: Vec3::new(0., 0., 0.),
            max: Vec3::new(1., 1., 1.),
        };
        let inside = Vec3::new(0.5, 0.5, 0.5);
        let east = Vec3::new(3., 0.5, 0.5);
        let west = Vec3::new(-1., 0.5, 0.5);
        // from outside: the point on the entered face
        assert_eq!(b.clip(east, west), Some(Vec3::new(1., 0.5, 0.5)));
        assert_eq!(b.clip(west, east), Some(Vec3::new(0., 0.5, 0.5)));
        // a miss
        assert_eq!(b.clip(east, Vec3::new(3., 4., 0.5)), None);
        // from inside, leaving or not: no face is entered
        assert!(b.contains(inside));
        assert_eq!(b.clip(inside, east), None);
        assert_eq!(b.clip(inside, Vec3::new(0.75, 0.5, 0.5)), None);
        // the caller's `contains` check is what reports these
        let unit = Aabb {
            min: Vec3::new(0.25, 0.25, 0.25),
            max: Vec3::new(0.75, 0.75, 0.75),
        };
        assert!(unit.collided_along_vector(Vec3::new(3., 0., 0.), &[b]));
    }

    #[test]
    fn test_aabb_clip_iterable() {
        assert_ne!(
            Aabb::clip_iterable(
                &[Aabb {
                    min: Vec3::new(0., 0., 0.),
                    max: Vec3::new(1., 1., 1.),
                }],
                Vec3::new(-1., -1., -1.),
                Vec3::new(1., 1., 1.),
                BlockPos::new(0, 0, 0),
            ),
            None
        );
    }
}
