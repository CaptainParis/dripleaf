//! A hostile server can send a finite velocity far beyond anything vanilla
//! produces, for example as explosion knockback or a teleport delta (both are
//! doubles). One step then collided over a swept box of that length, which took
//! 27 to 38 ms per step at 1e5 blocks a tick.
//!
//! A move is now at most `MAX_MOVE_PER_TICK` long. Moves within that bound are
//! unchanged, and a non-finite component means no move.

use std::sync::Arc;

use azalea_block::BlockState;
use azalea_core::position::{BlockPos, ChunkPos, Vec3};
use azalea_entity::{Attributes, Physics, PlayerAbilities, Pose, dimensions::calculate_dimensions};
use azalea_physics::{
    client_movement::ClientMovementState,
    collision::MAX_MOVE_PER_TICK,
    predict::{Inputs, NoEntityColliders, OwnedEnv, PhysState, step},
};
use azalea_registry::builtin::{BlockKind, EntityKind};
use azalea_world::{Chunk, ChunkStorage, World};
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
    for x in -64..64 {
        for z in -64..64 {
            world.chunks.set_block_state(BlockPos::new(x, 63, z), stone);
        }
    }
    (world, keep)
}

fn stepped(world: &World, velocity: Vec3) -> PhysState {
    let pos = Vec3::new(0.5, 64.5, 0.5);
    let dimensions = calculate_dimensions(EntityKind::Player, Pose::Standing);
    let mut physics = Physics::new(&dimensions, pos);
    physics.velocity = velocity;
    let mut s = PhysState {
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
    };
    let env = OwnedEnv {
        abilities: PlayerAbilities::default(),
        enough_food_to_sprint: true,
        ..Default::default()
    };
    step(
        &mut s,
        &Inputs::default(),
        &env.env(),
        world,
        &NoEntityColliders,
    );
    s
}

#[test]
fn a_huge_velocity_moves_at_most_the_bound() {
    let (w, _keep) = world();
    for v in [
        Vec3::new(1e5, 0., 0.),
        Vec3::new(1e5, 1e5, -1e5),
        Vec3::new(-3e6, 0., 2e6),
        Vec3::new(0., 1e9, 0.),
        Vec3::new(f64::MAX, f64::MAX, 0.),
    ] {
        let s = stepped(&w, v);
        let moved = (s.position - Vec3::new(0.5, 64.5, 0.5)).length();
        assert!(
            moved <= MAX_MOVE_PER_TICK + 1e-6,
            "velocity {v:?} moved {moved}"
        );
        assert!(
            moved > MAX_MOVE_PER_TICK - 1.0,
            "velocity {v:?} still moves about the bound: {moved}"
        );
    }
    // the clamp keeps the direction: the move is along (1, 1, -1)
    let s = stepped(&w, Vec3::new(1e5, 1e5, -1e5));
    let d = s.position - Vec3::new(0.5, 64.5, 0.5);
    assert!(
        (d.x - d.y).abs() < 0.1 && (d.x + d.z).abs() < 0.1 && d.x > 15.,
        "the direction of (1, 1, -1): {d:?}"
    );
}

/// A non-finite velocity component is also dropped from the velocity. Otherwise
/// a NaN vertical velocity leaves the body hovering with no gravity for good.
/// After a step the velocity is finite and the body falls onto the floor.
#[test]
fn a_non_finite_velocity_does_not_stick() {
    let (w, _keep) = world();
    let mut s = start(
        Vec3::new(f64::NAN, f64::NAN, f64::INFINITY),
        Vec3::new(0.5, 70., 0.5),
    );
    for _ in 0..40 {
        step_once(&w, &mut s, false);
    }
    let v = s.physics.velocity;
    assert!(
        v.x.is_finite() && v.y.is_finite() && v.z.is_finite(),
        "velocity {v:?}"
    );
    assert!(
        (s.position.y - 64.0).abs() < 1e-6,
        "fell onto the floor: {:?}",
        s.position
    );
}

#[test]
fn moves_within_the_bound_are_unchanged() {
    let (w, _keep) = world();
    // straight east at 20 a tick: the air drag after the move, nothing clamped
    let s = stepped(&w, Vec3::new(20., 0., 0.));
    assert!((s.position.x - 20.5).abs() < 1e-9, "{:?}", s.position);
}

/// The sneak edge guard (`maybe_back_off_from_edge`) walks a move back 0.05 at
/// a time while there is no ground under it. With a move of 1e30 (where `x -
/// 0.05 == x`), inf or NaN, the loop never ended and the bot's thread was stuck
/// in one step. Huge moves are now clamped first, and non-finite components are
/// no move at all, so every such step ends on the floor.
#[test]
fn a_huge_or_non_finite_move_while_sneaking_on_the_ground_ends() {
    // a floor 8 wide: a 32-block move east runs off it, so the edge guard walks
    // it back. On the big floor the walk would never run.
    let (w, _keep) = small_floor();
    for v in [
        Vec3::new(1e30, 0., 0.),
        Vec3::new(f64::INFINITY, 0., 0.),
        Vec3::new(f64::NAN, 0., f64::NEG_INFINITY),
        Vec3::new(0., f64::NAN, 0.),
    ] {
        let s = sneaking(&w, v);
        assert!(
            s.position.x.is_finite() && s.position.y.is_finite() && s.position.z.is_finite(),
            "velocity {v:?}: {:?}",
            s.position
        );
        assert!(
            s.position.x < 4.5 && s.position.y == 64.0,
            "velocity {v:?}: backed off at the floor's edge: {:?}",
            s.position
        );
    }
}

fn small_floor() -> (World, Vec<Arc<RwLock<Chunk>>>) {
    let mut world = World::from(ChunkStorage::new(384, -64));
    let mut keep = Vec::new();
    for cx in -4..=4 {
        for cz in -4..=4 {
            keep.push(world.chunks.upsert(ChunkPos::new(cx, cz), Chunk::default()));
        }
    }
    let stone: BlockState = BlockKind::Stone.into();
    for x in -4..4 {
        for z in -4..4 {
            world.chunks.set_block_state(BlockPos::new(x, 63, z), stone);
        }
    }
    (world, keep)
}

fn start(velocity: Vec3, pos: Vec3) -> PhysState {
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

fn step_once(world: &World, s: &mut PhysState, sneak: bool) {
    let env = OwnedEnv {
        abilities: PlayerAbilities::default(),
        enough_food_to_sprint: true,
        ..Default::default()
    };
    step(
        s,
        &Inputs {
            sneak,
            ..Default::default()
        },
        &env.env(),
        world,
        &NoEntityColliders,
    );
}

fn sneaking(world: &World, velocity: Vec3) -> PhysState {
    let pos = Vec3::new(0.5, 64., 0.5);
    let dimensions = calculate_dimensions(EntityKind::Player, Pose::Crouching);
    let mut physics = Physics::new(&dimensions, pos);
    physics.velocity = velocity;
    physics.set_on_ground(true);
    let mut s = PhysState {
        position: pos,
        physics,
        look: Default::default(),
        jumping: false,
        sprinting: false,
        crouching: true,
        pose: Pose::Crouching,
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
    step(
        &mut s,
        &Inputs {
            sneak: true,
            ..Default::default()
        },
        &env.env(),
        world,
        &NoEntityColliders,
    );
    s
}
