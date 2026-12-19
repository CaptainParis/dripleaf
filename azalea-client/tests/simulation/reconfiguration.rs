use std::sync::Arc;

use azalea_client::{
    InConfigState, InGameState,
    cookies::ServerCookies,
    inventory::{LastSentSelectedHotbarSlot, equipment_effects::LastEquipmentItems},
    mining::{MineBlockPos, Mining, StartMiningBlockEvent},
    movement::LastSentInput,
    packet::config::SendConfigPacketEvent,
    test_utils::prelude::*,
};
use azalea_core::position::{BlockPos, ChunkPos, Vec3};
use azalea_entity::{
    Dead, HasClientLoaded, InLoadedChunk, LookDirection, Position,
    metadata::{Health, Sprinting},
};
use azalea_protocol::{
    common::movements::{PositionMoveRotation, RelativeMovements},
    packets::{
        ConnectionProtocol, config,
        config::ServerboundConfigPacket,
        game::{
            ClientboundBlockUpdate, ClientboundPlayerPosition, ClientboundSetHealth,
            ClientboundStartConfiguration, ClientboundStoreCookie, ServerboundPlayerInput,
        },
    },
};
use azalea_registry::{builtin::BlockKind, identifier::Identifier};
use bevy_ecs::observer::On;
use parking_lot::Mutex;

fn cookie(simulation: &Simulation, key: &str) -> Option<Vec<u8>> {
    simulation
        .app
        .world()
        .get::<ServerCookies>(simulation.entity)
        .and_then(|cookies| cookies.map.get(&Identifier::new(key)).cloned())
}

// 1.21.4 handleConfigurationStart drops the player and the level
// (`clearClientLevel`), and the next play Login makes new ones. Here the
// client's entity stays, and what belonged to the old player stayed on it:
// the new server's player started as loaded, dead, mining, and with the old
// server's idea of what was sent.
#[test]
fn reconfiguration_leaves_nothing_of_the_old_player() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    simulation.tick();
    let floor = BlockPos::new(0, 2, 0);
    simulation.receive_packet(ClientboundBlockUpdate {
        pos: floor,
        block_state: BlockKind::Stone.into(),
    });
    simulation.receive_packet(ClientboundPlayerPosition {
        id: 1,
        change: PositionMoveRotation {
            pos: floor.up(1).center_bottom(),
            delta: Vec3::ZERO,
            look_direction: LookDirection::default(),
        },
        relative: RelativeMovements::all_absolute(),
    });
    for _ in 0..3 {
        simulation.tick();
    }
    simulation.write_message(StartMiningBlockEvent {
        entity: simulation.entity,
        position: floor,
        force: true,
    });
    simulation.tick();
    simulation.receive_packet(ClientboundSetHealth {
        health: 0.,
        food: 20,
        saturation: 0.,
    });
    simulation.update();
    let entity = simulation.entity;
    simulation.app.world_mut().entity_mut(entity).insert((
        LastSentInput(ServerboundPlayerInput {
            forward: true,
            ..Default::default()
        }),
        Sprinting(true),
    ));

    // what this test is about is there before
    assert!(simulation.has_component::<InGameState>());
    assert!(simulation.has_component::<HasClientLoaded>());
    assert!(simulation.has_component::<InLoadedChunk>());
    assert!(simulation.has_component::<Dead>());
    assert!(simulation.has_component::<Mining>());
    assert!(simulation.has_component::<LastSentSelectedHotbarSlot>());
    assert!(simulation.has_component::<LastEquipmentItems>());

    simulation.receive_packet(ClientboundStartConfiguration);
    simulation.update();

    assert!(simulation.has_component::<InConfigState>());
    assert!(!simulation.has_component::<InGameState>());
    assert!(!simulation.has_component::<HasClientLoaded>());
    assert!(!simulation.has_component::<InLoadedChunk>());
    assert!(!simulation.has_component::<Dead>());
    assert!(!simulation.has_component::<Mining>());
    assert!(!simulation.has_component::<MineBlockPos>());
    assert!(!simulation.has_component::<LastSentInput>());
    assert!(!simulation.has_component::<LastSentSelectedHotbarSlot>());
    assert!(!simulation.has_component::<LastEquipmentItems>());
    assert!(!simulation.has_component::<Position>());
    // the entity data is a new player's
    assert!(!*simulation.component::<Sprinting>());
    assert!(*simulation.component::<Health>() > 0.);
}

