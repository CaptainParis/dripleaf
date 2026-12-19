//! Differential tests: the collision code against the code it replaced
//! ([`reference`]), over random and boundary inputs, for exact equality (the
//! same bits of every `f64`, the same shapes in the same order).

mod reference;

use std::sync::{Arc, LazyLock};

use azalea_block::{BlockState, fluid_state::FluidState};
use azalea_core::{
    aabb::Aabb,
    direction::{Axis, AxisCycle},
    position::{BlockPos, ChunkPos, Vec3, Vec3i},
};
use azalea_entity::{
    Attributes, Jumping, LookDirection, OnClimbable, Physics, Pose,
    dimensions::calculate_dimensions, metadata::Sprinting,
};
use azalea_registry::builtin::{BlockKind, EntityKind};
use azalea_world::{Chunk, ChunkStorage, World};
use parking_lot::RwLock;

use self::reference::OldShape;
use super::{
    AxisCollider, BLOCK_SHAPE, BlockWithShape, Collider, CompactArray, MoveCtx, MoverType, Shapes,
    VoxelShape, box_shape, has_large_collision_shape,
    large_shapes::LARGE_COLLISION_SHAPE_STATES,
    mergers::IndexMerger,
    shape::{BoxShape, GridShape, MovedCoords, UnitCubeAt},
    world_collisions::{
        EntityCollisionContext, any_block_collision, collect_block_colliders,
        find_supporting_block, get_block_collisions,
    },
};
use crate::{
    chunk_window::{BlockSource, ChunkWindow},
    client_movement::ClientMovementState,
};

// ---- inputs

/// A small deterministic generator (splitmix64), so a failure repeats.
pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Self {
        Self(seed)
    }
    pub(crate) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub(crate) fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    /// `lo` to `hi`, both included.
    pub(crate) fn range(&mut self, lo: i32, hi: i32) -> i32 {
        lo + self.below((hi - lo + 1) as u64) as i32
    }
    /// In `0.0..1.0`.
    pub(crate) fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    pub(crate) fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len() as u64) as usize]
    }
    pub(crate) fn chance(&mut self, one_in: u64) -> bool {
        self.below(one_in) == 0
    }

    /// A coordinate in the blocks `lo..=hi`. Half of them are at a place
    /// where collision code decides: on a block's edge or a sixteenth, or a
    /// player's half width from one, and within a few `EPSILON` of that.
    pub(crate) fn coord(&mut self, lo: i32, hi: i32) -> f64 {
        let base = self.range(lo, hi) as f64;
        let part = match self.below(12) {
            0 => 0.,
            1 | 2 => self.below(17) as f64 / 16.,
            3 => 0.3,
            4 => 0.7,
            5 => 0.5,
            _ => self.unit(),
        };
        base + part + self.nudge()
    }

    /// Nothing, or a step of about [`EPSILON`](azalea_core::math::EPSILON)
    /// either way.
    pub(crate) fn nudge(&mut self) -> f64 {
        match self.below(16) {
            0 => 1.0e-7,
            1 => -1.0e-7,
            2 => 5.0e-8,
            3 => -5.0e-8,
            4 => 1.5e-7,
            5 => -1.5e-7,
            6 => 1.0e-9,
            7 => -1.0e-9,
            _ => 0.,
        }
    }
}

/// Every block state.
fn all_states() -> impl Iterator<Item = BlockState> {
    (0..=BlockState::MAX_STATE).map(|id| BlockState::try_from(id).unwrap())
}

/// The block states that worlds are filled from, by what they test.
pub(crate) struct Palette {
    /// A collision shape larger than the cell (fences, walls, ...).
    large: Vec<BlockState>,
    /// A collision shape that is neither empty nor the full cube.
    partial: Vec<BlockState>,
    /// The shape depends on the entity or the position: powder snow,
    /// scaffolding, bamboo, pointed dripstone; and the blocks that vanilla
    /// gives a dynamic shape (moving piston, shulker boxes).
    special: Vec<BlockState>,
    /// Water and lava at every level, and waterlogged blocks.
    pub(crate) fluid: Vec<BlockState>,
}

pub(crate) static PALETTE: LazyLock<Palette> = LazyLock::new(|| {
    let mut palette = Palette {
        large: Vec::new(),
        partial: Vec::new(),
        special: Vec::new(),
        fluid: Vec::new(),
    };
    for state in all_states() {
        let kind = BlockKind::from(state);
        if has_large_collision_shape(state) {
            palette.large.push(state);
        }
        if !state.is_collision_shape_empty() && !state.is_collision_shape_full() {
            palette.partial.push(state);
        }
        if matches!(
            kind,
            BlockKind::PowderSnow
                | BlockKind::Scaffolding
                | BlockKind::Bamboo
                | BlockKind::PointedDripstone
                | BlockKind::MovingPiston
                | BlockKind::ShulkerBox
                | BlockKind::RedShulkerBox
        ) {
            palette.special.push(state);
        }
        if !FluidState::from(state).is_empty() {
            palette.fluid.push(state);
        }
    }
    palette
});

