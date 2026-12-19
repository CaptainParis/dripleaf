use std::hint::black_box;

use azalea_block::{
    BlockState, BlockStates, BlockTrait,
    properties::{FacingCardinal, Waterlogged},
};
use azalea_registry::{Registry, builtin::BlockKind};
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};

fn random_states() -> Vec<BlockState> {
    (0..1024)
        .map(|_| BlockState::try_from(rand::random_range(0..=BlockState::MAX_STATE)).unwrap())
        .collect()
}

/// Benchmarks a lookup that goes from a [`BlockState`] to a small value, over
/// 1024 random states.
fn bench_lookup<T>(c: &mut Criterion, name: &str, lookup: impl Fn(BlockState) -> T) {
    c.bench_function(name, |b| {
        b.iter_batched_ref(
            random_states,
            |blocks| {
                for &block in blocks.iter() {
                    black_box(lookup(black_box(block)));
                }
            },
            BatchSize::LargeInput,
        );
    });
}

fn bench_lookups(c: &mut Criterion) {
    bench_lookup(c, "BlockKind from BlockState", |b| b.as_block_kind());
    bench_lookup(c, "BlockBehavior from BlockState", |b| b.behavior());
    bench_lookup(c, "counts_as_air", |b| b.counts_as_air());
    bench_lookup(c, "Waterlogged from BlockState", |b| {
        b.property::<Waterlogged>()
    });
    bench_lookup(c, "FacingCardinal from BlockState", |b| {
        b.property::<FacingCardinal>()
    });

    let kinds = (0..).map_while(BlockKind::from_u32).collect::<Vec<_>>();
    c.bench_function("BlockStates from every BlockKind", |b| {
        b.iter(|| BlockStates::from(black_box(&kinds[..])));
    });
}

fn bench_block(c: &mut Criterion) {
    c.bench_function("Box<dyn BlockTrait> from BlockState", |b| {
        b.iter_batched(
            random_states,
            |blocks| {
                for block in blocks {
                    black_box(block.boxed());
                }
            },
            BatchSize::LargeInput,
        );
    });

    c.bench_function("&dyn BlockTrait from BlockState", |b| {
        b.iter_batched(
            random_states,
            |blocks| {
                for block in blocks {
                    let r: &dyn BlockTrait = block.to_trait();
                    black_box(r);
                }
            },
            BatchSize::LargeInput,
        );
    });
}

criterion_group!(benches, bench_block, bench_lookups);
criterion_main!(benches);
