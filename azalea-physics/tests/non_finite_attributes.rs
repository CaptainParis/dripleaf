//! A NaN `movement_speed` from the server, with a `water_movement_efficiency`
//! above 0, used to make every step in water compute `0 * NaN`. The NaN was
//! dropped each step, so the body hovered with no gravity. Vanilla's
//! `sanitizeValue` reads the speed as its minimum, and the body sinks
//! like any other.

use std::sync::Arc;

use azalea_block::BlockState;
use azalea_core::position::{BlockPos, ChunkPos, Vec3};
use azalea_entity::{Attributes, Physics, PlayerAbilities, Pose, dimensions::calculate_dimensions};
use azalea_physics::{
    client_movement::{ClientMovementState, WalkDirection},
    predict::{Inputs, NoEntityColliders, OwnedEnv, PhysState, step},
};
use azalea_registry::builtin::{BlockKind, EntityKind};
use azalea_world::{Chunk, ChunkStorage, World};
use parking_lot::RwLock;

fn pool() -> (World, Vec<Arc<RwLock<Chunk>>>) {
    let mut world = World::from(ChunkStorage::new(384, -64));
    let mut keep = Vec::new();
    for cx in -2..=2 {
        for cz in -2..=2 {
            keep.push(world.chunks.upsert(ChunkPos::new(cx, cz), Chunk::default()));
        }
    }
    let water: BlockState = BlockKind::Water.into();
    let stone: BlockState = BlockKind::Stone.into();
    for x in -16..16 {
        for z in -16..16 {
            world.chunks.set_block_state(BlockPos::new(x, 50, z), stone);
            for y in 51..80 {
                world.chunks.set_block_state(BlockPos::new(x, y, z), water);
            }
        }
    }
    (world, keep)
}

#[test]
fn a_nan_movement_speed_does_not_make_the_body_hover_in_water() {
    let (w, _keep) = pool();
    let pos = Vec3::new(0.5, 70., 0.5);
    let dimensions = calculate_dimensions(EntityKind::Player, Pose::Standing);
    let mut attributes = Attributes::new(EntityKind::Player);
    attributes.movement_speed.base = f64::NAN;
    // as with Depth Strider, the water speed leans toward the movement speed
    attributes.water_movement_efficiency.base = 0.5;
    let mut s = PhysState {
        position: pos,
        physics: Physics::new(&dimensions, pos),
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
        attributes,
        movement: ClientMovementState::default(),
        last_sent: None,
    };
    let env = OwnedEnv {
        abilities: PlayerAbilities::default(),
        enough_food_to_sprint: true,
        ..Default::default()
    };
    for _ in 0..60 {
        step(
            &mut s,
            &Inputs {
                walk: WalkDirection::Forward,
                ..Default::default()
            },
            &env.env(),
            &w,
            &NoEntityColliders,
        );
    }
    assert!(
        s.position.x.is_finite() && s.position.y.is_finite() && s.position.z.is_finite(),
        "{:?}",
        s.position
    );
    assert!(s.position.y < 69.0, "sinks in water: {:?}", s.position);
}