impl Palette {
    /// A block for a mixed world: about a third stone, the rest spread over
    /// the lists and over every block state there is.
    pub(crate) fn block(&self, rng: &mut Rng) -> BlockState {
        match rng.below(20) {
            0..=6 => BlockKind::Stone.into(),
            7..=9 => rng.pick(&self.partial),
            10 | 11 => rng.pick(&self.large),
            12 | 13 => rng.pick(&self.special),
            14 => rng.pick(&self.fluid),
            _ => BlockState::try_from(rng.below(u64::from(BlockState::MAX_STATE) + 1) as u32)
                .unwrap(),
        }
    }
}

/// The y ranges that test worlds have blocks in: the bottom of the world,
/// the middle over a section border (y 64), and the top.
pub(crate) const BANDS: [(i32, i32); 3] = [(-64, -59), (60, 68), (314, 319)];
/// Test worlds have blocks from `-REACH` to `REACH` on x and z: over the
/// chunk borders at -16, 0 and 16.
pub(crate) const REACH: i32 = 20;

pub(crate) struct TestWorld {
    pub(crate) world: World,
    _keep: Vec<Arc<RwLock<Chunk>>>,
}

/// A world of 384 blocks from y -64 with the chunks -2..=1 on x and z loaded,
/// but for (1, -2). `block` gives the block of each position of the
/// [`BANDS`], or none for air.
pub(crate) fn test_world(mut block: impl FnMut(BlockPos) -> Option<BlockState>) -> TestWorld {
    let mut world = World::from(ChunkStorage::new(384, -64));
    let mut keep = Vec::new();
    for x in -2..=1 {
        for z in -2..=1 {
            if (x, z) != (1, -2) {
                keep.push(world.chunks.upsert(ChunkPos::new(x, z), Chunk::default()));
            }
        }
    }
    for (bottom, top) in BANDS {
        for y in bottom..=top {
            for x in -REACH..=REACH {
                for z in -REACH..=REACH {
                    let pos = BlockPos::new(x, y, z);
                    if let Some(state) = block(pos) {
                        world.chunks.set_block_state(pos, state);
                    }
                }
            }
        }
    }
    TestWorld { world, _keep: keep }
}

/// A world with a block of the palette at one position in `one_in`.
fn mixed_world(rng: &mut Rng, one_in: u64) -> TestWorld {
    test_world(|_| rng.chance(one_in).then(|| PALETTE.block(rng)))
}

/// A box near the blocks of a test world: mostly the size of a player or
/// another entity, at times aligned with the blocks, flat, huge or empty.
pub(crate) fn entity_box(rng: &mut Rng) -> Aabb {
    let (bottom, top) = rng.pick(&BANDS);
    let min = Vec3::new(
        rng.coord(-REACH - 2, REACH + 1),
        rng.coord(bottom - 3, top + 2),
        rng.coord(-REACH - 2, REACH + 1),
    );
    let (width, height) = match rng.below(16) {
        // a player: standing, sneaking, swimming
        0..=5 => (0.6_f32 as f64, 1.8_f32 as f64),
        6 => (0.6_f32 as f64, 1.5_f32 as f64),
        7 => (0.6_f32 as f64, 0.6_f32 as f64),
        // the size of a block, of two, of an item
        8 => (1., 1.),
        9 => (2., 2.),
        10 => (0.25, 0.25),
        // a slice under the feet, as the supporting block's
        11 => (0.6_f32 as f64, 1.0e-6),
        // none
        12 => (0., 0.),
        13 => (1.0e-8, 1.0e-8),
        _ => (rng.unit() * 3., rng.unit() * 3.),
    };
    Aabb {
        min,
        max: Vec3::new(min.x + width, min.y + height, min.z + width),
    }
}

fn context(rng: &mut Rng, aabb: &Aabb) -> EntityCollisionContext {
    EntityCollisionContext {
        entity_bottom: aabb.min.y,
        descending: rng.chance(4),
        can_walk_on_powder_snow: rng.chance(3),
        fall_distance: if rng.chance(4) { 3. } else { 0. },
    }
}

fn movement(rng: &mut Rng) -> Vec3 {
    let part = |rng: &mut Rng| match rng.below(10) {
        0 | 1 => 0.,
        2 => -0.0784000015258789,
        3 => rng.nudge(),
        4 => (rng.unit() - 0.5) * 6.,
        5 => rng.pick(&[1., -1., 0.5, -0.5, 0.42]),
        _ => (rng.unit() - 0.5) * 0.8,
    };
    Vec3::new(part(rng), part(rng), part(rng))
}

// ---- exact comparison

fn bits(v: Vec3) -> [u64; 3] {
    [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()]
}

/// A shape as its grid and the bits of its coordinates.
fn shape_bits(shape: &VoxelShape) -> (bool, &super::DiscreteVoxelShape, [Vec<u64>; 3]) {
    (
        matches!(shape, VoxelShape::Array(_)),
        shape.shape(),
        [Axis::X, Axis::Y, Axis::Z]
            .map(|axis| shape.get_coords(axis).iter().map(|c| c.to_bits()).collect()),
    )
}

const AXES: [Axis; 3] = [Axis::X, Axis::Y, Axis::Z];

fn and(a: bool, b: bool) -> bool {
    a && b
}

/// Every collision shape there is, once.
fn static_shapes() -> Vec<&'static VoxelShape> {
    let mut shapes: Vec<&'static VoxelShape> = Vec::new();
    for state in all_states() {
        let shape = state.base_collision_shape();
        if !shapes.iter().any(|known| std::ptr::eq(*known, shape)) {
            shapes.push(shape);
        }
    }
    shapes
}

