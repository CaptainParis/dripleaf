//! The cost of physics prediction per simulated tick. The budget is at most
//! 20 µs. Each sample runs 100 ticks from a fresh copy of the state, and the
//! reported time is per tick. Building the snapshot (`World::snapshot`) is
//! measured separately, per build.

use std::{hint::black_box, sync::Arc};

use azalea_block::BlockState;
use azalea_core::position::{BlockPos, ChunkPos, Vec3};
use azalea_entity::{
    Attributes, LookDirection, Physics, PlayerAbilities, Pose, Position,
    dimensions::calculate_dimensions,
};
use azalea_physics::{
    client_movement::{ClientMovementState, WalkDirection},
    predict::{Inputs, NoEntityColliders, OwnedEnv, PhysState, step},
};
use azalea_registry::builtin::{BlockKind, EntityKind};
use azalea_world::{Chunk, ChunkStorage, World};
use criterion::{BatchSize, Criterion, Throughput, criterion_group, criterion_main};
use parking_lot::RwLock;

const TICKS: u64 = 100;

/// Stone floor at y 63 over x -16..32, z -16..64, a pool at z 20..40.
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
    for x in -16..32 {
        for z in -16..64 {
            world.chunks.set_block_state(BlockPos::new(x, 63, z), stone);
        }
        for z in 20..40 {
            world.chunks.set_block_state(BlockPos::new(x, 61, z), stone);
            world.chunks.set_block_state(BlockPos::new(x, 62, z), water);
            world.chunks.set_block_state(BlockPos::new(x, 63, z), water);
        }
    }
    (world, keep)
}

/// 3x3 columns whose sections at y -64..96 hold a pseudo-random mix of 32
/// block kinds.
fn mixed_world() -> (World, Vec<Arc<RwLock<Chunk>>>) {
    use azalea_registry::builtin::BlockKind as B;
    let kinds = [
        B::Stone,
        B::Granite,
        B::Diorite,
        B::Andesite,
        B::Deepslate,
        B::Dirt,
        B::GrassBlock,
        B::Gravel,
        B::Sand,
        B::Clay,
        B::CoalOre,
        B::IronOre,
        B::CopperOre,
        B::GoldOre,
        B::RedstoneOre,
        B::LapisOre,
        B::DiamondOre,
        B::Tuff,
        B::Calcite,
        B::Water,
        B::Lava,
        B::OakLog,
        B::OakLeaves,
        B::Cobblestone,
        B::MossyCobblestone,
        B::Obsidian,
        B::Netherrack,
        B::Basalt,
        B::Glowstone,
        B::Bedrock,
        B::Air,
        B::CaveAir,
    ];
    let mut world = World::from(ChunkStorage::new(384, -64));
    let mut keep = Vec::new();
    for cx in -1..=1 {
        for cz in -1..=1 {
            keep.push(world.chunks.upsert(ChunkPos::new(cx, cz), Chunk::default()));
        }
    }
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    for x in -16..32 {
        for z in -16..32 {
            for y in -64..96 {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let state: BlockState = kinds[(seed >> 59) as usize].into();
                world.chunks.set_block_state(BlockPos::new(x, y, z), state);
            }
        }
    }
    (world, keep)
}

fn state(pos: Vec3) -> PhysState {
    let dimensions = calculate_dimensions(EntityKind::Player, Pose::Standing);
    let mut physics = Physics::new(&dimensions, pos);
    physics.set_on_ground(true);
    PhysState {
        position: pos,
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
    }
}

fn bench(c: &mut Criterion) {
    let (world, _keep) = world();
    let env = OwnedEnv {
        abilities: PlayerAbilities::default(),
        enough_food_to_sprint: true,
        ..Default::default()
    };
    let mut group = c.benchmark_group("predict_step");
    group.throughput(Throughput::Elements(TICKS));
    let cases: [(&str, Vec3, Inputs, bool); 4] = [
        (
            "walk",
            Vec3::new(0.5, 64., 0.5),
            Inputs {
                walk: WalkDirection::Forward,
                ..Default::default()
            },
            false,
        ),
        (
            "sprint_jump",
            Vec3::new(0.5, 64., -10.5),
            Inputs {
                walk: WalkDirection::Forward,
                jump: true,
                sprint: true,
                ..Default::default()
            },
            false,
        ),
        (
            "swim",
            Vec3::new(0.5, 62., 22.5),
            Inputs {
                walk: WalkDirection::Forward,
                jump: true,
                ..Default::default()
            },
            false,
        ),
        (
            "glide",
            Vec3::new(0.5, 250., 0.5),
            Inputs {
                look: LookDirection::new(0., 10.),
                ..Default::default()
            },
            true,
        ),
    ];
    for (name, pos, inputs, glide) in cases {
        let mut start = state(pos);
        if glide {
            start.fall_flying = true;
            start.pose = Pose::FallFlying;
            start.physics.set_on_ground(false);
            start.physics.velocity = Vec3::new(0., 0., 1.);
        }
        group.bench_function(name, |b| {
            b.iter_batched(
                || start.clone(),
                |mut s| {
                    for _ in 0..TICKS {
                        step(&mut s, &inputs, &env.env(), &world, &NoEntityColliders);
                    }
                    black_box(s.position)
                },
                BatchSize::SmallInput,
            )
        });
    }
    group.finish();

    // building the snapshot, measured separately over 3x3 whole columns (24
    // sections each). Once on the course, which is mostly single-value air
    // sections, and once on terrain-like columns, where every block from y -64
    // to 96 is one of 32 kinds. Those use indirect palettes, like real terrain,
    // with air above.
    let mut group = c.benchmark_group("predict_snapshot");
    let center = BlockPos::new(0, 64, 0);
    group.bench_function("build", |b| b.iter(|| black_box(world.snapshot(center, 1))));
    let (mixed, _keep_mixed) = mixed_world();
    group.bench_function("build_mixed", |b| {
        b.iter(|| black_box(mixed.snapshot(center, 1)))
    });
    let snapshot = world.snapshot(center, 1);
    group.throughput(Throughput::Elements(TICKS));
    let walk = Inputs {
        walk: WalkDirection::Forward,
        ..Default::default()
    };
    let start = state(Vec3::new(0.5, 64., 0.5));
    group.bench_function("walk_on_snapshot", |b| {
        b.iter_batched(
            || start.clone(),
            |mut s| {
                for _ in 0..TICKS {
                    step(
                        &mut s,
                        &walk,
                        &env.env(),
                        &snapshot.world,
                        &NoEntityColliders,
                    );
                }
                black_box(s.position)
            },
            BatchSize::SmallInput,
        )
    });
    group.finish();
    let _ = Position::new(Vec3::ZERO);
}

criterion_group!(benches, bench);
criterion_main!(benches);
