use azalea_entity::{Dead, LocalEntity, metadata::Health};
use bevy_app::{App, Plugin, Update};
use bevy_ecs::{
    prelude::*,
    system::{SystemParam, SystemState},
};

use self::game::DeathEvent;
use crate::client_chat::ChatReceivedEvent;

pub mod config;
pub mod game;
pub mod login;
pub mod relative_updates;

pub struct PacketPlugin;

/// Send a [`DeathEvent`] when the health of one of our players drops to
/// nothing (1.21.4 `LivingEntity.isDeadOrDying`: `health <= 0`), unless the
/// death was already announced.
///
/// A vanilla server announces a death twice: with `PlayerCombatKill` at once,
/// and with the health in the player's next tick. [`Dead`] marks the player
/// from the first of them (in whichever order they come) until the respawn,
/// so the second sends no event, and a listener that respawns asks once.
///
/// Other entities have health too, and aren't ours to respawn: only a
/// [`LocalEntity`] gets the event.
#[allow(clippy::type_complexity)]
pub fn death_event_on_0_health(
    mut commands: Commands,
    query: Query<(Entity, &Health), (Changed<Health>, With<LocalEntity>, Without<Dead>)>,
    mut death_events: MessageWriter<DeathEvent>,
) {
    for (entity, health) in query.iter() {
        if **health <= 0. {
            commands.entity(entity).insert(Dead);
            death_events.write(DeathEvent {
                entity,
                packet: None,
            });
        }
    }
}

impl Plugin for PacketPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(crate::bad_packet::BadPacketPlugin)
            .add_systems(
                Update,
                relative_updates::debug_detect_updates_received_on_local_entities,
            )
            .add_observer(game::handle_outgoing_packets_observer)
            .add_observer(config::handle_outgoing_packets_observer)
            .add_observer(login::handle_outgoing_packets_observer)
            .add_systems(
                Update,
                // `add_dead` marks every entity without health, ours
                // included; the event has to see the player before it does
                death_event_on_0_health.before(azalea_entity::add_dead),
            )
            .add_message::<game::ReceiveGamePacketEvent>()
            .add_message::<config::ReceiveConfigPacketEvent>()
            .add_message::<login::ReceiveLoginPacketEvent>()
            //
            .add_message::<game::AddPlayerEvent>()
            .add_message::<game::RemovePlayerEvent>()
            .add_message::<game::UpdatePlayerEvent>()
            .add_message::<ChatReceivedEvent>()
            .add_message::<game::DeathEvent>()
            .add_message::<game::ResourcePackEvent>()
            .add_message::<game::WorldLoadedEvent>()
            .add_message::<login::ReceiveCustomQueryEvent>();
    }
}

pub(crate) use azalea_protocol::azalea_protocol_macros::declare_packet_handlers;

/// The [`SystemState`] of [`as_system`] for one parameter type, kept between
/// calls. `None` while a call is using it.
#[derive(Resource)]
struct CachedSystemState<T: SystemParam + 'static>(Option<Box<SystemState<T>>>);

pub(crate) fn as_system<T>(ecs: &mut World, f: impl FnOnce(T::Item<'_, '_>))
where
    T: SystemParam + 'static,
{
    // creating a new SystemState is expensive, so we save them as a Resource in
    // the ecs. The state is boxed and taken out of the resource in place:
    // removing the resource and inserting it again (which is also what
    // `World::resource_scope` does) moves the resource's entity to another
    // archetype and back on every packet.
    let cached = ecs
        .get_resource_mut::<CachedSystemState<T>>()
        .and_then(|mut cached| cached.bypass_change_detection().0.take());
    let mut system_state = cached.unwrap_or_else(|| Box::new(SystemState::<T>::new(ecs)));
    let values = system_state
        .get_mut(ecs)
        // network-safe: the parameter types are fixed in code and the
        // resources they need are inserted by the plugins at startup
        .expect("system parameters should be valid");
    f(values);
    // this can run commands that call `as_system` for the same `T`: they
    // find no state and make one, and the last one put back is kept
    system_state.apply(ecs);
    match ecs.get_resource_mut::<CachedSystemState<T>>() {
        Some(mut cached) => cached.bypass_change_detection().0 = Some(system_state),
        None => ecs.insert_resource(CachedSystemState(Some(system_state))),
    }
}

#[cfg(test)]
mod tests {
    use bevy_ecs::prelude::*;

    use super::{CachedSystemState, as_system};

    #[derive(Resource, Default)]
    struct Calls(u32);

    /// The state made by the first call is the one every later call uses,
    /// and it stays where it is in the ECS.
    #[test]
    fn as_system_keeps_its_state_in_place() {
        let mut ecs = World::new();
        ecs.init_resource::<Calls>();
        type Params = (Local<'static, u32>, ResMut<'static, Calls>);

        let mut seen = Vec::new();
        let mut archetypes = Vec::new();
        for _ in 0..3 {
            as_system::<Params>(&mut ecs, |(mut local, mut calls)| {
                *local += 1;
                calls.0 += 1;
                seen.push(*local);
            });
            archetypes.push(ecs.archetypes().len());
            assert!(
                ecs.resource::<CachedSystemState<Params>>().0.is_some(),
                "the state is back after the call"
            );
        }
        // a `Local` lives in the state, so it counts up only if the state
        // is reused
        assert_eq!(seen, [1, 2, 3]);
        assert_eq!(ecs.resource::<Calls>().0, 3);
        assert_eq!(archetypes[0], archetypes[2]);
    }

    /// A command applied at the end of a call can call `as_system` with the
    /// same parameters.
    #[test]
    fn as_system_can_be_entered_again_from_its_own_commands() {
        let mut ecs = World::new();
        ecs.init_resource::<Calls>();
        type Params = (Commands<'static, 'static>, ResMut<'static, Calls>);

        as_system::<Params>(&mut ecs, |(mut commands, mut calls)| {
            calls.0 += 1;
            commands.queue(|ecs: &mut World| {
                as_system::<Params>(ecs, |(_, mut calls)| calls.0 += 10);
            });
        });
        assert_eq!(ecs.resource::<Calls>().0, 11);
        as_system::<Params>(&mut ecs, |(_, mut calls)| calls.0 += 100);
        assert_eq!(ecs.resource::<Calls>().0, 111);
        assert!(ecs.resource::<CachedSystemState<Params>>().0.is_some());
    }
}
