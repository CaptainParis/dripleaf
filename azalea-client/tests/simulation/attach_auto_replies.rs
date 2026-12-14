//! Muted auto-reply switches stop the replies Azalea sends on its own and
//! count them instead. The replies covered are the teleport accept and its
//! move, pong, chunk batch received, and client tick end. The packets still
//! update the client state. Keep-alive has no switch. Once unmuted, the
//! replies are sent again.

use azalea_client::{attach_hooks::AutoReplies, chunks::ChunkBatchInfo, test_utils::prelude::*};
use azalea_core::position::Vec3;
use azalea_entity::{LookDirection, Position};
use azalea_protocol::{
    common::movements::{PositionMoveRotation, RelativeMovements},
    packets::{
        ConnectionProtocol,
        game::{
            ClientboundChunkBatchFinished, ClientboundChunkBatchStart, ClientboundKeepAlive,
            ClientboundPing, ClientboundPlayerPosition, ServerboundGamePacket,
        },
    },
};

fn names(sent: &SentPackets) -> Vec<&'static str> {
    use azalea_protocol::packets::ProtocolPacket;
    let mut out = Vec::new();
    while let Some(p) = sent.next() {
        out.push(ServerboundGamePacket::name(&p));
    }
    out
}

fn position(id: u32, x: f64) -> ClientboundPlayerPosition {
    ClientboundPlayerPosition {
        id,
        change: PositionMoveRotation {
            pos: Vec3::new(x, 64., 0.5),
            delta: Vec3::ZERO,
            look_direction: LookDirection::default(),
        },
        relative: RelativeMovements::all_absolute(),
    }
}

#[test]
fn muted_replies_are_not_sent_and_counted() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    assert!(simulation.has_component::<ChunkBatchInfo>());
    let mut replies = AutoReplies::default();
    replies.set_all(true);
    let entity = simulation.entity;
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(replies);
    let sent = SentPackets::new(&mut simulation);

    simulation.receive_packet(position(7, 100.5));
    simulation.receive_packet(ClientboundPing { id: 3 });
    simulation.receive_packet(ClientboundChunkBatchStart);
    simulation.receive_packet(ClientboundChunkBatchFinished { batch_size: 0 });
    simulation.receive_packet(ClientboundKeepAlive { id: 9 });
    simulation.tick();
    simulation.tick();

    let n = names(&sent);
    assert_eq!(n, ["keep_alive"], "only the keep-alive answer goes");
    // the teleport still moved the model
    assert_eq!(simulation.component::<Position>().x, 100.5);
    let r = simulation.component::<AutoReplies>();
    assert_eq!(r.teleport_accept.muted_count, 1);
    assert_eq!(r.pong.muted_count, 1);
    assert_eq!(r.chunk_batch_received.muted_count, 1);
    assert!(r.client_tick_end.muted_count >= 2, "{r:?}");

    simulation.with_component_mut::<AutoReplies>(|r| r.set_all(false));
    simulation.receive_packet(position(8, 200.5));
    simulation.receive_packet(ClientboundPing { id: 4 });
    simulation.receive_packet(ClientboundChunkBatchStart);
    simulation.receive_packet(ClientboundChunkBatchFinished { batch_size: 0 });
    simulation.tick();
    let n = names(&sent);
    for want in [
        "accept_teleportation",
        "move_player_pos_rot",
        "pong",
        "chunk_batch_received",
        "client_tick_end",
    ] {
        assert!(n.contains(&want), "{want} in {n:?}");
    }
}

#[test]
fn muted_player_loaded_still_marks_the_player_loaded() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let mut replies = AutoReplies::default();
    replies.player_loaded.muted = true;
    let entity = simulation.entity;
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(replies);
    let sent = SentPackets::new(&mut simulation);
    simulation.receive_packet(
        azalea_protocol::packets::game::ClientboundSetChunkCacheCenter { x: 0, z: 0 },
    );
    simulation.receive_packet(make_basic_empty_chunk(
        azalea_core::position::ChunkPos::new(0, 0),
        (384 + 64) / 16,
    ));
    simulation.receive_packet(position(1, 8.5));
    for _ in 0..3 {
        simulation.tick();
    }
    assert!(!names(&sent).contains(&"player_loaded"));
    assert_eq!(
        simulation
            .component::<AutoReplies>()
            .player_loaded
            .muted_count,
        1
    );
    assert!(simulation.has_component::<azalea_entity::HasClientLoaded>());
}

