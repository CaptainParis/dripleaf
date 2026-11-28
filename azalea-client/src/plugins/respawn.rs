use std::time::{Duration, Instant};

use azalea_protocol::packets::game::s_client_command::{self, ServerboundClientCommand};
use bevy_app::{App, Plugin, Update};
use bevy_ecs::prelude::*;

use crate::packet::game::SendGamePacketEvent;

/// Tell the server that we're respawning.
#[derive(Clone, Debug, Message)]
pub struct PerformRespawnEvent {
    pub entity: Entity,
}

/// How long a client waits after `WIN_GAME` (the end credits, sent when it
/// leaves the End through the exit portal for the first time) before it
/// answers `PERFORM_RESPAWN`. Vanilla answers when the credits screen closes;
/// the default is to answer at once (as a player pressing Escape, only
/// faster).
#[derive(Clone, Copy, Debug, Default, Resource)]
pub struct CreditsRespawnDelay(pub Duration);

/// A `PERFORM_RESPAWN` after the end credits, waiting for
/// [`CreditsRespawnDelay`]. A second `WIN_GAME` meanwhile keeps `at`.
#[derive(Clone, Component, Copy, Debug)]
pub struct PendingCreditsRespawn {
    pub at: Instant,
}

/// A `PERFORM_RESPAWN` after the end credits that nobody sent: `WIN_GAME`
/// came, or its [`PendingCreditsRespawn`] was due, while the
/// `credits_respawn` switch of [`AutoReplies`] was muted. That attach hook
/// leaves the credits to a human's client.
///
/// The bot sends it once the switch is unmuted (the human detached during the
/// credits), unless the server respawned us first (the human's client
/// answered). While the client has a [`GameplayGate`] it waits, because the
/// gate would drop the packet. So the order in which a proxy removes its hooks
/// doesn't matter. An owed respawn goes as soon as nothing holds it, without
/// [`CreditsRespawnDelay`]: the human's client already kept the credits screen
/// open for its own time.
///
/// Two can go for one credits screen: a second `WIN_GAME` while muted, with
/// a delayed one pending, owes one and keeps the pending one. And a human's
/// `PERFORM_RESPAWN` the server hasn't answered when the human detaches
/// isn't seen by the bot (forwarded packets bypass its send events), so the
/// bot sends its own. Vanilla ignores a `PERFORM_RESPAWN` that respawns
/// nothing, so both are harmless.
///
/// [`AutoReplies`]: crate::attach_hooks::AutoReplies
/// [`GameplayGate`]: crate::attach_hooks::GameplayGate
#[derive(Clone, Component, Copy, Debug, Default)]
pub struct MutedCreditsRespawn;

/// A respawn the auto-respawn reflex owes: the player died while
/// [`Frozen`] or gated. This happens when a human's client controlled the
/// player through the attach hooks, or while the hooks are coming off.
///
/// The server's `Respawn` clears it: the human respawned the player. Health
/// reads 0 until the `SetHealth` that follows. Once the player is neither
/// frozen nor gated ([`GameplayGate`]), the reflex respawns it if it is still
/// dead and drops the marker either way. The death event comes only on the
/// change to 0 health, so without the marker a player the human left dead
/// would stay dead.
///
/// [`Frozen`]: azalea_entity::Frozen
/// [`GameplayGate`]: crate::attach_hooks::GameplayGate
#[derive(Clone, Component, Copy, Debug, Default)]
pub struct FrozenDeathRespawn;

/// A plugin that makes [`PerformRespawnEvent`] send the packet to respawn.
pub struct RespawnPlugin;
impl Plugin for RespawnPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<PerformRespawnEvent>()
            .init_resource::<CreditsRespawnDelay>()
            .add_systems(
                Update,
                (
                    perform_respawn,
                    (send_pending_credits_respawn, send_muted_credits_respawn)
                        .chain()
                        // each checks its own `AutoReplies` switch
                        .ambiguous_with(crate::client_information::send_client_information)
                        .ambiguous_with(crate::chunks::handle_chunk_batch_finished_event),
                ),
            );
    }
}

pub fn perform_respawn(mut events: MessageReader<PerformRespawnEvent>, mut commands: Commands) {
    for event in events.read() {
        commands.trigger(SendGamePacketEvent::new(
            event.entity,
            ServerboundClientCommand {
                action: s_client_command::Action::PerformRespawn,
            },
        ));
    }
}

/// The client got `WIN_GAME`: answer `PERFORM_RESPAWN` now, or after
/// [`CreditsRespawnDelay`].
pub fn credits_respawn(commands: &mut Commands, entity: Entity, delay: Duration, pending: bool) {
    if delay.is_zero() {
        commands.trigger(SendGamePacketEvent::new(
            entity,
            ServerboundClientCommand {
                action: s_client_command::Action::PerformRespawn,
            },
        ));
    } else if !pending {
        commands.entity(entity).insert(PendingCreditsRespawn {
            at: Instant::now() + delay,
        });
    }
}

pub fn send_pending_credits_respawn(
    mut commands: Commands,
    // gated: due later, once the gate is off (it would drop the packet)
    query: Query<(Entity, &PendingCreditsRespawn), Without<crate::attach_hooks::GameplayGate>>,
    mut replies: Query<&mut crate::attach_hooks::AutoReplies>,
) {
    let now = Instant::now();
    for (entity, pending) in &query {
        if now >= pending.at {
            commands.entity(entity).remove::<PendingCreditsRespawn>();
            // muted meanwhile by an attach hook (a human took over), so the
            // human's client answers
            if !crate::attach_hooks::reply_allowed_for(&mut replies, entity, |r| {
                &mut r.credits_respawn
            }) {
                commands.entity(entity).insert(MutedCreditsRespawn);
                continue;
            }
            commands.trigger(SendGamePacketEvent::new(
                entity,
                ServerboundClientCommand {
                    action: s_client_command::Action::PerformRespawn,
                },
            ));
        }
    }
}

/// Send a [`MutedCreditsRespawn`] once its switch is unmuted (or the
/// [`AutoReplies`] are gone) and the client isn't gated.
///
/// [`AutoReplies`]: crate::attach_hooks::AutoReplies
pub fn send_muted_credits_respawn(
    mut commands: Commands,
    query: Query<
        (Entity, Option<&crate::attach_hooks::AutoReplies>),
        (
            With<MutedCreditsRespawn>,
            Without<crate::attach_hooks::GameplayGate>,
        ),
    >,
) {
    for (entity, replies) in &query {
        if replies.is_some_and(|r| r.credits_respawn.muted) {
            continue;
        }
        commands.entity(entity).remove::<MutedCreditsRespawn>();
        commands.trigger(SendGamePacketEvent::new(
            entity,
            ServerboundClientCommand {
                action: s_client_command::Action::PerformRespawn,
            },
        ));
    }
}
