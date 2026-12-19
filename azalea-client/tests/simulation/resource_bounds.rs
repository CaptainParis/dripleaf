//! Resource bounds: what a client keeps is bounded by what it can see.

use azalea_client::{local_player::WorldHolder, test_utils::prelude::*};
use azalea_core::position::ChunkPos;
use azalea_protocol::packets::{
    ConnectionProtocol,
    game::{ClientboundForgetLevelChunk, ClientboundSetChunkCacheCenter},
};

const SECTIONS: usize = 384 / 16;

fn weak_map_len(s: &Simulation) -> usize {
    let mut n = 0;
    s.with_component::<WorldHolder>(|wh| n = wh.shared.read().chunks.len());
    n
}

fn ring_count(s: &Simulation) -> usize {
    let mut n = 0;
    s.with_component::<WorldHolder>(|wh| n = wh.partial.read().chunks.loaded_count());
    n
}

/// A forgotten chunk and a chunk the ring evicts leave the shared weak map at
/// once (the map held a dead `Weak` per chunk ever received before).
#[test]
fn weak_map_pruned_on_forget_and_eviction() {
    let _lock = init();
    let mut s = Simulation::new(ConnectionProtocol::Game);
    s.receive_packet(default_login_packet());
    s.tick();
    // default client view distance 8: ring radius 11, 23 slots per side
    s.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), SECTIONS));
    s.receive_packet(make_basic_empty_chunk(ChunkPos::new(1, 0), SECTIONS));
    s.tick();
    assert_eq!(weak_map_len(&s), 2);
    assert_eq!(ring_count(&s), 2);

    s.receive_packet(ClientboundForgetLevelChunk {
        pos: ChunkPos::new(0, 0),
    });
    s.tick();
    assert_eq!(weak_map_len(&s), 1);
    assert_eq!(ring_count(&s), 1);

    // the centre moves 23 chunks east: (1, 0) is stale, (24, 0) takes its slot
    s.receive_packet(ClientboundSetChunkCacheCenter { x: 23, z: 0 });
    s.tick();
    assert_eq!(ring_count(&s), 1, "the stale slot still counts");
    s.receive_packet(make_basic_empty_chunk(ChunkPos::new(24, 0), SECTIONS));
    s.tick();
    assert_eq!(ring_count(&s), 1);
    assert_eq!(weak_map_len(&s), 1, "the evicted chunk's entry is gone");
    assert!(s.chunk(ChunkPos::new(1, 0)).is_none());
    assert!(s.chunk(ChunkPos::new(24, 0)).is_some());
}

/// An entity that moves to another chunk leaves no empty set behind in
/// `World::entities_by_chunk`; a removed entity leaves nothing.
#[test]
fn entities_by_chunk_has_no_empty_sets() {
    use azalea_core::{entity_id::MinecraftEntityId, position::Vec3};
    use azalea_protocol::{
        common::movements::{PositionMoveRotation, RelativeMovements},
        packets::game::{ClientboundRemoveEntities, ClientboundTeleportEntity},
    };
    use azalea_registry::builtin::EntityKind;

    let _lock = init();
    let mut s = Simulation::new(ConnectionProtocol::Game);
    s.receive_packet(default_login_packet());
    for x in 0..4 {
        s.receive_packet(make_basic_empty_chunk(ChunkPos::new(x, 0), SECTIONS));
    }
    s.tick();
    s.receive_packet(make_basic_add_entity(EntityKind::Cow, 123, (0.5, 64., 0.5)));
    s.tick();
    let chunk_entries = |s: &Simulation| {
        let mut v = Vec::new();
        s.with_component::<WorldHolder>(|wh| {
            let w = wh.shared.read();
            v = w
                .entities_by_chunk
                .iter()
                .map(|(p, e)| (*p, e.len()))
                .collect();
        });
        v.sort_by_key(|(p, _)| (p.x, p.z));
        v
    };
    // our own player (at the origin) and the cow
    assert_eq!(chunk_entries(&s), vec![(ChunkPos::new(0, 0), 2)]);
    for step in 1..4 {
        s.receive_packet(ClientboundTeleportEntity {
            id: MinecraftEntityId(123),
            change: PositionMoveRotation {
                pos: Vec3::new(16., 0., 0.),
                delta: Vec3::ZERO,
                look_direction: Default::default(),
            },
            relative: RelativeMovements::all_relative(),
            on_ground: true,
        });
        s.tick();
        let entries = chunk_entries(&s);
        assert!(entries.iter().all(|(_, n)| *n > 0), "{entries:?}");
        assert_eq!(
            entries,
            vec![(ChunkPos::new(0, 0), 1), (ChunkPos::new(step, 0), 1)]
        );
    }
    s.receive_packet(ClientboundRemoveEntities {
        entity_ids: vec![MinecraftEntityId(123)],
    });
    s.tick();
    assert_eq!(chunk_entries(&s), vec![(ChunkPos::new(0, 0), 1)]);
}