#[test]
fn muted_client_information_is_not_sent_and_counted() {
    // Azalea sends client information when it leaves the login state. The
    // simulation starts past login, so the test leaves login by hand. It
    // inserts the login marker and then removes it, as the login handler does.
    use std::sync::Arc;

    use azalea_client::packet::{config::SendConfigPacketEvent, login::InLoginState};
    use azalea_protocol::packets::config::ServerboundConfigPacket;
    use bevy_ecs::observer::On;
    use parking_lot::Mutex;

    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Configuration);
    let entity = simulation.entity;
    let sent = Arc::new(Mutex::new(0));
    let s = sent.clone();
    simulation
        .app
        .add_observer(move |e: On<SendConfigPacketEvent>| {
            if e.sent_by == entity
                && matches!(e.packet, ServerboundConfigPacket::ClientInformation(_))
            {
                *s.lock() += 1;
            }
        });
    let leave_login = |simulation: &mut Simulation| {
        simulation
            .app
            .world_mut()
            .entity_mut(entity)
            .insert(InLoginState);
        simulation.tick();
        simulation
            .app
            .world_mut()
            .entity_mut(entity)
            .remove::<InLoginState>();
        simulation.tick();
    };

    let mut replies = AutoReplies::default();
    replies.client_information.muted = true;
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(replies);
    leave_login(&mut simulation);
    assert_eq!(*sent.lock(), 0);
    assert_eq!(
        simulation
            .component::<AutoReplies>()
            .client_information
            .muted_count,
        1
    );

    simulation.with_component_mut::<AutoReplies>(|r| r.set_all(false));
    leave_login(&mut simulation);
    assert_eq!(*sent.lock(), 1, "unmuted, it goes");
    assert_eq!(
        simulation
            .component::<AutoReplies>()
            .client_information
            .muted_count,
        1
    );
}

fn client_commands(sent: &SentPackets) -> usize {
    names(sent)
        .iter()
        .filter(|n| **n == "client_command")
        .count()
}

fn win_game() -> azalea_protocol::packets::game::ClientboundGameEvent {
    use azalea_protocol::packets::game::{ClientboundGameEvent, c_game_event::EventType};
    ClientboundGameEvent {
        event: EventType::WinGame,
        param: 0.,
    }
}

fn credits_delay(simulation: &mut Simulation, delay: std::time::Duration) {
    simulation
        .app
        .world_mut()
        .insert_resource(azalea_client::respawn::CreditsRespawnDelay(delay));
}

fn credits_muted(simulation: &mut Simulation, muted: bool) {
    simulation.with_component_mut::<AutoReplies>(|r| r.credits_respawn.muted = muted);
}

fn joined_with_replies() -> (Simulation, SentPackets) {
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let entity = simulation.entity;
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(AutoReplies::default());
    let sent = SentPackets::new(&mut simulation);
    (simulation, sent)
}

#[test]
fn muted_credits_respawn_is_owed_until_unmuted() {
    // PERFORM_RESPAWN after the end credits (WinGame). While a human is
    // attached, their client answers it. If the human leaves during the
    // credits, the bot answers instead.
    use azalea_client::respawn::MutedCreditsRespawn;
    let _lock = init();
    let (mut simulation, sent) = joined_with_replies();
    credits_muted(&mut simulation, true);
    simulation.receive_packet(win_game());
    simulation.tick();
    simulation.tick();
    assert_eq!(client_commands(&sent), 0);
    assert_eq!(
        simulation
            .component::<AutoReplies>()
            .credits_respawn
            .muted_count,
        1
    );
    assert!(simulation.has_component::<MutedCreditsRespawn>());
    // unmuted (the human detached in the credits): the bot answers, once
    credits_muted(&mut simulation, false);
    simulation.tick();
    simulation.tick();
    assert_eq!(client_commands(&sent), 1);
    assert!(!simulation.has_component::<MutedCreditsRespawn>());
    simulation.tick();
    assert_eq!(client_commands(&sent), 0);
    // unmuted, a new one goes at once
    simulation.receive_packet(win_game());
    simulation.tick();
    assert_eq!(client_commands(&sent), 1);
}

