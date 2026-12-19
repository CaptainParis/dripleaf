//! Prediction on a snapshot compared with the step on the live world.
//!
//! The rule: a step that read nothing outside the snapshot
//! (`Snapshot::take_read_outside` is false) ends bit-equal to the live step,
//! whatever it probed and why. The tests cover:
//!
//! - Fast velocities (knockback onto a floor 19 below, into a wall 31 east, or
//!   to a ceiling 31 above). They read outside a 1-chunk snapshot but not
//!   outside the one `snapshot_for` sizes.
//! - What the tick itself adds (a movement speed of 8), and the sneak edge
//!   guard probing past the square (ground across a gap, a deep block in the
//!   next column). The flag catches these.
//! - Probes far above or below the feet (a deep block under the edge at a step
//!   height of 10, a block over lava for the jump-out check). They read the
//!   whole column of the copy and are equal.
//! - Random states on mixed terrain, which hold the rule on both boxes.

use std::sync::Arc;

use azalea_block::BlockState;
use azalea_core::position::{BlockPos, ChunkPos, Vec3};
use azalea_entity::{
    Attributes, MobEffectData, Physics, PlayerAbilities, Pose, dimensions::calculate_dimensions,
};
use azalea_physics::{
    client_movement::{ClientMovementState, WalkDirection},
    predict::{
        Inputs, NoEntityColliders, OwnedEnv, PhysState, SNAPSHOT_MAX_RADIUS, snapshot_for,
        state_bits, step,
    },
};
use azalea_registry::builtin::{BlockKind, EntityKind, MobEffect};
use azalea_world::{Chunk, ChunkStorage, World, snapshot::Snapshot};
use parking_lot::RwLock;

fn world() -> (World, Vec<Arc<RwLock<Chunk>>>) {
    let mut world = World::from(ChunkStorage::new(384, -64));
    let mut keep = Vec::new();
    for cx in -4..=4 {
        for cz in -4..=4 {
            keep.push(world.chunks.upsert(ChunkPos::new(cx, cz), Chunk::default()));
        }
    }
    let stone: BlockState = BlockKind::Stone.into();
    for x in -8..40 {
        for z in -8..8 {
            // the floor 19 below the feet, the ceiling 31 above the head (both
            // outside the feet's section and the one either side)
            world.chunks.set_block_state(BlockPos::new(x, 44, z), stone);
            world.chunks.set_block_state(BlockPos::new(x, 97, z), stone);
        }
    }
    // a low ceiling over x -8..-2 for the boosted jump (y 68: above the
    // band the guess copies around feet at y 45)
    for x in -8..-2 {
        for z in -8..8 {
            world.chunks.set_block_state(BlockPos::new(x, 68, z), stone);
        }
    }
    for y in 45..97 {
        for z in -8..8 {
            // the wall: x 32, two chunks east (outside the 3x3 columns)
            world.chunks.set_block_state(BlockPos::new(32, y, z), stone);
        }
    }
    (world, keep)
}

fn state(velocity: Vec3) -> PhysState {
    state_at(Vec3::new(0.5, 64., 0.5), velocity)
}

fn state_at(pos: Vec3, velocity: Vec3) -> PhysState {
    let dimensions = calculate_dimensions(EntityKind::Player, Pose::Standing);
    let mut physics = Physics::new(&dimensions, pos);
    physics.velocity = velocity;
    PhysState {
        position: pos,
        physics,
        look: Default::default(),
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
    }
}

fn stepped(world: &World, start: &PhysState, inputs: &Inputs, env: &OwnedEnv) -> PhysState {
    let mut s = start.clone();
    step(&mut s, inputs, &env.env(), world, &NoEntityColliders);
    s
}

fn env() -> OwnedEnv {
    OwnedEnv {
        abilities: PlayerAbilities::default(),
        enough_food_to_sprint: true,
        ..Default::default()
    }
}

