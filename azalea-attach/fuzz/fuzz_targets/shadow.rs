//! The attach proxy's shadow (what it keeps of the server's stream to replay to
//! a vanilla client) over any decoded packet sequence, then every replay
//! producer. Checks: no panic, and every packet the replay would send survives
//! a byte-exact serialize, decode, serialize round trip. The vanilla client
//! must parse what the proxy re-encodes.
//!
//! Input: frames of `[kind byte][u16 LE length][packet id and body]`. An odd
//! kind is a configuration packet, an even one a game packet.
#![no_main]

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use azalea_attach::{codec::decode, shadow::Shadow, store::SharedStore};
use azalea_protocol::{
    packets::{config::ClientboundConfigPacket, game::ClientboundGamePacket},
    write::serialize_packet,
};
use libfuzzer_sys::fuzz_target;

fn round_trips(p: &ClientboundGamePacket) {
    let raw = serialize_packet(p).expect("serialize");
    let back = decode::<ClientboundGamePacket>(&raw)
        .unwrap_or_else(|e| panic!("the replay's {p:?} doesn't decode: {e}"));
    let again = serialize_packet(&back).expect("serialize");
    assert_eq!(
        raw, again,
        "the replay's packet changes on a round trip: {p:?}"
    );
}

fuzz_target!(|data: &[u8]| {
    let mut shadow = Shadow::with_store(Arc::new(SharedStore::default()));
    let start = Instant::now();
    let mut now = start;
    let mut rest = data;
    while rest.len() >= 3 {
        let kind = rest[0];
        let len = u16::from_le_bytes([rest[1], rest[2]]) as usize;
        rest = &rest[3..];
        let (frame, tail) = rest.split_at(len.min(rest.len()));
        rest = tail;
        now += Duration::from_millis(50);
        if kind & 1 == 1 {
            if let Ok(p) = decode::<ClientboundConfigPacket>(frame) {
                shadow.config_packet(&Arc::new(p));
            }
        } else if let Ok(p) = decode::<ClientboundGamePacket>(frame) {
            shadow.game_packet(&Arc::new(p), Some(1), now);
        }
    }
    for p in shadow
        .own_player(now)
        .iter()
        .chain(shadow.maps().iter())
        .chain(shadow.hud(now).iter())
    {
        round_trips(p);
    }
    if let Some(b) = shadow.border(now) {
        round_trips(&ClientboundGamePacket::InitializeBorder(b));
    }
    for e in shadow.config_replay() {
        assert!(!e.raw.is_empty());
    }
});
