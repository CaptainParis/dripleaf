use azalea_chat::FormattedText;
use azalea_client::{packet::game::DeathEvent, test_utils::prelude::*};
use azalea_core::position::Vec3;
use azalea_entity::{Dead, EntityDataItem, EntityDataValue, EntityMetadataItems};
use azalea_protocol::packets::{
    ConnectionProtocol,
    game::{ClientboundPlayerCombatKill, ClientboundSetEntityData, ClientboundSetHealth},
};
use azalea_registry::builtin::EntityKind;

fn no_health(health: f32) -> ClientboundSetHealth {
    ClientboundSetHealth {
        health,
        food: 20,
        saturation: 5.,
    }
}

fn killed(simulation: &Simulation) -> ClientboundPlayerCombatKill {
    ClientboundPlayerCombatKill {
        player_id: simulation.minecraft_entity_id(),
        message: FormattedText::default(),
    }
}

// A vanilla server announces a death with PlayerCombatKill at once and with
// SetHealth in the player's next tick. Both sent a DeathEvent, and a listener
// that respawns on it asked the server twice.
#[test]
fn a_death_is_announced_once_whichever_packet_is_first() {
    let _lock = init();

    for kill_first in [true, false] {
        let mut simulation = Simulation::new(ConnectionProtocol::Game);
        let deaths = simulation.record_messages::<DeathEvent>();
        simulation.receive_packet(default_login_packet());
        simulation.tick();

        if kill_first {
            simulation.receive_packet(killed(&simulation));
            simulation.tick();
            simulation.receive_packet(no_health(0.));
        } else {
            simulation.receive_packet(no_health(0.));
            simulation.tick();
            simulation.receive_packet(killed(&simulation));
        }
        simulation.tick();
        simulation.tick();

        let deaths = deaths.lock();
        assert_eq!(deaths.len(), 1, "kill first: {kill_first}");
        assert_eq!(deaths[0].entity, simulation.entity);
        // the event of the packet that came first
        assert_eq!(deaths[0].packet.is_some(), kill_first);
        assert!(simulation.has_component::<Dead>());
    }
}

// both packets in one read, as when the client was slow
#[test]
fn a_death_in_one_batch_is_announced_once() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let deaths = simulation.record_messages::<DeathEvent>();
    simulation.receive_packet(default_login_packet());
    simulation.tick();

    simulation.receive_packet(no_health(0.));
    simulation.receive_packet(killed(&simulation));
    simulation.tick();
    simulation.tick();
    assert_eq!(deaths.lock().len(), 1);
}

// 1.21.4 LivingEntity.isDeadOrDying is `health <= 0`; the event was only for
// a health of exactly 0
#[test]
fn a_health_below_zero_is_a_death() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let deaths = simulation.record_messages::<DeathEvent>();
    simulation.receive_packet(default_login_packet());
    simulation.tick();

    simulation.receive_packet(no_health(-3.));
    simulation.tick();
    simulation.tick();
    assert_eq!(deaths.lock().len(), 1);
}

// every living entity has health. The event is for our own players (a
// listener answers it with a respawn request), and a mob's death sent one.
#[test]
fn the_death_of_a_mob_is_not_our_death() {
    let _lock = init_expecting_errors();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let deaths = simulation.record_messages::<DeathEvent>();
    simulation.receive_packet(default_login_packet());
    simulation.tick();

    simulation.receive_packet(make_basic_add_entity(
        EntityKind::Zombie,
        77,
        Vec3::new(1., 64., 1.),
    ));
    simulation.tick();
    // LivingEntity.DATA_HEALTH_ID
    simulation.receive_packet(ClientboundSetEntityData {
        id: azalea_core::entity_id::MinecraftEntityId(77),
        packed_items: EntityMetadataItems(vec![EntityDataItem {
            index: 9,
            value: EntityDataValue::Float(0.),
        }]),
    });
    simulation.tick();
    simulation.tick();
    assert!(deaths.lock().is_empty());
}