// 1.21.4 hands the cookies from each state's listener to the next
// (`serverCookies`), so they last from the login to the end of the
// connection. They were kept with the game state's components: a cookie sent
// during configuration was dropped, and reconfiguration lost them all.
#[test]
fn cookies_last_through_configuration_until_the_connection_ends() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    simulation.receive_packet(ClientboundStoreCookie {
        key: Identifier::new("azalea:from_game"),
        payload: vec![3],
    });
    simulation.update();
    assert_eq!(cookie(&simulation, "azalea:from_game"), Some(vec![3]));

    simulation.receive_packet(ClientboundStartConfiguration);
    simulation.update();
    assert_eq!(cookie(&simulation, "azalea:from_game"), Some(vec![3]));

    simulation.receive_packet(config::ClientboundStoreCookie {
        key: Identifier::new("azalea:from_config"),
        payload: vec![1, 2],
    });
    simulation.update();
    assert_eq!(cookie(&simulation, "azalea:from_config"), Some(vec![1, 2]));

    // into the game state again
    simulation.receive_packet(config::ClientboundFinishConfiguration);
    simulation.update();
    assert!(simulation.has_component::<InGameState>());
    assert_eq!(cookie(&simulation, "azalea:from_config"), Some(vec![1, 2]));
    assert_eq!(cookie(&simulation, "azalea:from_game"), Some(vec![3]));

    simulation.disconnect();
    simulation.update();
    assert!(!simulation.has_component::<ServerCookies>());
}

// 1.21.4 sends the brand and the client information once, after the login
// (ClientHandshakePacketListenerImpl.handleLoginFinished), and not when the
// server sends the client back to configuration.
#[test]
fn reconfiguration_sends_no_brand_or_client_information() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let entity = simulation.entity;
    let sent = Arc::new(Mutex::new(Vec::new()));
    let s = sent.clone();
    simulation
        .app
        .add_observer(move |e: On<SendConfigPacketEvent>| {
            if e.sent_by == entity {
                s.lock().push(e.packet.clone());
            }
        });
    simulation.receive_packet(default_login_packet());
    simulation.tick();

    simulation.receive_packet(ClientboundStartConfiguration);
    for _ in 0..3 {
        simulation.tick();
    }
    let sent = sent.lock();
    assert!(
        !sent.iter().any(|p| matches!(
            p,
            ServerboundConfigPacket::CustomPayload(_)
                | ServerboundConfigPacket::ClientInformation(_)
        )),
        "{sent:?}"
    );
}

// the login state also ends when the connection does. Its end used to send
// the brand and the client information to a configuration state that the
// client never reached.
#[test]
fn a_login_that_ends_in_a_disconnect_sends_no_brand() {
    use azalea_client::packet::login::InLoginState;

    let _lock = init();
    // the simulation has no login state of its own: a client that's
    // connected, with the login's marker and not yet the configuration's
    let mut simulation = Simulation::new(ConnectionProtocol::Configuration);
    let entity = simulation.entity;
    let sent = Arc::new(Mutex::new(0));
    let s = sent.clone();
    simulation
        .app
        .add_observer(move |e: On<SendConfigPacketEvent>| {
            if e.sent_by == entity {
                *s.lock() += 1;
            }
        });
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .remove::<InConfigState>()
        .insert(InLoginState);
    simulation.update();

    simulation.disconnect();
    simulation.update();
    simulation.update();
    assert!(!simulation.has_component::<InLoginState>());
    assert_eq!(*sent.lock(), 0);
}