/// `updates_received` has entries only for entities the client knows: the
/// server's removal takes the entity's entry out.
#[test]
fn updates_received_forgets_removed_entities() {
    use azalea_core::{entity_id::MinecraftEntityId, position::Vec3};
    use azalea_protocol::{
        common::movements::{PositionMoveRotation, RelativeMovements},
        packets::game::{ClientboundRemoveEntities, ClientboundTeleportEntity},
    };
    use azalea_registry::builtin::EntityKind;

    let _lock = init();
    let mut s = Simulation::new(ConnectionProtocol::Game);
    s.receive_packet(default_login_packet());
    s.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), SECTIONS));
    s.tick();
    let ids = [100, 101, 102];
    for id in ids {
        let mut add = make_basic_add_entity(EntityKind::Cow, id, (0.5, 64., 0.5));
        add.uuid = uuid::Uuid::from_u128(id as u128);
        s.receive_packet(add);
    }
    s.tick();
    for id in ids {
        s.receive_packet(ClientboundTeleportEntity {
            id: MinecraftEntityId(id),
            change: PositionMoveRotation {
                pos: Vec3::new(1., 0., 0.),
                delta: Vec3::ZERO,
                look_direction: Default::default(),
            },
            relative: RelativeMovements::all_relative(),
            on_ground: true,
        });
    }
    s.tick();
    let counted = |s: &Simulation| {
        let mut v = Vec::new();
        s.with_component::<WorldHolder>(|wh| {
            v = wh
                .partial
                .read()
                .entity_infos
                .updates_received
                .keys()
                .map(|k| k.0)
                .collect();
        });
        v.sort();
        v
    };
    assert_eq!(counted(&s), vec![100, 101, 102]);
    s.receive_packet(ClientboundRemoveEntities {
        entity_ids: vec![MinecraftEntityId(100), MinecraftEntityId(102)],
    });
    s.tick();
    assert_eq!(counted(&s), vec![101]);
}

/// Changing dimension back and forth keeps the `Worlds` map at the worlds in
/// use (at most overworld, nether and end).
#[test]
fn worlds_map_bounded_across_dimension_changes() {
    use azalea_registry::{DataRegistry, data::DimensionKind, identifier::Identifier};

    let _lock = init();
    let mut s = Simulation::new(ConnectionProtocol::Game);
    s.receive_packet(default_login_packet());
    s.tick();
    let names = [
        "minecraft:the_nether",
        "minecraft:the_end",
        "minecraft:overworld",
    ];
    for i in 0..12 {
        s.receive_packet(make_basic_respawn_packet(
            DimensionKind::new_raw(0),
            Identifier::new(names[i % 3]),
        ));
        s.tick();
        let mut n = 0;
        s.with_resource::<azalea_world::Worlds>(|w| n = w.map.len());
        assert!(n <= 3, "{n} worlds after {i} changes");
    }
    let mut live = 0;
    s.with_resource::<azalea_world::Worlds>(|w| live = w.live_count());
    assert_eq!(live, 1);
}

/// A chunk out of the ring is refused and counted (`ChunkCap`); the ring and
/// the weak map never hold more than the ring's capacity.
#[test]
fn chunk_out_of_ring_refused_and_counted() {
    use azalea_core::decode_errors::decode_errors;

    let _lock = init_expecting_errors();
    let mut s = Simulation::new(ConnectionProtocol::Game);
    // client view distance 7: ring radius 10
    s.with_component_mut::<azalea_client::ClientInformation>(|ci| ci.view_distance = 7);
    s.receive_packet(default_login_packet());
    s.tick();
    let before = decode_errors().chunk_cap;
    s.receive_packet(make_basic_empty_chunk(ChunkPos::new(10, -10), SECTIONS));
    s.receive_packet(make_basic_empty_chunk(ChunkPos::new(11, 0), SECTIONS));
    s.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, -11), SECTIONS));
    s.tick();
    assert_eq!(decode_errors().chunk_cap - before, 2);
    assert_eq!(ring_count(&s), 1);
    assert_eq!(weak_map_len(&s), 1);
    assert!(s.chunk(ChunkPos::new(11, 0)).is_none());
}

