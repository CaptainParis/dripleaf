//! Disconnect a client from the server.

use azalea_chat::FormattedText;
use azalea_core::entity_id::MinecraftEntityId;
use azalea_entity::{
    Dead, EntityBundle, HasClientLoaded, InLoadedChunk, LoadedBy, LocalEntity,
    indexing::{EntityChunkPos, remove_local_entity_from_world},
    metadata::PlayerMetadataBundle,
};
use bevy_app::{App, Plugin, PostUpdate};
use bevy_ecs::prelude::*;
use derive_more::Deref;
use tracing::info;

use super::login::IsAuthenticated;
#[cfg(feature = "online-mode")]
use crate::chat_signing;
use crate::{
    client::JoinedClientBundle, connection::RawConnection, local_player::WorldHolder, mining,
    tick_counter::TicksConnected,
};

pub struct DisconnectPlugin;
impl Plugin for DisconnectPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<DisconnectEvent>().add_systems(
            PostUpdate,
            (
                update_read_packets_task_running_component,
                remove_components_from_disconnected_players,
                // this happens after
                // `remove_components_from_disconnected_players` since that
                // system removes `IsConnectionAlive`, which ensures that
                // `DisconnectEvent` won't get called again from
                // `disconnect_on_connection_dead`
                disconnect_on_connection_dead,
            )
                .chain(),
        );
    }
}

/// An event sent when a client got disconnected from the server.
///
/// If the client was kicked with a reason, that reason will be present in the
/// [`reason`](DisconnectEvent::reason) field.
///
/// This event won't be sent if creating the initial connection to the server
/// failed, for that see [`ConnectionFailedEvent`].
///
/// [`ConnectionFailedEvent`]: crate::join::ConnectionFailedEvent
#[derive(Message)]
pub struct DisconnectEvent {
    pub entity: Entity,
    pub reason: Option<FormattedText>,
}

/// The components of one stay in the game state: what a 1.21.4 client loses
/// with its `LocalPlayer` and `ClientLevel` when the server sends it back to
/// configuration (`handleConfigurationStart`), or when the connection ends.
///
/// The next play `Login` starts from nothing, as vanilla's new player does:
/// no chunk is loaded, nothing was sent yet (input, selected slot), no block
/// is being mined, and no click or respawn is owed.
///
/// This shouldn't be used for inserts because not all of the components should
/// always be present.
#[derive(Bundle)]
pub struct RemoveOnLeavingGameBundle {
    pub joined_client: JoinedClientBundle,
    pub entity: EntityBundle,
    pub in_loaded_chunk: InLoadedChunk,
    // send ServerboundPlayerLoaded next time we join.
    pub has_client_loaded: HasClientLoaded,
    pub dead: Dead,

    // the rest of the mining components are already removed, as
    // JoinedClientBundle includes MineBundle
    pub mining: mining::Mining,
    pub mining_queued: mining::MiningQueued,
    pub use_item_queued: crate::interact::StartUseItemQueued,
    pub attack_queued: crate::attack::AttackQueued,

    // what the old server was told: the next one wasn't
    pub last_sent_input: crate::movement::LastSentInput,
    pub last_sent_selected_hotbar_slot: crate::inventory::LastSentSelectedHotbarSlot,
    // the equipment is compared against nothing again, so its modifiers are
    // applied to the new player's attributes
    pub last_equipment_items: crate::inventory::equipment_effects::LastEquipmentItems,

    // repairs after a bad packet, of chunks and an inventory that are gone
    pub unknown_chunks: crate::bad_packet::UnknownChunks,
    pub inventory_unknown: crate::bad_packet::InventoryUnknown,
    pub pending_clicks: crate::bad_packet::PendingClicks,

    // an end credits respawn owed by the bot (attach hook) too
    pub muted_credits_respawn: crate::respawn::MutedCreditsRespawn,
    // a respawn owed after a death while frozen (attach hook)
    pub frozen_death_respawn: crate::respawn::FrozenDeathRespawn,
    // a respawn after the end credits belongs to the old player
    pub pending_credits_respawn: crate::respawn::PendingCreditsRespawn,
}

/// A bundle of components that are removed when a client disconnects.
///
/// This shouldn't be used for inserts because not all of the components should
/// always be present.
#[derive(Bundle)]
pub struct RemoveOnDisconnectBundle {
    pub game: RemoveOnLeavingGameBundle,

