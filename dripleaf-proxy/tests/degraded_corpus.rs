//! The degraded encoder against the server's own chunk packets. Every block
//! entity's kind matches the block-to-kind table at its block state; the
//! synthesized set has exactly the server's positions and kinds; sign-type
//! entries from the store and the kinds whose data is empty come out equal to
//! the server's, the other kinds without their data (each counted).
//!
//! Fixture: `block-entity-chunks.bin`, the chunk packets with block entities
//! that a direct join to a Paper 1.21.4 server received. The world has a
//! sign, a hanging sign, a banner, a head, a chest and a campfire in chunk
//! 0,0 and again in chunk 6,0. Each frame is a u32 LE length, then the
//! packet id and body.

use std::io::Cursor;

use azalea::{
    core::position::ChunkBlockPos,
    protocol::packets::game::ClientboundGamePacket,
    world::{Chunk, chunk::block_entities::is_sign_kind},
};
use dripleaf_proxy::{codec::decode, degraded};

fn frames(bytes: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let n = u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap()) as usize;
        out.push(&bytes[i + 4..i + 4 + n]);
        i += 4 + n;
    }
    out
}

#[test]
fn the_degraded_encoder_matches_the_servers_block_entities() {
    let mut seen = 0;
    let mut without = 0;
    for raw in frames(include_bytes!("data/block-entity-chunks.bin")) {
        let ClientboundGamePacket::LevelChunkWithLight(p) =
            decode::<ClientboundGamePacket>(raw).unwrap()
        else {
            panic!("not a chunk packet");
        };
        let mut chunk = Chunk::read_with_dimension_height(
            &mut Cursor::new(&p.chunk_data.data[..]),
            384,
            -64,
            &p.chunk_data.heightmaps,
        )
        .unwrap();
        // the always-kept store holds the sign-type entries as sent
        for be in &p.chunk_data.block_entities {
            let pos = ChunkBlockPos {
                x: be.packed_xz >> 4,
                y: i32::from(be.y as i16),
                z: be.packed_xz & 15,
            };
            let state = chunk.get_block_state(&pos, -64).unwrap();
            assert_eq!(
                degraded::state_block_entity_kind(state),
                Some(be.kind),
                "the table at {pos:?} ({state:?})"
            );
            if degraded::data_is_empty(be.kind) {
                assert_eq!(
                    be.data,
                    degraded::empty_nbt(),
                    "{:?} sends no data",
                    be.kind
                );
            }
            if is_sign_kind(be.kind) {
                let mut nbt = Vec::new();
                azalea::buf::AzBuf::azalea_write(&be.data, &mut nbt).unwrap();
                assert!(chunk.block_entities.set(pos, be.kind, nbt.into()));
            }
            seen += 1;
        }
        let (synth, d) = degraded::synthesized_block_entities(&chunk, -64, true);
        let key = |b: &azalea::protocol::packets::game::c_level_chunk_with_light::BlockEntity| {
            (b.y, b.packed_xz, b.kind)
        };
        let mut server: Vec<_> = p.chunk_data.block_entities.clone();
        server.sort_by_key(key);
        assert_eq!(
            synth.iter().map(key).collect::<Vec<_>>(),
            server.iter().map(key).collect::<Vec<_>>(),
            "positions and kinds in chunk {},{}",
            p.x,
            p.z
        );
        for (s, v) in synth.iter().zip(&server) {
            if is_sign_kind(v.kind) || degraded::data_is_empty(v.kind) {
                assert_eq!(s.data, v.data, "{:?} equal to the server's", v.kind);
            } else {
                assert_eq!(s.data, degraded::empty_nbt());
                without += 1;
            }
        }
        assert_eq!(d.signs_blank, 0);
        assert_eq!(
            d.without_data,
            server
                .iter()
                .filter(|b| !is_sign_kind(b.kind) && !degraded::data_is_empty(b.kind))
                .count() as u32
        );
    }
    assert_eq!(seen, 12, "the fixture's block entities");
    assert_eq!(without, 2, "the two campfires");
}
