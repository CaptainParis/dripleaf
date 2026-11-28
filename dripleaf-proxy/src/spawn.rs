//! Spawn info: the replayed `Login` is built from the
//! bot's current world, not stored. Updated from the stream, latest wins:
//! `Login`, `Respawn`, `SetChunkCacheRadius`, `SetSimulationDistance`, own
//! `EntityEvent` 22/23 (debug info) and 24..28 (permission level),
//! `GameEvent` 3/11/12.

use azalea::{
    core::{entity_id::MinecraftEntityId, game_type::GameMode},
    protocol::packets::game::{
        ClientboundEntityEvent, ClientboundGamePacket, ClientboundLogin,
        ClientboundSetChunkCacheRadius, c_game_event::EventType,
    },
};

#[derive(Clone, Debug, PartialEq)]
pub struct SpawnInfo {
    /// The latest `Login` with every later change applied to it.
    pub login: ClientboundLogin,
    /// The latest `SetChunkCacheRadius` (the login's view distance until
    /// one comes).
    pub chunk_cache_radius: u32,
    /// Own permission level (entity events 24..28), if the server sent one.
    pub op_level: Option<u8>,
}

impl SpawnInfo {
    pub fn new(login: ClientboundLogin) -> Self {
        Self {
            chunk_cache_radius: login.chunk_radius,
            login,
            op_level: None,
        }
    }

    pub fn entity_id(&self) -> MinecraftEntityId {
        self.login.player_id
    }

    /// Apply a server packet. Returns `true` if it changed the world (a
    /// `Login` or `Respawn`: the world epoch rises).
    pub fn apply(this: &mut Option<Self>, p: &ClientboundGamePacket) -> bool {
        if let ClientboundGamePacket::Login(l) = p {
            *this = Some(Self::new(l.clone()));
            return true;
        }
        let Some(s) = this else {
            return false;
        };
        match p {
            ClientboundGamePacket::Respawn(r) => {
                s.login.common = r.common.clone();
                return true;
            }
            ClientboundGamePacket::SetChunkCacheRadius(r) => s.chunk_cache_radius = r.radius,
            ClientboundGamePacket::SetSimulationDistance(d) => {
                s.login.simulation_distance = d.simulation_distance;
            }
            ClientboundGamePacket::EntityEvent(e) if e.entity_id == s.login.player_id => {
                match e.event_id {
                    22 => s.login.reduced_debug_info = true,
                    23 => s.login.reduced_debug_info = false,
                    24..=28 => s.op_level = Some(e.event_id - 24),
                    _ => {}
                }
            }
            ClientboundGamePacket::GameEvent(g) => match g.event {
                EventType::ChangeGameMode => {
                    // network-safe: the float param is a small mode id
                    if let Some(m) = GameMode::from_id(g.param as u8) {
                        s.login.common.game_type = m;
                    }
                }
                // 1 = no death screen
                EventType::ImmediateRespawn => s.login.show_death_screen = g.param == 0.,
                EventType::LimitedCrafting => s.login.do_limited_crafting = g.param != 0.,
                _ => {}
            },
            _ => {}
        }
        false
    }

    /// The packet that opens the replayed play phase: the
    /// `Login`. The permission level follows later, with the own player's
    /// state.
    pub fn login_packets(&self) -> Vec<ClientboundGamePacket> {
        vec![ClientboundGamePacket::Login(self.login.clone())]
    }

    /// The view and simulation distance, always. A direct join sends them
    /// after the tab list and before `SetChunkCacheCenter`. The `Login`
    /// carries both too, but Paper sends them again at join.
    pub fn view_packets(&self) -> Vec<ClientboundGamePacket> {
        self.view_packets_with(None)
    }

    /// [`Self::view_packets`] with another chunk cache radius (the one
    /// recorded before the refresh's low view distance write).
    pub fn view_packets_with(&self, radius: Option<u32>) -> Vec<ClientboundGamePacket> {
        vec![
            ClientboundGamePacket::SetChunkCacheRadius(ClientboundSetChunkCacheRadius {
                radius: radius.unwrap_or(self.chunk_cache_radius),
            }),
            ClientboundGamePacket::SetSimulationDistance(
                azalea_protocol::packets::game::ClientboundSetSimulationDistance {
                    simulation_distance: self.login.simulation_distance,
                },
            ),
        ]
    }

