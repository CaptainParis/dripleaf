//! An entity spawned by `AddEntity` faces the rotation in the packet, as
//! vanilla `Entity.recreateFromPacket` sets yaw and pitch from the packed
//! bytes. Azalea used to build the entity at its position only, so an entity
//! that never rotated after spawning kept `LookDirection` (0, 0). A replayed
//! world then showed such entities, a strider for example, at yaw 0.

use azalea_client::test_utils::prelude::*;
use azalea_core::position::ChunkPos;
use azalea_entity::{LookDirection, metadata::Cow};
use azalea_protocol::packets::ConnectionProtocol;
use azalea_registry::builtin::EntityKind;
use bevy_ecs::query::With;

#[test]
fn an_added_entity_faces_the_packets_rotation() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    simulation.tick();
    let mut add = make_basic_add_entity(EntityKind::Cow, 123, (0.5, 64., 0.5));
    // packed degrees: -67 is -94.21875 deg yaw, 32 is 45 deg pitch
    add.y_rot = -67;
    add.x_rot = 32;
    simulation.receive_packet(add);
    simulation.tick();
    let mut q = simulation
        .app
        .world_mut()
        .query_filtered::<&LookDirection, With<Cow>>();
    let look = *q.single(simulation.app.world()).expect("the cow");
    assert_eq!((look.y_rot(), look.x_rot()), (-94.21875, 45.0));
}