/// At client view distance 7 the ring radius is 10 (441 chunks).
#[test]
fn ring_radius_is_ten_at_view_distance_seven() {
    let _lock = init();
    let mut s = Simulation::new(ConnectionProtocol::Game);
    s.with_component_mut::<azalea_client::ClientInformation>(|ci| ci.view_distance = 7);
    s.receive_packet(default_login_packet());
    s.tick();
    s.with_component::<WorldHolder>(|wh| {
        let p = wh.partial.read();
        assert_eq!(p.chunks.chunk_radius(), 10);
        assert_eq!(p.chunks.capacity(), 441);
    });
}

/// Past the entity cap, the farthest non-player entities are dropped from the
/// model and counted (`EntityCap`); players are never dropped.
#[test]
fn entity_cap_drops_farthest_non_players() {
    use azalea_client::resources::ResourceBounds;
    use azalea_core::decode_errors::decode_errors;
    use azalea_entity::indexing::EntityIdIndex;
    use azalea_registry::builtin::EntityKind;

    let _lock = init_expecting_errors();
    let mut s = Simulation::new(ConnectionProtocol::Game);
    s.with_resource_mut::<ResourceBounds>(|mut b| b.entity_cap = 4);
    s.receive_packet(default_login_packet());
    for x in 0..4 {
        s.receive_packet(make_basic_empty_chunk(ChunkPos::new(x, 0), SECTIONS));
    }
    s.tick();
    let before = decode_errors().entity_cap;
    // our player (at the origin) + 2 cows: under the cap
    for (id, x) in [(10, 5.0), (11, 50.0)] {
        let mut add = make_basic_add_entity(EntityKind::Cow, id, (x, 64., 0.5));
        add.uuid = uuid::Uuid::from_u128(id as u128);
        s.receive_packet(add);
    }
    s.tick();
    // a far player and two more cows: 6 known, 2 over
    let mut far_player = make_basic_add_entity(EntityKind::Player, 12, (60.0, 64., 0.5));
    far_player.uuid = uuid::Uuid::from_u128(12);
    s.receive_packet(far_player);
    for (id, x) in [(13, 40.0), (14, 2.0)] {
        let mut add = make_basic_add_entity(EntityKind::Cow, id, (x, 64., 0.5));
        add.uuid = uuid::Uuid::from_u128(id as u128);
        s.receive_packet(add);
    }
    s.tick();
    s.tick();
    let mut known: Vec<i32> =
        s.query_self::<&EntityIdIndex, _>(|i| i.iter().map(|(id, _)| id.0).collect());
    known.sort();
    // the player at 60 stays; the cows at 50 and 40 go
    assert_eq!(known, vec![0, 10, 12, 14]);
    assert_eq!(decode_errors().entity_cap - before, 2);

    // the server still tracks the dropped cows: their updates are skipped
    // quietly, counted as CappedEntity, not UnknownEntity
    let (unknown0, capped0) = (
        decode_errors().unknown_entity,
        decode_errors().capped_entity,
    );
    for id in [11, 13] {
        s.receive_packet(azalea_protocol::packets::game::ClientboundTeleportEntity {
            id: azalea_core::entity_id::MinecraftEntityId(id),
            change: azalea_protocol::common::movements::PositionMoveRotation {
                pos: azalea_core::position::Vec3::new(1., 0., 0.),
                delta: azalea_core::position::Vec3::ZERO,
                look_direction: Default::default(),
            },
            relative: azalea_protocol::common::movements::RelativeMovements::all_relative(),
            on_ground: true,
        });
    }
    s.tick();
    assert_eq!(decode_errors().unknown_entity, unknown0);
    assert_eq!(decode_errors().capped_entity - capped0, 2);
}

