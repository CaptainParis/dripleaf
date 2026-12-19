pub mod heap;
pub mod nodemap;

use std::{
    fmt::{self, Debug},
    hash::Hash,
    mem,
    time::{Duration, Instant},
};

use num_format::ToFormattedString;
use tracing::{debug, trace, warn};

use crate::pathfinder::astar::{
    heap::{PathfinderHeap, WeightedNode},
    nodemap::NodeMap,
};

pub struct Path<P, M>
where
    P: Eq + Hash + Copy + Debug,
{
    pub movements: Vec<Movement<P, M>>,
    pub is_partial: bool,
    /// The A* cost for executing the path.
    ///
    /// For Azalea's pathfinder, this is generally the estimated amount of time
    /// that it takes to complete the path, in ticks.
    pub cost: f32,
}

// used for better results when timing out
// based on Baritone's implementation (with tweaks), see
// https://github.com/cabaletta/baritone/blob/1.19.4/src/main/java/baritone/pathing/calc/AbstractNodeCostSearch.java#L68
// for more info
const COEFFICIENTS: [f32; 7] = [1.5, 2., 2.5, 3., 4., 5., 15.];

const MIN_IMPROVEMENT: f32 = 0.01;

// Sources:
// - https://en.wikipedia.org/wiki/A*_search_algorithm
// - https://github.com/evenfurther/pathfinding/blob/main/src/directed/astar.rs
// - https://github.com/cabaletta/baritone/blob/1.19.4/src/main/java/baritone/pathing/calc/AbstractNodeCostSearch.java
pub fn a_star<P, M, HeuristicFn, SuccessorsFn, SuccessFn>(
    start: P,
    heuristic: HeuristicFn,
    mut successors: SuccessorsFn,
    success: SuccessFn,
    min_timeout: PathfinderTimeout,
    max_timeout: PathfinderTimeout,
) -> Path<P, M>
where
    P: Eq + Hash + Copy + Debug,
    HeuristicFn: Fn(P) -> f32,
    SuccessorsFn: FnMut(P) -> Vec<Edge<P, M>>,
    SuccessFn: Fn(P) -> bool,
{
    let (edges, is_partial, cost) = search::<_, _, EachWinningMove<M>, _, _, _, _>(
        start,
        heuristic,
        |node, out| out.extend(successors(node)),
        success,
        min_timeout,
        max_timeout,
        || false,
    );
    Path {
        movements: edges.into_iter().map(|edge| edge.movement).collect(),
        is_partial,
        cost,
    }
}

/// [`a_star`] that returns the edges of the path with their costs, for move
/// data that the search can keep one copy of (see [`Interchangeable`]).
///
/// `should_stop` is asked every [`NODES_PER_CHECK`] expanded nodes (and at a
/// node timeout) whether the search should be given up, e.g. because its
/// result isn't wanted anymore. A search that is given up returns the best
/// partial path it has, like one that timed out.
pub(crate) fn a_star_edges<P, M, HeuristicFn, SuccessorsFn, SuccessFn, ShouldStopFn>(
    start: P,
    heuristic: HeuristicFn,
    successors: SuccessorsFn,
    success: SuccessFn,
    min_timeout: PathfinderTimeout,
    max_timeout: PathfinderTimeout,
    should_stop: ShouldStopFn,
) -> (Vec<Edge<P, M>>, bool, f32)
where
    P: Eq + Hash + Copy + Debug,
    M: Interchangeable,
    HeuristicFn: Fn(P) -> f32,
    SuccessorsFn: FnMut(P, &mut Vec<Edge<P, M>>),
    SuccessFn: Fn(P) -> bool,
    ShouldStopFn: FnMut() -> bool,
{
    search::<_, _, InternedWinningMoves<M>, _, _, _, _>(
        start,
        heuristic,
        successors,
        success,
        min_timeout,
        max_timeout,
        should_stop,
    )
}

/// How many nodes a search expands between two checks of its timeouts and of
/// whether it should stop. A node timeout is also checked at exactly its
/// number of nodes.
pub const NODES_PER_CHECK: usize = 1024;

/// The number of expanded nodes at which the timeouts are checked next:
/// the next multiple of [`NODES_PER_CHECK`], or a node timeout that comes
/// before it.
fn next_check_after(
    num_nodes: usize,
    min_timeout: PathfinderTimeout,
    max_timeout: PathfinderTimeout,
) -> usize {
    let mut next_check = (num_nodes / NODES_PER_CHECK + 1) * NODES_PER_CHECK;
    for timeout in [min_timeout, max_timeout] {
        if let PathfinderTimeout::Nodes(max_nodes) = timeout {
            // the first check is after the first node, so `Nodes(0)` is
            // reached there
            let max_nodes = max_nodes.max(1);
            if max_nodes > num_nodes {
                next_check = next_check.min(max_nodes);
            }
        }
    }
    next_check
}