    /// Own entity events to replay: the debug info flag is in `Login`; the
    /// permission level is an event of its own.
    pub fn own_events(&self) -> Vec<ClientboundGamePacket> {
        self.op_level
            .map(|l| {
                ClientboundGamePacket::EntityEvent(ClientboundEntityEvent {
                    entity_id: self.login.player_id,
                    event_id: 24 + l,
                })
            })
            .into_iter()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use azalea::{
        protocol::packets::game::{
            ClientboundGameEvent, ClientboundRespawn, ClientboundSetSimulationDistance,
        },
        registry::{DataRegistry, data::DimensionKind, identifier::Identifier},
    };

    use super::*;
    use crate::testutil::{common, login};

    fn ev(event: EventType, param: f32) -> ClientboundGamePacket {
        ClientboundGamePacket::GameEvent(ClientboundGameEvent { event, param })
    }

    #[test]
    fn every_replayed_field_follows_the_stream() {
        let mut s = None;
        assert!(!SpawnInfo::apply(
            &mut s,
            &ev(EventType::ChangeGameMode, 1.)
        ));
        assert!(s.is_none(), "nothing before a Login");
        assert!(SpawnInfo::apply(
            &mut s,
            &ClientboundGamePacket::Login(login())
        ));
        let mut nether = common("minecraft:the_nether", GameMode::Survival);
        nether.dimension_type = DimensionKind::new_raw(1);
        nether.seed = 99;
        let world_changed = SpawnInfo::apply(
            &mut s,
            &ClientboundGamePacket::Respawn(ClientboundRespawn {
                common: nether,
                data_to_keep: 0,
            }),
        );
        assert!(world_changed);
        for p in [
            ev(EventType::ChangeGameMode, 2.),
            ev(EventType::ImmediateRespawn, 1.),
            ev(EventType::LimitedCrafting, 1.),
            ClientboundGamePacket::EntityEvent(ClientboundEntityEvent {
                entity_id: MinecraftEntityId(42),
                event_id: 22,
            }),
            // someone else's event changes nothing
            ClientboundGamePacket::EntityEvent(ClientboundEntityEvent {
                entity_id: MinecraftEntityId(5),
                event_id: 23,
            }),
            ClientboundGamePacket::EntityEvent(ClientboundEntityEvent {
                entity_id: MinecraftEntityId(42),
                event_id: 28,
            }),
            ClientboundGamePacket::SetChunkCacheRadius(ClientboundSetChunkCacheRadius {
                radius: 7,
            }),
            ClientboundGamePacket::SetSimulationDistance(ClientboundSetSimulationDistance {
                simulation_distance: 5,
            }),
        ] {
            assert!(!SpawnInfo::apply(&mut s, &p));
        }
        let s = s.unwrap();
        let l = &s.login;
        assert_eq!(l.common.dimension, Identifier::new("minecraft:the_nether"));
        assert_eq!(l.common.dimension_type, DimensionKind::new_raw(1));
        assert_eq!(l.common.seed, 99);
        assert_eq!(l.common.game_type, GameMode::Adventure);
        assert!(!l.show_death_screen);
        assert!(l.do_limited_crafting);
        assert!(l.reduced_debug_info);
        assert_eq!(l.simulation_distance, 5);
        assert_eq!(
            l.chunk_radius, 10,
            "the login's view distance is the server's"
        );
        assert_eq!(s.login_packets().len(), 1, "the Login alone");
        // always sent, where Paper sends them (before the cache center)
        assert!(matches!(
            &s.view_packets()[..],
            [
                ClientboundGamePacket::SetChunkCacheRadius(r),
                ClientboundGamePacket::SetSimulationDistance(d),
            ] if r.radius == 7 && d.simulation_distance == 5
        ));
        assert!(matches!(
            &s.own_events()[..],
            [ClientboundGamePacket::EntityEvent(e)] if e.event_id == 28
        ));
        // a new Login replaces everything
        let mut s = Some(s);
        assert!(SpawnInfo::apply(
            &mut s,
            &ClientboundGamePacket::Login(login())
        ));
        assert_eq!(s.as_ref().unwrap().login_packets().len(), 1);
        assert!(matches!(
            &s.as_ref().unwrap().view_packets()[..],
            [
                ClientboundGamePacket::SetChunkCacheRadius(r),
                ClientboundGamePacket::SetSimulationDistance(d),
            ] if r.radius == 10 && d.simulation_distance == 10
        ));
        assert!(s.unwrap().own_events().is_empty());
    }
}