/// Steps `start` on `snapshot` and on the live world. The rule: no read
/// outside means bit-equal. Returns (equal, read outside).
fn check(
    world: &World,
    snapshot: &Snapshot,
    start: &PhysState,
    inputs: &Inputs,
    env: &OwnedEnv,
    what: &str,
) -> (bool, bool) {
    snapshot.take_read_outside();
    let on_snapshot = state_bits(&stepped(&snapshot.world, start, inputs, env));
    let outside = snapshot.take_read_outside();
    let live = state_bits(&stepped(world, start, inputs, env));
    let equal = on_snapshot == live;
    assert!(
        outside || equal,
        "{what}: nothing read outside the snapshot, yet it differs\n  snapshot {on_snapshot}\n  live     {live}"
    );
    (equal, outside)
}

#[test]
fn a_fast_step_on_its_snapshot_equals_the_live_step() {
    let (world, _keep) = world();
    for (what, v) in [
        ("down onto the floor", Vec3::new(0., -25., 0.)),
        ("east into the wall", Vec3::new(35., 0., 0.)),
        ("up into the ceiling", Vec3::new(0., 35., 0.)),
    ] {
        let start = state(v);
        let i = Inputs::default();
        let small = world.snapshot(BlockPos::from(start.position), 0);
        let (equal, outside) = check(&world, &small, &start, &i, &env(), what);
        assert!(
            outside,
            "{what}: a 1-column copy is too small, and the flag says so"
        );
        let _ = equal;
        let sized = snapshot_for(&world, &start).expect("within the largest box");
        assert_eq!(
            check(&world, &sized, &start, &i, &env(), what),
            (true, false),
            "{what}"
        );
    }
}

/// The tick adds to the velocity before it moves: the guess from the
/// velocity is too small, and the flag catches it.
#[test]
fn additions_before_the_move_leave_the_guess_and_are_caught() {
    let (world, _keep) = world();
    // walking east at movement speed 8 towards the wall at x 32
    let mut fast = state_at(Vec3::new(15.5, 45., 0.5), Vec3::new(10., 0., 0.));
    fast.physics.set_on_ground(true);
    fast.attributes.movement_speed.base = 8.;
    let walk = Inputs {
        walk: WalkDirection::Forward,
        look: azalea_entity::LookDirection::new(-90., 0.),
        ..Default::default()
    };
    let snapshot = snapshot_for(&world, &fast).expect("a guess");
    let (equal, outside) = check(&world, &snapshot, &fast, &walk, &env(), "movement speed 8");
    assert!(
        !equal && outside,
        "movement speed 8: leaves the guess, caught"
    );
}

fn empty_world() -> (World, Vec<Arc<RwLock<Chunk>>>) {
    let mut world = World::from(ChunkStorage::new(384, -64));
    let mut keep = Vec::new();
    for cx in -5..=5 {
        for cz in -5..=5 {
            keep.push(world.chunks.upsert(ChunkPos::new(cx, cz), Chunk::default()));
        }
    }
    (world, keep)
}

fn fill(world: &World, xs: std::ops::RangeInclusive<i32>, y: i32, block: BlockKind) {
    let block: BlockState = block.into();
    for z in 0..16 {
        for x in xs.clone() {
            world.chunks.set_block_state(BlockPos::new(x, y, z), block);
        }
    }
}

