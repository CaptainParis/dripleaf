use std::{
    cmp::{self, Reverse},
    collections::BinaryHeap,
};

use radix_heap::RadixHeapMap;

#[derive(Default)]
pub struct PathfinderHeap {
    /// Key is the f_score as a [`score_key`], value is (g_score, index)
    ///
    /// It has to be `Reverse`d to make it a min-heap.
    radix_heap: RadixHeapMap<Reverse<u32>, (f32, u32)>,
    // fallback
    binary_heap: BinaryHeap<WeightedNode>,
}

/// An f_score as an integer that orders like the score does
/// ([`f32::total_cmp`]): negative scores under positive ones, and `-0.0`
/// right under `0.0`.
///
/// The bits of a float order like the float only if it's positive, and the
/// radix heap panics on a key that is out of order. A heuristic can be
/// negative ([`InverseGoal`](crate::pathfinder::goals::InverseGoal) negates
/// one, which makes `-0.0` of a 0).
fn score_key(f_score: f32) -> u32 {
    let bits = f_score.to_bits();
    if bits >> 31 == 0 {
        bits | (1 << 31)
    } else {
        !bits
    }
}

/// The f_score of a [`score_key`].
fn score_of_key(key: u32) -> f32 {
    f32::from_bits(if key >> 31 == 1 {
        key & !(1 << 31)
    } else {
        !key
    })
}

impl PathfinderHeap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, mut item: WeightedNode) {
        if item.f_score.is_nan() {
            // a heuristic that has no answer for a node: looked at last
            item.f_score = f32::INFINITY;
        }
        let key = score_key(item.f_score);
        if let Some(top) = self.radix_heap.top() {
            // this can happen when the heuristic wasn't an underestimate, so
            // just fall back to a binary heap in those cases
            if key < top.0 {
                self.binary_heap.push(item);
                return;
            }
        }
        self.radix_heap
            .push(Reverse(key), (item.g_score, item.index))
    }
    pub fn pop(&mut self) -> Option<WeightedNode> {
        self.binary_heap.pop().or_else(|| {
            self.radix_heap
                .pop()
                .map(|(key, (g_score, index))| WeightedNode {
                    f_score: score_of_key(key.0),
                    g_score,
                    index,
                })
        })
    }
}

#[derive(PartialEq, Debug)]
#[repr(C)]
pub struct WeightedNode {
    /// Sum of the g_score and heuristic
    pub f_score: f32,
    /// The actual cost to get to this node
    pub g_score: f32,
    pub index: u32,
}

impl Ord for WeightedNode {
    #[inline]
    fn cmp(&self, other: &Self) -> cmp::Ordering {
        // intentionally inverted to make the BinaryHeap a min-heap
        match other.f_score.total_cmp(&self.f_score) {
            cmp::Ordering::Equal => self.g_score.total_cmp(&other.g_score),
            s => s,
        }
    }
}
impl Eq for WeightedNode {}
impl PartialOrd for WeightedNode {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn weighted_node(f: f32, g: f32) -> WeightedNode {
        WeightedNode {
            f_score: f,
            g_score: g,
            index: 0,
        }
    }

    #[test]
    fn score_keys_order_like_the_scores() {
        let scores = [
            f32::NEG_INFINITY,
            -1e30,
            -5.,
            -f32::MIN_POSITIVE,
            -0.,
            0.,
            f32::MIN_POSITIVE,
            3.5,
            1e30,
            f32::INFINITY,
        ];
        for pair in scores.windows(2) {
            assert!(
                score_key(pair[0]) < score_key(pair[1]),
                "{} then {}",
                pair[0],
                pair[1]
            );
        }
        for score in scores {
            assert_eq!(score_of_key(score_key(score)).to_bits(), score.to_bits());
        }
    }

    /// Scores in an order that made the radix heap panic when its key was
    /// the bits of the score: a `-0.0` or a negative score first, then a
    /// higher one. Every push is taken, and the pops come lowest first.
    #[test]
    fn negative_zero_and_nan_scores_pop_in_order() {
        for scores in [
            vec![-0., 1., 0., -2., 5.],
            vec![-5., -3., -4., 2., -0.],
            vec![f32::NAN, 1., -1., f32::NAN, 0.],
            vec![3., f32::NEG_INFINITY, f32::INFINITY, -0., 0.],
        ] {
            let mut heap = PathfinderHeap::new();
            for (index, &f_score) in scores.iter().enumerate() {
                heap.push(WeightedNode {
                    f_score,
                    g_score: 0.,
                    index: index as u32,
                });
            }
            let mut popped = Vec::new();
            while let Some(node) = heap.pop() {
                popped.push(node.f_score);
            }
            assert_eq!(popped.len(), scores.len());
            assert!(
                popped.is_sorted_by(|a, b| a.total_cmp(b).is_le()),
                "{scores:?} popped as {popped:?}"
            );
            assert!(popped.iter().all(|score| !score.is_nan()));
        }
    }

    /// A score that is pushed after a pop, when the radix heap has a lowest
    /// key to keep to. With the bits of the score as the key, a `-0.0` or a
    /// NaN that was popped made the push of the next score panic.
    #[test]
    fn a_score_after_a_pop_of_negative_zero_or_nan_is_taken() {
        for odd in [-0., f32::NAN, -3., f32::NEG_INFINITY] {
            let mut heap = PathfinderHeap::new();
            heap.push(weighted_node(0., 0.));
            assert_eq!(heap.pop().unwrap().f_score, 0.);

            heap.push(weighted_node(odd, 1.));
            heap.push(weighted_node(2., 1.));
            let first = heap.pop().unwrap().f_score;
            let second = heap.pop().unwrap().f_score;
            assert!(first.total_cmp(&second).is_le(), "{first} then {second}");

            heap.push(weighted_node(5., 2.));
            heap.push(weighted_node(1., 2.));
            assert_eq!(heap.pop().unwrap().f_score, 1.);
            assert_eq!(heap.pop().unwrap().f_score, 5.);
            assert!(heap.pop().is_none());
        }
    }

    #[test]
    fn test_weighted_node_eq() {
        let a = weighted_node(0., 0.);
        let b = weighted_node(0., 0.);
        assert!(a == b);
    }
    #[test]
    fn test_weighted_node_le() {
        let a = weighted_node(1., 0.);
        let b = weighted_node(0., 0.);
        assert_eq!(a.cmp(&b), cmp::Ordering::Less);
        assert!(a.le(&b));
    }
    #[test]
    fn test_weighted_node_le_g() {
        let a = weighted_node(0., 1.);
        let b = weighted_node(0., 0.);
        assert_eq!(a.cmp(&b), cmp::Ordering::Greater);
        assert!(!a.le(&b));
    }
}
