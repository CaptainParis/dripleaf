//! Applies random light packets to a chunk's light, then encodes the light
//! for the replay with `encode::light_data`.
//!
//! The result must be the packet vanilla would send for the same light. The
//! test computes that packet from its random input:
//!
//! - a mask bit and an array for each section that got a valid array
//! - an empty bit for each section marked empty without a mask bit
//! - masks as wide as their highest set bit, as in vanilla's
//!   `BitSet.toLongArray`
//!
//! The packet must also stay the same after it is written and read again.

use std::sync::Arc;

use azalea::{
    core::bitset::BitSet,
    protocol::packets::game::{
        ClientboundGamePacket, ClientboundLightUpdate,
        c_light_update::ClientboundLightUpdatePacketData,
    },
    world::chunk::light::{ChunkLight, LIGHT_SECTION_BYTES, LightLayer},
};
use dripleaf_proxy::{codec, encode};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// One array: all 0, all 0xFF, a light gradient, noise, a bad length, or all
/// 0 or all 0xFF with one different byte.
fn array(r: &mut Rng) -> Box<[u8]> {
    match r.below(8) {
        0 => vec![0; LIGHT_SECTION_BYTES].into(),
        1 => vec![0xFF; LIGHT_SECTION_BYTES].into(),
        2 | 3 => {
            let s = r.below(16) as usize;
            (0..LIGHT_SECTION_BYTES)
                .map(|i| (((i / 128 + s) % 16) as u8) * 0x11)
                .collect()
        }
        4 => (0..LIGHT_SECTION_BYTES).map(|_| r.next() as u8).collect(),
        5 => vec![3; [0, 100, 2047, 2049][r.below(4) as usize]].into(),
        6 => {
            let mut a = vec![0u8; LIGHT_SECTION_BYTES];
            a[r.below(2048) as usize] = 0x5A;
            a.into()
        }
        _ => {
            let mut a = vec![0xFFu8; LIGHT_SECTION_BYTES];
            a[r.below(2048) as usize] = 0x0F;
            a.into()
        }
    }
}

fn bits(r: &mut Rng, n: usize, per_mille: u64) -> BitSet {
    // none, the chunk's width, a word, and past the end
    let width = [0, n, 64, 128][r.below(4) as usize];
    let mut b = BitSet::new(width);
    for k in 0..width {
        if r.below(1000) < per_mille {
            b.set(k);
        }
    }
    b
}

/// A mask of these bits, as wide as the highest.
fn trimmed(ks: &[usize]) -> BitSet {
    let mut b = BitSet::new(ks.last().map_or(0, |k| k + 1));
    for &k in ks {
        b.set(k);
    }
    b
}

/// What one packet layer looks like after it's applied to a new chunk of `n`
/// light sections, computed from the input.
fn canonical(
    n: usize,
    mask: &BitSet,
    empty: &BitSet,
    arrays: &[Box<[u8]>],
) -> (BitSet, BitSet, Vec<Box<[u8]>>) {
    let mut arrays = arrays.iter();
    let (mut set, mut empties, mut sent) = (Vec::new(), Vec::new(), Vec::new());
    for k in 0..n {
        if mask.index(k) {
            // a bad or missing array leaves the section never sent
            if let Some(a) = arrays.next().filter(|a| a.len() == LIGHT_SECTION_BYTES) {
                set.push(k);
                sent.push(a.clone());
            }
        } else if empty.index(k) {
            empties.push(k);
        }
    }
    (trimmed(&set), trimmed(&empties), sent)
}

#[test]
fn random_light_packets_replay_as_canonical_packets() {
    let mut r = Rng(0x11_6874_2026_1128);
    for round in 0..300 {
        let world = [24usize, 16, 0, 254][round % 4];
        let n = world + 2;
        let mut light = ChunkLight::new(world);
        let mut want = Vec::new();
        for layer in [LightLayer::Sky, LightLayer::Block] {
            let mask = bits(&mut r, n, 400);
            let empty = bits(&mut r, n, 200);
            let named = (0..mask.len()).filter(|&k| mask.index(k)).count();
            // fewer arrays than mask bits, as many, more
            let count = (named as i64 + r.below(5) as i64 - 2).max(0) as usize;
            let arrays: Vec<Box<[u8]>> = (0..count).map(|_| array(&mut r)).collect();
            let _ = light.apply(layer, &mask, &empty, &arrays);
            want.push(canonical(n, &mask, &empty, &arrays));
        }
        let [
            (sky_y_mask, empty_sky_y_mask, sky),
            (block_y_mask, empty_block_y_mask, block),
        ] = <[_; 2]>::try_from(want).unwrap();
        let want = ClientboundLightUpdatePacketData {
            sky_y_mask,
            block_y_mask,
            empty_sky_y_mask,
            empty_block_y_mask,
            sky_updates: Arc::new(sky.into_boxed_slice()),
            block_updates: Arc::new(block.into_boxed_slice()),
        };
        let got = encode::light_data(&light);
        assert_eq!(got, want, "round {round}");

        // through the wire and back: the same packet, and the same light
        let p = ClientboundGamePacket::LightUpdate(ClientboundLightUpdate {
            x: 3,
            z: -2,
            light_data: got,
        });
        let raw = azalea::protocol::write::serialize_packet(&p).unwrap();
        let back: ClientboundGamePacket = codec::decode(&raw).unwrap();
        assert_eq!(back, p, "round {round}");
        let ClientboundGamePacket::LightUpdate(back) = back else {
            panic!()
        };
        let l = &back.light_data;
        let mut again = ChunkLight::new(world);
        again
            .apply(
                LightLayer::Sky,
                &l.sky_y_mask,
                &l.empty_sky_y_mask,
                &l.sky_updates,
            )
            .unwrap();
        again
            .apply(
                LightLayer::Block,
                &l.block_y_mask,
                &l.empty_block_y_mask,
                &l.block_updates,
            )
            .unwrap();
        assert_eq!(again, light, "round {round}");
    }
}