/// A box near `shape` moved by `delta`: its sides are at the shape's
/// coordinates, a nudge from them, or anywhere within a block of the shape.
fn box_near(rng: &mut Rng, shape: &VoxelShape, delta: Vec3) -> Aabb {
    let side = |rng: &mut Rng, axis: Axis| {
        let coords = shape.get_coords(axis);
        let delta = axis.choose(delta.x, delta.y, delta.z);
        match rng.below(4) {
            0 => rng.pick(coords) + delta + rng.nudge(),
            1 => rng.pick(coords) + delta + (rng.unit() - 0.5),
            _ => delta + rng.unit() * 3. - 1.,
        }
    };
    let ends = |rng: &mut Rng, axis: Axis| {
        let (a, b) = (side(rng, axis), side(rng, axis));
        // one in sixteen keeps the order it got, which may be inverted
        if rng.chance(16) {
            (a, b)
        } else {
            (a.min(b), a.max(b))
        }
    };
    let (x, y, z) = (ends(rng, Axis::X), ends(rng, Axis::Y), ends(rng, Axis::Z));
    Aabb {
        min: Vec3::new(x.0, y.0, z.0),
        max: Vec3::new(x.1, y.1, z.1),
    }
}

const DELTAS: [BlockPos; 6] = [
    BlockPos::new(0, 0, 0),
    BlockPos::new(3, 64, -7),
    BlockPos::new(-1, -64, -16),
    BlockPos::new(-29_999_984, 319, 29_999_983),
    // past the world border, where f64 no longer holds EPSILON steps
    BlockPos::new(1_200_000_000, 100, -2_000_000_000),
    BlockPos::new(i32::MAX - 1, i32::MIN + 1, i32::MIN + 1),
];

// ---- the tests

// A moved shape read in place collides as the moved shape that the old code
// built: every collision shape, at six places, against boxes at and around
// its coordinates, along each axis.
#[test]
fn colliders_collide_as_the_moved_shapes_did() {
    let mut rng = Rng::new(1);
    let moves = [
        0.3,
        -0.3,
        5.,
        -5.,
        1.0e-8,
        -1.0e-8,
        0.,
        -0.,
        1.0e-7,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ];
    let mut cases = 0u64;
    let mut stopped = 0u64;
    for shape in static_shapes() {
        for pos in DELTAS {
            let delta = pos.to_vec3_floored();
            let old = reference::move_relative(shape, delta);
            let mut colliders = vec![
                Collider::OffsetStatic(shape, delta),
                Collider::from(shape.move_relative(delta)),
            ];
            if std::ptr::eq(shape, &*BLOCK_SHAPE) || *shape == *BLOCK_SHAPE {
                colliders.push(Collider::UnitCube(pos));
            }
            for collider in &colliders {
                assert_eq!(
                    shape_bits(&collider.to_voxel_shape()),
                    shape_bits(&old.0),
                    "{collider:?}"
                );
                for axis in AXES {
                    assert_eq!(
                        collider.coords(axis).map(f64::to_bits).collect::<Vec<_>>(),
                        old.get_coords(axis)
                            .iter()
                            .map(|c| c.to_bits())
                            .collect::<Vec<_>>(),
                        "{collider:?}"
                    );
                }
            }
            for _ in 0..40 {
                let entity_box = box_near(&mut rng, shape, delta);
                for axis in AXES {
                    for movement in moves {
                        let want = old.collide(axis, &entity_box, movement);
                        for collider in &colliders {
                            let got = collider.collide(axis, &entity_box, movement);
                            assert_eq!(
                                got.to_bits(),
                                want.to_bits(),
                                "{collider:?} {axis:?} {entity_box:?} {movement}: {got} != {want}"
                            );
                            cases += 1;
                        }
                        if want.to_bits() != movement.to_bits() {
                            stopped += 1;
                        }
                    }
                }
            }
        }
    }
    println!("{cases} collide calls compared, {stopped} of the old ones changed the movement");
    assert!(stopped > cases / 200, "the boxes rarely met the shapes");
}

// the cube read in place has the grid and the coordinates of the moved
// `BLOCK_SHAPE`
#[test]
fn unit_cube_is_the_moved_block_shape() {
    let mut rng = Rng::new(2);
    let mut positions = DELTAS.to_vec();
    for _ in 0..2000 {
        positions.push(BlockPos::new(
            rng.next() as i32,
            rng.next() as i32,
            rng.next() as i32,
        ));
    }
    assert_eq!(BLOCK_SHAPE.get_coords(Axis::X), &UnitCubeAt::COORDS);
    assert_eq!(BLOCK_SHAPE.get_coords(Axis::Y), &UnitCubeAt::COORDS);
    assert_eq!(BLOCK_SHAPE.get_coords(Axis::Z), &UnitCubeAt::COORDS);
    for pos in positions {
        let moved = reference::move_relative(&BLOCK_SHAPE, pos.to_vec3_floored());
        let cube = UnitCubeAt(pos);
        assert!(!GridShape::is_empty(&cube));
        for axis in AXES {
            assert_eq!(cube.size(axis), moved.shape().size(axis));
            for index in 0..2 {
                assert_eq!(
                    cube.coord(axis, index).to_bits(),
                    moved.get(axis, index).to_bits()
                );
            }
        }
        for cycle in [AxisCycle::None, AxisCycle::Forward, AxisCycle::Backward] {
            for x in -1..=1 {
                for y in -1..=1 {
                    for z in -1..=1 {
                        let cell = Vec3i::new(x, y, z);
                        assert_eq!(
                            cube.is_full_wide_axis_cycle(cycle, cell),
                            moved.shape().is_full_wide_axis_cycle(cycle, cell)
                        );
                    }
                }
            }
        }
    }
}

