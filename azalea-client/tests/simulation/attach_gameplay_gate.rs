//! With the gameplay gate on, gameplay packets the bot sends on its own are
//! dropped and counted per packet name. Protocol upkeep and packets with the
//! proxy origin pass. Chat keeps its origin from `SendChatKindEvent` through
//! to the packet. The written report lists each written packet with its
//! origin. Without the gate, nothing is dropped.

use azalea_client::{
    attach_hooks::{GameplayGate, WRITTEN_CAP, WrittenGamePacket, WrittenGamePackets},
    client_chat::{ChatKind, handler::SendChatKindEvent},
    packet::game::{Origin, SendGamePacketEvent},
    test_utils::prelude::*,
};
use azalea_protocol::packets::{
    ConnectionProtocol,
    game::{ClientboundKeepAlive, ServerboundSwing, s_interact::InteractionHand},
};

fn swing() -> ServerboundSwing {
    ServerboundSwing {
        hand: InteractionHand::MainHand,
    }
}

fn written(simulation: &mut Simulation) -> Vec<WrittenGamePacket> {
    let mut out = Vec::new();
    simulation.with_component_mut::<WrittenGamePackets>(|w| out = std::mem::take(&mut w.packets));
    out
}

fn chat(simulation: &mut Simulation, text: &str, kind: ChatKind, origin: Origin) {
    let entity = simulation.entity;
    simulation.write_message(SendChatKindEvent {
        entity,
        content: text.into(),
        kind,
        origin,
    });
}

#[test]
fn gate_drops_bot_gameplay_and_passes_upkeep_and_proxy() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    // written means written to a network
    let _server = simulation.connect_socket();
    let entity = simulation.entity;
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert((GameplayGate::default(), WrittenGamePackets::default()));
    simulation.tick();
    written(&mut simulation);

    simulation.trigger(SendGamePacketEvent::new(entity, swing()));
    simulation.trigger(SendGamePacketEvent::new(entity, swing()));
    simulation.trigger(SendGamePacketEvent::from_proxy(entity, swing()));
    // keep-alive answers are the bot's in every phase
    simulation.receive_packet(ClientboundKeepAlive { id: 5 });
    chat(&mut simulation, "bot says", ChatKind::Message, Origin::Bot);
    chat(
        &mut simulation,
        "human says",
        ChatKind::Message,
        Origin::Proxy,
    );
    chat(&mut simulation, "tpa x", ChatKind::Command, Origin::Proxy);
    simulation.update();

    let w = written(&mut simulation);
    let names: Vec<(&str, Origin)> = w.iter().map(|w| (w.name, w.origin)).collect();
    assert!(names.contains(&("swing", Origin::Proxy)), "{names:?}");
    assert!(names.contains(&("keep_alive", Origin::Bot)), "{names:?}");
    assert!(names.contains(&("chat", Origin::Proxy)), "{names:?}");
    assert!(
        names.contains(&("chat_command", Origin::Proxy)),
        "{names:?}"
    );
    assert!(!names.contains(&("swing", Origin::Bot)), "{names:?}");
    assert!(!names.contains(&("chat", Origin::Bot)), "{names:?}");
    simulation.with_component::<GameplayGate>(|g| {
        assert_eq!(g.dropped.get("swing"), Some(&2));
        assert_eq!(g.dropped.get("chat"), Some(&1));
    });

    // gate off: the bot's packets go again
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .remove::<GameplayGate>();
    simulation.trigger(SendGamePacketEvent::new(entity, swing()));
    let w = written(&mut simulation);
    assert_eq!(
        w,
        [WrittenGamePacket {
            name: "swing",
            origin: Origin::Bot
        }]
    );
}

#[test]
fn bot_game_tick_packets_are_gated() {
    // The gate treats the packet the bot sends every tick (tick end) as
    // gameplay. While a human is attached, their client sends it.
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    // written means written to a network
    let _server = simulation.connect_socket();
    let entity = simulation.entity;
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert((GameplayGate::default(), WrittenGamePackets::default()));
    simulation.tick();
    simulation.tick();
    let w = written(&mut simulation);
    assert!(w.iter().all(|w| w.name != "client_tick_end"), "{w:?}");
    simulation.with_component::<GameplayGate>(|g| {
        assert!(
            g.dropped.get("client_tick_end").copied().unwrap_or(0) >= 2,
            "{g:?}"
        );
    });
}

#[test]
fn nothing_is_reported_without_a_network() {
    // A packet sent after the connection is gone isn't written, so it must
    // not close a ledger entry.
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let entity = simulation.entity;
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(WrittenGamePackets::default());
    simulation.trigger(SendGamePacketEvent::from_proxy(entity, swing()));
    simulation.tick();
    assert!(written(&mut simulation).is_empty());
}

#[test]
fn a_full_written_report_counts_instead_of_keeping() {
    // an owner that stops draining: past the cap, writes are counted only
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let _server = simulation.connect_socket();
    let entity = simulation.entity;
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(WrittenGamePackets::default());
    simulation.tick();
    written(&mut simulation);
    for _ in 0..WRITTEN_CAP + 5 {
        simulation.trigger(SendGamePacketEvent::from_proxy(entity, swing()));
    }
    simulation.with_component::<WrittenGamePackets>(|w| {
        assert_eq!(w.packets.len(), WRITTEN_CAP);
        assert!(w.packets.iter().all(|p| p.name == "swing"));
        assert_eq!(w.overflowed, 5);
    });
    // drained, it keeps again
    written(&mut simulation);
    simulation.trigger(SendGamePacketEvent::from_proxy(entity, swing()));
    simulation.with_component::<WrittenGamePackets>(|w| {
        assert_eq!((w.packets.len(), w.overflowed), (1, 5));
    });
}
