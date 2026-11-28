//! Micro benches with the same work in every build (the trees' own benches
//! differ between versions). The few API differences are the `cfg` blocks.
//!
//! - `shared/physics`: azalea's simulation app with one player standing on a
//!   stone floor of 8 x 8 chunks, ticked 200 times (all three builds). Each
//!   tick runs the app's Update and GameTick schedules; the player doesn't
//!   move, so this mostly measures the cost of a client tick.
//! - `shared/section_read/*`: decode one chunk section from the same bytes in
//!   the 1.21.4 wire format (the two 1.21.4 builds; 26.2 changed the format).

use std::{hint::black_box, io::Cursor};

use azalea::{
    pathfinder::simulation::{SimulatedPlayerBundle, SimulationSet},
    Vec3,
};
use azalea_core::position::{ChunkBlockPos, ChunkPos};
use azalea_world::{Chunk, ChunkStorage, PartialChunkStorage};
use criterion::{criterion_group, criterion_main, Criterion};

#[cfg(feature = "api-0-11")]
fn set_stone(chunk: &mut Chunk, pos: &ChunkBlockPos, min_y: i32) {
    chunk.set(pos, azalea_registry::Block::Stone.into(), min_y);
}
#[cfg(feature = "api-0-11")]
fn min_y(c: &ChunkStorage) -> i32 {
    c.min_y
}
#[cfg(feature = "api-0-16")]
fn set_stone(chunk: &mut Chunk, pos: &ChunkBlockPos, min_y: i32) {
    chunk.set_block_state(pos, azalea_registry::builtin::BlockKind::Stone.into(), min_y);
}
#[cfg(feature = "api-0-16")]
fn min_y(c: &ChunkStorage) -> i32 {
    c.min_y()
}

fn world(partial: &mut PartialChunkStorage, size: i32) -> ChunkStorage {
    let mut chunks = ChunkStorage::default();
    for x in -size..size {
        for z in -size..size {
            partial.set(&ChunkPos::new(x, z), Some(Chunk::default()), &mut chunks);
        }
    }
    let my = min_y(&chunks);
    for x in -size..size {
        for z in -size..size {
            let c = chunks.get(&ChunkPos::new(x, z)).unwrap();
            let mut c = c.write();
            for bx in 0..16u8 {
                for bz in 0..16u8 {
                    set_stone(&mut c, &ChunkBlockPos::new(bx, 1, bz), my);
                }
            }
        }
    }
    chunks
}

fn physics(c: &mut Criterion) {
    let mut partial = PartialChunkStorage::new(32);
    let w = world(&mut partial, 4);
    let mut sim = SimulationSet::new(w);
    c.bench_function("shared/physics (200 ticks)", |b| {
        b.iter(|| {
            let e = sim.spawn(SimulatedPlayerBundle::new(Vec3::new(0.5, 2.0, 0.5)));
            for _ in 0..200 {
                sim.tick();
            }
            sim.despawn(e);
        })
    });
}

fn varint(buf: &mut Vec<u8>, mut v: u32) {
    loop {
        if v & !0x7f == 0 {
            buf.push(v as u8);
            return;
        }
        buf.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
}

/// One section in the 1.21.4 wire format: block count, a block container with
/// `bits` bits per entry and `palette_len` entries (none for the global
/// palette), the long array with its length, random entries from a fixed
/// seed, then a single-value biome container.
fn section_bytes(bits: u8, palette_len: u32) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(&4096u16.to_be_bytes());
    buf.push(bits);
    let storage_bits: u32 = match bits {
        0 => 0,
        1..=4 => 4,
        5..=8 => bits as u32,
        _ => 15,
    };
    let global = bits > 8;
    if bits == 0 {
        varint(&mut buf, 1);
    } else if !global {
        varint(&mut buf, palette_len);
        for i in 0..palette_len {
            varint(&mut buf, 1 + i * 7);
        }
    }
    let words = if storage_bits == 0 { 0 } else { 4096usize.div_ceil(64 / storage_bits as usize) };
    varint(&mut buf, words as u32);
    let per_word = 64u32.checked_div(storage_bits).unwrap_or(0);
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let range = if global { 27_000 } else { palette_len.max(1) as u64 };
    for _ in 0..words {
        let mut word = 0u64;
        for j in 0..per_word {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            word |= ((seed >> 33) % range) << (j * storage_bits);
        }
        buf.extend_from_slice(&word.to_be_bytes());
    }
    // biomes: single value 0, no data
    buf.push(0);
    varint(&mut buf, 0);
    varint(&mut buf, 0);
    buf
}

#[cfg(feature = "api-0-11")]
fn read_section(b: &[u8]) -> (azalea_world::Section, u64) {
    use azalea_buf::AzaleaRead;
    let mut c = Cursor::new(b);
    let s = azalea_world::Section::azalea_read(&mut c).unwrap();
    (s, c.position())
}
#[cfg(feature = "api-0-16")]
fn read_section(b: &[u8]) -> (azalea_world::Section, u64) {
    use azalea_buf::AzBuf;
    let mut c = Cursor::new(b);
    let s = azalea_world::Section::azalea_read(&mut c).unwrap();
    (s, c.position())
}

fn section_read(c: &mut Criterion) {
    if cfg!(feature = "mc-26-2") {
        // the bytes are the 1.21.4 format; 26.2 reads sections differently
        return;
    }
    for (name, bits, palette_len) in [
        ("single value", 0, 1),
        ("linear, 4 bits, 5 entries", 4, 5),
        ("hashmap, 6 bits, 40 entries", 6, 40),
        ("global, 15 bits", 15, 0),
    ] {
        let bytes = section_bytes(bits, palette_len);
        // a section that doesn't parse, or leaves bytes, would make the number meaningless
        let (_, used) = read_section(&bytes);
        assert_eq!(used as usize, bytes.len(), "{name}: not all bytes read");
        c.bench_function(&format!("shared/section_read/{name}"), |b| {
            b.iter(|| black_box(read_section(black_box(&bytes[..]))))
        });
    }
}

criterion_group!(benches, physics, section_read);
criterion_main!(benches);
