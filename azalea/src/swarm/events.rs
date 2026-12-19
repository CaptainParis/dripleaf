use azalea_client::local_player::WorldHolder;
use azalea_core::{entity_id::MinecraftEntityId, tick::GameTick};
use bevy_app::{App, Plugin, Update};
use bevy_ecs::prelude::*;
use derive_more::{Deref, DerefMut};

use crate::swarm::{Swarm, SwarmEvent};

pub struct SwarmPlugin;
impl Plugin for SwarmPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<SwarmReadyEvent>()
            .add_systems(Update, (check_ready, send_login_event).chain())
            .add_systems(GameTick, send_tick_event)
            .init_resource::<IsSwarmReady>()
            .init_resource::<SwarmJoining>();
    }
}

/// All the bots from the swarm are now in the world.
#[derive(Message)]
pub struct SwarmReadyEvent;

#[derive(Default, Deref, DerefMut, Resource)]
struct IsSwarmReady(bool);

/// Set while [`SwarmBuilder::start`] is still adding the bots. A bot that
/// joined early must not make the swarm ready while the later ones haven't
/// been added yet.
///
/// [`SwarmBuilder::start`]: crate::swarm::SwarmBuilder::start
#[derive(Default, Deref, DerefMut, Resource)]
pub(crate) struct SwarmJoining(pub bool);

fn check_ready(
    query: Query<Option<&MinecraftEntityId>, With<WorldHolder>>,
    mut is_swarm_ready: ResMut<IsSwarmReady>,
    joining: Res<SwarmJoining>,
    mut ready_events: MessageWriter<SwarmReadyEvent>,
) {
    // if we already know the swarm is ready, do nothing
    if **is_swarm_ready || **joining {
        return;
    }
    // if all the players are in the world, we're ready
    let mut seen_any = false;
    for entity_id in query.iter() {
        seen_any = true;
        if entity_id.is_none() {
            return;
        }
    }
    if !seen_any {
        return;
    }

    // all the players are in the world, so we're ready
    **is_swarm_ready = true;
    ready_events.write(SwarmReadyEvent);
}

/// Turn [`SwarmReadyEvent`] into the [`SwarmEvent::Login`] that swarm handlers
/// receive.
fn send_login_event(mut ready_events: MessageReader<SwarmReadyEvent>, swarm: Option<Res<Swarm>>) {
    if ready_events.read().next().is_none() {
        return;
    }
    if let Some(swarm) = swarm {
        // the receiver is gone while the swarm shuts down
        let _ = swarm.swarm_tx.send(SwarmEvent::Login);
    }
}

pub(crate) fn send_tick_event(swarm: Option<Res<Swarm>>) {
    if let Some(swarm) = swarm {
        // the receiver is gone while the swarm shuts down
        let _ = swarm.swarm_tx.send(SwarmEvent::Tick);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use azalea_world::{PartialWorld, World};
    use bevy_ecs::system::SystemState;
    use parking_lot::RwLock;

    use super::*;

    #[test]
    fn ready_does_not_fire_with_zero_bots() {
        let mut app = App::new();
        app.add_message::<SwarmReadyEvent>()
            .init_resource::<IsSwarmReady>()
            .init_resource::<SwarmJoining>()
            .add_systems(Update, check_ready);
        app.update();
        {
            let mut state = SystemState::<ResMut<Messages<SwarmReadyEvent>>>::new(app.world_mut());
            let mut messages = state.get_mut(app.world_mut()).unwrap();
            assert_eq!(messages.drain().count(), 0);
        }

        app.world_mut().spawn((
            WorldHolder {
                partial: Arc::new(RwLock::new(PartialWorld::default())),
                shared: Arc::new(RwLock::new(World::default())),
            },
            MinecraftEntityId(0),
        ));
        app.update();
        let mut state = SystemState::<ResMut<Messages<SwarmReadyEvent>>>::new(app.world_mut());
        let mut messages = state.get_mut(app.world_mut()).unwrap();
        assert_eq!(messages.drain().count(), 1);
    }

    fn ready_world_app() -> App {
        let mut app = App::new();
        app.add_message::<SwarmReadyEvent>()
            .init_resource::<IsSwarmReady>()
            .init_resource::<SwarmJoining>()
            .add_systems(Update, (check_ready, send_login_event).chain());
        app.world_mut().spawn((
            WorldHolder {
                partial: Arc::new(RwLock::new(PartialWorld::default())),
                shared: Arc::new(RwLock::new(World::default())),
            },
            MinecraftEntityId(0),
        ));
        app
    }

    #[test]
    fn ready_waits_until_the_bots_are_all_added() {
        let (swarm, mut swarm_rx, _bots_rx) = Swarm::for_tests();
        let mut app = ready_world_app();
        app.insert_resource(swarm);
        app.world_mut().resource_mut::<SwarmJoining>().0 = true;

        app.update();
        assert!(
            swarm_rx.try_recv().is_err(),
            "no Login while bots are being added"
        );

        app.world_mut().resource_mut::<SwarmJoining>().0 = false;
        app.update();
        assert!(matches!(swarm_rx.try_recv(), Ok(SwarmEvent::Login)));
        // once
        app.update();
        assert!(swarm_rx.try_recv().is_err());
    }
}
