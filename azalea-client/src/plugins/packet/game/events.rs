use std::sync::{Arc, Weak};

use azalea_chat::FormattedText;
use azalea_core::decode_errors::{DecodeErrorKind, record_decode_error};
use azalea_protocol::packets::{
    Packet, ProtocolPacket,
    game::{ClientboundGamePacket, ClientboundPlayerCombatKill, ServerboundGamePacket},
};
use azalea_world::{World, WorldName};
use bevy_ecs::prelude::*;
use parking_lot::RwLock;
use tracing::{error, trace};
use uuid::Uuid;

use crate::{
    attach_hooks::{GameplayGate, WrittenGamePacket, WrittenGamePackets, gate_passes},
    client::InGameState,
    connection::RawConnection,
    player::PlayerInfo,
};

/// An event that's sent when we receive a packet.
/// ```
/// # use azalea_client::packet::game::ReceiveGamePacketEvent;
/// # use azalea_protocol::packets::game::ClientboundGamePacket;
/// # use bevy_ecs::message::MessageReader;
///
/// fn handle_packets(mut events: MessageReader<ReceiveGamePacketEvent>) {
///     for ReceiveGamePacketEvent { entity, packet } in events.read() {
///         match packet.as_ref() {
///             ClientboundGamePacket::LevelParticles(p) => {
///                 // ...
///             }
///             _ => {}
///         }
///     }
/// }
/// ```
#[derive(Clone, Debug, Message)]
pub struct ReceiveGamePacketEvent {
    /// The client entity that received the packet.
    pub entity: Entity,
    /// The packet that was actually received.
    pub packet: Arc<ClientboundGamePacket>,
}

/// Who a packet sent to the server comes from.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Origin {
    /// The bot's own systems (every packet Azalea sends by itself).
    #[default]
    Bot,
    /// An attach proxy, for a human controlling the client: passes the
    /// [`GameplayGate`].
    Proxy,
}

/// An event for sending a packet to the server while we're in the `game` state.
#[derive(Clone, Debug, EntityEvent)]
pub struct SendGamePacketEvent {
    #[event_target]
    pub sent_by: Entity,
    pub packet: ServerboundGamePacket,
    pub origin: Origin,
}
impl SendGamePacketEvent {
    pub fn new(sent_by: Entity, packet: impl Packet<ServerboundGamePacket>) -> Self {
        Self::with_origin(sent_by, packet, Origin::Bot)
    }
    /// A packet an attach proxy sends for the human controlling the client.
    pub fn from_proxy(sent_by: Entity, packet: impl Packet<ServerboundGamePacket>) -> Self {
        Self::with_origin(sent_by, packet, Origin::Proxy)
    }
    pub fn with_origin(
        sent_by: Entity,
        packet: impl Packet<ServerboundGamePacket>,
        origin: Origin,
    ) -> Self {
        let packet = packet.into_variant();
        Self {
            sent_by,
            packet,
            origin,
        }
    }
}

#[allow(clippy::type_complexity)]
pub fn handle_outgoing_packets_observer(
    trigger: On<SendGamePacketEvent>,
    mut query: Query<(
        &mut RawConnection,
        Option<&InGameState>,
        Option<&mut GameplayGate>,
        Option<&mut WrittenGamePackets>,
    )>,
) {
    let event = trigger.event();

    if let Ok((mut raw_connection, in_game_state, gate, written)) = query.get_mut(event.sent_by) {
        if in_game_state.is_none() {
            error!(
                "Tried to send a game packet {:?} while not in game state",
                event.packet
            );
            record_decode_error(DecodeErrorKind::SendState);
            return;
        }
        // attach hook: while a human controls the client, the bot's own
        // gameplay packets are dropped
        if event.origin == Origin::Bot
            && let Some(mut gate) = gate
            && !gate_passes(&event.packet)
        {
            trace!("Gated game packet: {:?}", event.packet);
            *gate.dropped.entry(event.packet.name()).or_default() += 1;
            return;
        }

        trace!("Sending game packet: {:?}", event.packet);
        // without a network the write is a no-op: nothing is reported
        let networked = raw_connection.network.is_some();
        // a proxy's packet is stamped as forwarded, so a tap at enqueue can
        // tell it from the bot's own
        let res = if event.origin == Origin::Proxy {
            raw_connection.write_from_proxy(event.packet.clone())
        } else {
            raw_connection.write(event.packet.clone())
        };
        match res {
            Ok(()) => {
                if networked && let Some(mut written) = written {
                    written.push(WrittenGamePacket {
                        name: event.packet.name(),
                        origin: event.origin,
                    });
                }
            }
            Err(e) => error!("Failed to send packet: {e}"),
        }
    } else {
        trace!("Not sending game packet: {:?}", event.packet);
    }
}

/// A player joined the game (or more specifically, was added to the tab
/// list of a local player).
#[derive(Clone, Debug, Message)]
pub struct AddPlayerEvent {
    /// The local player entity that received this event.
    pub entity: Entity,
    pub info: PlayerInfo,
}
/// A player left the game (or maybe is still in the game and was just
/// removed from the tab list of a local player).
#[derive(Clone, Debug, Message)]
pub struct RemovePlayerEvent {
    /// The local player entity that received this event.
    pub entity: Entity,
    pub info: PlayerInfo,
}
/// A player was updated in the tab list of a local player (gamemode, display
/// name, or latency changed).
#[derive(Clone, Debug, Message)]
pub struct UpdatePlayerEvent {
    /// The local player entity that received this event.
    pub entity: Entity,
    pub info: PlayerInfo,
}

/// Event for when an entity dies.
///
/// If it's a local player and there's a reason in the death screen, the
/// [`ClientboundPlayerCombatKill`] will be included.
#[derive(Clone, Debug, Message)]
pub struct DeathEvent {
    pub entity: Entity,
    pub packet: Option<ClientboundPlayerCombatKill>,
}

/// A KeepAlive packet is sent from the server to verify that the client is
/// still connected.
#[derive(Clone, Debug, EntityEvent)]
pub struct KeepAliveEvent {
    pub entity: Entity,
    /// The ID of the keepalive.
    ///
    /// This is an arbitrary number, but vanilla servers use the current time to
    /// generate this.
    pub id: u64,
}

#[derive(Clone, Debug, Message)]
pub struct ResourcePackEvent {
    pub entity: Entity,
    /// The random ID for this request to download the resource pack.
    ///
    /// The packet for replying to a resource pack push must contain the same
    /// ID.
    pub id: Uuid,
    pub url: String,
    pub hash: String,
    pub required: bool,
    pub prompt: Option<FormattedText>,
}

/// A world instance (aka dimension) was loaded by a client.
///
/// Since the world is given to you as a weak reference, it won't be able to be
/// `upgrade`d if all local players unload it.
#[derive(Clone, Debug, Message)]
pub struct WorldLoadedEvent {
    pub entity: Entity,
    pub name: WorldName,
    pub world: Weak<RwLock<World>>,
}
#[deprecated = "renamed to `WorldLoadedEvent`."]
pub type InstanceLoadedEvent = WorldLoadedEvent;

/// A Bevy trigger that's sent when our client receives a [`ClientboundPing`]
/// packet in the game state.
///
/// Also see [`ConfigPingEvent`] which is used for the config state.
///
/// [`ClientboundPing`]: azalea_protocol::packets::game::ClientboundPing
/// [`ConfigPingEvent`]: crate::packet::config::ConfigPingEvent
#[derive(Clone, Debug, EntityEvent)]
pub struct GamePingEvent {
    pub entity: Entity,
    pub packet: azalea_protocol::packets::game::ClientboundPing,
}