/// A light array filled with `fill`.
///
/// Two values are special. 0x12 starts with a 0x34 byte, and packs to a few
/// bytes. 0x99 gives seeded noise, which doesn't compress and is kept raw.
fn light_array(fill: u8) -> Box<[u8]> {
    match fill {
        0x99 => {
            let mut x = 0x9e37_79b9_7f4a_7c15u64;
            (0..2048)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    x as u8
                })
                .collect()
        }
        _ => {
            let mut a = vec![fill; 2048];
            if fill == 0x12 {
                a[0] = 0x34;
            }
            a.into()
        }
    }
}

fn light_packet(
    sky: &[(usize, u8)],
    empty_sky: &[usize],
) -> azalea_protocol::packets::game::c_light_update::ClientboundLightUpdatePacketData {
    use std::sync::Arc;

    use azalea_core::bitset::BitSet;
    let mut mask = BitSet::new(26);
    let mut empty = BitSet::new(26);
    let mut arrays = Vec::new();
    for &(k, fill) in sky {
        mask.set(k);
        arrays.push(light_array(fill));
    }
    for &k in empty_sky {
        empty.set(k);
    }
    azalea_protocol::packets::game::c_light_update::ClientboundLightUpdatePacketData {
        sky_y_mask: mask,
        empty_sky_y_mask: empty,
        sky_updates: Arc::new(arrays.into_boxed_slice()),
        ..Default::default()
    }
}

/// A simulation whose client keeps light, as an attach proxy's bot does.
fn simulation_that_keeps_light() -> Simulation {
    let mut s = Simulation::new(ConnectionProtocol::Game);
    let player = s.entity;
    s.app
        .world_mut()
        .entity_mut(player)
        .insert(azalea_client::attach_hooks::KeepLight);
    s
}

/// In a world with a light keeper, light is kept per chunk as received
/// (all-0 and all-15 sections without their bytes), updated by
/// `LightUpdate`, dropped with the chunk; a light update for a chunk we
/// don't have is dropped and counted.
#[test]
fn light_kept_per_chunk_and_dropped_with_it() {
    use azalea_core::decode_errors::decode_errors;
    use azalea_protocol::packets::game::ClientboundLightUpdate;
    use azalea_world::chunk::light::{ChunkLight, LightLayer::Sky, LightSection};

    let _lock = init();
    let mut s = simulation_that_keeps_light();
    s.receive_packet(default_login_packet());
    s.tick();
    let pos = ChunkPos::new(2, 3);
    let mut chunk = make_basic_empty_chunk(pos, SECTIONS);
    chunk.light_data = light_packet(&[(0, 0), (1, 0x12), (25, 0xFF)], &[2]);
    s.receive_packet(chunk);
    s.tick();
    let light = s.chunk(pos).unwrap().read().light.clone();
    assert_eq!(light.sections(), 26);
    assert_eq!(light.kind(Sky, 0), LightSection::Zero);
    assert_eq!(light.kind(Sky, 1), LightSection::Data);
    assert_eq!(light.bytes(Sky, 1).unwrap()[0], 0x34);
    assert_eq!(light.kind(Sky, 2), LightSection::Empty);
    assert_eq!(light.kind(Sky, 25), LightSection::Full);
    assert_eq!(light.data_sections(), 1);
    let packed = ChunkLight::stored_len(light_array(0x12)[..].try_into().unwrap());
    assert!(packed < 2048, "{packed}");
    // a u16 for each of the 52 sections, and the one packed section
    assert_eq!(light.heap_bytes(), 104 + packed);

    s.receive_packet(ClientboundLightUpdate {
        x: pos.x,
        z: pos.z,
        light_data: light_packet(&[(1, 0xFF)], &[]),
    });
    s.tick();
    let light = s.chunk(pos).unwrap().read().light.clone();
    assert_eq!(light.kind(Sky, 1), LightSection::Full);
    assert_eq!(
        light.kind(Sky, 2),
        LightSection::Empty,
        "unnamed sections unchanged"
    );
    assert_eq!(light.data_sections(), 0);

    // for a chunk we don't have: dropped, counted, nothing stored
    let before = decode_errors().light_unloaded;
    s.receive_packet(ClientboundLightUpdate {
        x: 5,
        z: 5,
        light_data: light_packet(&[(1, 0x12)], &[]),
    });
    s.tick();
    assert_eq!(decode_errors().light_unloaded - before, 1);
    assert!(s.chunk(ChunkPos::new(5, 5)).is_none());

    // forgetting the chunk drops its light with it
    let weak = std::sync::Arc::downgrade(&s.chunk(pos).unwrap());
    s.receive_packet(ClientboundForgetLevelChunk { pos });
    s.tick();
    assert!(weak.upgrade().is_none());
    assert_eq!(weak_map_len(&s), 0);
}