fn search<P, M, WinningMovesStore, HeuristicFn, SuccessorsFn, SuccessFn, ShouldStopFn>(
    start: P,
    heuristic: HeuristicFn,
    mut successors: SuccessorsFn,
    success: SuccessFn,
    min_timeout: PathfinderTimeout,
    max_timeout: PathfinderTimeout,
    mut should_stop: ShouldStopFn,
) -> (Vec<Edge<P, M>>, bool, f32)
where
    P: Eq + Hash + Copy + Debug,
    WinningMovesStore: WinningMoves<M>,
    HeuristicFn: Fn(P) -> f32,
    SuccessorsFn: FnMut(P, &mut Vec<Edge<P, M>>),
    SuccessFn: Fn(P) -> bool,
    ShouldStopFn: FnMut() -> bool,
{
    let start_time = Instant::now();

    let mut open_set = PathfinderHeap::new();
    open_set.push(WeightedNode {
        g_score: 0.,
        f_score: 0.,
        index: 0,
    });
    let mut nodes: NodeMap<P> = NodeMap::default();
    nodes.insert(
        start,
        Node {
            came_from: u32::MAX,
            g_score: 0.,
        },
    );

    let mut best_paths: [u32; 7] = [0; 7];
    let start_heuristic = heuristic(start);
    let mut best_path_scores: [f32; 7] = [start_heuristic; 7];
    let mut node_heuristics: Vec<f32> = vec![start_heuristic];
    // the move that reached each node on the best path to it so far (the
    // node itself is its target), by node index. the start node has none.
    let mut winning_moves = WinningMovesStore::default();
    winning_moves.push(None);

    let mut num_nodes = 0_usize;
    let mut num_movements = 0;
    let mut scratch: Vec<Edge<P, M>> = Vec::new();
    let mut next_check = next_check_after(num_nodes, min_timeout, max_timeout);

    while let Some(WeightedNode { index, g_score, .. }) = open_set.pop() {
        let (&node, node_data) = nodes.get_index(index).unwrap();
        if g_score > node_data.g_score {
            continue;
        }

        num_nodes += 1;

        if success(node) {
            let best_path = index;
            log_perf_info(start_time, num_nodes, num_movements);

            return (
                reconstruct_edges(nodes, best_path, winning_moves),
                false,
                g_score,
            );
        }

        scratch.clear();
        successors(node, &mut scratch);
        for neighbor in scratch.drain(..) {
            let tentative_g_score = g_score + neighbor.cost;
            // let neighbor_heuristic = heuristic(neighbor.movement.target);
            let neighbor_heuristic;
            let neighbor_index;

            num_movements += 1;

            match nodes.entry(neighbor.movement.target) {
                indexmap::map::Entry::Occupied(mut e) => {
                    if e.get().g_score > tentative_g_score {
                        neighbor_index = e.index() as u32;
                        neighbor_heuristic = node_heuristics[neighbor_index as usize];
                        e.insert(Node {
                            came_from: index,
                            g_score: tentative_g_score,
                        });
                        winning_moves.set(
                            neighbor_index as usize,
                            neighbor.movement.data,
                            neighbor.cost,
                        );
                    } else {
                        continue;
                    }
                }
                indexmap::map::Entry::Vacant(e) => {
                    neighbor_heuristic = heuristic(*e.key());
                    neighbor_index = e.index() as u32;
                    e.insert(Node {
                        came_from: index,
                        g_score: tentative_g_score,
                    });
                    node_heuristics.push(neighbor_heuristic);
                    winning_moves.push(Some((neighbor.movement.data, neighbor.cost)));
                }
            }

            // we don't update the existing node, which means that the same node
            // might be present in the open_set multiple times. this is fine
            // because at the start of the loop we check `g_score >
            // node_data.g_score`.
            open_set.push(WeightedNode {
                index: neighbor_index,
                g_score: tentative_g_score,
                f_score: tentative_g_score + neighbor_heuristic,
            });

            for (coefficient_i, &coefficient) in COEFFICIENTS.iter().enumerate() {
                let node_score = neighbor_heuristic + tentative_g_score / coefficient;
                if best_path_scores[coefficient_i] - node_score > MIN_IMPROVEMENT {
                    best_paths[coefficient_i] = neighbor_index;
                    best_path_scores[coefficient_i] = node_score;
                }
            }
        }

        // check for timeout every ~1ms, and at the exact node of a node
        // timeout
        if num_nodes >= next_check {
            next_check = next_check_after(num_nodes, min_timeout, max_timeout);

            if should_stop() {
                trace!("A* search was told to stop, returning best path");
                break;
            }

            let elapsed = start_time.elapsed();
            // A hard cap whatever the options say, node-count timeouts
            // included. The search runs on the shared async compute pool,
            // which the tick watchdog doesn't watch.
            if elapsed >= SEARCH_TIME_CAP {
                warn!("A* search hit the {SEARCH_TIME_CAP:?} cap, returning best path");
                break;
            }
            let is_reached = |timeout: PathfinderTimeout| match timeout {
                PathfinderTimeout::Time(max_duration) => elapsed >= max_duration,
                PathfinderTimeout::Nodes(max_nodes) => num_nodes >= max_nodes,
            };

            if is_reached(min_timeout) {
                // means we have a non-empty path
                if best_paths[6] != 0 {
                    break;
                }

                if is_reached(max_timeout) {
                    // timeout, we're gonna be returning an empty path :(
                    trace!("A* couldn't find a path in time, returning best path");
                    break;
                }
            }
        }
    }

    let best_path_idx = determine_best_path_idx(best_paths, 0);
    log_perf_info(start_time, num_nodes, num_movements);
    (
        reconstruct_edges(nodes, best_paths[best_path_idx], winning_moves),
        true,
        best_path_scores[best_path_idx],
    )
}

