//! Iterators for iterating over Minecraft blocks and chunks, based on
//! [prismarine-world's iterators](https://github.com/PrismarineJS/prismarine-world/blob/master/src/iterators.js).

use azalea_core::position::{BlockPos, ChunkPos};

/// An octahedron iterator, useful for iterating over blocks in a world.
///
/// It yields every block at most `max_distance` blocks (Manhattan distance,
/// `|x| + |y| + |z|`) from `start`, each one once, nearest first: `start`
/// itself, then the shell at distance 1, then the one at 2, and so on.
///
/// ```
/// # use azalea_core::position::BlockPos;
/// # use azalea_world::iterators::BlockIterator;
///
/// let mut iter = BlockIterator::new(BlockPos::default(), 4);
/// for block_pos in iter {
///     println!("{:?}", block_pos);
/// }
/// ```
pub struct BlockIterator {
    start: BlockPos,
    max_distance: u32,

    /// The signs of the octant being walked: each -1 or 1.
    pos: BlockPos,
    /// The distance of the shell being walked.
    apothem: u32,
    left: i32,
    right: i32,
}
impl BlockIterator {
    pub fn new(start: BlockPos, max_distance: u32) -> Self {
        Self {
            start,
            max_distance,

            pos: BlockPos {
                x: -1,
                y: -1,
                z: -1,
            },
            // the shell at distance 0 is `start` alone
            apothem: 0,
            left: 0,
            right: 1,
        }
    }
}

impl Iterator for BlockIterator {
    type Item = BlockPos;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.apothem > self.max_distance {
                return None;
            }

            self.right -= 1;
            if self.right < 0 {
                self.left -= 1;
                if self.left < 0 {
                    self.pos.z += 2;
                    if self.pos.z > 1 {
                        self.pos.y += 2;
                        if self.pos.y > 1 {
                            self.pos.x += 2;
                            if self.pos.x > 1 {
                                // The shell is done. The check is here and
                                // not only at the top: the first block of
                                // the next shell is past `max_distance`.
                                self.apothem += 1;
                                if self.apothem > self.max_distance {
                                    return None;
                                }
                                self.pos.x = -1;
                            }
                            self.pos.y = -1;
                        }
                        self.pos.z = -1;
                    }
                    self.left = self.apothem as i32;
                }
                self.right = self.left;
            }
            let (x, y, z) = (
                self.right,
                (self.apothem as i32) - self.left,
                self.left - self.right,
            );
            // A coordinate of 0 is the same block in both octants along its
            // axis. It is yielded in the negative one only.
            if (x == 0 && self.pos.x > 0)
                || (y == 0 && self.pos.y > 0)
                || (z == 0 && self.pos.z > 0)
            {
                continue;
            }
            return Some(
                BlockPos {
                    x: self.pos.x * x,
                    y: self.pos.y * y,
                    z: self.pos.z * z,
                } + self.start,
            );
        }
    }
}

/// A spiral iterator, useful for iterating over chunks in a world.
///
/// It yields every chunk less than `max_distance` chunks from `start` on
/// both axes (a square with a side of `max_distance * 2 - 1`), each one once,
/// starting with `start` and spiraling out.
///
/// You can use [`ChunkIterator`] instead to sort by x+y+z (Manhattan) distance.
///
/// ```
/// # use azalea_core::position::ChunkPos;
/// # use azalea_world::iterators::SquareChunkIterator;
///
/// let mut iter = SquareChunkIterator::new(ChunkPos::default(), 4);
/// for chunk_pos in iter {
///     println!("{:?}", chunk_pos);
/// }
/// ```
pub struct SquareChunkIterator {
    start: ChunkPos,
    number_of_points: u32,

    dir: ChunkPos,

    segment_len: u32,
    pos: ChunkPos,
    segment_passed: u32,
    current_iter: u32,
}
fn number_of_points(max_distance: u32) -> u32 {
    max_distance
        .saturating_mul(2)
        .saturating_sub(1)
        .saturating_pow(2)
}