/// Without a light keeper in the world, which is every bot that no attach
/// proxy serves, a chunk stores no light and a light update is dropped
/// unread, also one for a chunk the client doesn't have.
#[test]
fn a_world_without_a_light_keeper_stores_no_light() {
    use azalea_core::decode_errors::decode_errors;
    use azalea_protocol::packets::game::ClientboundLightUpdate;
    use azalea_world::chunk::light::{LightLayer::Sky, LightSection};

    let _lock = init();
    let mut s = Simulation::new(ConnectionProtocol::Game);
    s.receive_packet(default_login_packet());
    s.tick();
    let pos = ChunkPos::new(2, 3);
    let mut chunk = make_basic_empty_chunk(pos, SECTIONS);
    chunk.light_data = light_packet(&[(0, 0), (1, 0x12), (25, 0xFF)], &[2]);
    s.receive_packet(chunk);
    s.tick();
    let before = decode_errors();
    for (x, z) in [(pos.x, pos.z), (5, 5)] {
        s.receive_packet(ClientboundLightUpdate {
            x,
            z,
            light_data: light_packet(&[(1, 0x99)], &[3]),
        });
    }
    s.tick();
    let light = s.chunk(pos).unwrap().read().light.clone();
    assert_eq!(light.heap_bytes(), 0);
    assert_eq!(light.sections(), 26);
    for k in 0..26 {
        assert_eq!(light.kind(Sky, k), LightSection::Missing, "{k}");
    }
    assert_eq!(decode_errors(), before, "nothing is counted either");
    assert_eq!(
        s.component::<WorldHolder>()
            .shared
            .read()
            .replay
            .light_keepers,
        0
    );
}

