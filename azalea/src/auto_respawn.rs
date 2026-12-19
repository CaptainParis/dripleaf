use azalea_client::{
    attach_hooks::GameplayGate,
    packet::{death_event_on_0_health, game::DeathEvent},
    respawn::{FrozenDeathRespawn, PerformRespawnEvent, perform_respawn},
};
use azalea_entity::{Frozen, metadata::Health};
use bevy_app::Update;
use bevy_ecs::prelude::*;

use crate::app::{App, Plugin};

/// A plugin that makes [`DeathEvent`]s send [`PerformRespawnEvent`]s.
#[derive(Clone, Default)]
pub struct AutoRespawnPlugin;
impl Plugin for AutoRespawnPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            Update,
            (auto_respawn, send_frozen_death_respawn)
                .chain()
                .before(perform_respawn)
                .after(death_event_on_0_health),
        );
    }
}

#[allow(clippy::type_complexity)]
fn auto_respawn(
    mut commands: Commands,
    mut events: MessageReader<DeathEvent>,
    mut perform_respawn_events: MessageWriter<PerformRespawnEvent>,
    held: Query<(), Or<(With<Frozen>, With<GameplayGate>)>>,
) {
    for event in events.read() {
        // A frozen player is controlled by an attached human client, which
        // respawns it, and the bot's own reflexes stay off meanwhile. If the
        // human leaves it dead, the respawn is still owed. The same holds
        // when only the gameplay gate is on (the hooks come off separately),
        // because the gate would drop the packet.
        if held.contains(event.entity) {
            commands.entity(event.entity).try_insert(FrozenDeathRespawn);
            continue;
        }
        perform_respawn_events.write(PerformRespawnEvent {
            entity: event.entity,
        });
    }
}

/// Respawn a player that died while frozen, once it is neither frozen nor
/// gated (the gate would drop the packet) and only if it is still dead (the
/// human may have respawned it). A human's respawn that the server hasn't
/// answered yet isn't visible here, so the bot may send a second one. Vanilla
/// ignores it.
#[allow(clippy::type_complexity)]
fn send_frozen_death_respawn(
    mut commands: Commands,
    query: Query<
        (Entity, Option<&Health>),
        (
            With<FrozenDeathRespawn>,
            Without<Frozen>,
            Without<GameplayGate>,
        ),
    >,
    mut perform_respawn_events: MessageWriter<PerformRespawnEvent>,
) {
    for (entity, health) in &query {
        commands.entity(entity).try_remove::<FrozenDeathRespawn>();
        if health.is_some_and(|h| **h <= 0.) {
            perform_respawn_events.write(PerformRespawnEvent { entity });
        }
    }
}

// the simulation test utilities need azalea-client's `log` feature
#[cfg(all(test, feature = "log"))]
mod tests {
    use azalea_client::test_utils::prelude::*;
    use azalea_protocol::packets::{
        ConnectionProtocol,
        game::{ClientboundSetHealth, ServerboundGamePacket},
    };

    use super::*;

    fn died(simulation: &mut Simulation) {
        simulation.receive_packet(ClientboundSetHealth {
            health: 20.,
            food: 20,
            saturation: 5.,
        });
        simulation.tick();
        simulation.receive_packet(ClientboundSetHealth {
            health: 0.,
            food: 20,
            saturation: 5.,
        });
        simulation.tick();
        simulation.tick();
    }

    fn respawns(sent: &SentPackets) -> usize {
        let mut n = 0;
        while let Some(p) = sent.next() {
            n += usize::from(matches!(p, ServerboundGamePacket::ClientCommand(_)));
        }
        n
    }