impl SquareChunkIterator {
    pub fn new(start: ChunkPos, max_distance: u32) -> Self {
        Self {
            start,
            number_of_points: number_of_points(max_distance),

            dir: ChunkPos { x: 1, z: 0 },

            segment_len: 1,
            pos: ChunkPos::default(),
            segment_passed: 0,
            current_iter: 0,
        }
    }

    /// Change the distance that this iterator won't go past.
    ///
    /// ```
    /// # use azalea_core::position::ChunkPos;
    /// # use azalea_world::iterators::SquareChunkIterator;
    ///
    /// let mut iter = SquareChunkIterator::new(ChunkPos::default(), 2);
    /// while let Some(chunk_pos) = iter.next() {
    ///     println!("{:?}", chunk_pos);
    /// }
    /// iter.set_max_distance(4);
    /// while let Some(chunk_pos) = iter.next() {
    ///     println!("{:?}", chunk_pos);
    /// }
    /// ```
    pub fn set_max_distance(&mut self, max_distance: u32) {
        self.number_of_points = number_of_points(max_distance);
    }
}
impl Iterator for SquareChunkIterator {
    type Item = ChunkPos;

    fn next(&mut self) -> Option<Self::Item> {
        if self.current_iter >= self.number_of_points {
            return None;
        }

        let output = self.start + self.pos;

        // make a step, add the direction to the current position
        self.pos.x += self.dir.x;
        self.pos.z += self.dir.z;
        self.segment_passed += 1;

        if self.segment_passed == self.segment_len {
            // done with current segment
            self.segment_passed = 0;

            // rotate directions
            (self.dir.x, self.dir.z) = (-self.dir.z, self.dir.x);

            // increase segment length if necessary
            if self.dir.z == 0 {
                self.segment_len += 1;
            }
        }
        self.current_iter += 1;
        Some(output)
    }
}

/// A diagonal spiral iterator, useful for iterating over chunks in a world.
///
/// ```
/// # use azalea_core::position::ChunkPos;
/// # use azalea_world::iterators::ChunkIterator;
///
/// let mut iter = ChunkIterator::new(ChunkPos::default(), 4);
/// for chunk_pos in iter {
///     println!("{:?}", chunk_pos);
/// }
/// ```
pub struct ChunkIterator {
    pub max_distance: u32,
    pub start: ChunkPos,
    pub pos: ChunkPos,
    pub layer: u32,
    pub leg: i32,
}
impl ChunkIterator {
    pub fn new(start: ChunkPos, max_distance: u32) -> Self {
        Self {
            max_distance,
            start,
            pos: ChunkPos { x: 2, z: -1 },
            layer: 1,
            leg: -1,
        }
    }
}
impl Iterator for ChunkIterator {
    type Item = ChunkPos;

