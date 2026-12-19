use azalea_client::{ClientInformation, local_player::WorldHolder, test_utils::prelude::*};
use azalea_core::position::ChunkPos;
use azalea_protocol::packets::{
    ConnectionProtocol,
    game::{ClientboundSetChunkCacheCenter, ClientboundSetChunkCacheRadius},
};

fn chunk_radius(simulation: &Simulation) -> u32 {
    let mut radius = 0;
    simulation.with_component(|world_holder: &WorldHolder| {
        radius = world_holder.partial.read().chunks.chunk_radius();
    });
    radius
}

// 1.21.4 handleSetChunkCacheRadius → ClientChunkCache.updateViewRadius: the
// ring of chunks follows the server's view distance, and loses the chunks
// outside of the new one. The packet used to be ignored.
#[test]
fn the_chunk_ring_follows_the_servers_radius() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    // the default view distance is 8: a ring of radius 8 + 3
    assert_eq!(chunk_radius(&simulation), 11);

    let near = ChunkPos::new(1, 0);
    let far = ChunkPos::new(9, 0);
    simulation.receive_packet(ClientboundSetChunkCacheCenter { x: 0, z: 0 });
    for pos in [near, far] {
        simulation.receive_packet(make_basic_empty_chunk(pos, (384 + 64) / 16));
    }
    simulation.tick();
    assert!(simulation.chunk(near).is_some());
    assert!(simulation.chunk(far).is_some());

    simulation.receive_packet(ClientboundSetChunkCacheRadius { radius: 2 });
    simulation.tick();
    assert_eq!(chunk_radius(&simulation), 5);
    assert!(simulation.chunk(near).is_some());
    assert!(simulation.chunk(far).is_none());

    // The radius is the server's to choose, and the ring takes memory by its
    // square. The server sends nothing past the client's own view distance,
    // so that's as large as the ring gets.
    simulation.receive_packet(ClientboundSetChunkCacheRadius { radius: u32::MAX });
    simulation.tick();
    assert_eq!(chunk_radius(&simulation), 11);
    assert!(simulation.chunk(near).is_some());
}

// The ring is made for the client's view distance. With a larger one set
// later, the server sends chunks that the old ring had no room for.
#[test]
fn the_chunk_ring_follows_the_clients_view_distance() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    simulation.receive_packet(ClientboundSetChunkCacheCenter { x: 0, z: 0 });
    // out of the ring for a view distance of 8 (radius 11)
    let far = ChunkPos::new(14, 0);
    assert_eq!(chunk_radius(&simulation), 11);

    simulation.with_component_mut::<ClientInformation>(|information| {
        information.view_distance = 12;
    });
    simulation.update();
    assert_eq!(chunk_radius(&simulation), 15);
    simulation.receive_packet(make_basic_empty_chunk(far, (384 + 64) / 16));
    simulation.tick();
    assert!(simulation.chunk(far).is_some());
}