/// What a search keeps for each node it has found: the data and the cost of
/// the move that reached the node on the best path to it so far.
///
/// The cost is kept as the move gave it. The difference of the two nodes'
/// `g_score`s is not that cost: the sum was rounded, and the score of the
/// earlier node can improve again after the later one was reached.
trait WinningMoves<M>: Default {
    /// Add the move of the next node (`None` for the start node).
    fn push(&mut self, winning_move: Option<(M, f32)>);
    /// Replace the move of the node at `index` with a better one.
    fn set(&mut self, index: usize, data: M, cost: f32);
    /// Take the move of the node at `index` out. `None` if the node has no
    /// move, or its move was already taken.
    fn take(&mut self, index: usize) -> Option<(M, f32)>;
}

/// Every node's move as it is, for move data that the search knows nothing
/// about.
struct EachWinningMove<M>(Vec<Option<(M, f32)>>);
impl<M> Default for EachWinningMove<M> {
    fn default() -> Self {
        Self(Vec::new())
    }
}
impl<M> WinningMoves<M> for EachWinningMove<M> {
    fn push(&mut self, winning_move: Option<(M, f32)>) {
        self.0.push(winning_move);
    }
    fn set(&mut self, index: usize, data: M, cost: f32) {
        self.0[index] = Some((data, cost));
    }
    fn take(&mut self, index: usize) -> Option<(M, f32)> {
        self.0[index].take()
    }
}

/// Move data that a search can keep a single copy of: two values that are
/// [the same](Self::is_same) are interchangeable, so that a path can be
/// rebuilt with either.
pub(crate) trait Interchangeable: Clone {
    fn is_same(&self, other: &Self) -> bool;
}

/// 8 bytes for each node: the cost of its move, and an index into the
/// distinct move data that the search has seen (a search has a handful: one
/// for each kind of move).
struct InternedWinningMoves<M> {
    distinct: Vec<M>,
    of_node: Vec<InternedWinningMove>,
}
#[derive(Clone, Copy)]
struct InternedWinningMove {
    cost: f32,
    /// An index in `distinct`, or [`Self::NONE`].
    data: u32,
}
impl InternedWinningMove {
    /// The start node, or a node whose move was taken.
    const NONE: Self = Self {
        cost: 0.,
        data: u32::MAX,
    };
}
impl<M> Default for InternedWinningMoves<M> {
    fn default() -> Self {
        Self {
            distinct: Vec::new(),
            of_node: Vec::new(),
        }
    }
}
impl<M: Interchangeable> InternedWinningMoves<M> {
    fn intern(&mut self, data: M, cost: f32) -> InternedWinningMove {
        // a scan, because there are only a few kinds of moves
        let index = self
            .distinct
            .iter()
            .position(|known| known.is_same(&data))
            .unwrap_or_else(|| {
                self.distinct.push(data);
                self.distinct.len() - 1
            });
        let data = u32::try_from(index)
            .ok()
            .filter(|&index| index != InternedWinningMove::NONE.data)
            .expect("a search can't have seen billions of distinct moves");
        InternedWinningMove { cost, data }
    }
}
impl<M: Interchangeable> WinningMoves<M> for InternedWinningMoves<M> {
    fn push(&mut self, winning_move: Option<(M, f32)>) {
        let interned = match winning_move {
            Some((data, cost)) => self.intern(data, cost),
            None => InternedWinningMove::NONE,
        };
        self.of_node.push(interned);
    }
    fn set(&mut self, index: usize, data: M, cost: f32) {
        self.of_node[index] = self.intern(data, cost);
    }
    fn take(&mut self, index: usize) -> Option<(M, f32)> {
        let InternedWinningMove { cost, data } =
            mem::replace(&mut self.of_node[index], InternedWinningMove::NONE);
        let data = self.distinct.get(data as usize)?;
        Some((data.clone(), cost))
    }
}