// The check for whether a block's shape meets the entity box, from the
// parts of the two shapes, answers as the old join of the two built shapes
// did.
#[test]
fn views_match_as_the_built_shapes_did() {
    let mut rng = Rng::new(3);
    let mut cases = 0u64;
    let mut met = 0u64;
    for shape in static_shapes() {
        for pos in DELTAS {
            let delta = pos.to_vec3_floored();
            let old = reference::move_relative(shape, delta);
            let moved = MovedCoords::new(shape, delta);
            let mut boxes: Vec<Aabb> = (0..60).map(|_| box_near(&mut rng, shape, delta)).collect();
            if !shape.is_empty() {
                // the box that is the shape's own bounds: for a one-box
                // shape, the two shapes are equal
                boxes.push(old.bounds());
            }
            for entity_box in boxes {
                let want =
                    reference::Shapes::matches_anywhere(&old, &OldShape::from(&entity_box), and);
                let entity_shape = BoxShape::new(&entity_box);
                let got = Shapes::views_match_anywhere(moved.view(shape), entity_shape.view(), and);
                assert_eq!(got, want, "{shape:?} at {pos:?} and {entity_box:?}");
                // and the join of two built shapes, which kept its shortcut
                let built = shape.move_relative(delta);
                assert_eq!(
                    Shapes::matches_anywhere(&built, &VoxelShape::from(&entity_box), and),
                    want
                );
                cases += 1;
                met += u64::from(want);
            }
        }
    }
    println!("{cases} pairs compared, {met} met");
    assert!(met > cases / 50 && met < cases / 2);
}

// in the unit cube an entity box on the eighths grid is a cube shape with
// up to 8 cells an axis, not a box of its own
#[test]
fn views_match_for_boxes_on_the_grid_of_the_unit_cube() {
    let mut rng = Rng::new(4);
    let shapes = static_shapes();
    let ops: [fn(bool, bool) -> bool; 4] = [and, |a, b| a || b, |a, b| a && !b, |a, b| a != b];
    let mut grid = 0u64;
    for _ in 0..40_000 {
        let shape = rng.pick(&shapes);
        let side = |rng: &mut Rng| rng.below(9) as f64 / 8. + rng.nudge() / 4.;
        let ends = |rng: &mut Rng| {
            let (a, b) = (side(rng), side(rng));
            (a.min(b), a.max(b))
        };
        let (x, y, z) = (ends(&mut rng), ends(&mut rng), ends(&mut rng));
        let entity_box = Aabb {
            min: Vec3::new(x.0, y.0, z.0),
            max: Vec3::new(x.1, y.1, z.1),
        };
        let old_entity = OldShape::from(&entity_box);
        assert_eq!(
            shape_bits(&old_entity.0),
            shape_bits(&VoxelShape::from(&entity_box))
        );
        grid += u64::from(matches!(old_entity.0, VoxelShape::Cube(_)));
        let old = reference::move_relative(shape, Vec3::ZERO);
        let moved = MovedCoords::new(shape, Vec3::ZERO);
        let entity_shape = BoxShape::new(&entity_box);
        for op in ops {
            let want = reference::Shapes::matches_anywhere(&old, &old_entity, op);
            assert_eq!(
                Shapes::views_match_anywhere(moved.view(shape), entity_shape.view(), op),
                want,
                "{shape:?} and {entity_box:?}"
            );
            assert_eq!(
                Shapes::matches_anywhere(
                    &shape.move_relative(Vec3::ZERO),
                    &VoxelShape::from(&entity_box),
                    op
                ),
                want
            );
        }
    }
    assert!(grid > 20_000, "{grid} boxes were on the grid");
}

// `box_shape` after the split into `box_kind`
#[test]
fn box_shape_is_unchanged() {
    let mut rng = Rng::new(5);
    for _ in 0..200_000 {
        let side = |rng: &mut Rng| match rng.below(6) {
            0 => rng.below(9) as f64 / 8. + rng.nudge(),
            1 => rng.below(17) as f64 / 16. + rng.nudge(),
            2 => rng.unit(),
            3 => rng.coord(-3, 3),
            4 => rng.pick(&[f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0., -0., 1.]),
            _ => rng.unit() * 2. - 0.5,
        };
        let v: [f64; 6] = std::array::from_fn(|_| side(&mut rng));
        let new = box_shape(v[0], v[1], v[2], v[3], v[4], v[5]);
        let old = reference::box_shape(v[0], v[1], v[2], v[3], v[4], v[5]);
        assert_eq!(shape_bits(&new), shape_bits(&old.0), "{v:?}");
    }
}

