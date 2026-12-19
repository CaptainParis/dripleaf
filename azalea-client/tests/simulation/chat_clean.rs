//! What a chat message looks like on the wire: without control characters,
//! at most 256 UTF-16 code units (the server disconnects for more), and not
//! sent at all when nothing is left of it.

use azalea_client::{
    client_chat::{ChatKind, handler::SendChatKindEvent},
    packet::game::Origin,
    test_utils::prelude::*,
};
use azalea_protocol::packets::{ConnectionProtocol, game::ServerboundGamePacket};

fn chat(simulation: &mut Simulation, text: &str, kind: ChatKind) {
    let entity = simulation.entity;
    simulation.write_message(SendChatKindEvent {
        entity,
        content: text.into(),
        kind,
        origin: Origin::Bot,
    });
}

/// The chat packets sent since the last call, as (is a command, text).
fn sent_chat(sent_packets: &SentPackets) -> Vec<(bool, String)> {
    let mut out = Vec::new();
    while let Some(packet) = sent_packets.next() {
        match packet {
            ServerboundGamePacket::Chat(p) => out.push((false, p.message)),
            ServerboundGamePacket::ChatCommand(p) => out.push((true, p.command)),
            _ => {}
        }
    }
    out
}

#[test]
fn a_message_with_nothing_left_of_it_is_not_sent() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let sent_packets = SentPackets::new(&mut simulation);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    sent_chat(&sent_packets);

    chat(&mut simulation, "", ChatKind::Message);
    chat(&mut simulation, "\n\t§\u{7f}", ChatKind::Message);
    simulation.tick();
    assert_eq!(sent_chat(&sent_packets), vec![]);

    // a lone `/` is an empty command, which vanilla does send
    chat(&mut simulation, "", ChatKind::Command);
    chat(&mut simulation, "hi\n there", ChatKind::Message);
    simulation.tick();
    assert_eq!(
        sent_chat(&sent_packets),
        vec![(true, String::new()), (false, "hi there".to_owned())]
    );
}

#[test]
fn a_message_is_cut_to_what_the_server_reads() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let sent_packets = SentPackets::new(&mut simulation);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    sent_chat(&sent_packets);

    // 200 characters, but 400 UTF-16 code units
    chat(&mut simulation, &"😀".repeat(200), ChatKind::Message);
    simulation.tick();
    let sent = sent_chat(&sent_packets);
    assert_eq!(sent, vec![(false, "😀".repeat(128))]);
}
