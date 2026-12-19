//! Heap allocations of the collision checks and of a predicted tick.
//!
//! A check that finds no collider allocates nothing, and one that moves the
//! mover allocates its list of colliders and no shape for a full block or for
//! a block's own shape. The counts are of one call each, after a first call
//! that builds what is built once (the shape tables).
//!
//! This is its own test binary because of the counting allocator.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    sync::Arc,
};

use azalea_block::{BlockState, properties::SlabKind};
use azalea_core::{
    aabb::Aabb,
    position::{BlockPos, ChunkPos, Vec3},
};
use azalea_entity::{
    Attributes, Jumping, LookDirection, OnClimbable, Physics, PlayerAbilities, Pose,
    dimensions::calculate_dimensions, metadata::Sprinting,
};
use azalea_physics::{
    client_movement::{ClientMovementState, WalkDirection},
    collision::{
        BlockWithShape, MoveCtx, MoverType, move_colliding,
        world_collisions::{
            EntityCollisionContext, any_block_collision, find_supporting_block,
            get_block_collisions,
        },
    },
    predict::{Inputs, NoEntityColliders, OwnedEnv, PhysState, step},
};
use azalea_registry::builtin::{BlockKind, EntityKind};
use azalea_world::{Chunk, ChunkStorage, World};
use parking_lot::RwLock;

struct Counting;
thread_local! {
    /// Allocations made on this thread, and their bytes.
    static CALLS: Cell<usize> = const { Cell::new(0) };
    static BYTES: Cell<usize> = const { Cell::new(0) };
}
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        // `try_with`: a thread can allocate while its locals are destroyed
        let _ = CALLS.try_with(|c| c.set(c.get() + 1));
        let _ = BYTES.try_with(|b| b.set(b.get() + l.size()));
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static A: Counting = Counting;

/// The allocations `f` makes on this thread, as calls and bytes. A `realloc`
/// counts as an allocation of the new size.
fn allocations<T>(f: impl FnOnce() -> T) -> (usize, usize) {
    let (calls, bytes) = (CALLS.get(), BYTES.get());
    let value = f();
    let counted = (CALLS.get() - calls, BYTES.get() - bytes);
    drop(value);
    counted
}

/// A stone floor at y 63 over x -16..32 and z -16..64 (four chunks meet at
/// every multiple of 16), with on it, up to z 20: a row of bottom slabs at
/// x 5, a fence at (8, 64, 8) and a row of stairs at x 11 (that go up to the
/// north). A pool of water is over z 40..60.
fn world() -> (World, Vec<Arc<RwLock<Chunk>>>) {
    let mut world = World::from(ChunkStorage::new(384, -64));
    let mut keep = Vec::new();
    for cx in -1..=1 {
        for cz in -1..=3 {
            keep.push(world.chunks.upsert(ChunkPos::new(cx, cz), Chunk::default()));
        }
    }
    let stone: BlockState = BlockKind::Stone.into();
    let water: BlockState = BlockKind::Water.into();
    let slab: BlockState = azalea_block::blocks::StoneSlab {
        kind: SlabKind::Bottom,
        waterlogged: false,
    }
    .into();
    let stairs: BlockState = BlockKind::StoneStairs.into();
    for x in -16..32 {
        for z in -16..64 {
            world.chunks.set_block_state(BlockPos::new(x, 63, z), stone);
        }
        for z in 40..60 {
            world.chunks.set_block_state(BlockPos::new(x, 61, z), stone);
            world.chunks.set_block_state(BlockPos::new(x, 62, z), water);
            world.chunks.set_block_state(BlockPos::new(x, 63, z), water);
        }
    }
    for z in -16..20 {
        world.chunks.set_block_state(BlockPos::new(5, 64, z), slab);
        world
            .chunks
            .set_block_state(BlockPos::new(11, 64, z), stairs);
    }
    world
        .chunks
        .set_block_state(BlockPos::new(8, 64, 8), BlockKind::OakFence.into());
    (world, keep)
}

/// A standing player's box with its feet's middle at `feet`.
fn player_box(feet: Vec3) -> Aabb {
    calculate_dimensions(EntityKind::Player, Pose::Standing).make_bounding_box(feet)
}

fn context(aabb: &Aabb) -> EntityCollisionContext {
    EntityCollisionContext {
        entity_bottom: aabb.min.y,
        descending: false,
        can_walk_on_powder_snow: false,
        fall_distance: 0.,
    }
}