/// Sorted coordinates, some of them closer than `EPSILON` to the one before.
fn coord_list(rng: &mut Rng, max_len: u64) -> Vec<f64> {
    let mut at = rng.coord(-2, 2);
    (0..1 + rng.below(max_len))
        .map(|_| {
            let here = at;
            at += match rng.below(6) {
                0 => 0.,
                1 => 5.0e-8,
                2 => 1.0e-7,
                3 => 1.5e-7,
                _ => rng.unit(),
            };
            here
        })
        .collect()
}

// the mergers with borrowed and inline lists give the lists and indexes of
// the ones that owned boxed lists, also for merges too long to be inline
#[test]
fn index_mergers_are_unchanged() {
    let mut rng = Rng::new(6);
    let mut kinds = [0u64; 4];
    for round in 0..150_000 {
        let max_len = if round % 10 == 0 { 30 } else { 9 };
        let (a, b) = (coord_list(&mut rng, max_len), coord_list(&mut rng, max_len));
        let b = match rng.below(8) {
            0 => a.clone(),
            1 => b.iter().map(|c| c + 10.).collect(),
            2 => b.iter().map(|c| c - 10.).collect(),
            _ => b,
        };
        let (first, second) = (rng.chance(2), rng.chance(2));
        let new = Shapes::create_index_merger(1, &a, &b, first, second);
        let old = reference::Shapes::create_index_merger(1, &a, &b, first, second);
        kinds[match (&new, &old) {
            (IndexMerger::Identical { .. }, reference::IndexMerger::Identical { .. }) => 0,
            (
                IndexMerger::NonOverlapping { swap: false, .. },
                reference::IndexMerger::NonOverlapping { swap: false, .. },
            ) => 1,
            (
                IndexMerger::NonOverlapping { swap: true, .. },
                reference::IndexMerger::NonOverlapping { swap: true, .. },
            ) => 2,
            (IndexMerger::Indirect { .. }, reference::IndexMerger::Indirect { .. }) => 3,
            _ => panic!("{new:?} and {old:?}"),
        }] += 1;
        assert_eq!(new.size(), old.size());
        assert_eq!(
            new.get_list()
                .iter()
                .map(|c| c.to_bits())
                .collect::<Vec<_>>(),
            old.get_list()
                .iter()
                .map(|c| c.to_bits())
                .collect::<Vec<_>>()
        );
        // stop at a random index, as a join that found its answer does
        let stop_at = rng.below(40) as i32;
        // what a merger's index walk calls for each step
        type Step<'a> = &'a mut dyn FnMut(i32, i32, i32) -> bool;
        let indexes = |walk: &dyn Fn(Step) -> bool| {
            let mut seen = Vec::new();
            let finished = walk(&mut |a, b, c| {
                seen.push((a, b, c));
                c != stop_at
            });
            (seen, finished)
        };
        assert_eq!(
            indexes(&|consumer| new.for_merged_indexes(consumer)),
            indexes(&|consumer| old.for_merged_indexes(consumer)),
            "{a:?} {b:?} {first} {second}"
        );
    }
    println!("identical, lower first, upper first, indirect: {kinds:?}");
    assert!(kinds.iter().all(|&n| n > 1000), "{kinds:?}");
}

#[test]
fn compact_array_holds_any_length() {
    for len in 0..40usize {
        let values: Vec<f64> = (0..len).map(|i| i as f64 * 1.5).collect();
        let collected: CompactArray<f64> = values.iter().copied().collect();
        let boxed: CompactArray<f64> = values.clone().into_boxed_slice().into();
        let wide: CompactArray<f64, 16> = values.iter().copied().collect();
        assert_eq!(collected.as_slice(), values);
        assert_eq!(boxed.as_slice(), values);
        assert_eq!(wide.as_slice(), values);
        assert_eq!(collected, boxed);
        assert_eq!(collected.len(), len);
        assert_eq!(collected.is_empty(), len == 0);
        let mut filled = CompactArray::<isize, 16>::filled(len);
        assert_eq!(filled.as_slice(), vec![0; len]);
        for (i, slot) in filled.as_mut_slice().iter_mut().enumerate() {
            *slot = i as isize;
        }
        assert_eq!(filled.as_slice(), (0..len as isize).collect::<Vec<_>>());
        // one entry more or another value is another list
        let longer: CompactArray<f64> = values.iter().copied().chain([0.]).collect();
        assert_ne!(collected, longer);
        if len > 0 {
            let mut other = values.clone();
            other[len - 1] += 1.;
            assert_ne!(collected, CompactArray::from(other.as_slice()));
        }
    }
    let pair: CompactArray<f64> = [1., 2.].into();
    assert_eq!(pair.as_slice(), [1., 2.]);
}

/// The colliders of the new walk, as the shapes that the old walk made.
fn collider_bits(colliders: &[Collider]) -> Vec<String> {
    colliders
        .iter()
        .map(|c| format!("{:?}", shape_bits(&c.to_voxel_shape())))
        .collect()
}

fn old_bits(shapes: &[OldShape]) -> Vec<String> {
    shapes
        .iter()
        .map(|s| format!("{:?}", shape_bits(&s.0)))
        .collect()
}

