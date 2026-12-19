use azalea_protocol::{
    common::client_information::ClientInformation,
    packets::config::s_client_information::ServerboundClientInformation,
};
use bevy_app::prelude::*;
use bevy_ecs::prelude::*;
use tracing::{debug, warn};

use super::packet::config::SendConfigPacketEvent;
use crate::{
    InConfigState,
    attach_hooks::{AutoReplies, reply_allowed},
    brand::send_brand,
    packet::login::InLoginState,
};

/// Send [`ServerboundClientInformation`] on join.
pub struct ClientInformationPlugin;
impl Plugin for ClientInformationPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            Update,
            send_client_information
                .after(send_brand)
                // each checks its own `AutoReplies` switch, so their order
                // doesn't matter
                .ambiguous_with(crate::chunks::handle_chunk_batch_finished_event),
        );
    }
}

pub fn send_client_information(
    mut commands: Commands,
    mut removed: RemovedComponents<InLoginState>,
    query: Query<&ClientInformation>,
    mut replies: Query<&mut AutoReplies>,
    in_config: Query<(), With<InConfigState>>,
) {
    for entity in removed.read() {
        // the login state also ends with a disconnect, and then there's no
        // configuration state to send to (like the brand, this goes out once
        // after the login, and not when the server reconfigures the client)
        if !in_config.contains(entity) {
            continue;
        }
        if !reply_allowed(replies.get_mut(entity).ok(), |r| &mut r.client_information) {
            continue;
        }
        let client_information = match query.get(entity).ok() {
            Some(i) => i,
            None => {
                warn!(
                    "ClientInformation component was not set before leaving login state, using a default"
                );
                &ClientInformation::default()
            }
        };

        debug!("Writing ClientInformation while in config state: {client_information:?}");
        commands.trigger(SendConfigPacketEvent::new(
            entity,
            ServerboundClientInformation {
                information: client_information.clone(),
            },
        ));
    }
}
