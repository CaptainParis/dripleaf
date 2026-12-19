//! Arbitrary data sent by the server that gets temporarily stored on the
//! client.

use std::collections::HashMap;

use azalea_protocol::packets::{
    config,
    game::{self},
    login,
};
use azalea_registry::identifier::Identifier;
use bevy_app::{App, Plugin};
use bevy_ecs::{
    component::Component,
    entity::Entity,
    event::EntityEvent,
    observer::On,
    system::{Commands, Query},
};
use tracing::warn;

use crate::{
    InConfigState, InGameState,
    packet::{
        config::SendConfigPacketEvent,
        game::SendGamePacketEvent,
        login::{InLoginState, SendLoginPacketEvent},
    },
};

pub struct CookiesPlugin;
impl Plugin for CookiesPlugin {
    fn build(&self, app: &mut App) {
        app.add_observer(handle_request_cookie)
            .add_observer(handle_store_cookie);
    }
}

/// At most this many cookies per client.
///
/// Vanilla keeps every cookie, so a server could grow the map without bound
/// by storing distinct keys. Past this cap a new key is dropped, but a stored
/// key still updates.
pub const MAX_COOKIES: usize = 256;

/// A component that holds arbitrary data sent by the server, that our client
/// temporarily stores and persists across transfers.
///
/// It's added with the first cookie that the server stores, in whichever
/// state that is, and stays through configuration and the game (1.21.4 keeps
/// the cookies in `ClientCommonPacketListenerImpl.serverCookies`, which every
/// state's listener hands to the next). It's removed when the connection
/// ends.
#[derive(Component, Default)]
pub struct ServerCookies {
    pub map: HashMap<Identifier, Vec<u8>>,
}

#[derive(EntityEvent)]
pub struct RequestCookieEvent {
    pub entity: Entity,
    pub key: Identifier,
}
#[derive(EntityEvent)]
pub struct StoreCookieEvent {
    pub entity: Entity,
    pub key: Identifier,
    pub payload: Vec<u8>,
}

#[allow(clippy::type_complexity)]
pub fn handle_request_cookie(
    request_cookie: On<RequestCookieEvent>,
    mut commands: Commands,
    query: Query<(
        Option<&ServerCookies>,
        Option<&InGameState>,
        Option<&InConfigState>,
        Option<&InLoginState>,
    )>,
) {
    let Ok((server_cookies, in_game_state, in_config_state, in_login_state)) =
        query.get(request_cookie.entity)
    else {
        return;
    };

    let key = request_cookie.key.clone();
    let payload = server_cookies.and_then(|c| c.map.get(&key)).cloned();

    if in_game_state.is_some() {
        commands.trigger(SendGamePacketEvent::new(
            request_cookie.entity,
            game::ServerboundCookieResponse { key, payload },
        ));
    } else if in_config_state.is_some() {
        commands.trigger(SendConfigPacketEvent::new(
            request_cookie.entity,
            config::ServerboundCookieResponse { key, payload },
        ));
    } else if in_login_state.is_some() {
        commands.trigger(SendLoginPacketEvent::new(
            request_cookie.entity,
            login::ServerboundCookieResponse { key, payload },
        ));
    } else {
        warn!("got RequestCookieEvent while in an unknown state")
    }
}
pub fn handle_store_cookie(
    store_cookie: On<StoreCookieEvent>,
    mut commands: Commands,
    mut query: Query<Option<&mut ServerCookies>>,
) {
    let Ok(server_cookies) = query.get_mut(store_cookie.entity) else {
        warn!("got StoreCookieEvent for an entity that doesn't exist");
        return;
    };
    if let Some(mut server_cookies) = server_cookies {
        // a new key past the cap is dropped, a stored one still updates
        if server_cookies.map.len() >= MAX_COOKIES
            && !server_cookies.map.contains_key(&store_cookie.key)
        {
            tracing::debug!(
                "dropped a cookie past the {MAX_COOKIES} the client keeps: {}",
                store_cookie.key
            );
            return;
        }
        server_cookies
            .map
            .insert(store_cookie.key.clone(), store_cookie.payload.clone());
    } else {
        // the first cookie of this connection
        commands.entity(store_cookie.entity).insert(ServerCookies {
            map: HashMap::from([(store_cookie.key.clone(), store_cookie.payload.clone())]),
        });
    }
}

#[cfg(test)]
mod tests {
    use azalea_protocol::{
        packets::{config::ClientboundConfigPacket, game::ClientboundGamePacket},
        read::deserialize_packet,
        write::serialize_packet,
    };
    use bevy_ecs::world::World;

    use super::*;

    fn store(world: &mut World, entity: Entity, key: &str, len: usize) {
        world.trigger(StoreCookieEvent {
            entity,
            key: Identifier::new(key),
            payload: vec![1; len],
        });
    }

    /// A server can't grow the cookie map without bound. Past `MAX_COOKIES`
    /// keys a new key is dropped, and a stored one still updates.
    #[test]
    fn the_cookie_map_is_bounded() {
        let mut world = World::new();
        world.add_observer(handle_store_cookie);
        let e = world.spawn(ServerCookies::default()).id();
        for i in 0..10_000 {
            store(&mut world, e, &format!("x:k{i}"), 8);
        }
        let map = &world.get::<ServerCookies>(e).unwrap().map;
        assert_eq!(map.len(), MAX_COOKIES);
        store(&mut world, e, "x:k0", 3);
        assert_eq!(
            world.get::<ServerCookies>(e).unwrap().map[&Identifier::new("x:k0")],
            vec![1; 3]
        );
    }

    /// A stored cookie payload is at most 5 KiB, as in vanilla
    /// `ClientboundStoreCookiePacket`. A longer one fails to decode.
    #[test]
    fn a_store_cookie_payload_over_5_kib_fails_to_decode() {
        for (len, ok) in [(5120, true), (5121, false)] {
            let game = serialize_packet(&ClientboundGamePacket::StoreCookie(
                game::ClientboundStoreCookie {
                    key: Identifier::new("x:k"),
                    payload: vec![0; len],
                },
            ))
            .unwrap();
            assert_eq!(
                deserialize_packet::<ClientboundGamePacket>(&mut std::io::Cursor::new(&game[..]))
                    .is_ok(),
                ok,
                "game, {len} bytes"
            );
            let config = serialize_packet(&ClientboundConfigPacket::StoreCookie(
                config::ClientboundStoreCookie {
                    key: Identifier::new("x:k"),
                    payload: vec![0; len],
                },
            ))
            .unwrap();
            assert_eq!(
                deserialize_packet::<ClientboundConfigPacket>(&mut std::io::Cursor::new(
                    &config[..]
                ))
                .is_ok(),
                ok,
                "config, {len} bytes"
            );
        }
    }
}