// The walk over the blocks around a box finds the shapes that the old walk
// found, in its order; so do the two searches built on it.
#[test]
fn the_walk_finds_what_the_old_walk_found() {
    let mut rng = Rng::new(7);
    let (mut cases, mut found, mut hits, mut supported) = (0u64, 0u64, 0u64, 0u64);
    let mut kinds = [0u64; 3];
    for world_index in 0..24 {
        // from sparse to nearly solid
        let w = mixed_world(&mut rng, 1 + world_index % 6);
        for _ in 0..2500 {
            let aabb = entity_box(&mut rng);
            let context = context(&mut rng, &aabb);
            let old = reference::get_block_collisions(&w.world, &aabb, &context);
            let mut new = Vec::new();
            collect_block_colliders(&w.world, &aabb, &context, &mut new);
            assert_eq!(collider_bits(&new), old_bits(&old), "{aabb:?}");
            let built = get_block_collisions(&w.world, &aabb, &context);
            assert_eq!(
                built.iter().map(shape_bits).collect::<Vec<_>>(),
                old.iter().map(|s| shape_bits(&s.0)).collect::<Vec<_>>()
            );
            for collider in &new {
                kinds[match collider {
                    Collider::UnitCube(_) => 0,
                    Collider::OffsetStatic(..) => 1,
                    Collider::Aabb(_) | Collider::Shape(_) => 2,
                }] += 1;
            }

            let hit = any_block_collision(&w.world, &aabb, &context);
            assert_eq!(
                hit,
                reference::any_block_collision(&w.world, &aabb, &context),
                "{aabb:?}"
            );
            assert_eq!(hit, !old.is_empty());

            let position = Vec3::new(
                (aabb.min.x + aabb.max.x) / 2. + rng.nudge(),
                aabb.min.y,
                (aabb.min.z + aabb.max.z) / 2. + rng.nudge(),
            );
            let support = find_supporting_block(&w.world, position, &aabb, &context);
            assert_eq!(
                support,
                reference::find_supporting_block(&w.world, position, &aabb, &context),
                "{aabb:?}"
            );
            cases += 1;
            found += new.len() as u64;
            hits += u64::from(hit);
            supported += u64::from(support.is_some());
        }
    }
    println!(
        "{cases} boxes, {found} colliders (cube, static shape, other: {kinds:?}), {hits} boxes \
         with one, {supported} with a supporting block"
    );
    assert!(hits > cases / 4 && hits < cases);
    assert!(kinds.iter().all(|&n| n > 500), "{kinds:?}");
}

// a box as large as a move of 32 blocks covers more chunks than a window
// holds, and a box at the edge of the i32 range has no blocks at all
#[test]
fn the_walk_is_unchanged_for_large_and_far_boxes() {
    let mut rng = Rng::new(8);
    let w = mixed_world(&mut rng, 3);
    let mut boxes = Vec::new();
    for _ in 0..40 {
        let aabb = entity_box(&mut rng);
        boxes.push(aabb.expand_towards(Vec3::new(
            (rng.unit() - 0.5) * 64.,
            (rng.unit() - 0.5) * 8.,
            (rng.unit() - 0.5) * 64.,
        )));
    }
    for far in [1.0e300, 3.0e9, 2_147_483_647.5, 2_147_483_600.] {
        for sign in [1., -1.] {
            let min = Vec3::new(far * sign, 64., -far * sign);
            boxes.push(Aabb {
                min,
                max: min + Vec3::new(0.6, 1.8, 0.6),
            });
        }
    }
    boxes.push(Aabb {
        min: Vec3::new(-1.0e300, -1.0e300, -1.0e300),
        max: Vec3::new(1.0e300, 1.0e300, 1.0e300),
    });
    boxes.push(Aabb {
        min: Vec3::new(f64::NAN, 64., 0.),
        max: Vec3::new(f64::NAN, 65., 1.),
    });
    let mut found = 0;
    for aabb in boxes {
        let context = context(&mut rng, &aabb);
        let old = reference::get_block_collisions(&w.world, &aabb, &context);
        let mut new = Vec::new();
        collect_block_colliders(&w.world, &aabb, &context, &mut new);
        assert_eq!(collider_bits(&new), old_bits(&old), "{aabb:?}");
        assert_eq!(
            any_block_collision(&w.world, &aabb, &context),
            reference::any_block_collision(&w.world, &aabb, &context)
        );
        assert_eq!(
            find_supporting_block(&w.world, aabb.min, &aabb, &context),
            reference::find_supporting_block(&w.world, aabb.min, &aabb, &context)
        );
        found += new.len();
    }
    assert!(found > 1000, "{found}");
}