#[test]
fn muted_credits_respawn_is_not_owed_after_the_server_respawned_us() {
    // the human's client answered: the server's Respawn ends the credits
    use azalea_client::respawn::MutedCreditsRespawn;
    use azalea_registry::DataRegistry;
    let _lock = init();
    let (mut simulation, sent) = joined_with_replies();
    credits_muted(&mut simulation, true);
    simulation.receive_packet(win_game());
    simulation.tick();
    assert!(simulation.has_component::<MutedCreditsRespawn>());
    let mut respawn = make_basic_respawn_packet(
        azalea_registry::data::DimensionKind::new_raw(0),
        azalea_registry::identifier::Identifier::new("minecraft:overworld"),
    );
    respawn.data_to_keep = 3;
    simulation.receive_packet(respawn);
    simulation.tick();
    assert!(!simulation.has_component::<MutedCreditsRespawn>());
    credits_muted(&mut simulation, false);
    simulation.tick();
    simulation.tick();
    assert_eq!(client_commands(&sent), 0);
}

#[test]
fn a_delayed_credits_respawn_muted_when_due_is_owed() {
    use azalea_client::respawn::{MutedCreditsRespawn, PendingCreditsRespawn};
    let _lock = init();
    let (mut simulation, sent) = joined_with_replies();
    credits_delay(&mut simulation, std::time::Duration::from_millis(50));
    simulation.receive_packet(win_game());
    simulation.tick();
    // handled unmuted: waiting for the delay
    assert!(simulation.has_component::<PendingCreditsRespawn>());
    assert_eq!(client_commands(&sent), 0);
    credits_muted(&mut simulation, true);
    std::thread::sleep(std::time::Duration::from_millis(60));
    simulation.tick();
    simulation.tick();
    assert_eq!(client_commands(&sent), 0);
    assert!(!simulation.has_component::<PendingCreditsRespawn>());
    assert!(simulation.has_component::<MutedCreditsRespawn>());
    assert_eq!(
        simulation
            .component::<AutoReplies>()
            .credits_respawn
            .muted_count,
        1
    );
    credits_muted(&mut simulation, false);
    simulation.tick();
    assert_eq!(client_commands(&sent), 1);
    assert!(!simulation.has_component::<MutedCreditsRespawn>());
}

fn gate(simulation: &mut Simulation, on: bool) {
    use azalea_client::attach_hooks::GameplayGate;
    let entity = simulation.entity;
    let mut e = simulation.app.world_mut().entity_mut(entity);
    if on {
        e.insert(GameplayGate::default());
    } else {
        e.remove::<GameplayGate>();
    }
}

#[test]
fn an_owed_credits_respawn_waits_for_the_gate() {
    // unmuted a frame before the gate goes: the gate would drop it
    use azalea_client::respawn::MutedCreditsRespawn;
    let _lock = init();
    let (mut simulation, sent) = joined_with_replies();
    gate(&mut simulation, true);
    credits_muted(&mut simulation, true);
    simulation.receive_packet(win_game());
    simulation.tick();
    credits_muted(&mut simulation, false);
    simulation.tick();
    simulation.tick();
    assert_eq!(client_commands(&sent), 0, "held while gated");
    assert!(simulation.has_component::<MutedCreditsRespawn>());
    gate(&mut simulation, false);
    simulation.tick();
    simulation.tick();
    assert_eq!(client_commands(&sent), 1);
    assert!(!simulation.has_component::<MutedCreditsRespawn>());
}

#[test]
fn a_credits_respawn_while_gated_is_owed() {
    // WIN_GAME unmuted but gated (the switch and the gate change apart)
    use azalea_client::respawn::MutedCreditsRespawn;
    let _lock = init();
    let (mut simulation, sent) = joined_with_replies();
    gate(&mut simulation, true);
    simulation.receive_packet(win_game());
    simulation.tick();
    assert_eq!(client_commands(&sent), 0);
    assert!(simulation.has_component::<MutedCreditsRespawn>());
    gate(&mut simulation, false);
    simulation.tick();
    assert_eq!(client_commands(&sent), 1);
}

#[test]
fn a_delayed_credits_respawn_due_while_gated_waits() {
    use azalea_client::respawn::PendingCreditsRespawn;
    let _lock = init();
    let (mut simulation, sent) = joined_with_replies();
    credits_delay(&mut simulation, std::time::Duration::from_millis(20));
    simulation.receive_packet(win_game());
    simulation.tick();
    assert!(simulation.has_component::<PendingCreditsRespawn>());
    gate(&mut simulation, true);
    // well past the 20 ms delay
    std::thread::sleep(std::time::Duration::from_millis(100));
    simulation.tick();
    simulation.tick();
    assert_eq!(client_commands(&sent), 0, "held while gated");
    gate(&mut simulation, false);
    simulation.tick();
    assert_eq!(client_commands(&sent), 1);
    simulation.tick();
    assert_eq!(client_commands(&sent), 0);
}
