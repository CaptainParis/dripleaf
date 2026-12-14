//! The forward model (`azalea_physics::predict::step`) against the client's
//! own `GameTick`, bit for bit, on every tick of a course: walk, sprint and
//! sprint-jump, sneak to an edge, a slab step and a block to jump onto,
//! a water pool (swim, jump out), a ladder, lava, a boat in the way and a
//! long drop, then a wall just past a chunk border. Each tick the state is
//! taken from the ECS, stepped with the tick's inputs, and compared with the
//! state the client reaches; the same step on a snapshot of the blocks near
//! the player (`World::snapshot`) must end in the same state too.

use azalea_block::{BlockState, blocks};
use azalea_client::{
    ClientMovementState, WalkDirection,
    local_player::WorldHolder,
    predict::{capture, capture_colliders},
    test_utils::prelude::*,
};
use azalea_core::position::{BlockPos, ChunkPos, Vec3};
use azalea_entity::{
    EntityDataItem, EntityDataValue, EntityMetadataItems, Jumping, LookDirection,
    OptionalUnsignedInt,
};
use azalea_physics::predict::{Inputs, PhysState, snapshot_for, state_bits, step};
use azalea_protocol::{
    common::movements::{PositionMoveRotation, RelativeMovements},
    packets::{
        ConnectionProtocol,
        game::{
            ClientboundAddEntity, ClientboundBlockUpdate, ClientboundContainerSetSlot,
            ClientboundPlayerPosition, ClientboundRemoveEntities, ClientboundSetChunkCacheCenter,
            ClientboundSetEntityData,
        },
    },
};
use azalea_registry::builtin::{BlockKind, EntityKind, ItemKind};
use uuid::Uuid;

fn key(s: &PhysState) -> String {
    state_bits(s)
}

fn set_block(sim: &mut Simulation, pos: BlockPos, block_state: BlockState) {
    sim.receive_packet(ClientboundBlockUpdate { pos, block_state });
}

fn fill(sim: &mut Simulation, a: BlockPos, b: BlockPos, block: BlockState) {
    for x in a.x..=b.x {
        for y in a.y..=b.y {
            for z in a.z..=b.z {
                set_block(sim, BlockPos::new(x, y, z), block);
            }
        }
    }
}

/// The course, along +z (yaw 0 faces +z): stone floor at y 63, x 4..12.
fn build(sim: &mut Simulation) {
    let stone: BlockState = BlockKind::Stone.into();
    fill(
        sim,
        BlockPos::new(4, 63, 0),
        BlockPos::new(12, 63, 44),
        stone,
    );
    // a slab to step up onto, then a full block to jump onto
    fill(
        sim,
        BlockPos::new(4, 64, 12),
        BlockPos::new(12, 64, 12),
        BlockKind::SmoothStoneSlab.into(),
    );
    fill(
        sim,
        BlockPos::new(4, 64, 16),
        BlockPos::new(12, 64, 17),
        stone,
    );
    // a pool two deep
    fill(
        sim,
        BlockPos::new(4, 61, 20),
        BlockPos::new(12, 61, 25),
        stone,
    );
    fill(
        sim,
        BlockPos::new(4, 62, 20),
        BlockPos::new(12, 63, 25),
        BlockKind::Water.into(),
    );
    // a ladder on a wall, the way on blocked but at x 4 and 12
    fill(
        sim,
        BlockPos::new(5, 64, 31),
        BlockPos::new(11, 69, 31),
        stone,
    );
    let ladder: BlockState = blocks::Ladder {
        facing: azalea_block::properties::FacingCardinal::North,
        waterlogged: false,
    }
    .into();
    fill(
        sim,
        BlockPos::new(5, 64, 30),
        BlockPos::new(11, 69, 30),
        ladder,
    );
    // lava in the floor
    fill(
        sim,
        BlockPos::new(4, 63, 36),
        BlockPos::new(12, 63, 37),
        BlockKind::Lava.into(),
    );
    // the floor ends at z 44: a drop of 12 to y 51
    fill(
        sim,
        BlockPos::new(0, 51, 40),
        BlockPos::new(15, 51, 60),
        stone,
    );
    // a wall in the first row of the next chunk (z 48), walked into from
    // the chunk before
    fill(
        sim,
        BlockPos::new(0, 52, 48),
        BlockPos::new(15, 53, 48),
        stone,
    );
}