/// The reads that are tests rather than moves. The sneak edge guard probes
/// ground at the full intended move and down to the step height. The fluid
/// jump-out check probes above the stored start box.
///
/// A probe past the copied square is caught. A probe far above or below the
/// feet but inside the square reads the whole column of the copy, and the
/// steps are equal and unflagged. This is the regression test for copying
/// whole columns: a copy that kept only a band of sections around the feet,
/// without flagging what it left out, differs there unflagged and fails
/// `check`.
#[test]
fn probes_past_the_move_are_caught() {
    let sneak = Inputs {
        sneak: true,
        ..Default::default()
    };
    let on_ground = |pos: Vec3, v: Vec3| {
        let mut s = state_at(pos, v);
        s.physics.set_on_ground(true);
        s
    };
    // (equal, read outside) per copy
    const DIFFERS: (bool, bool) = (false, true);
    const EQUAL: (bool, bool) = (true, false);
    let run = |what: &str, world: &World, start: &PhysState, inputs: &Inputs, r: u32| {
        let snapshot = world.snapshot(BlockPos::from(start.position), r);
        check(
            world,
            &snapshot,
            start,
            inputs,
            &env(),
            &format!("{what}, radius {r}"),
        )
    };
    let run_sized = |what: &str, world: &World, start: &PhysState, inputs: &Inputs| {
        let snapshot = snapshot_for(world, start).expect("a guess");
        check(
            world,
            &snapshot,
            start,
            inputs,
            &env(),
            &format!("{what}, snapshot_for"),
        )
    };

    // A: sneaking on a platform x 0..11, thrown east at 30 a tick; ground
    // again at x 33..60, past a 1- and a 3-column copy. Live: the guard's
    // first probe finds that ground and the player flies across; on the
    // copy, empty ground reads as a drop and the guard backs off.
    {
        let (world, _keep) = empty_world();
        fill(&world, 0..=11, 63, BlockKind::Stone);
        fill(&world, 33..=60, 63, BlockKind::Stone);
        let a = on_ground(Vec3::new(5.5, 64., 8.5), Vec3::new(30., 0., 0.));
        let what = "A, sneak edge, thrown across";
        assert_eq!(run(what, &world, &a, &sneak, 0), DIFFERS, "{what}");
        assert_eq!(run(what, &world, &a, &sneak, 1), DIFFERS, "{what}");
        assert_eq!(run(what, &world, &a, &sneak, 2), EQUAL, "{what}");
        assert_eq!(run_sized(what, &world, &a, &sneak), EQUAL, "{what}");
    }
    // A2: the same through `snapshot_for`'s guess: walking east at v 10
    // (radius 1) with a movement speed of 30 off a platform x -2..4,
    // ground again at x 32..70.
    {
        let (world, _keep) = empty_world();
        fill(&world, -2..=4, 63, BlockKind::Stone);
        fill(&world, 32..=70, 63, BlockKind::Stone);
        let mut a2 = on_ground(Vec3::new(0.5, 64., 8.5), Vec3::new(10., 0., 0.));
        a2.attributes.movement_speed.base = 30.;
        let walk = Inputs {
            sneak: true,
            walk: WalkDirection::Forward,
            look: azalea_entity::LookDirection::new(-90., 0.),
            ..Default::default()
        };
        let what = "A2, sneak edge, movement speed 30";
        assert_eq!(run(what, &world, &a2, &walk, 0), DIFFERS, "{what}");
        assert_eq!(run(what, &world, &a2, &walk, 1), DIFFERS, "{what}");
        assert_eq!(run_sized(what, &world, &a2, &walk), DIFFERS, "{what}");
        assert_eq!(run(what, &world, &a2, &walk, 2), EQUAL, "{what}");
    }
    // C: sneaking at the edge of a platform x 0..5 (feet at x 5.5), v 1
    // east, a step height of 20; a block 17 below the platform's top under
    // x 6..8, far outside the feet's section. Live and on a 1-column copy
    // the guard's probe reaches it, so the player is not held at the edge.
    {
        let (world, _keep) = empty_world();
        fill(&world, 0..=5, 63, BlockKind::Stone);
        // step height 10 is vanilla's maximum, since the attribute is clamped
        // to its range. The deep block is 8 under the feet.
        fill(&world, 6..=8, 55, BlockKind::Stone);
        let mut c = on_ground(Vec3::new(5.5, 64., 8.5), Vec3::new(1., 0., 0.));
        c.attributes.step_height.base = 10.;
        let what = "C, sneak edge, step height 10 over a deep block";
        assert_eq!(run(what, &world, &c, &sneak, 0), EQUAL, "{what}");
        assert_eq!(run_sized(what, &world, &c, &sneak), EQUAL, "{what}");
        // the same deep block is what holds the guard: without it the
        // player stays on the platform
        let mut held = c.clone();
        step(&mut held, &sneak, &env().env(), &world, &NoEntityColliders);
        fill(&world, 6..=8, 55, BlockKind::Air);
        let mut backed = c.clone();
        step(
            &mut backed,
            &sneak,
            &env().env(),
            &world,
            &NoEntityColliders,
        );
        assert!(
            held.position.x > backed.position.x,
            "{what}: the deep block decides ({} against {})",
            held.position.x,
            backed.position.x
        );
    }
    // C at a chunk border: the platform runs to x 15 (feet at x 15.5), the
    // deep block is in the next column (x 16..18). A 1-column copy has no
    // ground there and the probe reads outside it: caught.
    {
        let (world, _keep) = empty_world();
        fill(&world, 0..=15, 63, BlockKind::Stone);
        fill(&world, 16..=18, 55, BlockKind::Stone);
        let mut c = on_ground(Vec3::new(15.5, 64., 8.5), Vec3::new(1., 0., 0.));
        c.attributes.step_height.base = 10.;
        let what = "C at a chunk border";
        assert_eq!(run(what, &world, &c, &sneak, 0), DIFFERS, "{what}");
        assert_eq!(run(what, &world, &c, &sneak, 1), EQUAL, "{what}");
        assert_eq!(run_sized(what, &world, &c, &sneak), EQUAL, "{what}");
    }
    // B: in two lava blocks at (8.5, 95.5, 8.5), falling at 29 into a wall
    // at x 10; the jump-out check's box (the box after the move, put back at
    // the start height and moved by the new velocity plus 0.6, as vanilla's
    // `isFree`) reaches the blocks at y 81..=83, fifteen above the feet
    // after the fall. Equal on a 1-column copy.
    {
        let (world, _keep) = empty_world();
        let lava: BlockState = BlockKind::Lava.into();
        let stone: BlockState = BlockKind::Stone.into();
        world.chunks.set_block_state(BlockPos::new(8, 95, 8), lava);
        world.chunks.set_block_state(BlockPos::new(8, 96, 8), lava);
        for y in 60..=100 {
            for z in 0..16 {
                world.chunks.set_block_state(BlockPos::new(10, y, z), stone);
            }
        }
        let above = |block: BlockState| {
            for y in 81..=83 {
                world.chunks.set_block_state(BlockPos::new(9, y, 8), block);
            }
        };
        above(stone);
        let b = state_at(Vec3::new(8.5, 95.5, 8.5), Vec3::new(2., -29., 0.));
        let none = Inputs::default();
        let what = "B, lava jump-out under a block";
        assert_eq!(run(what, &world, &b, &none, 0), EQUAL, "{what}");
        assert_eq!(run_sized(what, &world, &b, &none), EQUAL, "{what}");
        // the block above decides the jump-out
        let mut under = b.clone();
        step(&mut under, &none, &env().env(), &world, &NoEntityColliders);
        above(BlockState::AIR);
        let mut open = b.clone();
        step(&mut open, &none, &env().env(), &world, &NoEntityColliders);
        assert_eq!(open.physics.velocity.y, 0.3, "{what}: free, so out");
        assert_ne!(
            state_bits(&under),
            state_bits(&open),
            "{what}: the blocks above the feet decide"
        );
    }
}