/// The allocations of one `move_colliding` of a player on the ground at
/// `feet`.
fn one_move(world: &World, feet: Vec3, movement: Vec3, on_ground: bool) -> (usize, usize) {
    let dimensions = calculate_dimensions(EntityKind::Player, Pose::Standing);
    let attributes = Attributes::new(EntityKind::Player);
    let movement_state = ClientMovementState::default();
    let mut counted = (0, 0);
    // the first is the one that builds the tables
    for _ in 0..2 {
        let mut position = feet;
        let mut physics = Physics::new(&dimensions, feet);
        physics.set_on_ground(on_ground);
        physics.velocity = movement;
        let mut ctx = MoveCtx {
            mover_type: MoverType::Own,
            world,
            position: &mut position,
            physics: &mut physics,
            colliders: &NoEntityColliders,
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
            leather_boots: false,
        };
        counted = allocations(|| move_colliding(&mut ctx, movement));
    }
    counted
}

/// The allocations of 100 predicted ticks from `feet`, which end on the
/// floor or in the pool.
fn hundred_ticks(world: &World, feet: Vec3, inputs: &Inputs) -> (usize, usize) {
    let dimensions = calculate_dimensions(EntityKind::Player, Pose::Standing);
    let mut physics = Physics::new(&dimensions, feet);
    physics.set_on_ground(true);
    let start = PhysState {
        position: feet,
        physics,
        look: LookDirection::default(),
        jumping: false,
        sprinting: false,
        crouching: false,
        pose: Pose::Standing,
        dimensions,
        fall_flying: false,
        swimming: false,
        fluid_on_eyes: Default::default(),
        on_climbable: false,
        attributes: Attributes::new(EntityKind::Player),
        movement: ClientMovementState::default(),
        last_sent: None,
    };
    let env = OwnedEnv {
        abilities: PlayerAbilities::default(),
        enough_food_to_sprint: true,
        ..Default::default()
    };
    let mut counted = (0, 0);
    for _ in 0..2 {
        let mut state = start.clone();
        counted = allocations(|| {
            for _ in 0..100 {
                step(&mut state, inputs, &env.env(), world, &NoEntityColliders);
            }
        });
        // it went somewhere, and didn't leave the floor or the pool
        assert!(state.position.z > feet.z + 5., "{:?}", state.position);
        assert!(state.position.z < 60., "{:?}", state.position);
        assert!(state.position.y > 61., "{:?}", state.position);
    }
    counted
}