    pub minecraft_entity_id: MinecraftEntityId,
    pub world_holder: WorldHolder,
    pub player_metadata: PlayerMetadataBundle,
    //// This makes it close the TCP connection.
    pub raw_connection: RawConnection,
    /// This makes it not send [`DisconnectEvent`] again.
    pub is_connection_alive: IsConnectionAlive,
    /// The state the connection was in. A connection that ends during the
    /// login or the configuration would otherwise leave its marker for the
    /// next one.
    pub in_login_state: crate::packet::login::InLoginState,
    pub in_config_state: crate::InConfigState,
    /// Resend our chat signing certs next time.
    #[cfg(feature = "online-mode")]
    pub chat_signing_session: chat_signing::ChatSigningSession,
    /// The signed chat chain and the server's command tree belong to one
    /// connection. The next connection starts a new chain, and the server
    /// sends its own tree.
    pub secure_chat: crate::secure_chat::SecureChatState,
    pub command_tree: crate::secure_chat::CommandTree,
    /// They're not authenticated anymore if they disconnected.
    pub is_authenticated: IsAuthenticated,
    /// A session server join that's still running is for a connection that's
    /// gone.
    pub auth_task: super::login::AuthTask,
    /// The server's cookies last for one connection (and a transfer, which
    /// isn't implemented).
    pub cookies: crate::cookies::ServerCookies,
    /// The registries are the next connection's to send.
    pub carried_registries: crate::packet::config::CarriedRegistries,
    /// The bad packets of a connection are counted for that connection.
    pub bad_packet_log: crate::bad_packet::BadPacketLog,
    // TickCounter is reset on reconnect
    pub ticks_alive: TicksConnected,

    /// The attach hook state belongs to the session. The next session starts
    /// without it, and the proxy adds what it needs again.
    pub attach: AttachHooksBundle,
}

#[derive(Bundle)]
pub struct AttachHooksBundle {
    pub frame_tap: crate::attach_hooks::InboundFrameTap,
    pub gate: crate::attach_hooks::GameplayGate,
    pub written: crate::attach_hooks::WrittenGamePackets,
    pub replies: crate::attach_hooks::AutoReplies,
    pub frozen: azalea_entity::Frozen,
    pub replay_storage: crate::attach_hooks::ReplayStorage,
    pub tab_extras: crate::attach_hooks::ReplayTabExtras,
    pub entity_state: crate::attach_hooks::ReplayEntityState,
}

/// A system that removes the several components from our clients when they get
/// a [`DisconnectEvent`].
pub fn remove_components_from_disconnected_players(
    mut commands: Commands,
    mut events: MessageReader<DisconnectEvent>,
    mut loaded_by_query: Query<&mut LoadedBy>,
    world_query: Query<(
        &WorldHolder,
        Option<&EntityChunkPos>,
        Option<&MinecraftEntityId>,
    )>,
) {
    for DisconnectEvent { entity, reason } in events.read() {
        info!(
            "A client {entity:?} was disconnected{}",
            if let Some(reason) = reason {
                format!(": {reason}")
            } else {
                "".to_owned()
            }
        );
        commands
            .entity(*entity)
            .remove::<RemoveOnDisconnectBundle>();
        // note that we don't remove the client from the ECS, so if they decide
        // to reconnect they'll keep their state

        // now we have to remove ourselves from the LoadedBy for every entity.
        // in theory this could be inefficient if we have massive swarms... but
        // in practice this is fine.
        for mut loaded_by in &mut loaded_by_query {
            LoadedBy::remove_from(&mut loaded_by, *entity);
        }

        // and out of the indexes of the world we were in, which other
        // clients may keep alive
        if let Ok((world_holder, chunk_pos, id)) = world_query.get(*entity) {
            remove_local_entity_from_world(
                &mut world_holder.shared.write(),
                *entity,
                chunk_pos.map(|c| **c),
                id.copied(),
            );
        }
    }
}

#[derive(Clone, Component, Copy, Debug, Deref)]
pub struct IsConnectionAlive(bool);

fn update_read_packets_task_running_component(
    query: Query<(Entity, &RawConnection, Option<&IsConnectionAlive>)>,
    mut commands: Commands,
) {
    for (entity, raw_connection, alive) in &query {
        let running = raw_connection.is_alive();
        if alive.is_none_or(|a| a.0 != running) {
            commands.entity(entity).insert(IsConnectionAlive(running));
        }
    }
}

#[allow(clippy::type_complexity)]
fn disconnect_on_connection_dead(
    query: Query<
        (Entity, &IsConnectionAlive, Option<&RawConnection>),
        // in configuration too (first join or a server switch), so a closed
        // connection always ends with a DisconnectEvent
        (
            Changed<IsConnectionAlive>,
            Or<(With<LocalEntity>, With<crate::InConfigState>)>,
        ),
    >,
    mut disconnect_events: MessageWriter<DisconnectEvent>,
) {
    for (entity, &is_connection_alive, conn) in &query {
        if !*is_connection_alive {
            disconnect_events.write(DisconnectEvent {
                entity,
                // set when we closed it ourselves (bad packet policy)
                reason: conn.and_then(|c| c.close_reason()).map(FormattedText::from),
            });
        }
    }
}
