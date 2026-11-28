use std::{hint::black_box, io::Cursor};

use azalea_buf::AzBuf;
use azalea_core::{delta::QuantizedVelocity, entity_id::MinecraftEntityId, position::Vec3};
use azalea_protocol::packets::game::ClientboundAddEntity;
use azalea_registry::builtin::EntityKind;
use criterion::{Criterion, criterion_group, criterion_main};
use uuid::Uuid;

fn benchmark(c: &mut Criterion) {
    c.bench_function("c_add_entity", |b| {
        let mut buf = Vec::new();
        ClientboundAddEntity {
            id: MinecraftEntityId(1),
            uuid: Uuid::nil(),
            entity_type: EntityKind::Zombie,
            position: Vec3::new(1., 67., 0.),
            x_rot: 0,
            y_rot: 0,
            y_head_rot: 0,
            data: 0,
            movement: QuantizedVelocity::from_vec3(Vec3::new(0., -0.08, 0.)),
        }
        .azalea_write(&mut buf)
        .unwrap();
        b.iter(|| {
            black_box(ClientboundAddEntity::azalea_read(&mut Cursor::new(&buf)).unwrap());
        });
    });
}

/// A compressed frame (VarInt size, zlib) of `data`.
fn frame(data: &[u8]) -> Vec<u8> {
    use std::io::Read;

    use azalea_buf::AzBufVar;
    let mut v = Vec::new();
    (data.len() as u32).azalea_write_var(&mut v).unwrap();
    flate2::bufread::ZlibEncoder::new(data, flate2::Compression::default())
        .read_to_end(&mut v)
        .unwrap();
    v
}

/// The decoder before the reusable inflate state: a `ZlibDecoder` per frame.
fn fresh_decoder(frame: &[u8]) -> Box<[u8]> {
    use std::io::Read;

    use azalea_buf::AzBufVar;
    let mut stream = Cursor::new(frame);
    let n = u32::azalea_read_var(&mut stream).unwrap();
    let mut out = Vec::with_capacity((n as usize).min(1 << 20));
    flate2::read::ZlibDecoder::new(stream)
        .take(n as u64 + 1)
        .read_to_end(&mut out)
        .unwrap();
    out.into_boxed_slice()
}

fn inflate(c: &mut Criterion) {
    // chunk-like: 20 KB of low-entropy bytes; small: 300 bytes just over the
    // threshold
    let chunk: Vec<u8> = (0..20_000u32).map(|i| (i % 7 + i / 1000) as u8).collect();
    let small: Vec<u8> = (0..300u32).map(|i| (i * 31 % 251) as u8).collect();
    for (name, data) in [("chunk", &chunk), ("small", &small)] {
        let f = frame(data);
        c.bench_function(&format!("inflate_{name}_fresh"), |b| {
            b.iter(|| black_box(fresh_decoder(black_box(&f))));
        });
        c.bench_function(&format!("inflate_{name}_reused"), |b| {
            b.iter(|| {
                black_box(
                    azalea_protocol::read::compression_decoder(
                        &mut Cursor::new(black_box(&f[..])),
                        256,
                    )
                    .unwrap(),
                )
            });
        });
    }
}

criterion_group!(benches, benchmark, inflate);
criterion_main!(benches);