/// What `collide` reads of a mover, and the two results.
fn collide_both(
    world: &World,
    aabb: Aabb,
    movement: Vec3,
    rng: &mut Rng,
    colliders: &Vec<Aabb>,
) -> (Vec3, Vec3) {
    let dimensions = calculate_dimensions(EntityKind::Player, Pose::Standing);
    let mut position = Vec3::new(
        (aabb.min.x + aabb.max.x) / 2.,
        aabb.min.y,
        (aabb.min.z + aabb.max.z) / 2.,
    );
    let mut physics = Physics::new(&dimensions, position);
    physics.bounding_box = aabb;
    physics.set_on_ground(rng.chance(2));
    physics.fall_distance = if rng.chance(4) { 3. } else { 0. };
    let mut attributes = Attributes::new(EntityKind::Player);
    attributes.step_height.base = rng.pick(&[0.6, 0.6, 0.6, 0., 1., 1.5, 0.5]);
    let movement_state = ClientMovementState {
        trying_to_crouch: rng.chance(4),
        ..Default::default()
    };
    let ctx = MoveCtx {
        mover_type: MoverType::Own,
        world,
        position: &mut position,
        physics: &mut physics,
        colliders,
        physics_state: Some(&movement_state),
        attributes: &attributes,
        abilities: None,
        dimensions: &dimensions,
        fall_flying: false,
        swimming: false,
        effects: None,
        direction: LookDirection::default(),
        sprinting: Sprinting(false),
        on_climbable: OnClimbable(false),
        pose: None,
        jumping: Jumping(false),
        leather_boots: rng.chance(3),
    };
    (
        super::collide(&ctx, movement),
        reference::collide(&ctx, movement),
    )
}

// `Entity.collide` (the move against blocks and entities, and the step up)
// gives the same movement, bit for bit, as it did over the old shapes
#[test]
fn collide_moves_as_it_did() {
    let mut rng = Rng::new(9);
    let (mut cases, mut stopped, mut stepped) = (0u64, 0u64, 0u64);
    for world_index in 0..24 {
        let w = mixed_world(&mut rng, 1 + world_index % 6);
        for _ in 0..2500 {
            let aabb = entity_box(&mut rng);
            let movement = movement(&mut rng);
            // at times a boat or a shulker in the way
            let mut colliders = Vec::new();
            while rng.chance(8) {
                let min = aabb.min + movement * rng.unit() + Vec3::new(rng.unit(), 0., rng.unit());
                colliders.push(Aabb {
                    min,
                    max: min + Vec3::new(1.375, 0.5625, 1.375),
                });
            }
            let (new, old) = collide_both(&w.world, aabb, movement, &mut rng, &colliders);
            assert_eq!(
                bits(new),
                bits(old),
                "{aabb:?} by {movement:?}: {new:?} != {old:?}"
            );
            cases += 1;
            stopped += u64::from(bits(old) != bits(movement));
            stepped += u64::from(old.y > movement.y && movement.y <= 0.);
        }
    }
    println!("{cases} moves, {stopped} stopped by something, {stepped} ended higher than asked");
    assert!(stopped > cases / 4 && stepped > cases / 100);
}

// walking on a floor of slabs, stairs, fences, walls and full blocks, where
// most moves touch a block exactly and many step up
#[test]
fn collide_moves_as_it_did_on_a_floor() {
    let mut rng = Rng::new(10);
    let (mut cases, mut stepped) = (0u64, 0u64);
    for _ in 0..12 {
        let w = test_world(|pos| match pos.y {
            63 | -62 | 316 => Some(BlockKind::Stone.into()),
            64 | -61 | 317 => rng.chance(3).then(|| {
                if rng.chance(2) {
                    rng.pick(&PALETTE.partial)
                } else {
                    PALETTE.block(&mut rng)
                }
            }),
            _ => None,
        });
        for _ in 0..4000 {
            let floor = rng.pick(&[64., -61., 317.]);
            let feet = Vec3::new(
                rng.coord(-REACH, REACH),
                floor + rng.pick(&[0., 0., 0.5, 1., 0.1875, 0.0625, 1.5]) + rng.nudge(),
                rng.coord(-REACH, REACH),
            );
            let aabb =
                calculate_dimensions(EntityKind::Player, Pose::Standing).make_bounding_box(feet);
            let mut movement = movement(&mut rng);
            if rng.chance(2) {
                movement.y = -0.0784000015258789;
            }
            let (new, old) = collide_both(&w.world, aabb, movement, &mut rng, &Vec::new());
            assert_eq!(
                bits(new),
                bits(old),
                "{aabb:?} by {movement:?}: {new:?} != {old:?}"
            );
            cases += 1;
            stepped += u64::from(old.y > movement.y && movement.y <= 0.);
        }
    }
    println!("{cases} moves, {stepped} ended higher than asked");
    assert!(stepped > cases / 50);
}

// ---- the table of large collision shapes

/// On how many axes the collision shape of `state` passes its cell.
fn axes_past_the_cell(state: BlockState) -> usize {
    let shape = state.base_collision_shape();
    if shape.is_empty() {
        return 0;
    }
    let bounds = shape.bounds();
    AXES.iter()
        .filter(|axis| bounds.min(axis) < 0. || bounds.max(axis) > 1.)
        .count()
}

/// The blocks that vanilla gives a dynamic shape and whose shape there can
/// pass the cell, which the table has though their shapes here don't.
fn is_dynamic_large(kind: BlockKind) -> bool {
    kind == BlockKind::MovingPiston || azalea_registry::tags::blocks::SHULKER_BOXES.contains(&kind)
}