fn log_perf_info(start_time: Instant, num_nodes: usize, num_movements: usize) {
    let elapsed = start_time.elapsed();
    let elapsed_seconds = elapsed.as_secs_f64();
    let nodes_per_second = (num_nodes as f64 / elapsed_seconds) as u64;
    let num_movements_per_second = (num_movements as f64 / elapsed_seconds) as u64;
    debug!(
        "Considered {} nodes in {elapsed:?}",
        num_nodes.to_formatted_string(&num_format::Locale::en)
    );
    debug!(
        "A* ran at {} nodes per second and {} movements per second",
        nodes_per_second.to_formatted_string(&num_format::Locale::en),
        num_movements_per_second.to_formatted_string(&num_format::Locale::en),
    );
}

fn determine_best_path_idx(best_paths: [u32; 7], start: u32) -> usize {
    // this basically makes sure we don't create a path that's really short

    for (i, &node) in best_paths.iter().enumerate() {
        if node != start {
            return i;
        }
    }
    warn!("No best node found, returning first node");
    0
}

fn reconstruct_edges<P, M>(
    nodes: NodeMap<P>,
    mut current_index: u32,
    mut winning_moves: impl WinningMoves<M>,
) -> Vec<Edge<P, M>>
where
    P: Eq + Hash + Copy + Debug,
{
    let mut path = Vec::new();
    while let Some((&node_position, node)) = nodes.get_index(current_index) {
        if node.came_from == u32::MAX {
            break;
        }
        let Some((data, cost)) = winning_moves.take(current_index as usize) else {
            warn!(
                "a successor stopped being possible while reconstructing the path, returning empty path"
            );
            return vec![];
        };
        path.push(Edge {
            movement: Movement {
                target: node_position,
                data,
            },
            cost,
        });
        current_index = node.came_from;
    }
    path.reverse();
    path
}

pub struct Node {
    pub came_from: u32,
    pub g_score: f32,
}

#[derive(Clone, Debug)]
pub struct Edge<P: Hash + Copy, M> {
    pub movement: Movement<P, M>,
    pub cost: f32,
}

pub struct Movement<P: Hash + Copy, M> {
    pub target: P,
    pub data: M,
}

impl<P: Hash + Copy + Debug, M: Debug> Debug for Movement<P, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Movement")
            .field("target", &self.target)
            .field("data", &self.data)
            .finish()
    }
}
impl<P: Hash + Copy + Clone, M: Clone> Clone for Movement<P, M> {
    fn clone(&self) -> Self {
        Self {
            target: self.target,
            data: self.data.clone(),
        }
    }
}

/// The longest one search may take, whatever its [`PathfinderTimeout`]s.
pub const SEARCH_TIME_CAP: Duration = Duration::from_secs(60);

