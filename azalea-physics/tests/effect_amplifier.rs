//! A jump boost amplifier above 255 jumps the same as 255. Vanilla's
//! `MobEffectInstance` constructor clamps the amplifier to 0..=255. Without the
//! clamp, `level + 1` in `jump_boost_power` overflowed: a panic in debug
//! builds, a wrap in release builds.

use std::sync::Arc;

use azalea_block::BlockState;
use azalea_core::position::{BlockPos, ChunkPos, Vec3};
use azalea_entity::{
    ActiveEffects, Attributes, MobEffectData, Physics, PlayerAbilities, Pose,
    dimensions::calculate_dimensions,
};
use azalea_physics::{
    client_movement::ClientMovementState,
    predict::{Inputs, NoEntityColliders, OwnedEnv, PhysState, state_bits, step},
};
use azalea_registry::builtin::{BlockKind, EntityKind, MobEffect};
use azalea_world::{Chunk, ChunkStorage, World};
use parking_lot::RwLock;

fn floor() -> (World, Vec<Arc<RwLock<Chunk>>>) {
    let mut world = World::from(ChunkStorage::new(384, -64));
    let mut keep = Vec::new();
    for cx in -2..=2 {
        for cz in -2..=2 {
            keep.push(world.chunks.upsert(ChunkPos::new(cx, cz), Chunk::default()));
        }
    }
    let stone: BlockState = BlockKind::Stone.into();
    for x in -16..16 {
        for z in -16..16 {
            world.chunks.set_block_state(BlockPos::new(x, 63, z), stone);
        }
    }
    (world, keep)
}

/// The state after a jump from the floor with jump boost at `amplifier`.
fn jump(amplifier: i32) -> String {
    let (w, _keep) = floor();
    let pos = Vec3::new(0.5, 64., 0.5);
    let dimensions = calculate_dimensions(EntityKind::Player, Pose::Standing);
    let mut physics = Physics::new(&dimensions, pos);
    physics.set_on_ground(true);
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
    let mut effects = ActiveEffects::default();
    effects.insert(
        MobEffect::JumpBoost,
        MobEffectData {
            amplifier,
            duration: 200,
            ..Default::default()
        },
    );
    let env = OwnedEnv {
        abilities: PlayerAbilities::default(),
        enough_food_to_sprint: true,
        effects,
        ..Default::default()
    };
    step(
        &mut s,
        &Inputs {
            jump: true,
            ..Default::default()
        },
        &env.env(),
        &w,
        &NoEntityColliders,
    );
    for _ in 0..3 {
        step(
            &mut s,
            &Inputs::default(),
            &env.env(),
            &w,
            &NoEntityColliders,
        );
    }
    state_bits(&s)
}

#[test]
fn a_jump_boost_amplifier_is_clamped_to_vanilla_s_range() {
    let top = jump(255);
    assert_ne!(top, jump(0), "the boost shows in the state");
    for a in [i32::MAX, i32::MAX - 1, 256] {
        assert_eq!(jump(a), top, "amplifier {a} jumps as 255");
    }
    let bottom = jump(0);
    for a in [-1, i32::MIN] {
        assert_eq!(jump(a), bottom, "amplifier {a} jumps as 0");
    }
}