/// Platforms, gaps, water, lava, slabs, cobweb and ladders, and random
/// states (velocities to 50 a tick, Jump Boost, speeds, step heights to 25,
/// sneaking, gliding) and inputs: the rule holds on a 1-column copy, a
/// 3x3 copy and the copy `snapshot_for` sizes.
#[test]
fn whenever_nothing_was_read_outside_the_steps_are_equal() {
    let mut world = World::from(ChunkStorage::new(384, -64));
    let mut keep = Vec::new();
    for cx in -6..=6 {
        for cz in -6..=6 {
            keep.push(world.chunks.upsert(ChunkPos::new(cx, cz), Chunk::default()));
        }
    }
    let kinds: [BlockState; 10] = [
        BlockKind::Stone.into(),
        BlockKind::Air.into(),
        BlockKind::Air.into(),
        BlockKind::Air.into(),
        BlockKind::Air.into(),
        BlockKind::Water.into(),
        BlockKind::Lava.into(),
        BlockKind::SmoothStoneSlab.into(),
        BlockKind::Cobweb.into(),
        BlockKind::Ladder.into(),
    ];
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut rnd = move || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as u32
    };
    for x in -48..48 {
        for z in -48..48 {
            // platforms: layers with holes, so ground lies past any copy
            for y in 30..100 {
                let layer = y % 6 == 0;
                let k = if layer && rnd() % 4 != 0 {
                    kinds[0]
                } else {
                    kinds[(rnd() % 10) as usize]
                };
                if !k.is_air() && (layer || rnd() % 3 == 0) {
                    world.chunks.set_block_state(BlockPos::new(x, y, z), k);
                }
            }
        }
    }
    let unit = |r: u32| (r % 20001) as f64 / 10000. - 1.;
    let (mut equal_n, mut outside_n) = (0, 0);
    for case in 0..1500 {
        let scale = [0.3, 1., 4., 20., 50.][(rnd() % 5) as usize];
        let v = Vec3::new(
            unit(rnd()) * scale,
            unit(rnd()) * scale,
            unit(rnd()) * scale,
        );
        let pos = Vec3::new(
            unit(rnd()) * 24.,
            66. + unit(rnd()) * 24.,
            unit(rnd()) * 24.,
        );
        let mut start = state_at(pos, v);
        start.physics.set_on_ground(rnd() % 2 == 0);
        start.fall_flying = rnd() % 5 == 0;
        let sneak = rnd() % 2 == 0;
        start.crouching = sneak && rnd() % 2 == 0;
        start.movement.trying_to_crouch = start.crouching;
        start.attributes.movement_speed.base = [0.1, 0.1, 1., 8.][(rnd() % 4) as usize];
        start.attributes.step_height.base = [0.6, 0.6, 1., 5., 25.][(rnd() % 5) as usize];
        let mut e = env();
        if rnd() % 3 == 0 {
            e.effects.insert(
                MobEffect::JumpBoost,
                MobEffectData {
                    amplifier: (rnd() % 256) as i32,
                    duration: 100,
                    flags: Default::default(),
                },
            );
        }
        e.has_glider = true;
        let inputs = Inputs {
            walk: [
                WalkDirection::None,
                WalkDirection::Forward,
                WalkDirection::BackwardLeft,
            ][(rnd() % 3) as usize],
            jump: rnd() % 2 == 0,
            sneak,
            sprint: rnd() % 2 == 0,
            look: azalea_entity::LookDirection::new(
                unit(rnd()) as f32 * 180.,
                unit(rnd()) as f32 * 90.,
            ),
        };
        let what = format!("case {case}");
        for r in [0, 1] {
            let snapshot = world.snapshot(BlockPos::from(start.position), r);
            let (equal, outside) = check(&world, &snapshot, &start, &inputs, &e, &what);
            equal_n += (equal && !outside) as u32;
            outside_n += outside as u32;
        }
        if let Some(sized) = snapshot_for(&world, &start) {
            let (equal, outside) = check(&world, &sized, &start, &inputs, &e, &what);
            equal_n += (equal && !outside) as u32;
            outside_n += outside as u32;
        }
    }
    assert!(
        equal_n > 2000 && outside_n > 100,
        "inside and equal {equal_n}, read outside {outside_n}"
    );
}

#[test]
fn too_fast_or_not_finite_has_no_snapshot() {
    let (world, _keep) = world();
    let reach = 16. * SNAPSHOT_MAX_RADIUS as f64;
    assert!(snapshot_for(&world, &state(Vec3::new(reach - 7., -500., 0.))).is_some());
    assert!(snapshot_for(&world, &state(Vec3::new(reach, 0., 0.))).is_none());
    assert!(snapshot_for(&world, &state(Vec3::new(0., f64::NAN, 0.))).is_none());
    let mut far = state(Vec3::ZERO);
    far.position.x = f64::INFINITY;
    assert!(snapshot_for(&world, &far).is_none());
}