#[test]
fn large_collision_shape_table_matches_the_shapes() {
    let mut derived = vec![0u64; (BlockState::MAX_STATE as usize + 1).div_ceil(64)];
    let mut kinds: Vec<BlockKind> = Vec::new();
    for state in all_states() {
        let kind = BlockKind::from(state);
        if axes_past_the_cell(state) > 0 || is_dynamic_large(kind) {
            derived[state.id() as usize / 64] |= 1 << (state.id() % 64);
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
    }
    if derived != LARGE_COLLISION_SHAPE_STATES {
        let rows: Vec<String> = derived
            .chunks(4)
            .map(|row| {
                let words: Vec<String> = row.iter().map(|w| format!("{w:#018x}")).collect();
                format!("    {},", words.join(", "))
            })
            .collect();
        panic!(
            "the table of large collision shapes isn't what the shapes give. \
             LARGE_COLLISION_SHAPE_STATES should be:\n[u64; {}] = [\n{}\n];",
            derived.len(),
            rows.join("\n")
        );
    }
    for state in all_states() {
        assert_eq!(
            has_large_collision_shape(state),
            axes_past_the_cell(state) > 0 || is_dynamic_large(BlockKind::from(state)),
            "{state:?}"
        );
    }
    // what the blocks are, so a change in the data shows as one
    use azalea_registry::tags::blocks::{FENCE_GATES, FENCES, SHULKER_BOXES, WALLS};
    for kind in kinds {
        assert!(
            FENCES.contains(&kind)
                || FENCE_GATES.contains(&kind)
                || WALLS.contains(&kind)
                || SHULKER_BOXES.contains(&kind)
                || matches!(
                    kind,
                    BlockKind::MovingPiston | BlockKind::PistonHead | BlockKind::PitcherCrop
                ),
            "{kind:?} has a large collision shape"
        );
    }
}

// The walk skips the blocks on the faces of its box unless their shape is
// large, and those on its edges unless they are a moving piston. That finds
// the same blocks as looking at every one of them only while these hold.
#[test]
fn skipped_blocks_cannot_reach_the_box() {
    for state in all_states() {
        // a block on an edge is outside the box on two axes
        assert!(axes_past_the_cell(state) <= 1, "{state:?}");
        // the shapes that a context or a position gives stay in the cell
        let kind = BlockKind::from(state);
        if is_dynamic_large(kind) || matches!(kind, BlockKind::PowderSnow | BlockKind::Scaffolding)
        {
            assert_eq!(axes_past_the_cell(state), 0, "{state:?}");
        }
    }
    // a random offset doesn't move a shape out of its cell
    let mut rng = Rng::new(11);
    let mut offset = 0;
    for state in all_states() {
        if state.is_collision_shape_empty() {
            continue;
        }
        for _ in 0..200 {
            let pos = BlockPos::new(rng.range(-64, 64), rng.range(-8, 8), rng.range(-64, 64));
            let std::borrow::Cow::Owned(shape) = state.collision_shape(pos) else {
                break;
            };
            let bounds = shape.bounds();
            for axis in AXES {
                assert!(
                    bounds.min(&axis) >= 0. && bounds.max(&axis) <= 1.,
                    "{state:?}"
                );
            }
            offset += 1;
        }
    }
    assert!(offset > 1000, "{offset} offset shapes looked at");
}

// ---- block reads through a window

#[test]
fn window_reads_what_the_storage_reads() {
    let mut rng = Rng::new(12);
    let w = mixed_world(&mut rng, 2);
    let chunks = &w.world.chunks;
    let (mut held, mut unheld, mut blocks) = (0u64, 0u64, 0u64);
    for _ in 0..3000 {
        let (bottom, top) = rng.pick(&BANDS);
        let min = BlockPos::new(
            rng.range(-40, 36),
            rng.range(bottom - 2, top),
            rng.range(-40, 36),
        );
        // most areas fit a window; some are too wide, some are empty
        let size = |rng: &mut Rng| match rng.below(8) {
            0 => rng.range(17, 60),
            1 => -rng.range(1, 3),
            _ => rng.range(0, 16),
        };
        let max = BlockPos::new(min.x + size(&mut rng), min.y + 3, min.z + size(&mut rng));
        let window = ChunkWindow::new(chunks, min, max);
        let reader = window.read(chunks);
        if ChunkPos::from(max).x - ChunkPos::from(min).x < 2
            && ChunkPos::from(max).z - ChunkPos::from(min).z < 2
            && max.x >= min.x
            && max.z >= min.z
        {
            held += 1;
        } else {
            unheld += 1;
        }
        for _ in 0..60 {
            // in the area, around it, and outside the world's height
            let pos = BlockPos::new(
                rng.range(min.x - 20, max.x.max(min.x) + 20),
                if rng.chance(10) {
                    rng.pick(&[-65, -64, 319, 320, i32::MIN, i32::MAX])
                } else {
                    rng.range(min.y - 1, min.y + 4)
                },
                rng.range(min.z - 20, max.z.max(min.z) + 20),
            );
            let want = chunks.get_block_state(pos);
            assert_eq!(reader.block_state(pos), want, "{pos:?} in {min:?}..{max:?}");
            let fluid = |f: Option<FluidState>| f.map(|f| (f.kind, f.amount, f.falling));
            assert_eq!(
                fluid(reader.fluid_state(pos)),
                fluid(chunks.get_fluid_state(pos))
            );
            blocks += u64::from(want.is_some_and(|b| !b.is_air()));
        }
    }
    println!("{held} windows with chunks, {unheld} without, {blocks} blocks read");
    assert!(held > 1000 && unheld > 300 && blocks > 10_000);
}
