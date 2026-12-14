//! Leaving the End through its exit portal for the first time removes the
//! player from every level and sends `WIN_GAME` (param 0). This matches
//! vanilla 1.21.4 `EndPortalBlock.entityInside` ->
//! `ServerPlayer.showEndCredits` with `!seenCredits`. The server respawns the
//! player in the overworld only when the client answers `PERFORM_RESPAWN`;
//! vanilla sends it when the credits screen closes. The client answers at
//! once by default, or after `CreditsRespawnDelay`.

use std::time::Duration;

use azalea_client::{respawn::CreditsRespawnDelay, test_utils::prelude::*};
use azalea_protocol::packets::{
    ConnectionProtocol,
    game::{
        ClientboundGameEvent, ServerboundGamePacket,
        c_game_event::EventType,
        s_client_command::{Action, ServerboundClientCommand},
    },
};
use azalea_registry::{DataRegistry, data::DimensionKind, identifier::Identifier};
use azalea_world::WorldName;

fn respawns(sent: &SentPackets) -> usize {
    let mut n = 0;
    while let Some(p) = sent.next() {
        if matches!(
            p,
            ServerboundGamePacket::ClientCommand(ServerboundClientCommand {
                action: Action::PerformRespawn
            })
        ) {
            n += 1;
        }
    }
    n
}

fn in_the_end() -> (Simulation, SentPackets) {
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(make_basic_login_packet(
        DimensionKind::new_raw(0),
        Identifier::new("minecraft:the_end"),
    ));
    simulation.tick();
    let sent = SentPackets::new(&mut simulation);
    (simulation, sent)
}

fn win_game(param: f32) -> ClientboundGameEvent {
    ClientboundGameEvent {
        event: EventType::WinGame,
        param,
    }
}

#[test]
fn win_game_answers_perform_respawn() {
    let _lock = init();
    // 1.21.4 sends param 0; the client doesn't read it, so 1 is the same
    for param in [0.0, 1.0] {
        let (mut simulation, sent) = in_the_end();
        simulation.receive_packet(win_game(param));
        simulation.update();
        assert_eq!(respawns(&sent), 1, "param {param}");
        simulation.update();
        assert_eq!(respawns(&sent), 0, "param {param}: only once");

        // the server's answer: a respawn into the overworld
        simulation.receive_packet(make_basic_respawn_packet(
            DimensionKind::new_raw(0),
            Identifier::new("minecraft:overworld"),
        ));
        simulation.tick();
        assert_eq!(
            *simulation.component::<WorldName>(),
            Identifier::new("minecraft:overworld")
        );
    }
}

#[test]
fn other_game_events_send_no_respawn() {
    let _lock = init();
    let (mut simulation, sent) = in_the_end();
    for event in [
        EventType::NoRespawnBlockAvailable,
        EventType::StartRaining,
        EventType::StopRaining,
        EventType::ArrowHitPlayer,
        EventType::RainLevelChange,
        EventType::ImmediateRespawn,
        EventType::WaitForLevelChunks,
    ] {
        simulation.receive_packet(ClientboundGameEvent { event, param: 0.0 });
        simulation.update();
    }
    assert_eq!(respawns(&sent), 0);
}

#[test]
fn win_game_respawn_waits_for_the_configured_delay() {
    let _lock = init();
    let (mut simulation, sent) = in_the_end();
    simulation
        .app
        .insert_resource(CreditsRespawnDelay(Duration::from_secs(2)));
    simulation.receive_packet(win_game(0.0));
    simulation.update();
    assert_eq!(respawns(&sent), 0, "not before the delay");
    // a second WinGame 1 s later, while one is pending, keeps the first
    // deadline (2 s; a reset would make it 3 s)
    std::thread::sleep(Duration::from_millis(1000));
    simulation.receive_packet(win_game(0.0));
    simulation.update();
    assert_eq!(respawns(&sent), 0);
    // 2.4 s: 0.4 s past the first deadline, 0.6 s before a reset one
    std::thread::sleep(Duration::from_millis(1400));
    simulation.update();
    assert_eq!(respawns(&sent), 1, "sent once the first deadline passed");
    simulation.update();
    simulation.update();
    assert_eq!(respawns(&sent), 0, "and only once");
}

// a Respawn that comes while one waits (the server, a plugin or a death moved
// us anyway) cancels it: a PERFORM_RESPAWN after it would be stale
#[test]
fn a_respawn_cancels_the_pending_credits_respawn() {
    let _lock = init();
    let (mut simulation, sent) = in_the_end();
    simulation
        .app
        .insert_resource(CreditsRespawnDelay(Duration::from_secs(1)));
    simulation.receive_packet(win_game(0.0));
    simulation.update();
    simulation.receive_packet(make_basic_respawn_packet(
        DimensionKind::new_raw(0),
        Identifier::new("minecraft:overworld"),
    ));
    simulation.update();
    std::thread::sleep(Duration::from_millis(1200));
    simulation.update();
    simulation.update();
    assert_eq!(respawns(&sent), 0, "no stale PERFORM_RESPAWN");
}