    /// The simulation lock, without the panic on a warning that `init`
    /// installs. That subscriber is process-wide, and the pathfinder tests in
    /// this binary log warnings on other threads.
    fn lock() -> parking_lot::MutexGuard<'static, ()> {
        init_expecting_errors()
    }

    fn frozen(simulation: &mut Simulation, on: bool) {
        let entity = simulation.entity;
        let mut e = simulation.app.world_mut().entity_mut(entity);
        if on {
            e.insert(azalea_entity::Frozen);
        } else {
            e.remove::<azalea_entity::Frozen>();
        }
    }

    fn joined() -> (Simulation, SentPackets) {
        let mut simulation = Simulation::new(ConnectionProtocol::Game);
        simulation.app.add_plugins(AutoRespawnPlugin);
        simulation.receive_packet(default_login_packet());
        simulation.tick();
        let sent = SentPackets::new(&mut simulation);
        (simulation, sent)
    }

    #[test]
    fn a_frozen_player_is_not_respawned_by_the_bot() {
        let _lock = lock();
        let (mut simulation, sent) = joined();
        frozen(&mut simulation, true);
        died(&mut simulation);
        for _ in 0..5 {
            simulation.tick();
        }
        assert_eq!(respawns(&sent), 0);
    }

    #[test]
    fn an_unfrozen_player_is_respawned_once() {
        let _lock = lock();
        let (mut simulation, sent) = joined();
        died(&mut simulation);
        for _ in 0..3 {
            simulation.tick();
        }
        assert_eq!(respawns(&sent), 1);
    }

    #[test]
    fn dead_when_unfrozen_respawns_once() {
        // Died while frozen, and the human detached before respawning. Health
        // stays 0 and no new death event comes.
        let _lock = lock();
        let (mut simulation, sent) = joined();
        frozen(&mut simulation, true);
        died(&mut simulation);
        assert_eq!(respawns(&sent), 0);
        frozen(&mut simulation, false);
        for _ in 0..3 {
            simulation.tick();
        }
        assert_eq!(respawns(&sent), 1);
        for _ in 0..3 {
            simulation.tick();
        }
        assert_eq!(respawns(&sent), 0, "only once");
    }

    #[test]
    fn respawned_by_the_human_is_not_respawned_again() {
        let _lock = lock();
        let (mut simulation, sent) = joined();
        frozen(&mut simulation, true);
        died(&mut simulation);
        simulation.receive_packet(ClientboundSetHealth {
            health: 20.,
            food: 20,
            saturation: 5.,
        });
        simulation.tick();
        frozen(&mut simulation, false);
        for _ in 0..3 {
            simulation.tick();
        }
        assert_eq!(respawns(&sent), 0);
    }

    #[test]
    fn dead_when_unfrozen_waits_for_the_gate() {
        // The proxy may take Frozen off a frame before the gameplay gate, and
        // the gate drops a client_command, so the respawn waits for the gate.
        use azalea_client::attach_hooks::GameplayGate;
        let _lock = lock();
        let (mut simulation, sent) = joined();
        let entity = simulation.entity;
        simulation
            .app
            .world_mut()
            .entity_mut(entity)
            .insert(GameplayGate::default());
        frozen(&mut simulation, true);
        died(&mut simulation);
        frozen(&mut simulation, false);
        for _ in 0..3 {
            simulation.tick();
        }
        assert_eq!(respawns(&sent), 0, "held while gated");
        simulation
            .app
            .world_mut()
            .entity_mut(entity)
            .remove::<GameplayGate>();
        for _ in 0..3 {
            simulation.tick();
        }
        assert_eq!(respawns(&sent), 1);
        for _ in 0..3 {
            simulation.tick();
        }
        assert_eq!(respawns(&sent), 0, "only once");
    }

    #[test]
    fn respawned_by_the_server_before_its_health_is_not_respawned_again() {
        // The human respawned the bot and detached between the server's
        // Respawn and SetHealth packets, so health still reads 0.
        use azalea_client::attach_hooks::GameplayGate;
        use azalea_registry::{DataRegistry, data::DimensionKind, identifier::Identifier};
        let _lock = lock();
        let (mut simulation, sent) = joined();
        let entity = simulation.entity;
        simulation
            .app
            .world_mut()
            .entity_mut(entity)
            .insert(GameplayGate::default());
        frozen(&mut simulation, true);
        died(&mut simulation);
        let mut respawn = make_basic_respawn_packet(
            DimensionKind::new_raw(0),
            Identifier::new("minecraft:overworld"),
        );
        respawn.data_to_keep = 3;
        simulation.receive_packet(respawn);
        simulation.tick();
        frozen(&mut simulation, false);
        simulation
            .app
            .world_mut()
            .entity_mut(entity)
            .remove::<GameplayGate>();
        for _ in 0..3 {
            simulation.tick();
        }
        assert_eq!(respawns(&sent), 0);
    }

    #[test]
    fn a_death_while_gated_waits_for_the_gate() {
        // Unfrozen a frame before the gate goes, and the bot dies in between.
        use azalea_client::attach_hooks::GameplayGate;
        let _lock = lock();
        let (mut simulation, sent) = joined();
        let entity = simulation.entity;
        simulation
            .app
            .world_mut()
            .entity_mut(entity)
            .insert(GameplayGate::default());
        died(&mut simulation);
        assert_eq!(respawns(&sent), 0, "held while gated");
        simulation
            .app
            .world_mut()
            .entity_mut(entity)
            .remove::<GameplayGate>();
        for _ in 0..3 {
            simulation.tick();
        }
        assert_eq!(respawns(&sent), 1);
        for _ in 0..3 {
            simulation.tick();
        }
        assert_eq!(respawns(&sent), 0, "only once");
    }
}
