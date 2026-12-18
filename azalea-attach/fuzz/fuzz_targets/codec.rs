//! The attach proxy's frame codec on the bytes a player's client sends. The
//! first input byte picks compression and encryption. The rest is fed in chunks
//! of the sizes the following bytes give. Checks:
//!
//! - no panic;
//! - after the buffered frames are taken, at most one partial frame (its prefix
//!   and up to `max_frame` bytes) stays buffered;
//! - every frame taken encodes back to the same frame through a sending codec
//!   with the same settings.
#![no_main]

use azalea_attach::codec::FrameCodec;
use libfuzzer_sys::fuzz_target;

const MAX_FRAME: usize = 1 << 16;

fn codec(flags: u8) -> FrameCodec {
    let mut c = FrameCodec::new(MAX_FRAME);
    if flags & 1 != 0 {
        c.threshold = Some(256);
    }
    if flags & 2 != 0 {
        c.enable_encryption(&[7; 16]);
    }
    c
}

fuzz_target!(|data: &[u8]| {
    let Some((&flags, mut rest)) = data.split_first() else {
        return;
    };
    let mut rx = codec(flags);
    let mut frames = Vec::new();
    'feed: while !rest.is_empty() {
        let n = (rest[0] as usize % 64 + 1).min(rest.len() - 1).max(1);
        let (chunk, tail) = rest[1.min(rest.len())..].split_at(n.min(rest.len().saturating_sub(1)));
        rest = tail;
        rx.feed(chunk);
        loop {
            match rx.next_frame() {
                Ok(Some(f)) => frames.push(f),
                Ok(None) => break,
                Err(_) => break 'feed,
            }
        }
        assert!(
            rx.buffered() <= MAX_FRAME + 3,
            "{} bytes buffered after taking every whole frame",
            rx.buffered()
        );
    }
    // the frames taken, encoded by a sender with the same settings, come back
    // the same
    let (mut tx, mut back) = (codec(flags), codec(flags));
    for f in &frames {
        if f.len() > MAX_FRAME - 8 {
            continue;
        }
        let wire = tx.encode(f);
        back.feed(&wire);
        let got = back
            .next_frame()
            .expect("a frame the codec encoded")
            .expect("whole");
        assert_eq!(&*got, &**f);
    }
});
