//! The world epoch and the last teleport id come from the packets the bot
//! decoded (`ReceiveGamePacketEvent`), not from the frame tap, which is only
//! on during an attach. Over recorded streams they equal the values the
//! older tap-fed rule gave.
//!
//! Fixtures: the play-state frames of the kinds that move them (`Login`,
//! `Respawn`, `StartConfiguration`, `PlayerPosition`, with `SetTime` as
//! filler), in stream order, recorded on the bot's server link:
//! `play-marks-queue.bin` has ten logins through a queue server's
//! transfers, `play-marks-portal.bin` a portal `Respawn`. Each frame is a
//! u32 LE length, then the packet id and body.

use azalea_protocol::packets::{
    ProtocolPacket,
    game::{ClientboundGamePacket, ClientboundSetTime, ClientboundStartConfiguration},
};
use dripleaf_proxy::{
    codec::decode,
    ids::{frame_id, game_cb},
    plugin::StreamMarks,
};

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

/// The older tap-fed rule, as an earlier `Proxy::frame` computed it.
fn tap_fed(marks: &mut (u64, u32), raw: &[u8]) {
    let Some((id, _)) = frame_id(raw) else { return };
    match id {
        game_cb::LOGIN | game_cb::RESPAWN | game_cb::START_CONFIGURATION => marks.0 += 1,
        game_cb::PLAYER_POSITION => {
            if let Ok(ClientboundGamePacket::PlayerPosition(p)) = decode(raw) {
                marks.1 = p.id;
            }
        }
        _ => {}
    }
}

#[test]
fn epoch_and_teleport_id_from_events_equal_the_tap_fed_values() {
    for (name, bytes) in [
        ("queue", &include_bytes!("data/play-marks-queue.bin")[..]),
        ("portal", &include_bytes!("data/play-marks-portal.bin")[..]),
    ] {
        let mut tap = (0, 0);
        let mut events = StreamMarks::default();
        let mut moves = 0;
        for raw in frames(bytes) {
            tap_fed(&mut tap, raw);
            let p: ClientboundGamePacket = decode(raw).expect("recorded frame decodes");
            events.on_packet(&p);
            assert_eq!(
                (events.epoch, events.last_teleport),
                tap,
                "{name}: after {}",
                p.name()
            );
            moves += 1;
        }
        assert!(
            tap.0 > 0 && tap.1 > 0,
            "{name}: the stream moved both ({tap:?})"
        );
        eprintln!(
            "{name}: {moves} frames, epoch {}, last teleport {}",
            tap.0, tap.1
        );
    }
}

#[test]
fn start_configuration_is_reported() {
    let mut m = StreamMarks::default();
    assert!(m.on_packet(&ClientboundGamePacket::StartConfiguration(
        ClientboundStartConfiguration
    )));
    assert_eq!(m.epoch, 1);
    assert!(
        !m.on_packet(&ClientboundGamePacket::SetTime(ClientboundSetTime {
            game_time: 1,
            day_time: 1,
            tick_day_time: true,
        }))
    );
}