fn teleport(sim: &mut Simulation, pos: Vec3) {
    sim.receive_packet(ClientboundPlayerPosition {
        id: 1,
        change: PositionMoveRotation {
            pos,
            delta: Vec3::ZERO,
            look_direction: LookDirection::default(),
        },
        relative: RelativeMovements::all_absolute(),
    });
}

/// A start position (teleported to, then two ticks not compared), or ticks
/// of one input.
enum Seg {
    To(Vec3),
    Hold(u32, Inputs),
}

fn walk(ticks: u32, walk: WalkDirection, jump: bool, sneak: bool, sprint: bool, yaw: f32) -> Seg {
    Seg::Hold(
        ticks,
        Inputs {
            walk,
            jump,
            sneak,
            sprint,
            look: LookDirection::new(yaw, 0.),
        },
    )
}

#[derive(Default, Debug)]
struct Seen {
    sprint: bool,
    crouch: bool,
    step_up: bool,
    water: bool,
    lava: bool,
    climb: bool,
    boat: bool,
    fall: bool,
    jump: bool,
    chunk_border_wall: bool,
}

/// One tick, checked: the state taken from the ECS, stepped with `inputs` on
/// the live world and on its snapshot (`snapshot_for`), then the client's own
/// tick with the same inputs; all three must end bit-equal. Returns the state
/// before the tick, the client's after it, and the number of colliders.
fn check_tick(sim: &mut Simulation, inputs: &Inputs, tick: u32) -> (PhysState, PhysState, usize) {
    let (mut state, env) = capture(sim.app.world(), sim.entity).expect("a local player");
    let colliders = capture_colliders(sim.app.world(), sim.entity);
    let before = state.clone();
    let mut on_snapshot = state.clone();
    {
        let world_holder = sim.component::<WorldHolder>();
        let world = world_holder.shared.read();
        let snapshot = snapshot_for(&world, &state).expect("a snapshot for the course's speeds");
        step(&mut state, inputs, &env.env(), &world, &colliders);
        step(
            &mut on_snapshot,
            inputs,
            &env.env(),
            &snapshot.world,
            &colliders,
        );
        assert!(
            !snapshot.take_read_outside(),
            "tick {tick}: the course's steps read only their snapshots"
        );
    }
    assert_eq!(
        key(&on_snapshot),
        key(&state),
        "tick {tick}: the step on the snapshot and on the live world differ"
    );

    sim.with_component_mut::<ClientMovementState>(|m| {
        m.move_direction = inputs.walk;
        m.trying_to_sprint = inputs.sprint;
        m.trying_to_crouch = inputs.sneak;
    });
    sim.with_component_mut::<Jumping>(|j| **j = inputs.jump);
    sim.with_component_mut::<LookDirection>(|l| *l = inputs.look);
    sim.tick();
    let (client, _) = capture(sim.app.world(), sim.entity).unwrap();
    assert_eq!(
        key(&state),
        key(&client),
        "tick {tick}: the forward model and the client differ"
    );
    (before, client, colliders.len())
}

