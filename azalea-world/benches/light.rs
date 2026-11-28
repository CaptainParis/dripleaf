//! Storing the light of a chunk packet, and encoding it again for a replay.

use std::hint::black_box;

use azalea_core::bitset::BitSet;
use azalea_world::chunk::light::{ChunkLight, LIGHT_SECTION_BYTES, LightLayer};
use criterion::{Criterion, criterion_group, criterion_main};

/// One layer of a light packet: the layer, its mask and its arrays.
type Layer = (LightLayer, BitSet, Vec<Box<[u8]>>);

/// The light of a typical chunk packet.
///
/// Five sections hold data: block light underground and sky light at the
/// surface. The sky above is all 15, and the rest is all 0.
fn packet() -> [Layer; 2] {
    let gradient = |seed: usize| -> Box<[u8]> {
        (0..LIGHT_SECTION_BYTES)
            .map(|i| {
                let a = ((i / 256 + seed) % 16) as u8;
                let b = ((i / 16 + seed) % 16) as u8;
                a | (b << 4)
            })
            .collect()
    };
    let mut sky = BitSet::new(26);
    let mut sky_arrays = Vec::new();
    for k in 0..26 {
        sky.set(k);
        sky_arrays.push(match k {
            0..=8 => vec![0u8; LIGHT_SECTION_BYTES].into(),
            9 | 10 => gradient(k),
            _ => vec![0xFFu8; LIGHT_SECTION_BYTES].into(),
        });
    }
    let mut block = BitSet::new(26);
    let mut block_arrays = Vec::new();
    for k in 0..26 {
        block.set(k);
        block_arrays.push(match k {
            2..=4 => gradient(k),
            _ => vec![0u8; LIGHT_SECTION_BYTES].into(),
        });
    }
    [
        (LightLayer::Sky, sky, sky_arrays),
        (LightLayer::Block, block, block_arrays),
    ]
}

fn bench_light(c: &mut Criterion) {
    let p = packet();
    let empty = BitSet::new(0);
    let stored = || {
        let mut l = ChunkLight::new(24);
        for (layer, mask, arrays) in &p {
            l.apply(*layer, mask, &empty, arrays).unwrap();
        }
        l
    };
    c.bench_function("ChunkLight::apply (a chunk packet's light)", |b| {
        b.iter(|| black_box(stored()));
    });
    let l = stored();
    c.bench_function("ChunkLight::packet_layer (both layers)", |b| {
        b.iter(|| {
            black_box(l.packet_layer(LightLayer::Sky));
            black_box(l.packet_layer(LightLayer::Block));
        });
    });
}

criterion_group!(benches, bench_light);
criterion_main!(benches);
