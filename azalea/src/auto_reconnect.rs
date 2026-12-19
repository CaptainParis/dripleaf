//! Auto-reconnect to the server when the client is kicked.
//!
//! See [`AutoReconnectPlugin`] for more information.

use std::{
    collections::hash_map::RandomState,
    hash::{BuildHasher, Hasher},
    time::{Duration, Instant},
};

use azalea_client::InGameState;
use bevy_app::prelude::*;
use bevy_ecs::prelude::*;

use super::{
    disconnect::DisconnectEvent,
    join::{ConnectOpts, ConnectionFailedEvent, StartJoinServerEvent},
};
use crate::account::Account;

/// The default delay that Azalea will use for reconnecting our clients.
///
/// See [`AutoReconnectPlugin`] for more information.
pub const DEFAULT_RECONNECT_DELAY: Duration = Duration::from_secs(5);

/// The longest [`start_rejoin_on_disconnect`] waits because of backoff. A
/// larger [`AutoReconnectDelay`] is used as it is.
pub const MAX_RECONNECT_BACKOFF: Duration = Duration::from_secs(5 * 60);

/// A default plugin that makes clients automatically rejoin the server when
/// they're disconnected.
///
/// The reconnect delay is configurable globally or per-client with the
/// [`AutoReconnectDelay`] resource/component. Auto reconnecting can be disabled
/// by removing the resource from the ECS.
///
/// The delay defaults to [`DEFAULT_RECONNECT_DELAY`]. It's the delay before
/// the first retry. Each retry that doesn't get the client into the game
/// doubles it (up to [`MAX_RECONNECT_BACKOFF`]), and a random +-25% is added so
/// that many bots kicked at once don't all reconnect in the same instant.
pub struct AutoReconnectPlugin;
impl Plugin for AutoReconnectPlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(AutoReconnectDelay::new(DEFAULT_RECONNECT_DELAY))
            .add_systems(
                Update,
                (
                    reset_reconnect_attempts,
                    start_rejoin_on_disconnect,
                    rejoin_after_delay,
                )
                    .chain()
                    .before(super::join::handle_start_join_server_event),
            );
    }
}

pub fn start_rejoin_on_disconnect(
    mut commands: Commands,
    mut disconnect_events: MessageReader<DisconnectEvent>,
    mut connection_failed_events: MessageReader<ConnectionFailedEvent>,
    auto_reconnect_delay_res: Option<Res<AutoReconnectDelay>>,
    auto_reconnect_delay_query: Query<&AutoReconnectDelay>,
    attempts_query: Query<&ReconnectAttempts>,
) {
    for entity in disconnect_events
        .read()
        .map(|e| e.entity)
        .chain(connection_failed_events.read().map(|e| e.entity))
    {
        let Some(delay) = get_delay(
            &auto_reconnect_delay_res,
            auto_reconnect_delay_query,
            entity,
        ) else {
            // no auto reconnect
            continue;
        };

        let attempts = attempts_query.get(entity).map_or(0, |a| a.0);
        let delay = backoff_delay(delay, attempts, random_unit());
        // the entity may have been despawned since the event
        commands.entity(entity).try_insert((
            InternalReconnectAfter {
                instant: Instant::now() + delay,
            },
            ReconnectAttempts(attempts.saturating_add(1)),
        ));
    }
}

/// A client that made it into the game starts over with the base delay.
pub fn reset_reconnect_attempts(
    mut commands: Commands,
    query: Query<Entity, (Added<InGameState>, With<ReconnectAttempts>)>,
) {
    for entity in &query {
        commands.entity(entity).try_remove::<ReconnectAttempts>();
    }
}

/// The delay before retry number `attempts` (0 for the first), where `base`
/// is the configured delay and `jitter` is in `0.0..1.0`.
fn backoff_delay(base: Duration, attempts: u32, jitter: f64) -> Duration {
    let cap = base.max(MAX_RECONNECT_BACKOFF);
    let doubled = base
        .checked_mul(1u32 << attempts.min(16))
        .map_or(cap, |d| d.min(cap));
    // +-25%
    doubled.mul_f64(0.75 + jitter * 0.5)
}

/// A random number in `0.0..1.0`. The std hasher is randomly seeded per
/// instance, which is plenty for spreading out reconnects.
fn random_unit() -> f64 {
    let bits = RandomState::new().build_hasher().finish();
    (bits >> 11) as f64 / (1u64 << 53) as f64
}