#[test]
fn test_predict_step_matches_the_client_bit_for_bit() {
    let _lock = init();
    let mut sim = Simulation::new(ConnectionProtocol::Game);
    sim.receive_packet(default_login_packet());
    sim.tick();
    sim.receive_packet(ClientboundSetChunkCacheCenter { x: 0, z: 1 });
    for x in -1..=1 {
        for z in -1..=4 {
            sim.receive_packet(make_basic_empty_chunk(ChunkPos::new(x, z), (384 + 64) / 16));
        }
    }
    build(&mut sim);
    // a boat in the way, on the floor at z 8
    sim.receive_packet(ClientboundAddEntity {
        id: 100.into(),
        uuid: Uuid::from_u128(100),
        entity_type: EntityKind::OakBoat,
        position: Vec3::new(8.5, 64., 8.5),
        x_rot: 0,
        y_rot: 0,
        y_head_rot: 0,
        data: 0,
        movement: Default::default(),
    });
    teleport(&mut sim, Vec3::new(8.5, 64., 2.5));
    for _ in 0..5 {
        sim.tick();
    }

    use WalkDirection::*;
    let script = [
        walk(10, Forward, false, false, false, 0.),
        walk(10, None, false, false, false, 0.),
        // around the boat, then back to the middle
        walk(12, Forward, false, false, false, 30.),
        walk(12, Forward, false, false, true, -30.),
        walk(8, Forward, true, false, true, 0.),
        // slab and block
        walk(10, Forward, false, false, false, 0.),
        walk(10, Forward, true, false, false, 0.),
        // sneak off the block's edge: the edge guard stops it
        walk(20, Forward, false, true, false, 0.),
        walk(10, Forward, false, false, false, 0.),
        // the pool: in, swim, jump out
        walk(15, Forward, false, false, false, 0.),
        walk(15, Forward, true, false, true, 0.),
        walk(10, Forward, true, false, false, 0.),
        // the ladder: walk into it and climb, sneak on it, fall off
        walk(40, Forward, false, false, false, 0.),
        walk(10, Forward, true, false, false, 0.),
        walk(10, Forward, false, true, false, 0.),
        walk(30, None, false, false, false, 0.),
        // into the lava, swim in it
        Seg::To(Vec3::new(8.5, 64., 33.5)),
        walk(25, Forward, false, false, false, 0.),
        walk(20, Forward, true, false, false, 0.),
        // off the end and down
        Seg::To(Vec3::new(8.5, 64., 41.5)),
        walk(30, Forward, false, false, true, 0.),
        walk(40, None, false, false, false, 0.),
        // into the wall past the chunk border
        Seg::To(Vec3::new(8.5, 52., 45.5)),
        walk(15, Forward, false, false, false, 0.),
    ];

    let mut seen = Seen::default();
    let mut tick = 0;
    for seg in script {
        let (ticks, inputs) = match seg {
            Seg::To(pos) => {
                teleport(&mut sim, pos);
                sim.tick();
                sim.tick();
                continue;
            }
            Seg::Hold(ticks, inputs) => (ticks, inputs),
        };
        for _ in 0..ticks {
            let (before, client, colliders) = check_tick(&mut sim, &inputs, tick);
            if colliders > 0 {
                seen.boat |= before.physics.horizontal_collision;
            }
            let before_y = before.position.y;

            seen.sprint |= client.sprinting;
            seen.crouch |= client.crouching;
            seen.step_up |= client.physics.on_ground()
                && client.position.y - before_y > 0.1
                && client.position.y - before_y < 0.6;
            seen.water |= client.physics.is_in_water();
            seen.lava |= client.physics.is_in_lava();
            seen.climb |= client.on_climbable && client.position.y > 65.;
            seen.fall |= client.physics.fall_distance > 8.;
            seen.jump |= client.physics.velocity.y > 0.3;
            seen.chunk_border_wall |= client.physics.horizontal_collision
                && client.position.z > 47.
                && client.position.z < 48.;
            tick += 1;
        }
    }
    let s = &seen;
    assert!(
        s.sprint
            && s.crouch
            && s.step_up
            && s.water
            && s.lava
            && s.climb
            && s.boat
            && s.fall
            && s.jump
            && s.chunk_border_wall,
        "the course must exercise every part: {seen:?}"
    );
}

fn rocket(sim: &mut Simulation, id: i32) {
    let pos = sim.component::<azalea_entity::Position>();
    sim.receive_packet(ClientboundAddEntity {
        id: id.into(),
        uuid: Uuid::from_u128(id as u128),
        entity_type: EntityKind::FireworkRocket,
        position: *pos,
        x_rot: 0,
        y_rot: 0,
        y_head_rot: 0,
        data: 0,
        movement: Default::default(),
    });
    // attached to the player (entity id 0 in the test login)
    sim.receive_packet(ClientboundSetEntityData {
        id: id.into(),
        packed_items: EntityMetadataItems(vec![EntityDataItem {
            index: 9,
            value: EntityDataValue::OptionalUnsignedInt(OptionalUnsignedInt(Some(0))),
        }]),
    });
    // handled before the next checked tick's capture
    sim.update();
}

