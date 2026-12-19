use azalea_buf::AzBuf;
use azalea_protocol::packets::config::s_custom_payload::ServerboundCustomPayload;
use bevy_app::prelude::*;
use bevy_ecs::prelude::*;

use super::packet::config::SendConfigPacketEvent;
use crate::{
    InConfigState, client_information::send_client_information, packet::login::InLoginState,
};

/// Send a [`ServerboundCustomPayload`] with "vanilla" as the brand on join.
///
/// You can [disable this plugin](https://azalea.rs/azalea/struct.ClientBuilder.html#method.new_without_plugins)
/// and register your own system if you'd like to send a different brand.
pub struct BrandPlugin;
impl Plugin for BrandPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Update, send_brand.before(send_client_information));
    }
}

/// 1.21.4 `ClientHandshakePacketListenerImpl.handleLoginFinished` sends the
/// brand once, right after the login is acknowledged. It isn't sent again
/// when the server sends the client back to configuration.
pub fn send_brand(
    mut commands: Commands,
    mut removed: RemovedComponents<InLoginState>,
    in_config: Query<(), With<InConfigState>>,
) {
    for entity in removed.read() {
        // the login state also ends with a disconnect, and then there's no
        // configuration state to send to
        if !in_config.contains(entity) {
            continue;
        }
        let mut brand_data = Vec::new();
        // pretend to be vanilla
        // network-safe: writing to a Vec can't fail
        "vanilla".to_owned().azalea_write(&mut brand_data).unwrap();
        commands.trigger(SendConfigPacketEvent::new(
            entity,
            ServerboundCustomPayload {
                identifier: "brand".into(),
                data: brand_data.into(),
            },
        ));
    }
}
