//! Details of a 1.21.4 client's movement that an anticheat checks: fluid
//! heights and flows, bounces, the sneak edge guard in the air, ladders,
//! swimming, creative flight, the movement attributes and effects.
//!
//! The expected values come from vanilla's constants.

use std::sync::Arc;

use azalea_block::{
    BlockState, blocks,
    fluid_state::{FluidKind, FluidState},
    properties::{ScaffoldingDistance, WaterLevel},
};
use azalea_core::{
    aabb::Aabb,
    direction::Direction,
    position::{BlockPos, ChunkPos, Vec3},
};
use azalea_entity::{
    Attributes, LookDirection, MobEffectData, Physics, PlayerAbilities, Pose,
    dimensions::calculate_dimensions,
};
use azalea_physics::{
    client_movement::{ClientMovementState, WalkDirection},
    collision::{
        fluid_shape, is_face_sturdy,
        world_collisions::{EntityCollisionContext, any_block_collision},
    },
    fluids::get_fluid_flow,
    player::{SwimmingEnv, process_fall_flying_activation, update_swimming},
    predict::{Inputs, NoEntityColliders, OwnedEnv, PhysState, step},
};
use azalea_registry::builtin::{BlockKind, EntityKind, MobEffect};
use azalea_world::{Chunk, ChunkStorage, World};
use parking_lot::RwLock;

/// An empty world of 5x5 chunks, with `fill` run on it.
fn world(fill: impl FnOnce(&mut World)) -> (World, Vec<Arc<RwLock<Chunk>>>) {
    let mut world = World::from(ChunkStorage::new(384, -64));
    let mut keep = Vec::new();
    for cx in -2..=2 {
        for cz in -2..=2 {
            keep.push(world.chunks.upsert(ChunkPos::new(cx, cz), Chunk::default()));
        }
    }
    fill(&mut world);
    (world, keep)
}

/// A layer of `block` at each of `ys`, 32 by 16 blocks around the origin.
fn layers(world: &mut World, ys: impl IntoIterator<Item = i32>, block: impl Into<BlockState>) {
    let block = block.into();
    for y in ys {
        for x in -8..24 {
            for z in -8..8 {
                world.chunks.set_block_state(BlockPos::new(x, y, z), block);
            }
        }
    }
}