/// The world decides whether light is kept, not the client that parses a
/// chunk. A chunk that was parsed before the world had a keeper gets its
/// light from the next packet for it, and light from before a time without
/// keepers is not taken for current.
#[test]
fn a_shared_world_keeps_light_for_its_keepers() {
    use azalea_client::attach_hooks::{KeepLight, reconcile_one};
    use azalea_protocol::packets::game::ClientboundLightUpdate;
    use azalea_world::chunk::light::{LightLayer::Sky, LightSection};

    let _lock = init();
    let mut s = Simulation::new(ConnectionProtocol::Game);
    s.receive_packet(default_login_packet());
    let keeper = s.add_client(5678, "keeper");
    let mut login = default_login_packet();
    login.player_id = azalea_core::entity_id::MinecraftEntityId(7);
    s.receive_packet_for(keeper, login);
    s.tick();
    let counts = |s: &Simulation| s.component::<WorldHolder>().shared.read().replay;
    let light = |s: &Simulation, pos| s.chunk(pos).unwrap().read().light.clone();
    let set_keeper = |s: &mut Simulation, on: bool| {
        let mut e = s.app.world_mut().entity_mut(keeper);
        if on {
            e.insert(KeepLight);
        } else {
            e.remove::<KeepLight>();
        }
        reconcile_one(s.app.world_mut(), keeper);
    };

    // parsed by the first client while nobody keeps light
    let pos = ChunkPos::new(0, 0);
    let mut chunk = make_basic_empty_chunk(pos, SECTIONS);
    chunk.light_data = light_packet(&[(1, 0x12)], &[2]);
    s.receive_packet(chunk.clone());
    s.tick();
    assert_eq!(light(&s, pos).heap_bytes(), 0);

    // the other client starts to keep light: the first client's parse of
    // another chunk stores its light
    set_keeper(&mut s, true);
    assert_eq!((counts(&s).light_keepers, counts(&s).light_epoch), (1, 1));
    let other = ChunkPos::new(1, 0);
    let mut other_chunk = make_basic_empty_chunk(other, SECTIONS);
    other_chunk.light_data = light_packet(&[(4, 0x12)], &[]);
    s.receive_packet(other_chunk);
    s.tick();
    assert_eq!(light(&s, other).kind(Sky, 4), LightSection::Data);
    assert!(light(&s, other).known_at(1));
    // and the keeper's packet for the chunk it didn't parse fills that one
    assert!(!light(&s, pos).known_at(1));
    s.receive_packet_for(keeper, chunk.clone());
    s.tick();
    assert_eq!(light(&s, pos).kind(Sky, 1), LightSection::Data);
    assert_eq!(light(&s, pos).kind(Sky, 2), LightSection::Empty);
    assert!(light(&s, pos).known_at(1));
    // an update that any client of the world receives is applied
    s.receive_packet(ClientboundLightUpdate {
        x: pos.x,
        z: pos.z,
        light_data: light_packet(&[(2, 0xFF)], &[]),
    });
    s.tick();
    assert_eq!(light(&s, pos).kind(Sky, 2), LightSection::Full);

    // nobody keeps light for a while: this update is not read
    set_keeper(&mut s, false);
    assert_eq!(counts(&s).light_keepers, 0);
    s.receive_packet(ClientboundLightUpdate {
        x: pos.x,
        z: pos.z,
        light_data: light_packet(&[(2, 0)], &[]),
    });
    s.tick();
    // kept again, under a new epoch: what is stored missed that update, so
    // the next update drops it instead of adding to it
    set_keeper(&mut s, true);
    assert_eq!((counts(&s).light_keepers, counts(&s).light_epoch), (1, 2));
    assert!(!light(&s, pos).known_at(2));
    s.receive_packet(ClientboundLightUpdate {
        x: pos.x,
        z: pos.z,
        light_data: light_packet(&[(6, 0xFF)], &[]),
    });
    s.tick();
    let now = light(&s, pos);
    assert_eq!(now.kind(Sky, 6), LightSection::Full);
    assert_eq!(
        now.kind(Sky, 1),
        LightSection::Missing,
        "from the old epoch"
    );
    assert_eq!(
        now.kind(Sky, 2),
        LightSection::Missing,
        "from the old epoch"
    );
    assert!(!now.known_at(2), "an update is not a chunk's whole light");
    // the chunk packet makes it whole again
    s.receive_packet_for(keeper, chunk);
    s.tick();
    let now = light(&s, pos);
    assert!(now.known_at(2));
    assert_eq!(now.kind(Sky, 1), LightSection::Data);
    assert_eq!(
        now.kind(Sky, 6),
        LightSection::Missing,
        "replaced as a whole"
    );
}

/// The resource snapshot reads every bounded map.
#[test]
fn resource_snapshot_reads_the_maps() {
    use azalea_client::resources::AppResources;
    use azalea_registry::builtin::EntityKind;

    let _lock = init();
    let mut s = simulation_that_keeps_light();
    s.with_component_mut::<azalea_client::ClientInformation>(|ci| ci.view_distance = 7);
    s.receive_packet(default_login_packet());
    // counted as a light keeper before the chunks arrive
    s.tick();
    let mut chunk = make_basic_empty_chunk(ChunkPos::new(0, 0), SECTIONS);
    // incompressible, so the chunk holds 2048 bytes of light
    chunk.light_data = light_packet(&[(1, 0x99)], &[]);
    s.receive_packet(chunk);
    s.receive_packet(make_basic_empty_chunk(ChunkPos::new(1, 0), SECTIONS));
    s.tick();
    let mut add = make_basic_add_entity(EntityKind::Cow, 50, (20.0, 64., 0.5));
    add.uuid = uuid::Uuid::from_u128(50);
    s.receive_packet(add);
    s.tick();
    let r = AppResources::read(s.app.world_mut());
    assert_eq!(r.clients.len(), 1);
    let c = &r.clients[0];
    assert_eq!(c.ring_loaded, 2);
    assert_eq!(c.ring_capacity, 441);
    assert_eq!(c.ring_radius, 10);
    assert_eq!(c.weak_map_len, 2);
    assert_eq!(c.entities, 2);
    assert_eq!(c.entities_by_chunk, 2);
    assert_eq!(c.entities_by_chunk_empty, 0);
    assert_eq!(c.updates_received_unknown, 0);
    assert!(c.light_bytes >= 2048 && c.light_max_chunk >= 2048, "{c:?}");
    assert_eq!(c.light_max_chunk, 104 + 2048, "{c:?}");
    // the second chunk was sent without light, and holds none
    assert_eq!(c.light_bytes, 104 + 2048, "{c:?}");
    assert_eq!(r.light_bytes_unique, c.light_bytes);
    assert_eq!(r.worlds, 1);
    assert_eq!(r.worlds_live, 1);
    assert!(r.ecs_entities >= 2);
}