/// The parts the first course has no place for: bubble columns (up and
/// down), the glide start from a jump press with an elytra on, a glide, and
/// one and then two attached firework rockets.
#[test]
fn test_predict_step_glide_rockets_and_bubble_columns() {
    let _lock = init();
    let mut sim = Simulation::new(ConnectionProtocol::Game);
    sim.receive_packet(default_login_packet());
    sim.tick();
    sim.receive_packet(ClientboundSetChunkCacheCenter { x: 0, z: 0 });
    for x in -1..=1 {
        for z in -1..=1 {
            sim.receive_packet(make_basic_empty_chunk(ChunkPos::new(x, z), (384 + 64) / 16));
        }
    }
    let stone: BlockState = BlockKind::Stone.into();
    fill(
        &mut sim,
        BlockPos::new(0, 60, 0),
        BlockPos::new(8, 60, 4),
        stone,
    );
    let up: BlockState = blocks::BubbleColumn { drag: false }.into();
    let down: BlockState = blocks::BubbleColumn { drag: true }.into();
    fill(
        &mut sim,
        BlockPos::new(2, 61, 2),
        BlockPos::new(2, 70, 2),
        up,
    );
    fill(
        &mut sim,
        BlockPos::new(6, 61, 2),
        BlockPos::new(6, 70, 2),
        down,
    );
    let none = |ticks| walk(ticks, WalkDirection::None, false, false, false, 0.);

    let mut tick = 0;
    let mut run = |sim: &mut Simulation, seg: Seg| -> Vec<PhysState> {
        let mut out = Vec::new();
        match seg {
            Seg::To(pos) => {
                teleport(sim, pos);
                sim.tick();
                sim.tick();
            }
            Seg::Hold(ticks, inputs) => {
                for _ in 0..ticks {
                    out.push(check_tick(sim, &inputs, tick).1);
                    tick += 1;
                }
            }
        }
        out
    };

    // up the bubble column, then down the other
    run(&mut sim, Seg::To(Vec3::new(2.5, 61., 2.5)));
    let rose = run(&mut sim, none(30));
    let lift = rose.iter().map(|s| s.physics.velocity.y).fold(0., f64::max);
    assert!(lift > 0.2, "the up column lifts: {lift}");
    run(&mut sim, Seg::To(Vec3::new(6.5, 69., 2.5)));
    let sank = run(&mut sim, none(20));
    let sink = sank.iter().map(|s| s.physics.velocity.y).fold(0., f64::min);
    assert!(sink < -0.1, "the down column pulls: {sink}");

    // high up, the jump key sent once (the glide start needs a rising edge),
    // the elytra on
    run(&mut sim, Seg::To(Vec3::new(8.5, 250., 8.5)));
    run(
        &mut sim,
        walk(1, WalkDirection::None, true, false, false, 0.),
    );
    run(&mut sim, none(1));
    sim.receive_packet(ClientboundContainerSetSlot {
        container_id: 0,
        state_id: 1,
        slot: 6,
        item_stack: ItemKind::Elytra.into(),
    });
    sim.update();
    run(&mut sim, none(3));
    let glide = |ticks| {
        Seg::Hold(
            ticks,
            Inputs {
                look: LookDirection::new(0., 15.),
                ..Default::default()
            },
        )
    };
    let started = run(
        &mut sim,
        walk(1, WalkDirection::None, true, false, false, 0.),
    );
    assert!(started[0].fall_flying, "the jump press starts the glide");
    let plain = run(&mut sim, glide(30));
    assert!(plain.iter().all(|s| s.fall_flying));
    let speed = |s: &PhysState| s.physics.velocity.length();
    let plain_top = plain.iter().map(speed).fold(0., f64::max);
    rocket(&mut sim, 200);
    let one = run(&mut sim, glide(20));
    rocket(&mut sim, 201);
    let attached = |sim: &Simulation| capture(sim.app.world(), sim.entity).unwrap().1.rockets;
    assert_eq!(attached(&sim), 2, "both rockets attached");
    let two = run(&mut sim, glide(20));
    let one_top = one.iter().map(speed).fold(0., f64::max);
    assert!(
        one_top > plain_top + 0.3,
        "the rocket boosts: {plain_top} {one_top}"
    );
    assert!(two.iter().all(|s| s.fall_flying));
    sim.receive_packet(ClientboundRemoveEntities {
        entity_ids: vec![200.into(), 201.into()],
    });
    sim.update();
    assert_eq!(attached(&sim), 0, "the rockets gone");
    let after = run(&mut sim, glide(20));
    assert!(after.iter().all(|s| s.fall_flying));
}
