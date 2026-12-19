//! Chunk state is idempotent under the live queue. The replay
//! encodes a chunk lazily at some point k after T0 (the model holds frames
//! N+1..k), and the client then gets every chunk frame after N from the
//! live queue again. For random sequences of block updates and block entity
//! data (with ReplayStorage, so block entities are kept), a chunk encoded at
//! every k followed by the whole queue must give the same chunk as applying
//! the frames directly.

use azalea::block::BlockState;
use azalea_attach::encode;
use azalea_client::{
    attach_hooks::ReplayStorage, local_player::WorldHolder, test_utils::prelude::*,
};
use azalea_core::position::{BlockPos, ChunkPos};
use azalea_protocol::packets::{
    ConnectionProtocol, ProtocolPacket,
    game::{
        ClientboundBlockEntityData, ClientboundBlockUpdate, ClientboundGamePacket,
        ClientboundSetChunkCacheCenter,
    },
};
use azalea_registry::builtin::{BlockEntityKind, BlockKind};
use simdnbt::owned::{BaseNbt, Nbt, NbtCompound, NbtTag};

const SECTIONS: usize = (384 + 64) / 16;
const CHUNK: ChunkPos = ChunkPos { x: 0, z: 0 };

fn sim() -> Simulation {
    let mut s = Simulation::new(ConnectionProtocol::Game);
    s.receive_packet(default_login_packet());
    s.tick();
    let e = s.entity;
    s.app.world_mut().entity_mut(e).insert(ReplayStorage);
    s.receive_packet(ClientboundSetChunkCacheCenter { x: 0, z: 0 });
    s
}

/// The chunk as the model holds it, as a full chunk frame.
fn chunk_now(s: &Simulation) -> ClientboundGamePacket {
    let h = s.app.world().get::<WorldHolder>(s.entity).expect("world");
    let p = h.partial.read();
    let c = p.chunks.limited_get(&CHUNK).expect("chunk loaded");
    ClientboundGamePacket::LevelChunkWithLight(Box::new(encode::chunk_packet(CHUNK, &c.read())))
}

fn bytes(p: &ClientboundGamePacket) -> Vec<u8> {
    let mut v = Vec::new();
    p.write(&mut v).unwrap();
    v
}

fn sign(text: String) -> Nbt {
    Nbt::Some(BaseNbt::new(
        "",
        NbtCompound::from_values(vec![("text".into(), NbtTag::String(text.into()))]),
    ))
}

/// A deterministic sequence of chunk frames over a few positions (so they
/// overwrite each other): stone, dirt, air, or a sign with its block entity
/// data (and sometimes new data for a sign already there).
fn frames(seed: u64, n: usize) -> Vec<ClientboundGamePacket> {
    let mut x = seed;
    let mut next = move || {
        x = x
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (x >> 33) as u32
    };
    let mut out = Vec::new();
    while out.len() < n {
        let pos = BlockPos::new(
            (next() % 3) as i32,
            64 + (next() % 2) as i32,
            (next() % 3) as i32,
        );
        let kind = match next() % 4 {
            0 => BlockKind::Stone,
            1 => BlockKind::Dirt,
            2 => BlockKind::Air,
            _ => BlockKind::OakSign,
        };
        out.push(ClientboundGamePacket::BlockUpdate(ClientboundBlockUpdate {
            pos,
            block_state: BlockState::from(kind),
        }));
        if kind == BlockKind::OakSign {
            out.push(ClientboundGamePacket::BlockEntityData(
                ClientboundBlockEntityData {
                    pos,
                    block_entity_type: BlockEntityKind::Sign,
                    tag: sign(format!("s{}", next() % 100)),
                },
            ));
        }
    }
    out
}

fn apply(s: &mut Simulation, fs: &[ClientboundGamePacket]) {
    for f in fs {
        s.receive_packet(f.clone());
    }
    s.tick();
}

#[test]
fn a_chunk_encoded_at_any_point_then_the_queue_equals_the_direct_apply() {
    let _lock = init();
    for seed in [1, 7, 42] {
        let queue = frames(seed, 24);
        let first = ClientboundGamePacket::LevelChunkWithLight(Box::new(make_basic_empty_chunk(
            CHUNK, SECTIONS,
        )));
        let mut direct = sim();
        apply(&mut direct, std::slice::from_ref(&first));
        apply(&mut direct, &queue);
        let want = bytes(&chunk_now(&direct));

        // the bot's model at each point k (frames 1..k applied)
        let mut bot = sim();
        apply(&mut bot, std::slice::from_ref(&first));
        for k in 0..=queue.len() {
            if k > 0 {
                apply(&mut bot, &queue[k - 1..k]);
            }
            let encoded = chunk_now(&bot);
            let mut client = sim();
            apply(&mut client, &[encoded]);
            apply(&mut client, &queue);
            let got = bytes(&chunk_now(&client));
            if got != want {
                let at = got.iter().zip(&want).position(|(a, b)| a != b);
                let be = |p: &ClientboundGamePacket| match p {
                    ClientboundGamePacket::LevelChunkWithLight(c) => {
                        format!("{:?}", c.chunk_data.block_entities)
                    }
                    _ => String::new(),
                };
                for (i, f) in queue.iter().enumerate() {
                    match f {
                        ClientboundGamePacket::BlockUpdate(u)
                            if (u.pos.x, u.pos.y, u.pos.z) == (1, 64, 1) =>
                        {
                            eprintln!("{i}: block {:?}", u.block_state)
                        }
                        ClientboundGamePacket::BlockEntityData(u)
                            if (u.pos.x, u.pos.y, u.pos.z) == (1, 64, 1) =>
                        {
                            eprintln!("{i}: block entity data")
                        }
                        _ => {}
                    }
                }
                panic!(
                    "seed {seed}, chunk encoded after {k} frames: {} vs {} bytes, first difference at {at:?}\n\
                     client block entities {}\ndirect block entities {}",
                    got.len(),
                    want.len(),
                    be(&chunk_now(&client)),
                    be(&chunk_now(&direct)),
                );
            }
        }
    }
}