    fn next(&mut self) -> Option<Self::Item> {
        if self.max_distance == 0 || self.layer == self.max_distance {
            return None;
        }

        match self.leg {
            -1 => {
                self.leg = 0;
                return Some(self.start);
            }
            0 => {
                if self.max_distance == 1 {
                    return None;
                }
                self.pos.x -= 1;
                self.pos.z += 1;
                if self.pos.x == 0 {
                    self.leg = 1;
                }
            }
            1 => {
                self.pos.x -= 1;
                self.pos.z -= 1;
                if self.pos.z == 0 {
                    self.leg = 2;
                }
            }
            2 => {
                self.pos.x += 1;
                self.pos.z -= 1;
                if self.pos.x == 0 {
                    self.leg = 3;
                }
            }
            3 => {
                self.pos.x += 1;
                self.pos.z += 1;
                if self.pos.z == 0 {
                    self.pos.x += 1;
                    self.leg = 0;
                    self.layer += 1;
                    if self.layer == self.max_distance {
                        return None;
                    }
                }
            }
            // network-safe: leg is only ever 0..=3
            _ => unreachable!(),
        }
        Some(self.start + self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The spiral yielded `start + dir` (one of the 4 chunks next to the
    /// start, over and over) instead of `start + pos`, and one chunk too
    /// many.
    #[test]
    fn square_chunk_iterator_yields_each_chunk_of_the_square_once() {
        let start = ChunkPos::new(7, -3);
        for max_distance in 1..=6u32 {
            let got: Vec<ChunkPos> = SquareChunkIterator::new(start, max_distance).collect();
            let r = max_distance as i32 - 1;
            let mut want = Vec::new();
            for x in -r..=r {
                for z in -r..=r {
                    want.push(ChunkPos::new(start.x + x, start.z + z));
                }
            }
            assert_eq!(got.len(), want.len(), "max_distance {max_distance}");
            assert_eq!(got[0], start);
            let key = |c: &ChunkPos| (c.x, c.z);
            let mut sorted = got.clone();
            sorted.sort_by_key(key);
            want.sort_by_key(key);
            assert_eq!(sorted, want, "max_distance {max_distance}");
            // a spiral: the rings come in order
            let ring = |c: &ChunkPos| (c.x - start.x).abs().max((c.z - start.z).abs());
            assert!(got.is_sorted_by_key(ring), "max_distance {max_distance}");
        }
        assert_eq!(
            SquareChunkIterator::new(ChunkPos::new(0, 0), 2)
                .map(|c| (c.x, c.z))
                .collect::<Vec<_>>(),
            [
                (0, 0),
                (1, 0),
                (1, 1),
                (0, 1),
                (-1, 1),
                (-1, 0),
                (-1, -1),
                (0, -1),
                (1, -1)
            ]
        );
    }

    #[test]
    fn square_chunk_iterator_goes_on_after_a_larger_max_distance() {
        let mut iter = SquareChunkIterator::new(ChunkPos::default(), 2);
        let mut got: Vec<ChunkPos> = iter.by_ref().collect();
        assert_eq!(got.len(), 9);
        assert_eq!(iter.next(), None);
        iter.set_max_distance(3);
        got.extend(iter);
        assert_eq!(got.len(), 25);
        let unique: std::collections::HashSet<_> = got.iter().map(|c| (c.x, c.z)).collect();
        assert_eq!(unique.len(), 25);
    }

    /// The octahedron left out its center, yielded a block with a
    /// coordinate of 0 once per sign of that coordinate, and yielded one
    /// block of the shell past `max_distance`.
    #[test]
    fn block_iterator_yields_each_block_of_the_octahedron_once() {
        let start = BlockPos::new(10, -60, -7);
        for max_distance in 0..=6u32 {
            let got: Vec<BlockPos> = BlockIterator::new(start, max_distance).collect();
            let r = max_distance as i32;
            let mut want = Vec::new();
            for x in -r..=r {
                for y in -r..=r {
                    for z in -r..=r {
                        if x.abs() + y.abs() + z.abs() <= r {
                            want.push(start + BlockPos::new(x, y, z));
                        }
                    }
                }
            }
            assert_eq!(got.len(), want.len(), "max_distance {max_distance}");
            assert_eq!(got[0], start);
            let key = |p: &BlockPos| (p.x, p.y, p.z);
            let mut sorted = got.clone();
            sorted.sort_by_key(key);
            want.sort_by_key(key);
            assert_eq!(sorted, want, "max_distance {max_distance}");
            // nearest first
            let distance = |p: &BlockPos| (*p - start).length_manhattan();
            assert!(
                got.is_sorted_by_key(distance),
                "max_distance {max_distance}"
            );
        }
        // 1, then 4 n^2 + 2 blocks in the shell at distance n
        assert_eq!(BlockIterator::new(start, 0).collect::<Vec<_>>(), [start]);
        assert_eq!(BlockIterator::new(start, 1).count(), 1 + 6);
        assert_eq!(BlockIterator::new(start, 2).count(), 1 + 6 + 18);
    }

    #[test]
    fn zero_distance_iterates_over_nothing() {
        assert_eq!(SquareChunkIterator::new(ChunkPos::default(), 0).count(), 0);
        assert_eq!(ChunkIterator::new(ChunkPos::default(), 0).count(), 0);
        let mut iter = SquareChunkIterator::new(ChunkPos::default(), 2);
        iter.set_max_distance(0);
        assert_eq!(iter.count(), 0);
    }
}