/// Two clients of one app hold the same chunk of a shared world. It counts in
/// each client's light numbers, but only once in the app's unique total.
#[test]
fn light_bytes_unique_counts_a_shared_chunk_once() {
    use azalea_client::resources::AppResources;

    let _lock = init();
    let mut s = simulation_that_keeps_light();
    s.receive_packet(default_login_packet());
    let b = s.add_client(5678, "other");
    s.receive_packet_for(b, default_login_packet());
    s.tick();
    let pos = ChunkPos::new(0, 0);
    let mut chunk = make_basic_empty_chunk(pos, SECTIONS);
    chunk.light_data = light_packet(&[(1, 0x99), (2, 0x12)], &[]);
    s.receive_packet(chunk.clone());
    s.receive_packet_for(b, chunk);
    s.tick();
    let one = s.chunk(pos).unwrap().read().light.heap_bytes();
    let packed = azalea_world::chunk::light::ChunkLight::stored_len(
        light_array(0x12)[..].try_into().unwrap(),
    );
    assert_eq!(one, 104 + 2048 + packed);
    let r = AppResources::read(s.app.world_mut());
    assert_eq!(r.clients.len(), 2);
    for c in &r.clients {
        assert_eq!(
            (c.ring_loaded, c.light_bytes, c.light_max_chunk),
            (1, one, one),
            "{c:?}"
        );
    }
    assert_eq!(
        r.light_bytes_unique, one,
        "the shared chunk once, not twice"
    );
}

/// A far teleport frees the chunks of the old view, their light and their
/// map entries.
///
/// The packets come in vanilla's order: the new centre, the forgets for the
/// old view, then the new chunks. Every forgotten chunk is out of range of
/// the new centre.
#[test]
fn far_teleport_frees_the_old_view() {
    use azalea_client::resources::{AppResources, ResourceBounds};
    use azalea_protocol::packets::game::{
        ClientboundChunkBatchFinished, ClientboundChunkBatchStart,
    };

    let _lock = init();
    let mut s = simulation_that_keeps_light();
    // no sweeps during the test, so only the forgets prune the map
    s.with_resource_mut::<ResourceBounds>(|mut b| {
        b.sweep_every = std::time::Duration::from_secs(1 << 30)
    });
    s.receive_packet(default_login_packet());
    s.receive_packet(ClientboundSetChunkCacheCenter { x: 0, z: 0 });
    let square =
        |cx: i32| (-2..=2).flat_map(move |x| (-2..=2).map(move |z| ChunkPos::new(cx + x, z)));
    for pos in square(0) {
        let mut chunk = make_basic_empty_chunk(pos, SECTIONS);
        if pos == ChunkPos::new(0, 0) {
            chunk.light_data = light_packet(&[(1, 0x99)], &[]);
        }
        s.receive_packet(chunk);
    }
    s.tick();
    assert_eq!(ring_count(&s), 25);
    assert_eq!(weak_map_len(&s), 25);
    let old: Vec<_> = square(0)
        .map(|p| std::sync::Arc::downgrade(&s.chunk(p).unwrap()))
        .collect();
    let held = AppResources::read(s.app.world_mut()).clients[0].light_bytes;
    assert_eq!(held, 104 + 2048, "the light of the chunk at the centre");

    // The ring has radius 11, so 23 columns. The old chunks are in columns
    // 21, 22, 0, 1 and 2 and the new ones in columns 6 to 10, so no new
    // chunk replaces an old one.
    s.receive_packet(ClientboundSetChunkCacheCenter { x: 100, z: 0 });
    for pos in square(0) {
        s.receive_packet(ClientboundForgetLevelChunk { pos });
    }
    s.receive_packet(ClientboundChunkBatchStart);
    for pos in square(100) {
        s.receive_packet(make_basic_empty_chunk(pos, SECTIONS));
    }
    s.receive_packet(ClientboundChunkBatchFinished { batch_size: 25 });
    s.tick();

    assert_eq!(ring_count(&s), 25, "the old view's slots are empty");
    assert_eq!(weak_map_len(&s), 25, "the old view's entries are pruned");
    assert!(
        old.iter().all(|w| w.upgrade().is_none()),
        "the old chunks are freed"
    );
    assert!(square(100).all(|p| s.chunk(p).is_some()));
    let r = AppResources::read(s.app.world_mut());
    let c = &r.clients[0];
    // the new chunks were sent without light, and hold none
    assert_eq!(c.light_max_chunk, 0, "no old light is held: {c:?}");
    assert_eq!(c.light_bytes, 0, "{c:?}");
}