#[test]
fn collision_checks_allocate_little() {
    let (world, _keep) = world();
    let gravity = -0.0784000015258789;
    let mut counts: Vec<(&str, usize, usize)> = Vec::new();
    let mut count = |name: &'static str, (calls, bytes): (usize, usize)| {
        println!("allocations of {name}: {calls} calls, {bytes} bytes");
        counts.push((name, calls, bytes));
    };

    // the checks, each twice so that the first builds the tables
    let on_floor = player_box(Vec3::new(2.5, 64., 2.5));
    let in_floor = player_box(Vec3::new(2.5, 63.5, 2.5));
    let at_fence = player_box(Vec3::new(8.5, 64., 7.3));
    let over_corner =
        player_box(Vec3::new(16., 64., 16.)).expand_towards(Vec3::new(0.2, gravity, 0.2));
    for (name, aabb) in [
        ("any_block_collision, standing on the floor", on_floor),
        ("any_block_collision, in the floor", in_floor),
        ("any_block_collision, in a fence", at_fence),
    ] {
        any_block_collision(&world, &aabb, &context(&aabb));
        count(
            name,
            allocations(|| any_block_collision(&world, &aabb, &context(&aabb))),
        );
    }
    let under_feet = Aabb {
        min: Vec3::new(on_floor.min.x, on_floor.min.y - 1.0e-6, on_floor.min.z),
        max: Vec3::new(on_floor.max.x, on_floor.min.y, on_floor.max.z),
    };
    let feet = Vec3::new(2.5, 64., 2.5);
    assert_eq!(
        find_supporting_block(&world, feet, &under_feet, &context(&on_floor)),
        Some(BlockPos::new(2, 63, 2))
    );
    count(
        "find_supporting_block, standing on the floor",
        allocations(|| find_supporting_block(&world, feet, &under_feet, &context(&on_floor))),
    );
    assert_eq!(
        get_block_collisions(&world, &over_corner, &context(&over_corner)).len(),
        4
    );
    count(
        "get_block_collisions, 4 full blocks",
        allocations(|| get_block_collisions(&world, &over_corner, &context(&over_corner))),
    );
    let slab_shape = BlockState::from(azalea_block::blocks::StoneSlab {
        kind: SlabKind::Bottom,
        waterlogged: false,
    })
    .collision_shape(BlockPos::ZERO);
    let stairs_shape = BlockState::from(BlockKind::StoneStairs).collision_shape(BlockPos::ZERO);
    let clip_from = Vec3::new(0.5, 1.5, -0.5);
    let clip_to = Vec3::new(0.5, 0.25, 0.8);
    assert!(
        slab_shape
            .clip(clip_from, clip_to, BlockPos::ZERO)
            .is_some()
    );
    count(
        "VoxelShape::clip, hitting slab",
        allocations(|| slab_shape.clip(clip_from, clip_to, BlockPos::ZERO)),
    );
    assert!(
        stairs_shape
            .clip(clip_from, clip_to, BlockPos::ZERO)
            .is_some()
    );
    count(
        "VoxelShape::clip, hitting stairs",
        allocations(|| stairs_shape.clip(clip_from, clip_to, BlockPos::ZERO)),
    );

    // one move
    count(
        "move_colliding, falling in the open",
        one_move(
            &world,
            Vec3::new(2.5, 80., 2.5),
            Vec3::new(0.1, gravity, 0.05),
            false,
        ),
    );
    count(
        "move_colliding, walking on the floor",
        one_move(
            &world,
            Vec3::new(2.5, 64., 2.5),
            Vec3::new(0.1, gravity, 0.05),
            true,
        ),
    );
    count(
        "move_colliding, walking on the floor over a chunk corner",
        one_move(
            &world,
            Vec3::new(15.9, 64., 15.9),
            Vec3::new(0.2, gravity, 0.2),
            true,
        ),
    );
    count(
        "move_colliding, stepping up a slab",
        one_move(
            &world,
            Vec3::new(4.65, 64., 2.5),
            Vec3::new(0.2, gravity, 0.),
            true,
        ),
    );
    count(
        "move_colliding, walking into a fence",
        one_move(
            &world,
            Vec3::new(8.5, 64., 7.6),
            Vec3::new(0., gravity, 0.2),
            true,
        ),
    );
    count(
        "move_colliding, walking into stairs from their side",
        one_move(
            &world,
            Vec3::new(10.65, 64., 2.5),
            Vec3::new(0.2, gravity, 0.),
            true,
        ),
    );

    // whole predicted ticks, as the `predict_step` bench runs them
    let walk = Inputs {
        walk: WalkDirection::Forward,
        ..Default::default()
    };
    let sprint_jump = Inputs {
        walk: WalkDirection::Forward,
        jump: true,
        sprint: true,
        ..Default::default()
    };
    let swim = Inputs {
        walk: WalkDirection::Forward,
        jump: true,
        ..Default::default()
    };
    count(
        "100 ticks walking",
        hundred_ticks(&world, Vec3::new(0.5, 64., -10.5), &walk),
    );
    count(
        "100 ticks sprint jumping",
        hundred_ticks(&world, Vec3::new(0.5, 64., -14.5), &sprint_jump),
    );
    count(
        "100 ticks swimming",
        hundred_ticks(&world, Vec3::new(0.5, 62., 42.5), &swim),
    );

    let names: Vec<&str> = counts.iter().map(|&(name, ..)| name).collect();
    let expected: Vec<&str> = AT_MOST.iter().map(|&(name, _)| name).collect();
    assert_eq!(names, expected);
    for (&(name, calls, _), &(_, at_most)) in counts.iter().zip(AT_MOST) {
        assert!(
            calls <= at_most,
            "{name}: {calls} allocations, at most {at_most}"
        );
    }
}

/// The most allocations each case may make: what it makes now that the walk
/// reads blocks through locked chunks, and gives full blocks and blocks' own
/// shapes as they are. A check that finds nothing to collide with makes
/// none. A move that collides makes the list of its colliders, and a shape
/// for a step up or for a block that isn't a full cube.
const AT_MOST: &[(&str, usize)] = &[
    ("any_block_collision, standing on the floor", 0),
    ("any_block_collision, in the floor", 0),
    ("any_block_collision, in a fence", 0),
    ("find_supporting_block, standing on the floor", 0),
    ("get_block_collisions, 4 full blocks", 6),
    ("VoxelShape::clip, hitting slab", 0),
    ("VoxelShape::clip, hitting stairs", 1),
    ("move_colliding, falling in the open", 0),
    ("move_colliding, walking on the floor", 0),
    (
        "move_colliding, walking on the floor over a chunk corner",
        0,
    ),
    ("move_colliding, stepping up a slab", 0),
    ("move_colliding, walking into a fence", 0),
    ("move_colliding, walking into stairs from their side", 0),
    ("100 ticks walking", 0),
    // 3 one-time allocations when entering sprint on tick 1; 0 per-tick
    // collision allocs
    ("100 ticks sprint jumping", 3),
    ("100 ticks swimming", 0),
];
