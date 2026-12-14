//! Soul sand's speed factor and cobweb's stuck multiplier, as vanilla's
//! `Entity.move` applies them:
//!
//! - The speed factor applies after the move (`getBlockSpeedFactor`, lerped by
//!   `movement_efficiency`).
//! - The stuck multiplier applies to the next move (`makeStuckInBlock` from
//!   `WebBlock.entityInside`). The move is scaled by (0.25, 0.05f, 0.25), the
//!   velocity is zeroed and the fall distance is reset.
//!
//! The expected values come from traces of a vanilla client.

use std::sync::Arc;

use azalea_block::BlockState;
use azalea_core::position::{BlockPos, ChunkPos, Vec3};
use azalea_entity::{Attributes, Physics, PlayerAbilities, Pose, dimensions::calculate_dimensions};
use azalea_physics::{
    client_movement::ClientMovementState,
    predict::{Inputs, NoEntityColliders, OwnedEnv, PhysState, step},
};
use azalea_registry::builtin::{BlockKind, EntityKind};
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

fn stepped(world: &World, mut s: PhysState) -> PhysState {
    step(
        &mut s,
        &Inputs::default(),
        &env().env(),
        world,
        &NoEntityColliders,
    );
    s
}

/// Sliding east on soul sand: the move is the same as on stone (the factor
/// comes after it), the velocity after it is 0.4 times stone's, before the
/// friction (both 0.6).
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

/// The block 0.500001 below the feet decides when the feet block has no
/// factor: on a bottom slab over soul sand the feet are at y + 0.5, so the
/// block below is the soul sand (0.5 below would be the slab).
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

/// In a cobweb: the tick that ends inside it sets the multiplier and resets
/// the fall distance; the next move is scaled by it and starts from a zero
/// velocity.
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

/// The block below is in the supporting block's column (vanilla
/// `mainSupportingBlockPos`), not the feet's: standing on the edge of stone
/// with the feet over the lower soul sand next to it, the stone carries the
/// player and no factor applies (seen in a vanilla client trace).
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

/// Of two blocks under the box, the one whose centre is nearest the
/// position supports the player; on an exact tie, the greater by vanilla's
/// `BlockPos.compareTo` (y, then z, then x). Ice at x 0, stone at x 1.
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

/// `Player.getBlockSpeedFactor` is 1 while flying or gliding, and a flying
/// player is not stuck in a cobweb.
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
