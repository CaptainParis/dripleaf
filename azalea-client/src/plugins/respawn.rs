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

/// A `PERFORM_RESPAWN` owed after the end credits: `WIN_GAME` came, or its
/// [`PendingCreditsRespawn`] was due, while the `credits_respawn` switch of
/// [`AutoReplies`] was muted.
///
/// The bot sends it once the switch is unmuted, unless the server respawned the
/// player first. It waits while the client has a [`GameplayGate`], and does
/// not wait for [`CreditsRespawnDelay`]. Sending two for one credits screen is
/// harmless: vanilla ignores a `PERFORM_RESPAWN` that respawns nothing.
///
/// [`AutoReplies`]: crate::attach_hooks::AutoReplies
/// [`GameplayGate`]: crate::attach_hooks::GameplayGate
#[derive(Clone, Component, Copy, Debug, Default)]
pub struct MutedCreditsRespawn;

/// A respawn owed by the auto-respawn reflex: the player died while
/// [`Frozen`] or gated (a human controlled it through the attach hooks).
///
/// The server's `Respawn` clears it. Once the player is neither frozen nor
/// gated ([`GameplayGate`]), the reflex respawns it if still dead, then drops
/// the marker. Needed because the death event fires only on the change to 0
/// health.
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