fn set(world: &mut World, x: i32, y: i32, z: i32, block: impl Into<BlockState>) {
    world
        .chunks
        .set_block_state(BlockPos::new(x, y, z), block.into());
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

fn stepped(world: &World, mut s: PhysState, inputs: &Inputs, env: &OwnedEnv) -> PhysState {
    step(&mut s, inputs, &env.env(), world, &NoEntityColliders);
    s
}

const GRAVITY: f64 = 0.08;
const AIR_DRAG: f64 = 0.9800000190734863;

/// The Y velocity after a tick that falls onto `block`, whose top is at
/// `top`, at 0.5 a tick.
fn falling_onto(block: BlockKind, top: f64, sneak: bool) -> f64 {
    let (w, _k) = world(|w| layers(w, [63], block));
    let start = state(
        Vec3::new(0.5, top + 0.2, 0.5),
        Vec3::new(0., -0.5, 0.),
        false,
    );
    let inputs = Inputs {
        sneak,
        ..Default::default()
    };
    let s = stepped(&w, start, &inputs, &env());
    assert_eq!(s.position.y, top, "{block:?}");
    s.physics.velocity.y
}

/// `SlimeBlock.updateEntityMovementAfterFallOn`: a fall onto slime turns
/// around at full speed, a bed gives back 0.66 of it, and neither bounces a
/// sneaking player. Every other block stops the fall.
#[test]
fn slime_and_beds_bounce_a_fall() {
    let after = |bounced: f64| (bounced - GRAVITY) * AIR_DRAG;
    assert_eq!(falling_onto(BlockKind::Stone, 64., false), after(0.));
    assert_eq!(falling_onto(BlockKind::SlimeBlock, 64., false), after(0.5));
    assert_eq!(falling_onto(BlockKind::SlimeBlock, 64., true), after(0.));
    // a bed is nine pixels high
    let bed_top = 63.5625;
    assert_eq!(
        falling_onto(BlockKind::RedBed, bed_top, false),
        after(0.5 * 0.66f32 as f64)
    );
    assert_eq!(falling_onto(BlockKind::RedBed, bed_top, true), after(0.));
}

/// `SlimeBlock.stepOn`: walking on slime is slowed by 0.4 (plus a fifth of
/// the vertical speed), unless the player sneaks.
#[test]
fn walking_on_slime_is_slow() {
    let slide = |block: BlockKind, sneak: bool| {
        let (w, _k) = world(|w| layers(w, [63], block));
        // standing: the Y velocity is one tick of gravity
        let velocity = Vec3::new(0.2, -GRAVITY * AIR_DRAG, 0.);
        let start = state(Vec3::new(0.5, 64., 0.5), velocity, true);
        let inputs = Inputs {
            sneak,
            ..Default::default()
        };
        let s = stepped(&w, start, &inputs, &env());
        assert!(s.physics.on_ground());
        s.physics.velocity
    };
    let free = slide(BlockKind::SlimeBlock, true);
    let slowed = slide(BlockKind::SlimeBlock, false);
    // when `stepOn` runs, the Y velocity is what the slime gave back of one
    // tick of gravity, less the next tick of it
    let standing = GRAVITY * AIR_DRAG;
    let vertical = ((standing - GRAVITY) * AIR_DRAG).abs();
    assert_eq!(slowed.x, free.x * (0.4 + vertical * 0.2));
    assert!(free.x > 0.1, "{free:?}");
}

/// `Player.isAboveGround`: a sneaking player that is in the air less than a
/// step above the ground is held back from the edge too (`||`, not `&&`).
#[test]
fn sneaking_holds_back_from_an_edge_just_above_the_ground() {
    // a floor up to x = 1, and the player 0.3 above it, drifting off
    let (w, _k) = world(|w| {
        for x in -8..=0 {
            for z in -8..8 {
                set(w, x, 63, z, BlockKind::Stone);
            }
        }
    });
    let start = || state(Vec3::new(0.9, 64.3, 0.5), Vec3::new(0.5, -0.1, 0.), false);
    let sneak = Inputs {
        sneak: true,
        ..Default::default()
    };
    let held = stepped(&w, start(), &sneak, &env());
    let free = stepped(&w, start(), &Inputs::default(), &env());
    assert_eq!(free.position.x, 0.9 + 0.5);
    // the box keeps a foot over the block that ends at 1
    assert!(held.position.x > 0.9, "{}", held.position.x);
    assert!(held.position.x < free.position.x, "{}", held.position.x);
    let min_x = held.dimensions.make_bounding_box(held.position).min.x;
    assert!(min_x < 1., "{min_x}");
}

/// `FluidState.getHeight(level, pos)`: water under water fills its block, so
/// a body whose head is in the lower of two water blocks is 1/9 of a block
/// deeper in than the lower block's own height says.
#[test]
fn water_under_water_fills_its_block() {
    let (w, _k) = world(|w| {
        set(w, 0, 64, 0, BlockKind::Water);
        set(w, 0, 65, 0, BlockKind::Water);
    });
    // feet at 63.1: the box (deflated by 0.001) ends at 64.899, in block 64
    let s = stepped(
        &w,
        state(Vec3::new(0.5, 63.1, 0.5), Vec3::ZERO, false),
        &Inputs::default(),
        &env(),
    );
    assert_eq!(s.physics.water_fluid_height, 65. - (63.1 + 0.001));

    // and alone it ends at 8/9
    let (w, _k) = world(|w| set(w, 0, 64, 0, BlockKind::Water));
    let s = stepped(
        &w,
        state(Vec3::new(0.5, 63.1, 0.5), Vec3::ZERO, false),
        &Inputs::default(),
        &env(),
    );
    assert_eq!(
        s.physics.water_fluid_height,
        (64f32 + 8. / 9.) as f64 - (63.1 + 0.001)
    );
}

/// The shape of a full fluid block under more of the same fluid is the whole
/// block (it used to wait for an amount of 9, which no fluid state has).
#[test]
fn the_shape_of_water_under_water_is_a_full_block() {
    let (w, _k) = world(|w| {
        set(w, 0, 64, 0, BlockKind::Water);
        set(w, 0, 65, 0, BlockKind::Water);
    });
    let water = FluidState::new_source_block(FluidKind::Water, false);
    let top = |pos: BlockPos| fluid_shape(&water, &w.chunks, pos).bounds().max.y;
    assert_eq!(top(BlockPos::new(0, 64, 0)), 1.);
    assert_eq!(top(BlockPos::new(0, 65, 0)), (8f32 / 9.) as f64);
}

/// `FlowingFluid.getFlow`: falling water beside a wall flows straight down,
/// and falling water in the open doesn't flow at all.
#[test]
fn falling_water_beside_a_wall_pulls_down() {
    let falling: BlockState = blocks::Water {
        level: WaterLevel::_8,
    }
    .into();
    let pos = BlockPos::new(0, 64, 0);
    let fluid = FluidState::from(falling);
    assert!(fluid.falling);

    let (open, _k) = world(|w| set(w, 0, 64, 0, falling));
    assert_eq!(get_fluid_flow(&fluid, &open, pos), Vec3::ZERO);

    let (walled, _k) = world(|w| {
        set(w, 0, 64, 0, falling);
        set(w, 1, 64, 0, BlockKind::Stone);
    });
    assert_eq!(get_fluid_flow(&fluid, &walled, pos), Vec3::new(0., -1., 0.));

    // the wall may also be one block higher
    let (walled_above, _k) = world(|w| {
        set(w, 0, 64, 0, falling);
        set(w, 0, 65, -1, BlockKind::Stone);
    });
    assert_eq!(
        get_fluid_flow(&fluid, &walled_above, pos),
        Vec3::new(0., -1., 0.)
    );

    // ice and leaves aren't walls for this
    for not_a_wall in [BlockKind::Ice, BlockKind::OakLeaves] {
        let (w, _k) = world(|w| {
            set(w, 0, 64, 0, falling);
            set(w, 1, 64, 0, not_a_wall);
        });
        assert_eq!(
            get_fluid_flow(&fluid, &w, pos),
            Vec3::ZERO,
            "{not_a_wall:?}"
        );
    }
}

/// `BlockState.isFaceSturdy`, as the flow of falling fluids asks it.
#[test]
fn face_sturdiness_follows_the_shape() {
    let slab: BlockState = blocks::StoneSlab {
        kind: azalea_block::properties::SlabKind::Bottom,
        waterlogged: false,
    }
    .into();
    assert!(is_face_sturdy(BlockKind::Stone.into(), Direction::East));
    assert!(is_face_sturdy(BlockKind::Glass.into(), Direction::North));
    assert!(is_face_sturdy(BlockKind::SoulSand.into(), Direction::West));
    assert!(!is_face_sturdy(BlockState::AIR, Direction::East));
    assert!(!is_face_sturdy(
        BlockKind::OakLeaves.into(),
        Direction::East
    ));
    // half of the side
    assert!(!is_face_sturdy(slab, Direction::East));
    assert!(is_face_sturdy(slab, Direction::Down));
    assert!(!is_face_sturdy(slab, Direction::Up));
    // a post in the middle
    assert!(!is_face_sturdy(BlockKind::OakFence.into(), Direction::East));
}

/// A flying player is in the water (`Player.isPushedByFluid` is false) but
/// its flow doesn't push it.
#[test]
fn a_flying_player_is_not_pushed_by_a_flow() {
    let falling: BlockState = blocks::Water {
        level: WaterLevel::_8,
    }
    .into();
    // a falling column against a wall pushes down
    let (w, _k) = world(|w| {
        for y in 60..70 {
            set(w, 0, y, 0, falling);
            set(w, 1, y, 0, BlockKind::Stone);
        }
    });
    let start = || state(Vec3::new(0.5, 64., 0.5), Vec3::ZERO, false);
    let mut flying = env();
    flying.abilities.flying = true;
    flying.abilities.flying_speed = 0.05;

    let pushed = stepped(&w, start(), &Inputs::default(), &env());
    let flown = stepped(&w, start(), &Inputs::default(), &flying);
    assert!(pushed.physics.is_in_water() && flown.physics.is_in_water());
    assert!(pushed.position.y < 64., "{}", pushed.position.y);
    // no push, no gravity and no swimming: it stays where it is
    assert_eq!(flown.position, Vec3::new(0.5, 64., 0.5));
    assert_eq!(flown.physics.velocity, Vec3::ZERO);
}

/// Creative flight (`Player.travel` and `LocalPlayer.aiStep`): no fall, the
/// jump and sneak keys move by three times the flying speed, and 0.6 of the
/// vertical speed is kept.
#[test]
fn creative_flight_hovers_and_moves_with_the_keys() {
    let (w, _k) = world(|_| {});
    let mut flying = env();
    flying.abilities.flying = true;
    flying.abilities.flying_speed = 0.05;
    let start = || state(Vec3::new(0.5, 80., 0.5), Vec3::ZERO, false);
    let thrust = (0.05f32 * 3.) as f64;

    let hover = stepped(&w, start(), &Inputs::default(), &flying);
    assert_eq!(hover.position.y, 80.);
    assert_eq!(hover.physics.velocity.y, 0.);

    let up = Inputs {
        jump: true,
        ..Default::default()
    };
    let risen = stepped(&w, start(), &up, &flying);
    assert_eq!(risen.position.y, 80. + thrust);
    assert_eq!(risen.physics.velocity.y, thrust * 0.6);

    let down = Inputs {
        sneak: true,
        ..Default::default()
    };
    let sunk = stepped(&w, start(), &down, &flying);
    assert_eq!(sunk.position.y, 80. - thrust);

    // in the air the keys accelerate by the flying speed, doubled by a sprint
    let forward = Inputs {
        walk: WalkDirection::Forward,
        ..Default::default()
    };
    let flown = stepped(&w, start(), &forward, &flying);
    let walked = stepped(&w, start(), &forward, &env());
    let ratio = (flown.position.z - 0.5) / (walked.position.z - 0.5);
    assert!((ratio - 0.05 / 0.02).abs() < 1e-6, "{ratio}");
}

/// The `gravity` attribute, Slow Falling and Levitation
/// (`LivingEntity.travelInAir`).
#[test]
fn gravity_comes_from_the_attribute_and_the_effects() {
    let (w, _k) = world(|_| {});
    let fall = |change: &dyn Fn(&mut PhysState, &mut OwnedEnv), velocity_y: f64| {
        let mut s = state(
            Vec3::new(0.5, 80., 0.5),
            Vec3::new(0., velocity_y, 0.),
            false,
        );
        let mut e = env();
        change(&mut s, &mut e);
        stepped(&w, s, &Inputs::default(), &e).physics.velocity.y
    };
    assert_eq!(fall(&|_, _| {}, 0.), -GRAVITY * AIR_DRAG);
    assert_eq!(
        fall(&|s, _| s.attributes.gravity.base = 0.02, 0.),
        -0.02 * AIR_DRAG
    );
    let slow_falling = |_: &mut PhysState, e: &mut OwnedEnv| {
        e.effects
            .insert(MobEffect::SlowFalling, MobEffectData::default());
    };
    // only on the way down
    assert_eq!(fall(&slow_falling, 0.), -0.01 * AIR_DRAG);
    assert_eq!(fall(&slow_falling, 0.3), (0.3 - GRAVITY) * AIR_DRAG);
    let levitation = |_: &mut PhysState, e: &mut OwnedEnv| {
        e.effects.insert(
            MobEffect::Levitation,
            MobEffectData {
                amplifier: 1,
                ..Default::default()
            },
        );
    };
    assert_eq!(fall(&levitation, 0.), (0.05 * 2. - 0.) * 0.2 * AIR_DRAG);
}

/// `LivingEntity.getJumpPower`: the `jump_strength` attribute, not a fixed
/// 0.42.
#[test]
fn the_jump_uses_the_jump_strength_attribute() {
    let (w, _k) = world(|w| layers(w, [63], BlockKind::Stone));
    let jump = |strength: Option<f64>| {
        let mut s = state(Vec3::new(0.5, 64., 0.5), Vec3::ZERO, true);
        if let Some(strength) = strength {
            s.attributes.jump_strength.base = strength;
        }
        let inputs = Inputs {
            jump: true,
            ..Default::default()
        };
        stepped(&w, s, &inputs, &env()).position.y - 64.
    };
    assert_eq!(jump(None), 0.42f32 as f64);
    assert_eq!(jump(Some(1.)), 1.);
    assert_eq!(jump(Some(0.)), 0.);
}

fn pool() -> (World, Vec<Arc<RwLock<Chunk>>>) {
    world(|w| {
        layers(w, [49], BlockKind::Stone);
        layers(w, 50..=70, BlockKind::Water);
    })
}

/// Dolphin's Grace: the water keeps 0.96 of the speed a tick, not 0.8.
#[test]
fn dolphins_grace_keeps_the_speed_in_water() {
    let (w, _k) = pool();
    let drift = |grace: bool| {
        let mut e = env();
        if grace {
            e.effects
                .insert(MobEffect::DolphinsGrace, MobEffectData::default());
        }
        let s = state(Vec3::new(0.5, 60., 0.5), Vec3::new(0.1, 0., 0.), false);
        stepped(&w, s, &Inputs::default(), &e).physics.velocity.x
    };
    assert_eq!(drift(false), 0.1 * 0.8f32 as f64);
    assert_eq!(drift(true), 0.1 * 0.96f32 as f64);
}

/// `Player.updateSwimming`.
#[test]
fn swimming_starts_under_water_and_lasts_in_water() {
    let (w, _k) = pool();
    let in_pool = Vec3::new(0.5, 60., 0.5);
    let base = SwimmingEnv {
        world: &w,
        position: in_pool,
        swimming: false,
        sprinting: true,
        in_water: true,
        underwater: true,
        flying: false,
    };
    assert!(update_swimming(&base));
    // the start needs the eyes under water and the feet in a water block
    assert!(!update_swimming(&SwimmingEnv {
        underwater: false,
        ..base
    }));
    assert!(!update_swimming(&SwimmingEnv {
        position: Vec3::new(0.5, 80., 0.5),
        ..base
    }));
    assert!(!update_swimming(&SwimmingEnv {
        sprinting: false,
        ..base
    }));
    // once swimming, the body in water is enough
    assert!(update_swimming(&SwimmingEnv {
        swimming: true,
        underwater: false,
        position: Vec3::new(0.5, 80., 0.5),
        ..base
    }));
    assert!(!update_swimming(&SwimmingEnv {
        swimming: true,
        in_water: false,
        ..base
    }));
    assert!(!update_swimming(&SwimmingEnv {
        swimming: true,
        flying: true,
        ..base
    }));
}

/// A whole tick under water: the sprint key starts a sprint there with any
/// forward impulse, the sprint becomes a swim at the next tick, the pose
/// follows it, and the look steers the swimmer (`Player.travel`).
#[test]
fn a_sprint_under_water_becomes_a_swim_steered_by_the_look() {
    let (w, _k) = pool();
    let sprint_forward = |pitch: f32| Inputs {
        walk: WalkDirection::Forward,
        sprint: true,
        look: LookDirection::new(0., pitch),
        ..Default::default()
    };
    let under_water = || {
        let mut s = state(Vec3::new(0.5, 60., 0.5), Vec3::ZERO, false);
        s.fluid_on_eyes = FluidKind::Water;
        s
    };

    let first = stepped(&w, under_water(), &sprint_forward(0.), &env());
    assert!(
        first.sprinting,
        "under water the sprint key starts a sprint"
    );
    assert!(!first.swimming, "the swim starts at the next tick");
    let second = stepped(&w, first, &sprint_forward(0.), &env());
    assert!(second.swimming);
    assert_eq!(second.pose, Pose::Swimming);

    // in water with the eyes out of it, the sprint key does nothing
    let mut surface = under_water();
    surface.fluid_on_eyes = FluidKind::Empty;
    surface.position = Vec3::new(0.5, 69.5, 0.5);
    surface.physics = Physics::new(&surface.dimensions, surface.position);
    let at_surface = stepped(&w, surface, &sprint_forward(0.), &env());
    assert!(at_surface.physics.is_in_water());
    assert!(!at_surface.sprinting);

    // looking down pulls a swimmer down, looking level doesn't
    let swimmer = || {
        let mut s = under_water();
        s.sprinting = true;
        s.swimming = true;
        s.pose = Pose::Swimming;
        s.dimensions = calculate_dimensions(EntityKind::Player, Pose::Swimming);
        s.physics = Physics::new(&s.dimensions, s.position);
        s
    };
    let level = stepped(&w, swimmer(), &sprint_forward(0.), &env());
    let diving = stepped(&w, swimmer(), &sprint_forward(90.), &env());
    assert!(level.swimming && diving.swimming);
    assert!(
        diving.position.y < level.position.y - 0.05,
        "{} against {}",
        diving.position.y,
        level.position.y
    );
}

/// `LocalPlayer.aiStep`: using an item cuts the impulses to a fifth and ends
/// a sprint; Blindness ends a sprint too.
#[test]
fn using_an_item_and_blindness_end_a_sprint() {
    let (w, _k) = world(|w| layers(w, [63], BlockKind::Stone));
    let sprinting = || {
        let mut s = state(Vec3::new(0.5, 64., 0.5), Vec3::ZERO, true);
        s.sprinting = true;
        s
    };
    let sprint_forward = Inputs {
        walk: WalkDirection::Forward,
        sprint: true,
        ..Default::default()
    };

    let plain = stepped(&w, sprinting(), &sprint_forward, &env());
    assert!(plain.sprinting);
    assert_eq!(plain.physics.z_acceleration, 0.98);

    let mut using = env();
    using.using_item = true;
    let slowed = stepped(&w, sprinting(), &sprint_forward, &using);
    assert!(!slowed.sprinting);
    assert_eq!(slowed.physics.z_acceleration, 0.2 * 0.98);

    let mut blind = env();
    blind
        .effects
        .insert(MobEffect::Blindness, MobEffectData::default());
    let blinded = stepped(&w, sprinting(), &sprint_forward, &blind);
    assert!(!blinded.sprinting);
    assert_eq!(blinded.physics.z_acceleration, 0.98);
}

/// `LivingEntity.handleOnClimbable`: the sneak key holds a player on a
/// ladder, whatever its pose is (it used to need the crouching pose).
#[test]
fn the_sneak_key_holds_on_a_ladder() {
    let (w, _k) = world(|w| {
        for y in 60..70 {
            set(w, 0, y, 0, BlockKind::Ladder);
        }
    });
    let start = || state(Vec3::new(0.5, 64.5, 0.5), Vec3::new(0., -0.1, 0.), false);
    let sneak = Inputs {
        sneak: true,
        ..Default::default()
    };
    let held = stepped(&w, start(), &sneak, &env());
    assert_eq!(held.position.y, 64.5);
    let sliding = stepped(&w, start(), &Inputs::default(), &env());
    assert_eq!(sliding.position.y, 64.5 - 0.1);
}

/// The climb of `handleRelativeFrictionAndCalculateMovement` asks
/// `onClimbable()` after the move: a jump that leaves the ladder block isn't
/// turned into a climb.
#[test]
fn the_climb_needs_a_ladder_where_the_move_ends() {
    let climb = |ladder_above: bool| {
        let (w, _k) = world(|w| {
            set(w, 0, 64, 0, BlockKind::Ladder);
            if ladder_above {
                set(w, 0, 65, 0, BlockKind::Ladder);
            }
        });
        let s = state(Vec3::new(0.5, 64.95, 0.5), Vec3::new(0., 0.1, 0.), false);
        let jump = Inputs {
            jump: true,
            ..Default::default()
        };
        let s = stepped(&w, s, &jump, &env());
        assert_eq!(s.position.y, 64.95 + 0.1);
        s.physics.velocity.y
    };
    assert_eq!(climb(true), (0.2 - GRAVITY) * AIR_DRAG);
    assert_eq!(climb(false), (0.1 - GRAVITY) * AIR_DRAG);
}

/// `ScaffoldingBlock.getCollisionShape`: a frame to stand on from above, a
/// thin floor in an unsupported bottom scaffolding, and nothing for a player
/// inside it or sneaking down through it.
#[test]
fn scaffolding_collides_by_where_the_entity_is() {
    let scaffolding = |bottom: bool, distance: ScaffoldingDistance| -> BlockState {
        blocks::Scaffolding {
            bottom,
            distance,
            waterlogged: false,
        }
        .into()
    };
    let context = |entity_bottom: f64, descending: bool| EntityCollisionContext {
        entity_bottom,
        descending,
        ..Default::default()
    };
    let slice = |min_y: f64, max_y: f64| Aabb {
        min: Vec3::new(0.2, min_y, 0.2),
        max: Vec3::new(0.8, max_y, 0.8),
    };
    let top = slice(64.9, 65.5);
    let floor = slice(64.05, 64.5);

    let (w, _k) = world(|w| set(w, 0, 64, 0, scaffolding(false, ScaffoldingDistance::_0)));
    // standing on top
    assert!(any_block_collision(&w, &top, &context(65., false)));
    // sneaking down through it, and inside it
    assert!(!any_block_collision(&w, &top, &context(65., true)));
    assert!(!any_block_collision(&w, &top, &context(64.5, false)));
    assert!(!any_block_collision(&w, &floor, &context(64.5, false)));

    let (w, _k) = world(|w| set(w, 0, 64, 0, scaffolding(true, ScaffoldingDistance::_3)));
    // the floor of an unsupported bottom scaffolding holds what is above it
    assert!(any_block_collision(&w, &floor, &context(64.2, false)));
    assert!(any_block_collision(&w, &floor, &context(64.2, true)));
    // it is two pixels high
    assert!(!any_block_collision(
        &w,
        &slice(64.13, 64.5),
        &context(64.2, false)
    ));
    // and not there for an entity that is below it
    assert!(!any_block_collision(&w, &floor, &context(63.5, false)));
}

/// The 0.9 high shape of powder snow under a long fall is tested against the
/// box at that height, not against the whole block.
#[test]
fn falling_powder_snow_is_nine_tenths_high() {
    let (w, _k) = world(|w| set(w, 0, 63, 0, BlockKind::PowderSnow));
    let falling = EntityCollisionContext {
        entity_bottom: 64.,
        fall_distance: 3.,
        ..Default::default()
    };
    let slice = |min_y: f64| Aabb {
        min: Vec3::new(0.2, min_y, 0.2),
        max: Vec3::new(0.8, 64.5, 0.8),
    };
    assert!(any_block_collision(&w, &slice(63.85), &falling));
    assert!(!any_block_collision(&w, &slice(63.95), &falling));
}

/// Before any input was sent every key counts as up, so the first jump press
/// in the air starts a glide.
#[test]
fn the_first_jump_press_can_start_a_glide() {
    let dimensions = calculate_dimensions(EntityKind::Player, Pose::Standing);
    let physics = Physics::new(&dimensions, Vec3::new(0.5, 80., 0.5));
    let mut fall_flying = false;
    assert!(process_fall_flying_activation(
        true,
        None,
        false,
        &mut fall_flying,
        &PlayerAbilities::default(),
        true,
        &physics,
        &Default::default(),
    ));
    assert!(fall_flying);
}

/// The forward model ends a glide where the server would (on the ground or
/// in water), and clamps the pitch it is given.
#[test]
fn the_model_ends_a_glide_on_the_ground_and_clamps_the_look() {
    let (w, _k) = world(|w| layers(w, [63], BlockKind::Stone));
    let mut gliding = state(Vec3::new(0.5, 64.1, 0.5), Vec3::new(0., -0.5, 0.), false);
    gliding.fall_flying = true;
    let landed = stepped(&w, gliding, &Inputs::default(), &env());
    assert!(landed.physics.on_ground());
    assert!(!landed.fall_flying);

    let up = Inputs {
        look: LookDirection::from((30., -120.)),
        ..Default::default()
    };
    let s = stepped(
        &w,
        state(Vec3::new(0.5, 64., 0.5), Vec3::ZERO, true),
        &up,
        &env(),
    );
    assert_eq!(s.look.x_rot(), -90.);
    assert_eq!(s.look.y_rot(), 30.);
}
