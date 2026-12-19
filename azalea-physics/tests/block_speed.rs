//! Block speed factors and stuck multipliers, as vanilla's `Entity.move`
//! applies them.
//!
//! The expected values come from vanilla's constants.

use std::sync::Arc;

use azalea_block::BlockState;
use azalea_core::position::{BlockPos, ChunkPos, Vec3};
use azalea_entity::{
    Attributes, MobEffectData, Physics, PlayerAbilities, Pose, dimensions::calculate_dimensions,
};
use azalea_physics::{
    client_movement::ClientMovementState,
    predict::{Inputs, NoEntityColliders, OwnedEnv, PhysState, step},
};
use azalea_registry::builtin::{BlockKind, EntityKind, MobEffect};
use azalea_world::{Chunk, ChunkStorage, World};
use parking_lot::RwLock;

fn world(floor: &[(i32, BlockKind)]) -> (World, Vec<Arc<RwLock<Chunk>>>) {
    let mut world = World::from(ChunkStorage::new(384, -64));
    let mut keep = Vec::new();
    for cx in -2..=2 {
        for cz in -2..=2 {
            keep.push(world.chunks.upsert(ChunkPos::new(cx, cz), Chunk::default()));
        }
    }
    for &(y, kind) in floor {
        let b: BlockState = kind.into();
        for x in -8..24 {
            for z in -8..8 {
                world.chunks.set_block_state(BlockPos::new(x, y, z), b);
            }
        }
    }
    (world, keep)
}