/// A forget for a chunk whose slot now holds a newer chunk leaves the newer
/// chunk alone.
#[test]
fn late_forget_leaves_the_new_chunk() {
    let _lock = init();
    let mut s = Simulation::new(ConnectionProtocol::Game);
    s.receive_packet(default_login_packet());
    s.receive_packet(ClientboundSetChunkCacheCenter { x: 0, z: 0 });
    s.receive_packet(make_basic_empty_chunk(ChunkPos::new(1, 0), SECTIONS));
    s.tick();
    s.receive_packet(ClientboundSetChunkCacheCenter { x: 23, z: 0 });
    s.receive_packet(make_basic_empty_chunk(ChunkPos::new(24, 0), SECTIONS));
    // apply the chunk first: chunks are applied in Update, but a forget runs
    // at once
    s.tick();
    let mut held = Vec::new();
    s.with_component::<WorldHolder>(|wh| {
        held = wh.partial.read().chunks.loaded_positions().collect()
    });
    assert_eq!(held, vec![ChunkPos::new(24, 0)], "the slot holds (24, 0)");

    s.receive_packet(ClientboundForgetLevelChunk {
        pos: ChunkPos::new(1, 0),
    });
    s.tick();
    assert!(s.chunk(ChunkPos::new(24, 0)).is_some());
    assert_eq!(ring_count(&s), 1);
    assert_eq!(weak_map_len(&s), 1);
}

/// In a shared world, a chunk that one client forgets after a far move stays
/// while another client holds it. The last holder's forget prunes it.
#[test]
fn shared_world_forget_keeps_the_other_bots_chunk() {
    let _lock = init();
    let mut s = Simulation::new(ConnectionProtocol::Game);
    s.receive_packet(default_login_packet());
    let a = s.entity;
    let b = s.add_client(5678, "other");
    s.receive_packet_for(b, default_login_packet());
    s.tick();
    let pos = ChunkPos::new(0, 0);
    s.receive_packet(make_basic_empty_chunk(pos, SECTIONS));
    s.receive_packet_for(b, make_basic_empty_chunk(pos, SECTIONS));
    s.tick();
    let holder = |s: &Simulation, e| s.app.world().get::<WorldHolder>(e).unwrap().clone();
    let (ha, hb) = (holder(&s, a), holder(&s, b));
    assert!(std::sync::Arc::ptr_eq(&ha.shared, &hb.shared), "one world");

    s.receive_packet_for(a, ClientboundSetChunkCacheCenter { x: 100, z: 0 });
    s.receive_packet_for(a, ClientboundForgetLevelChunk { pos });
    s.tick();
    assert_eq!(ha.partial.read().chunks.loaded_count(), 0, "a dropped it");
    {
        let shared = ha.shared.read().chunks.get(&pos);
        let partial_b = hb.partial.read();
        let in_b = partial_b.chunks.limited_get(&pos);
        assert!(shared.is_some(), "the shared map still has it");
        assert!(
            std::sync::Arc::ptr_eq(shared.as_ref().unwrap(), in_b.unwrap()),
            "the shared map's chunk is b's"
        );
    }
    assert_eq!(ha.shared.read().chunks.len(), 1);

    s.receive_packet_for(b, ClientboundForgetLevelChunk { pos });
    s.tick();
    assert!(ha.shared.read().chunks.get(&pos).is_none());
    assert_eq!(
        ha.shared.read().chunks.len(),
        0,
        "the last holder's forget prunes"
    );
}