fn get_delay(
    auto_reconnect_delay_res: &Option<Res<AutoReconnectDelay>>,
    auto_reconnect_delay_query: Query<&AutoReconnectDelay>,
    entity: Entity,
) -> Option<Duration> {
    let delay = if let Ok(c) = auto_reconnect_delay_query.get(entity) {
        Some(c.delay)
    } else {
        auto_reconnect_delay_res.as_ref().map(|r| r.delay)
    };

    if delay == Some(Duration::MAX) {
        // if the duration is set to max, treat that as autoreconnect being
        // disabled
        return None;
    }
    delay
}

pub fn rejoin_after_delay(
    mut commands: Commands,
    mut join_events: MessageWriter<StartJoinServerEvent>,
    query: Query<(Entity, &InternalReconnectAfter, &Account, &ConnectOpts)>,
) {
    for (entity, reconnect_after, account, connect_opts) in query.iter() {
        if Instant::now() >= reconnect_after.instant {
            // don't keep trying to reconnect
            commands
                .entity(entity)
                .try_remove::<InternalReconnectAfter>();

            // our Entity will be reused since the account has the same uuid
            join_events.write(StartJoinServerEvent {
                account: account.clone(),
                connect_opts: connect_opts.clone(),
                start_join_callback_tx: None,
            });
        }
    }
}

/// A resource *and* component that indicates how long to wait before
/// reconnecting when we're kicked.
///
/// This is the delay before the first retry; later ones back off from it (see
/// [`AutoReconnectPlugin`]).
///
/// Initially, it's a resource in the ECS set to 5 seconds. You can modify
/// the resource to update the global reconnect delay, or insert it as a
/// component to set the individual delay for a single client.
///
/// You can also remove this resource from the ECS to disable the default
/// auto-reconnecting behavior. Inserting the resource/component again will not
/// make clients that were already disconnected automatically reconnect.
#[derive(Clone, Debug, Resource)]
pub struct AutoReconnectDelay {
    pub delay: Duration,
}
impl AutoReconnectDelay {
    pub fn new(delay: Duration) -> Self {
        Self { delay }
    }
}

/// How many reconnects in a row failed to get the client into the game. It
/// drives the backoff, and is removed once the client is in the game.
#[derive(Clone, Component, Debug, Default)]
pub struct ReconnectAttempts(pub u32);

/// This is inserted when we're disconnected and indicates when we'll reconnect.
///
/// This is set based on [`AutoReconnectDelay`].
#[derive(Clone, Component, Debug)]
pub struct InternalReconnectAfter {
    pub instant: Instant,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_delay_doubles_up_to_the_cap_with_jitter() {
        let base = Duration::from_secs(5);
        // jitter 0.5 is no change
        assert_eq!(backoff_delay(base, 0, 0.5), base);
        assert_eq!(backoff_delay(base, 1, 0.5), base * 2);
        assert_eq!(backoff_delay(base, 3, 0.5), base * 8);
        assert_eq!(backoff_delay(base, 50, 0.5), MAX_RECONNECT_BACKOFF);
        assert_eq!(backoff_delay(base, 0, 0.0), base.mul_f64(0.75));
        assert!(backoff_delay(base, 0, 0.999) < base.mul_f64(1.25));
        // a base above the cap is never reduced
        let long = Duration::from_secs(3600);
        assert_eq!(backoff_delay(long, 5, 0.5), long);
        assert_eq!(backoff_delay(Duration::ZERO, 5, 0.5), Duration::ZERO);
    }

    #[test]
    fn random_unit_is_in_range() {
        for _ in 0..1000 {
            assert!((0.0..1.0).contains(&random_unit()));
        }
    }

    #[test]
    fn rejoin_survives_a_despawned_entity_and_counts_attempts() {
        let mut app = App::new();
        app.add_message::<DisconnectEvent>()
            .add_message::<ConnectionFailedEvent>()
            .insert_resource(AutoReconnectDelay::new(Duration::from_secs(5)))
            .add_systems(
                Update,
                (reset_reconnect_attempts, start_rejoin_on_disconnect).chain(),
            );
        let alive = app.world_mut().spawn_empty().id();
        let gone = app.world_mut().spawn_empty().id();
        app.world_mut().despawn(gone);
        for entity in [alive, gone] {
            app.world_mut().write_message(DisconnectEvent {
                entity,
                reason: None,
            });
        }
        app.update();
        assert_eq!(app.world().get::<ReconnectAttempts>(alive).unwrap().0, 1);
        assert!(app.world().get::<InternalReconnectAfter>(alive).is_some());

        // getting into the game starts over
        app.world_mut().entity_mut(alive).insert(InGameState);
        app.update();
        assert!(app.world().get::<ReconnectAttempts>(alive).is_none());
    }
}