fn state(pos: Vec3, velocity: Vec3, on_ground: bool) -> PhysState {
    let dimensions = calculate_dimensions(EntityKind::Player, Pose::Standing);
    let mut physics = Physics::new(&dimensions, pos);
    physics.velocity = velocity;
    physics.set_on_ground(on_ground);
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

fn env() -> OwnedEnv {
    OwnedEnv {
        abilities: PlayerAbilities::default(),
        enough_food_to_sprint: true,
        ..Default::default()
    }
}

fn stepped(world: &World, s: PhysState) -> PhysState {
    stepped_with(world, s, &Inputs::default(), &env())
}

fn stepped_with(world: &World, mut s: PhysState, inputs: &Inputs, env: &OwnedEnv) -> PhysState {
    step(&mut s, inputs, &env.env(), world, &NoEntityColliders);
    s
}

/// Sliding east on soul sand: velocity after the move is 0.4 times stone's.
#[test]
fn soul_sand_scales_the_velocity_after_the_move() {
    let (stone, _k1) = world(&[(63, BlockKind::Stone)]);
    let (sand, _k2) = world(&[(63, BlockKind::SoulSand)]);
    let v = Vec3::new(0.2, -0.0784000015258789, 0.);
    // soul sand is 14/16 high
    let on_stone = stepped(&stone, state(Vec3::new(0.5, 64., 0.5), v, true));
    let on_sand = stepped(&sand, state(Vec3::new(0.5, 63.875, 0.5), v, true));
    assert!(on_stone.physics.on_ground() && on_sand.physics.on_ground());
    assert_eq!(on_sand.position.x, on_stone.position.x);
    let friction = 0.6f32 * 0.91;
    let moved = 0.2;
    assert_eq!(on_stone.physics.velocity.x, moved * friction as f64);
    assert_eq!(
        on_sand.physics.velocity.x,
        moved * 0.4f32 as f64 * friction as f64
    );
    // movement_efficiency 1 ignores the factor
    let mut efficient = state(Vec3::new(0.5, 63.875, 0.5), v, true);
    efficient.attributes.movement_efficiency.base = 1.;
    let efficient = stepped(&sand, efficient);
    assert_eq!(efficient.physics.velocity.x, on_stone.physics.velocity.x);
}

/// The block 0.500001 below the feet decides when the feet block has no factor.
#[test]
fn the_block_below_is_0_500001_down() {
    let (w, _k) = world(&[(62, BlockKind::SoulSand), (63, BlockKind::SmoothStoneSlab)]);
    let v = Vec3::new(0.2, -0.0784000015258789, 0.);
    let s = stepped(&w, state(Vec3::new(0.5, 63.5, 0.5), v, true));
    assert!(s.physics.on_ground());
    assert_eq!(
        s.physics.velocity.x,
        0.2 * 0.4f32 as f64 * (0.6f32 * 0.91) as f64
    );
}

/// In a cobweb the next move is scaled, from a zero velocity.
#[test]
fn cobweb_scales_the_next_move_once() {
    let (w, _k) = world(&[]);
    w.chunks
        .set_block_state(BlockPos::new(0, 70, 0), BlockKind::Cobweb.into());
    let mut start = state(Vec3::new(0.5, 70.2, 0.5), Vec3::new(0.1, -0.5, 0.05), false);
    start.physics.fall_distance = 12.;
    let first = stepped(&w, start);
    assert_eq!(
        first.physics.stuck_speed_multiplier,
        Vec3::new(0.25, 0.05f32 as f64, 0.25)
    );
    assert_eq!(first.physics.fall_distance, 0.);
    // the same tick without the multiplier, in open air
    let (air, _k2) = world(&[]);
    let mut free = first.clone();
    free.physics.stuck_speed_multiplier = Vec3::ZERO;
    let free = stepped(&air, free);
    let second = stepped(&w, first.clone());
    let d = second.position - first.position;
    let d_free = free.position - first.position;
    // (to the rounding of position minus position)
    let near = |a: f64, b: f64| (a - b).abs() < 1e-12;
    assert!(near(d.x, d_free.x * 0.25), "{d:?} {d_free:?}");
    assert!(near(d.z, d_free.z * 0.25), "{d:?} {d_free:?}");
    assert!(near(d.y, d_free.y * 0.05f32 as f64), "{d:?} {d_free:?}");
    assert!(d_free.x.abs() > 0.01 && d_free.y.abs() > 0.01);
    // the velocity was zeroed before the move: only gravity and drag remain
    assert_eq!(second.physics.velocity.x, 0.);
    assert_eq!(second.physics.velocity.z, 0.);
    // still inside: stuck again for the next tick
    assert_eq!(
        second.physics.stuck_speed_multiplier,
        Vec3::new(0.25, 0.05f32 as f64, 0.25)
    );
    // out of the web, a tick moves freely and clears nothing more
    let mut out = second.clone();
    out.position = Vec3::new(5.5, 70.2, 0.5);
    out.physics.bounding_box = out.dimensions.make_bounding_box(out.position);
    out.physics.old_position = out.position;
    let out = stepped(&w, out);
    let out = stepped(&w, out);
    assert_eq!(out.physics.stuck_speed_multiplier, Vec3::ZERO);
}

/// Supporting block's column decides, not the feet's (vanilla trace).
#[test]
fn the_supporting_block_decides_not_the_feet_column() {
    let (w, _k) = world(&[(63, BlockKind::Stone)]);
    let sand: BlockState = BlockKind::SoulSand.into();
    for x in -8..24 {
        for z in 3..8 {
            w.chunks.set_block_state(BlockPos::new(x, 63, z), sand);
        }
    }
    let v = Vec3::new(0., -0.0784000015258789, 0.1);
    // a first tick on the ground sets the supporting block (the stone at z 2)
    let s = stepped(&w, state(Vec3::new(0.5, 64., 3.1), v, true));
    assert!(s.physics.on_ground());
    assert_eq!(
        s.physics.main_supporting_block_pos,
        Some(BlockPos::new(0, 63, 2))
    );
    let next = stepped(&w, s.clone());
    // stone's friction and no factor, though the feet are over soul sand
    let moved = s.physics.velocity.z;
    assert!(next.position.z > 3.2 && next.position.z < 3.3);
    assert_eq!(next.physics.velocity.z, moved * (0.6f32 * 0.91) as f64);
}

/// Nearest centre supports; ties go to the greater.
#[test]
fn the_nearest_block_supports_and_ties_go_to_the_greater() {
    let (w, _k) = world(&[(63, BlockKind::Stone)]);
    let ice: BlockState = BlockKind::Ice.into();
    for z in -8..8 {
        w.chunks.set_block_state(BlockPos::new(0, 63, z), ice);
    }
    let support = |x: f64, z: f64| {
        let s = stepped(
            &w,
            state(
                Vec3::new(x, 64., z),
                Vec3::new(0., -0.0784000015258789, 0.),
                true,
            ),
        );
        assert!(s.physics.on_ground());
        s.physics.main_supporting_block_pos
    };
    assert_eq!(support(0.9, 0.5), Some(BlockPos::new(0, 63, 0)));
    assert_eq!(support(1.1, 0.5), Some(BlockPos::new(1, 63, 0)));
    // x 1.0: both centres 0.5 away; x decides (1 > 0)
    assert_eq!(support(1.0, 0.5), Some(BlockPos::new(1, 63, 0)));
    // z 1.0 at x 0.5: (0, 63, 0) and (0, 63, 1) tie; z decides
    assert_eq!(support(0.5, 1.0), Some(BlockPos::new(0, 63, 1)));
    // the ice's friction while it supports (0.98 * 0.91), stone's otherwise
    let slide = |x: f64| {
        let v = Vec3::new(0., -0.0784000015258789, 0.1);
        stepped(&w, stepped(&w, state(Vec3::new(x, 64., -4.5), v, true)))
            .physics
            .velocity
            .z
    };
    assert!(slide(0.9) > slide(1.1) * 1.5);
}

/// Speed factor is 1 flying or gliding; flying not stuck in cobweb.
#[test]
fn flying_or_gliding_ignores_soul_sand_and_cobweb() {
    let (stone, _k1) = world(&[(63, BlockKind::Stone)]);
    let (sand, _k2) = world(&[(63, BlockKind::SoulSand)]);
    let v = Vec3::new(0.2, 0., 0.);
    let mut flying_env = env();
    flying_env.abilities.flying = true;
    let fly = |w: &World, y: f64| {
        let mut s = state(Vec3::new(0.5, y, 0.5), v, false);
        step(
            &mut s,
            &Inputs::default(),
            &flying_env.env(),
            w,
            &NoEntityColliders,
        );
        s.physics.velocity.x
    };
    assert_eq!(fly(&sand, 64.2), fly(&stone, 64.2));
    let glide = |w: &World| {
        let mut s = state(Vec3::new(0.5, 64.2, 0.5), Vec3::new(0.5, -0.1, 0.), false);
        s.fall_flying = true;
        let mut e = env();
        e.has_glider = true;
        step(&mut s, &Inputs::default(), &e.env(), w, &NoEntityColliders);
        s.physics.velocity.x
    };
    assert_eq!(glide(&sand), glide(&stone));
    let (web, _k3) = world(&[]);
    web.chunks
        .set_block_state(BlockPos::new(0, 70, 0), BlockKind::Cobweb.into());
    let mut s = state(Vec3::new(0.5, 70.2, 0.5), Vec3::new(0.1, 0., 0.), false);
    step(
        &mut s,
        &Inputs::default(),
        &flying_env.env(),
        &web,
        &NoEntityColliders,
    );
    assert_eq!(s.physics.stuck_speed_multiplier, Vec3::ZERO);
}

/// Honey has soul sand's speed factor (0.4), applied after the move.
#[test]
fn honey_scales_the_velocity_after_the_move() {
    let (w, _k) = world(&[(63, BlockKind::HoneyBlock)]);
    let v = Vec3::new(0.2, -0.0784000015258789, 0.);
    let s = stepped(&w, state(Vec3::new(0.5, 64., 0.5), v, true));
    assert!(s.physics.on_ground());
    assert_eq!(
        s.physics.velocity.x,
        0.2 * 0.4f32 as f64 * (0.6f32 * 0.91) as f64
    );
}

/// Jumping on honey: 0.42 * 0.5; the feet block's factor wins.
#[test]
fn honey_halves_the_jump() {
    let jump_y = |w: &World, y: f64| {
        let s = state(
            Vec3::new(0.5, y, 0.5),
            Vec3::new(0., -0.0784000015258789, 0.),
            true,
        );
        stepped_with(
            w,
            s,
            &Inputs {
                jump: true,
                ..Default::default()
            },
            &env(),
        )
        .physics
        .velocity
        .y
    };
    let after = |jump_power: f32| (jump_power as f64 - 0.08) * 0.9800000190734863;
    let (stone, _k1) = world(&[(63, BlockKind::Stone)]);
    let (honey, _k2) = world(&[(63, BlockKind::HoneyBlock)]);
    assert_eq!(jump_y(&stone, 64.), after(0.42f32));
    assert_eq!(jump_y(&honey, 64.), after(0.42f32 * 0.5f32));
    // feet in honey over stone: the feet block decides (seen before the
    // move into the honey cell is resolved, so `jump_from_ground` directly)
    let (feet_honey, _k3) = world(&[(63, BlockKind::Stone), (64, BlockKind::HoneyBlock)]);
    let mut physics = Physics::new(
        &calculate_dimensions(EntityKind::Player, Pose::Standing),
        Vec3::new(0.5, 64., 0.5),
    );
    physics.velocity = Vec3::new(0., -0.0784000015258789, 0.);
    azalea_physics::jump_from_ground(
        &mut physics,
        azalea_entity::Position::new(Vec3::new(0.5, 64., 0.5)),
        Default::default(),
        azalea_entity::metadata::Sprinting(false),
        &feet_honey,
        &azalea_entity::ActiveEffects::default(),
        &Attributes::new(EntityKind::Player),
    );
    assert_eq!(physics.velocity.y, (0.42f32 * 0.5f32) as f64);
}

fn honey_wall(w: &World) {
    for y in 60..=76 {
        w.chunks
            .set_block_state(BlockPos::new(2, y, 0), BlockKind::HoneyBlock.into());
        w.chunks
            .set_block_state(BlockPos::new(2, y, 1), BlockKind::HoneyBlock.into());
    }
}

/// Sliding down a honey side faster than -0.13 scales the horizontal velocity.
#[test]
fn honey_slide_scales_a_fast_fall() {
    let (w, _k) = world(&[]);
    honey_wall(&w);
    let mut start = state(Vec3::new(1.7, 70.2, 0.5), Vec3::new(0.3, -1.0, 0.4), false);
    start.physics.fall_distance = 5.;
    let s = stepped(&w, start);
    assert_eq!(s.physics.velocity.y, (-0.05 - 0.08) * 0.9800000190734863);
    let expected_z = 0.4 * 0.91f32 as f64 * 0.05;
    assert!(
        (s.physics.velocity.z - expected_z).abs() < 1e-12,
        "{:?} {expected_z:?}",
        s.physics.velocity
    );
    assert_eq!(s.physics.velocity.x, 0.);
    assert_eq!(s.physics.fall_distance, 0.);
}

/// Sliding slower than -0.13 keeps the horizontal velocity.
#[test]
fn honey_slide_keeps_a_slow_falls_horizontal_velocity() {
    let (w, _k) = world(&[]);
    honey_wall(&w);
    let mut start = state(Vec3::new(1.7, 70.05, 0.5), Vec3::new(0.3, -0.1, 1.2), false);
    start.physics.fall_distance = 5.;
    let s = stepped(&w, start);
    assert_eq!(s.physics.velocity.y, (-0.05 - 0.08) * 0.9800000190734863);
    assert_eq!(s.physics.velocity.z, 1.2 * 0.91f32 as f64);
    assert_eq!(s.physics.fall_distance, 0.);
}

/// dy -0.05 next to honey does not slide: it reconstructs to above -0.08.
#[test]
fn honey_does_not_slide_a_slow_fall() {
    let (w, _k) = world(&[]);
    honey_wall(&w);
    let mut start = state(
        Vec3::new(1.7, 70.05, 0.5),
        Vec3::new(0.3, -0.05, 1.2),
        false,
    );
    start.physics.fall_distance = 5.;
    let s = stepped(&w, start);
    assert_eq!(s.physics.velocity.y, (-0.05 - 0.08) * 0.9800000190734863);
    assert_eq!(s.physics.velocity.z, 1.2 * 0.91f32 as f64);
    assert!(s.physics.fall_distance > 5. && s.physics.fall_distance < 5.1);
}

/// In a sweet berry bush: stuck by (0.8, 0.75, 0.8) from the next tick.
#[test]
fn sweet_berry_bush_sets_the_stuck_multiplier() {
    let (w, _k) = world(&[]);
    w.chunks
        .set_block_state(BlockPos::new(0, 70, 0), BlockKind::SweetBerryBush.into());
    let mut start = state(Vec3::new(0.5, 70.2, 0.5), Vec3::new(0.1, -0.5, 0.05), false);
    start.physics.fall_distance = 12.;
    let first = stepped(&w, start);
    assert_eq!(
        first.physics.stuck_speed_multiplier,
        Vec3::new(0.8f32 as f64, 0.75, 0.8f32 as f64)
    );
    assert_eq!(first.physics.fall_distance, 0.);
    let (air, _k2) = world(&[]);
    let mut free_start = first.clone();
    free_start.physics.stuck_speed_multiplier = Vec3::ZERO;
    let free = stepped(&air, free_start);
    let second = stepped(&w, first.clone());
    let moved = second.position - first.position;
    let free_moved = free.position - first.position;
    let near = |a: f64, b: f64| (a - b).abs() < 1e-12;
    assert!(
        near(moved.x, free_moved.x * 0.8f32 as f64),
        "{moved:?} {free_moved:?}"
    );
    assert!(
        near(moved.z, free_moved.z * 0.8f32 as f64),
        "{moved:?} {free_moved:?}"
    );
    assert!(
        near(moved.y, free_moved.y * 0.75),
        "{moved:?} {free_moved:?}"
    );
    assert!(free_moved.x.abs() > 0.01 && free_moved.y.abs() > 0.01);
    assert_eq!(second.physics.velocity.x, 0.);
    assert_eq!(second.physics.velocity.z, 0.);
}

/// Weaving raises the cobweb multiplier to (0.5, 0.25, 0.5).
#[test]
fn weaving_raises_the_cobweb_stuck_multiplier() {
    let (w, _k) = world(&[]);
    w.chunks
        .set_block_state(BlockPos::new(0, 70, 0), BlockKind::Cobweb.into());
    let mut weaving = env();
    weaving
        .effects
        .insert(MobEffect::Weaving, MobEffectData::default());
    let mut start = state(Vec3::new(0.5, 70.2, 0.5), Vec3::new(0.1, -0.5, 0.05), false);
    start.physics.fall_distance = 12.;
    let s = stepped_with(&w, start, &Inputs::default(), &weaving);
    assert_eq!(s.physics.stuck_speed_multiplier, Vec3::new(0.5, 0.25, 0.5));
    assert_eq!(s.physics.fall_distance, 0.);
}

fn boots_env() -> OwnedEnv {
    let mut e = env();
    e.leather_boots = true;
    e
}

/// Powder snow without boots: no collision, stuck by (0.9, 1.5, 0.9).
#[test]
fn powder_snow_sinks_without_boots() {
    let (w, _k) = world(&[(63, BlockKind::PowderSnow)]);
    let mut start = state(Vec3::new(0.5, 64.2, 0.5), Vec3::new(0., -0.5, 0.), false);
    start.physics.fall_distance = 2.;
    let s = stepped(&w, start);
    assert!(!s.physics.on_ground());
    assert!(s.position.y < 64., "{s:?}");
    assert_eq!(
        s.physics.stuck_speed_multiplier,
        Vec3::new(0.9f32 as f64, 1.5, 0.9f32 as f64)
    );
    assert_eq!(s.physics.fall_distance, 0.);
}

/// Powder snow with leather boots, not sneaking: a full block to stand on.
#[test]
fn boots_stand_on_powder_snow() {
    let (w, _k) = world(&[(63, BlockKind::PowderSnow)]);
    let start = state(Vec3::new(0.5, 64.2, 0.5), Vec3::new(0., -0.5, 0.), false);
    let s = stepped_with(&w, start, &Inputs::default(), &boots_env());
    assert!(s.physics.on_ground());
    assert_eq!(s.position.y, 64.);
    assert_eq!(s.physics.stuck_speed_multiplier, Vec3::ZERO);
    assert_eq!(
        s.physics.main_supporting_block_pos,
        Some(BlockPos::new(0, 63, 0))
    );
}

/// Powder snow with leather boots while sneaking: the shape is empty.
#[test]
fn boots_sneaking_sink_in_powder_snow() {
    let (w, _k) = world(&[(63, BlockKind::PowderSnow)]);
    let start = state(Vec3::new(0.5, 64.2, 0.5), Vec3::new(0., -0.5, 0.), false);
    let s = stepped_with(
        &w,
        start,
        &Inputs {
            sneak: true,
            ..Default::default()
        },
        &boots_env(),
    );
    assert!(!s.physics.on_ground());
    assert!(s.position.y < 64., "{s:?}");
    assert_eq!(
        s.physics.stuck_speed_multiplier,
        Vec3::new(0.9f32 as f64, 1.5, 0.9f32 as f64)
    );
}

/// Falling far into powder snow: the shape is the 0.9-high falling shape.
#[test]
fn a_long_fall_lands_on_powder_snow() {
    let (w, _k) = world(&[(63, BlockKind::PowderSnow)]);
    let mut start = state(Vec3::new(0.5, 64.6, 0.5), Vec3::new(0., -1.0, 0.), false);
    start.physics.fall_distance = 3.;
    let s = stepped(&w, start);
    assert!(s.physics.on_ground());
    assert_eq!(s.position.y, 63. + 0.9f32 as f64);
    assert_eq!(
        s.physics.stuck_speed_multiplier,
        Vec3::new(0.9f32 as f64, 1.5, 0.9f32 as f64)
    );
}

/// Feet in powder snow against a wall: boots climb, else not.
#[test]
fn boots_climb_in_powder_snow() {
    let (w, _k) = world(&[]);
    w.chunks
        .set_block_state(BlockPos::new(1, 70, 0), BlockKind::PowderSnow.into());
    w.chunks
        .set_block_state(BlockPos::new(2, 70, 0), BlockKind::Stone.into());
    let climb = |e: &OwnedEnv| {
        let start = state(Vec3::new(1.7, 70.8, 0.5), Vec3::new(0.3, -0.5, 0.), false);
        stepped_with(&w, start, &Inputs::default(), e)
            .physics
            .velocity
            .y
    };
    assert_eq!(climb(&boots_env()), (0.2 - 0.08) * 0.9800000190734863);
    assert_eq!(climb(&env()), (-0.5 - 0.08) * 0.9800000190734863);
}

/// Flying in a berry bush or powder snow is not stuck.
#[test]
fn flying_is_not_stuck_in_bush_or_powder_snow() {
    let mut flying_env = env();
    flying_env.abilities.flying = true;
    let (bush, _k1) = world(&[]);
    bush.chunks
        .set_block_state(BlockPos::new(0, 70, 0), BlockKind::SweetBerryBush.into());
    let in_bush = state(Vec3::new(0.5, 70.2, 0.5), Vec3::new(0.1, -0.5, 0.05), false);
    let s = stepped_with(&bush, in_bush, &Inputs::default(), &flying_env);
    assert_eq!(s.physics.stuck_speed_multiplier, Vec3::ZERO);
    let (snow, _k2) = world(&[(63, BlockKind::PowderSnow)]);
    let in_snow = state(Vec3::new(0.5, 64.2, 0.5), Vec3::new(0., -0.5, 0.), false);
    let s = stepped_with(&snow, in_snow, &Inputs::default(), &flying_env);
    assert_eq!(s.physics.stuck_speed_multiplier, Vec3::ZERO);
}
