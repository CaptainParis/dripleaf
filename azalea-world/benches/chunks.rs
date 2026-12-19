use std::{hint::black_box, io::Cursor};

use azalea_buf::{AzBuf, AzBufVar};
use azalea_core::position::{BlockPos, ChunkBlockPos, ChunkPos};
use azalea_registry::builtin::BlockKind;
use azalea_world::{BitStorage, Chunk, ChunkStorage, Section};
use criterion::{BatchSize, Bencher, Criterion, criterion_group, criterion_main};

fn bench_chunks(c: &mut Criterion) {
    c.bench_function("Chunk::set", |b| {
        b.iter(|| {
            let mut chunk = Chunk::default();

            for x in 0..16 {
                for z in 0..16 {
                    chunk.set_block_state(
                        &ChunkBlockPos::new(x, 1, z),
                        BlockKind::Bedrock.into(),
                        0,
                    );
                }
            }

            black_box(chunk);
        });
    });

    c.bench_function("ChunkStorage::get_block_state", |b| {
        b.iter(|| {
            let mut storage = ChunkStorage::default();

            let chunk = storage.upsert(ChunkPos::new(0, 0), Chunk::default());

            for x in 0..16 {
                for z in 0..16 {
                    for y in 0..16 {
                        black_box(storage.get_block_state(BlockPos::new(x, y, z)));
                    }
                }
            }

            black_box(chunk);
        });
    });
}

fn bench_bitstorage_with(b: &mut Bencher, bits: usize, size: usize) {
    let mut storage = BitStorage::new(bits, size, None).unwrap();
    b.iter_batched(
        || {
            // let index = rand
            let mut vec = Vec::with_capacity(size);
            for _ in 0..size {
                vec.push(rand::random_range(0..size));
            }
            vec
        },
        |indices| {
            for index in indices {
                storage.set(index, 1);
            }
        },
        BatchSize::SmallInput,
    );
    black_box(storage);
}

fn bench_bitstorage(c: &mut Criterion) {
    // reads of a whole section, in order and scattered, at the widths chunks
    // use (4 to 8 bits for block palettes, 15 for the global palette)
    for bits in [4usize, 5, 8, 15] {
        let mut s = BitStorage::new(bits, 4096, None).unwrap();
        for i in 0..4096 {
            s.set(
                i,
                (i as u64).wrapping_mul(2_654_435_761) & ((1 << bits) - 1),
            );
        }
        c.bench_function(
            &format!("BitStorage::get x4096 ({bits} bits, in order)"),
            |b| {
                b.iter(|| {
                    let s = black_box(&s);
                    (0..4096).fold(0u64, |a, i| a.wrapping_add(s.get(i)))
                })
            },
        );
        c.bench_function(
            &format!("BitStorage::get x4096 ({bits} bits, scattered)"),
            |b| {
                b.iter(|| {
                    let s = black_box(&s);
                    (0..4096usize).fold(0u64, |a, i| a.wrapping_add(s.get((i * 1597) & 4095)))
                })
            },
        );
    }
    c.bench_function("BitStorage::set (1 bit per entry)", |b| {
        bench_bitstorage_with(b, 1, 4096)
    });
    c.bench_function("BitStorage::set (2 bits per entry)", |b| {
        bench_bitstorage_with(b, 2, 4096)
    });
    c.bench_function("BitStorage::set (3 bits per entry)", |b| {
        bench_bitstorage_with(b, 3, 4096)
    });
}

/// One chunk section in the 1.21.4 wire format: block count, a block state
/// container with `bits` bits per entry and `palette_len` palette entries
/// (none for the global palette), random entries from a fixed seed, then a
/// single-value biome container.
fn section_bytes(bits: u8, palette_len: u32) -> Vec<u8> {
    let mut buf = Vec::new();
    4096u16.azalea_write(&mut buf).unwrap();
    bits.azalea_write(&mut buf).unwrap();
    // the storage is 4 bits wide for a linear palette sent with 1 to 4 bits
    let storage_bits = match bits {
        0 => 0,
        1..=4 => 4,
        5..=8 => bits as u32,
        _ => 15,
    };
    let global = bits > 8;
    if bits == 0 {
        1u32.azalea_write_var(&mut buf).unwrap();
    } else if !global {
        palette_len.azalea_write_var(&mut buf).unwrap();
        for i in 0..palette_len {
            (1 + i * 7).azalea_write_var(&mut buf).unwrap();
        }
    }
    let words = if storage_bits == 0 {
        0
    } else {
        4096usize.div_ceil(64 / storage_bits as usize)
    };
    (words as u32).azalea_write_var(&mut buf).unwrap();
    let per_word = 64u32.checked_div(storage_bits).unwrap_or(0);
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let range = if global {
        27_000
    } else {
        palette_len.max(1) as u64
    };
    for _ in 0..words {
        let mut word = 0u64;
        for j in 0..per_word {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            word |= ((seed >> 33) % range) << (j * storage_bits);
        }
        word.azalea_write(&mut buf).unwrap();
    }
    // biomes: single value, no data
    0u8.azalea_write(&mut buf).unwrap();
    0u32.azalea_write_var(&mut buf).unwrap();
    0u32.azalea_write_var(&mut buf).unwrap();
    buf
}

fn bench_section_read(c: &mut Criterion) {
    for (name, bits, palette_len) in [
        ("single value", 0, 1),
        ("linear, 4 bits, 5 entries", 4, 5),
        ("hashmap, 6 bits, 40 entries", 6, 40),
        ("global, 15 bits", 15, 0),
    ] {
        let bytes = section_bytes(bits, palette_len);
        // a section that doesn't parse would make the numbers meaningless
        Section::azalea_read(&mut Cursor::new(&bytes[..])).unwrap();
        c.bench_function(&format!("Section::read ({name})"), |b| {
            b.iter(|| {
                black_box(Section::azalea_read(&mut Cursor::new(black_box(&bytes[..]))).unwrap())
            })
        });
    }
}

/// Every block of a section read from the wire, one palette kind each: the
/// hot path of block lookups.
fn bench_section_get(c: &mut Criterion) {
    for (name, bits, palette_len) in [
        ("single value", 0, 1),
        ("linear, 4 bits, 5 entries", 4, 5),
        ("hashmap, 6 bits, 40 entries", 6, 40),
        ("global, 15 bits", 15, 0),
    ] {
        let section =
            Section::azalea_read(&mut Cursor::new(&section_bytes(bits, palette_len)[..])).unwrap();
        c.bench_function(&format!("PalettedContainer::get_at_index ({name})"), |b| {
            b.iter(|| {
                let states = black_box(&section).states();
                for i in 0..4096 {
                    black_box(states.get_at_index(i));
                }
            })
        });
    }
}

criterion_group!(
    benches,
    bench_chunks,
    bench_bitstorage,
    bench_section_read,
    bench_section_get
);
criterion_main!(benches);