/// A timeout that the pathfinder will consider when calculating a path.
///
/// See [`PathfinderOpts::min_timeout`] and [`PathfinderOpts::max_timeout`] if
/// you want to modify this.
///
/// [`PathfinderOpts::min_timeout`]: super::goto_event::PathfinderOpts::min_timeout
/// [`PathfinderOpts::max_timeout`]: super::goto_event::PathfinderOpts::max_timeout
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PathfinderTimeout {
    /// Time out after a certain duration has passed.
    ///
    /// This is a good default so you don't waste too much time calculating a
    /// path if you're on a slow computer.
    Time(Duration),
    /// Time out after this many nodes have been considered.
    ///
    /// This is useful as an alternative to a time limit if you're doing
    /// something like running tests where you want consistent results.
    Nodes(usize),
}
impl Default for PathfinderTimeout {
    fn default() -> Self {
        Self::Time(Duration::from_secs(1))
    }
}
impl From<Duration> for PathfinderTimeout {
    fn from(duration: Duration) -> Self {
        Self::Time(duration)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::pathfinder::{moves::MoveData, positions::RelBlockPos};

    /// Assert that two lists of edges are the same: the same targets, the
    /// same costs to the bit, and move data that is interchangeable.
    pub(crate) fn assert_same_edges<P, M>(edges: &[Edge<P, M>], expected: &[Edge<P, M>])
    where
        P: Hash + Copy + Debug + PartialEq,
        M: Interchangeable + Debug,
    {
        assert_eq!(edges.len(), expected.len(), "{edges:?} != {expected:?}");
        for (edge, expected) in edges.iter().zip(expected) {
            assert_eq!(edge.movement.target, expected.movement.target);
            assert_eq!(edge.cost.to_bits(), expected.cost.to_bits());
            assert!(
                edge.movement.data.is_same(&expected.movement.data),
                "{edge:?} != {expected:?}"
            );
        }
    }

    /// The search as it was when it kept a whole edge for each node and
    /// checked its timeouts every 10,000 nodes, to compare against.
    pub(crate) fn a_star_edges_before<P, M, HeuristicFn, SuccessorsFn, SuccessFn>(
        start: P,
        heuristic: HeuristicFn,
        mut successors: SuccessorsFn,
        success: SuccessFn,
        min_timeout: PathfinderTimeout,
        max_timeout: PathfinderTimeout,
    ) -> (Vec<Edge<P, M>>, bool, f32)
    where
        P: Eq + Hash + Copy + Debug,
        HeuristicFn: Fn(P) -> f32,
        SuccessorsFn: FnMut(P, &mut Vec<Edge<P, M>>),
        SuccessFn: Fn(P) -> bool,
    {
        fn reconstruct_edges<P, M>(
            nodes: NodeMap<P>,
            mut current_index: u32,
            mut winning_edges: Vec<Option<Edge<P, M>>>,
        ) -> Vec<Edge<P, M>>
        where
            P: Eq + Hash + Copy + Debug,
        {
            let mut path = Vec::new();
            while let Some((&node_position, node)) = nodes.get_index(current_index) {
                if node.came_from == u32::MAX {
                    break;
                }
                let Some(found_edge) = winning_edges[current_index as usize].take() else {
                    return vec![];
                };
                path.push(Edge {
                    movement: Movement {
                        target: node_position,
                        data: found_edge.movement.data,
                    },
                    cost: found_edge.cost,
                });
                current_index = node.came_from;
            }
            path.reverse();
            path
        }

        let start_time = Instant::now();

        let mut open_set = PathfinderHeap::new();
        open_set.push(WeightedNode {
            g_score: 0.,
            f_score: 0.,
            index: 0,
        });
        let mut nodes: NodeMap<P> = NodeMap::default();
        nodes.insert(
            start,
            Node {
                came_from: u32::MAX,
                g_score: 0.,
            },
        );

        let mut best_paths: [u32; 7] = [0; 7];
        let start_heuristic = heuristic(start);
        let mut best_path_scores: [f32; 7] = [start_heuristic; 7];
        let mut node_heuristics: Vec<f32> = vec![start_heuristic];
        let mut winning_edges: Vec<Option<Edge<P, M>>> = vec![None];

        let mut num_nodes = 0_usize;
        let mut scratch: Vec<Edge<P, M>> = Vec::new();

        while let Some(WeightedNode { index, g_score, .. }) = open_set.pop() {
            let (&node, node_data) = nodes.get_index(index).unwrap();
            if g_score > node_data.g_score {
                continue;
            }

            num_nodes += 1;

            if success(node) {
                let best_path = index;
                return (
                    reconstruct_edges(nodes, best_path, winning_edges),
                    false,
                    g_score,
                );
            }

            scratch.clear();
            successors(node, &mut scratch);
            for neighbor in scratch.drain(..) {
                let tentative_g_score = g_score + neighbor.cost;
                let neighbor_heuristic;
                let neighbor_index;

                match nodes.entry(neighbor.movement.target) {
                    indexmap::map::Entry::Occupied(mut e) => {
                        if e.get().g_score > tentative_g_score {
                            neighbor_index = e.index() as u32;
                            neighbor_heuristic = node_heuristics[neighbor_index as usize];
                            e.insert(Node {
                                came_from: index,
                                g_score: tentative_g_score,
                            });
                            winning_edges[neighbor_index as usize] = Some(neighbor);
                        } else {
                            continue;
                        }
                    }
                    indexmap::map::Entry::Vacant(e) => {
                        neighbor_heuristic = heuristic(*e.key());
                        neighbor_index = e.index() as u32;
                        e.insert(Node {
                            came_from: index,
                            g_score: tentative_g_score,
                        });
                        node_heuristics.push(neighbor_heuristic);
                        winning_edges.push(Some(neighbor));
                    }
                }

                open_set.push(WeightedNode {
                    index: neighbor_index,
                    g_score: tentative_g_score,
                    f_score: tentative_g_score + neighbor_heuristic,
                });

                for (coefficient_i, &coefficient) in COEFFICIENTS.iter().enumerate() {
                    let node_score = neighbor_heuristic + tentative_g_score / coefficient;
                    if best_path_scores[coefficient_i] - node_score > MIN_IMPROVEMENT {
                        best_paths[coefficient_i] = neighbor_index;
                        best_path_scores[coefficient_i] = node_score;
                    }
                }
            }

            if num_nodes.is_multiple_of(10_000) {
                if start_time.elapsed() >= SEARCH_TIME_CAP {
                    break;
                }
                let min_timeout_reached = match min_timeout {
                    PathfinderTimeout::Time(max_duration) => start_time.elapsed() >= max_duration,
                    PathfinderTimeout::Nodes(max_nodes) => num_nodes >= max_nodes,
                };

                if min_timeout_reached {
                    if best_paths[6] != 0 {
                        break;
                    }

                    let max_timeout_reached = match max_timeout {
                        PathfinderTimeout::Time(max_duration) => {
                            start_time.elapsed() >= max_duration
                        }
                        PathfinderTimeout::Nodes(max_nodes) => num_nodes >= max_nodes,
                    };
                    if max_timeout_reached {
                        break;
                    }
                }
            }
        }

        let best_path_idx = determine_best_path_idx(best_paths, 0);
        (
            reconstruct_edges(nodes, best_paths[best_path_idx], winning_edges),
            true,
            best_path_scores[best_path_idx],
        )
    }

    /// Move data for the graphs of these tests: which of a node's edges it
    /// is.
    #[derive(Clone, Debug, PartialEq)]
    struct Tag(u64);
    impl Interchangeable for Tag {
        fn is_same(&self, other: &Self) -> bool {
            self == other
        }
    }

    fn mix(seed: u64) -> u64 {
        // splitmix64
        let mut z = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A grid of `side` by `side` nodes. A node has edges to its neighbours
    /// and to a few nodes further away, at costs with many digits; some of
    /// them go to the same node twice, with another cost and tag.
    fn grid_successors(seed: u64, side: u32, node: u32, out: &mut Vec<Edge<u32, Tag>>) {
        let (x, y) = (node % side, node / side);
        for i in 0..8u64 {
            let random = mix(seed ^ (u64::from(node) << 8) ^ i);
            let (dx, dy) = match i {
                0 | 4 => (1, 0),
                1 | 5 => (0, 1),
                2 => (-1, 0),
                3 => (0, -1),
                _ => ((random >> 8) as i64 % 7 - 3, (random >> 16) as i64 % 7 - 3),
            };
            let (tx, ty) = (i64::from(x) + dx, i64::from(y) + dy);
            if tx < 0 || ty < 0 || tx >= i64::from(side) || ty >= i64::from(side) {
                continue;
            }
            // a wall here and there
            if random % 11 == 0 {
                continue;
            }
            out.push(Edge {
                movement: Movement {
                    target: ty as u32 * side + tx as u32,
                    data: Tag(random % 5),
                },
                cost: 0.5 + (random >> 24) as f32 / (u64::MAX >> 24) as f32 * 9.731,
            });
        }
    }

    type GridSearch = (Vec<Edge<u32, Tag>>, bool, f32);

    /// The same search of a grid three ways: as before, keeping every
    /// node's move as it is, and keeping one copy of each move.
    ///
    /// The goal is the far corner. If it isn't `reachable`, the search goes
    /// on until it's out of nodes or of time, and returns its best path
    /// towards the corner.
    fn search_grid_three_ways(
        seed: u64,
        side: u32,
        heuristic_weight: f32,
        reachable: bool,
        timeout: PathfinderTimeout,
    ) -> [GridSearch; 3] {
        let goal = side * side - 1;
        let heuristic = |node: u32| {
            let dx = (node % side).abs_diff(goal % side);
            let dy = (node / side).abs_diff(goal / side);
            (dx + dy) as f32 * heuristic_weight
        };
        let successors =
            |node: u32, out: &mut Vec<Edge<u32, Tag>>| grid_successors(seed, side, node, out);
        let success = |node: u32| reachable && node == goal;
        [
            a_star_edges_before(0, heuristic, successors, success, timeout, timeout),
            search::<_, _, EachWinningMove<Tag>, _, _, _, _>(
                0,
                heuristic,
                successors,
                success,
                timeout,
                timeout,
                || false,
            ),
            a_star_edges(0, heuristic, successors, success, timeout, timeout, || {
                false
            }),
        ]
    }

    #[test]
    fn the_path_is_the_one_that_was_found_when_whole_edges_were_kept() {
        let never = PathfinderTimeout::Nodes(usize::MAX);
        let mut searches = Vec::new();
        for seed in 0..40 {
            let side = 20 + (seed as u32 % 5) * 15;
            // an underestimate, and overestimates (nodes are then reached
            // again at a better cost after they were expanded)
            let heuristic_weight = [0.5, 3., 12.][seed as usize % 3];
            // with no goal to reach, the search runs out of nodes
            let reachable = seed % 4 != 3;
            searches.push((seed, side, heuristic_weight, reachable, never));
        }
        // a search that runs into a node timeout at which the search as it
        // was looked at its timeouts too
        for (seed, nodes) in [(40, 10_000), (41, 20_000), (42, 10_000)] {
            let timeout = PathfinderTimeout::Nodes(nodes);
            searches.push((seed, 170, 0.5, false, timeout));
        }

        let mut complete = 0;
        let mut partial = 0;
        let mut longest = 0;
        for (seed, side, heuristic_weight, reachable, timeout) in searches {
            let [before, each, interned] =
                search_grid_three_ways(seed, side, heuristic_weight, reachable, timeout);
            for after in [&each, &interned] {
                assert_same_edges(&after.0, &before.0);
                assert_eq!(after.1, before.1, "seed {seed}");
                assert_eq!(after.2.to_bits(), before.2.to_bits(), "seed {seed}");
            }
            assert!(!before.0.is_empty(), "seed {seed}");
            if before.1 {
                partial += 1;
            } else {
                complete += 1;
            }
            longest = longest.max(before.0.len());
        }
        assert!(complete >= 20 && partial >= 10, "{complete} {partial}");
        assert!(longest > 50, "{longest}");
    }

    /// An endless line of nodes. With a heuristic that `improves`, the first
    /// node already gives a path worth returning, so the minimum timeout
    /// ends the search; without, only the maximum timeout does.
    ///
    /// Returns how many nodes were expanded and how often the search asked
    /// whether to stop. It stops when asked for the `stop_at_ask`th time.
    fn expand_a_line(
        min_timeout: PathfinderTimeout,
        max_timeout: PathfinderTimeout,
        improves: bool,
        stop_at_ask: usize,
    ) -> (usize, usize) {
        let expanded = Cell::new(0);
        let asked = Cell::new(0);
        let (edges, is_partial, _) = a_star_edges(
            0u32,
            |node| if improves { 1e6 - node as f32 } else { 0. },
            |node, out| {
                expanded.set(expanded.get() + 1);
                out.push(Edge {
                    movement: Movement {
                        target: node + 1,
                        data: Tag(0),
                    },
                    cost: 1.,
                });
            },
            |_| false,
            min_timeout,
            max_timeout,
            || {
                asked.set(asked.get() + 1);
                asked.get() == stop_at_ask
            },
        );
        assert!(is_partial);
        assert_eq!(edges.is_empty(), !improves);
        (expanded.get(), asked.get())
    }

    #[test]
    fn a_node_timeout_stops_the_search_at_exactly_that_many_nodes() {
        use PathfinderTimeout::Nodes;
        for nodes in [1, 2, 10, 1023, 1024, 1025, 2000, 2048, 10_000, 12_345] {
            for improves in [false, true] {
                let (expanded, _) = expand_a_line(Nodes(nodes), Nodes(nodes), improves, 0);
                assert_eq!(expanded, nodes, "improves: {improves}");
            }
        }
        // no nodes: the timeout is found reached after the first one
        assert_eq!(expand_a_line(Nodes(0), Nodes(0), false, 0).0, 1);

        // the minimum ends a search that has a path, the maximum one that
        // has none
        assert_eq!(expand_a_line(Nodes(10), Nodes(3000), true, 0).0, 10);
        assert_eq!(expand_a_line(Nodes(10), Nodes(3000), false, 0).0, 3000);
        // the checks: at 10, at 1024, at 2048 and at 3000
        assert_eq!(expand_a_line(Nodes(10), Nodes(3000), false, 0).1, 4);
    }

    #[test]
    fn a_time_timeout_is_checked_every_1024_nodes() {
        use PathfinderTimeout::{Nodes, Time};
        let already = Time(Duration::ZERO);
        let never = Time(Duration::MAX);
        for improves in [false, true] {
            assert_eq!(
                expand_a_line(already, already, improves, 0).0,
                NODES_PER_CHECK
            );
        }
        // a minimum that is reached with no path yet leaves it to the
        // maximum
        assert_eq!(expand_a_line(already, Nodes(1500), false, 0).0, 1500);
        assert_eq!(expand_a_line(Nodes(1500), already, false, 0).0, 1500);
        assert_eq!(expand_a_line(Nodes(1500), already, true, 0).0, 1500);
        // a time that isn't reached doesn't end the search
        assert_eq!(expand_a_line(Nodes(5000), never, true, 0).0, 5000);
        assert_eq!(expand_a_line(Nodes(10), never, false, 3), (2048, 3));
    }

    #[test]
    fn a_search_that_is_told_to_stop_stops_within_1024_nodes() {
        use PathfinderTimeout::Nodes;
        let never = Nodes(usize::MAX);
        for improves in [false, true] {
            assert_eq!(
                expand_a_line(never, never, improves, 1),
                (NODES_PER_CHECK, 1)
            );
            assert_eq!(
                expand_a_line(never, never, improves, 5),
                (5 * NODES_PER_CHECK, 5)
            );
        }
        // it's asked at a node timeout too
        assert_eq!(expand_a_line(Nodes(10), never, false, 1), (10, 1));
        assert_eq!(
            expand_a_line(Nodes(10), never, false, 2),
            (NODES_PER_CHECK, 2)
        );
    }

    #[test]
    fn a_node_takes_8_bytes_for_the_move_that_won_it() {
        assert_eq!(size_of::<InternedWinningMove>(), 8);
        // what the search kept for each node before, and what it would keep
        // without the single copies
        assert_eq!(size_of::<Option<Edge<RelBlockPos, MoveData>>>(), 48);
        assert_eq!(size_of::<Option<(MoveData, f32)>>(), 40);
    }

    #[test]
    fn single_copies_of_moves_give_back_every_move_and_cost() {
        let mut each = EachWinningMove::<Tag>::default();
        let mut interned = InternedWinningMoves::<Tag>::default();
        let mut nodes = 0;
        for i in 0..5000u64 {
            let random = mix(i);
            let winning_move = (Tag(random % 7), f32::from_bits((random >> 32) as u32));
            match random % 10 {
                // the start node
                0 => {
                    each.push(None);
                    interned.push(None);
                    nodes += 1;
                }
                1..=4 => {
                    each.push(Some(winning_move.clone()));
                    interned.push(Some(winning_move));
                    nodes += 1;
                }
                5..=7 if nodes > 0 => {
                    let index = (random >> 8) as usize % nodes;
                    each.set(index, winning_move.0.clone(), winning_move.1);
                    interned.set(index, winning_move.0, winning_move.1);
                }
                _ if nodes > 0 => {
                    let index = (random >> 8) as usize % nodes;
                    let (a, b) = (each.take(index), interned.take(index));
                    assert_eq!(a.is_some(), b.is_some());
                    if let (Some(a), Some(b)) = (a, b) {
                        assert_eq!((a.0, a.1.to_bits()), (b.0, b.1.to_bits()));
                    }
                }
                _ => {}
            }
        }
        assert!(nodes > 1000);
        assert_eq!(interned.distinct.len(), 7);
        for index in 0..nodes {
            let (a, b) = (each.take(index), interned.take(index));
            assert_eq!(
                a.map(|(tag, cost)| (tag, cost.to_bits())),
                b.map(|(tag, cost)| (tag, cost.to_bits()))
            );
            // a move is taken once
            assert!(interned.take(index).is_none());
        }
    }

    /// Why the cost is kept and not computed from the scores of the two
    /// nodes: the sum is rounded, so the difference isn't the cost, and a
    /// path with a cost that is off by a bit looks obstructed to the check
    /// that compares it with the cost of the move.
    #[test]
    fn the_difference_of_two_scores_is_not_the_cost_of_the_move() {
        let g_score = std::hint::black_box(1000.3_f32);
        let cost = std::hint::black_box(4.633_f32);
        assert_ne!((g_score + cost) - g_score, cost);
    }
}
