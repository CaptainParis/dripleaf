//! Clients of one shared world all get the same relative entity update from
//! the server, and the entity must take it once. Each client counts the
//! updates it got for the entity, from 0 and whether it applied them or not,
//! and applies one only when its count matches the entity's.

use azalea_client::test_utils::prelude::*;
use azalea_core::{delta::PositionDelta8, entity_id::MinecraftEntityId, position::ChunkPos};
use azalea_entity::{Position, indexing::EntityIdIndex};
use azalea_protocol::packets::{
    ConnectionProtocol,
    game::{ClientboundMoveEntityPos, ClientboundRemoveEntities},
};
use azalea_registry::builtin::EntityKind;
use bevy_ecs::entity::Entity;

const COW: i32 = 123;

/// Logs `client` in next to the cow, as the server does for a player that
/// comes into range of it.
fn show_cow(simulation: &mut Simulation, client: Entity) {
    simulation.receive_packet_for(client, default_login_packet());
    simulation.receive_packet_for(
        client,
        make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16),
    );
    simulation.tick();
    simulation.receive_packet_for(
        client,
        make_basic_add_entity(EntityKind::Cow, COW, (0.5, 64., 0.5)),
    );
    simulation.tick();
}

/// One block in +x, as the server sends it to every client that sees the cow.
fn move_cow(simulation: &mut Simulation, client: Entity) {
    simulation.receive_packet_for(
        client,
        ClientboundMoveEntityPos {
            entity_id: MinecraftEntityId(COW),
            delta: PositionDelta8 {
                xa: 4096,
                ya: 0,
                za: 0,
            },
            on_ground: true,
        },
    );
}

struct Cow {
    entity: Entity,
    start: f64,
}
impl Cow {
    fn find(simulation: &mut Simulation) -> Self {
        let entity = simulation.query_self::<&EntityIdIndex, _>(|index| {
            index
                .get_by_minecraft_entity(MinecraftEntityId(COW))
                .expect("the cow is indexed")
        });
        let start = simulation.app.world().get::<Position>(entity).unwrap().x;
        Self { entity, start }
    }

    /// The blocks the cow moved since it was found.
    fn moved(&self, simulation: &Simulation) -> f64 {
        let position = simulation.app.world().get::<Position>(self.entity);
        position.expect("the cow exists").x - self.start
    }
}

#[test]
fn a_move_both_clients_get_moves_the_entity_once() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let first = simulation.entity;
    let second = simulation.add_client(5678, "second");
    show_cow(&mut simulation, first);
    show_cow(&mut simulation, second);
    let cow = Cow::find(&mut simulation);

    // the very first update is the one the old rule applied twice: the
    // second client had no count yet, and that was taken as a count of 1
    for n in 1..=3 {
        move_cow(&mut simulation, first);
        move_cow(&mut simulation, second);
        simulation.tick();
        assert_eq!(cow.moved(&simulation), f64::from(n), "move {n}");
    }
}

#[test]
fn a_client_behind_the_other_skips_what_was_applied() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let first = simulation.entity;
    let second = simulation.add_client(5678, "second");
    show_cow(&mut simulation, first);
    show_cow(&mut simulation, second);
    let cow = Cow::find(&mut simulation);

    // the first client's connection is two packets ahead
    move_cow(&mut simulation, first);
    move_cow(&mut simulation, first);
    simulation.tick();
    assert_eq!(cow.moved(&simulation), 2.);

    // the second one gets the same two moves late, and they aren't applied
    // again. It counts them all the same: its third move is the next new one.
    move_cow(&mut simulation, second);
    move_cow(&mut simulation, second);
    simulation.tick();
    assert_eq!(cow.moved(&simulation), 2.);

    move_cow(&mut simulation, second);
    simulation.tick();
    assert_eq!(cow.moved(&simulation), 3., "the second client was first");
    move_cow(&mut simulation, first);
    simulation.tick();
    assert_eq!(cow.moved(&simulation), 3., "the first client was late");
}

#[test]
fn a_client_that_came_later_takes_over_once_it_caught_up() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let first = simulation.entity;
    show_cow(&mut simulation, first);
    let cow = Cow::find(&mut simulation);

    move_cow(&mut simulation, first);
    move_cow(&mut simulation, first);
    simulation.tick();
    assert_eq!(cow.moved(&simulation), 2.);

    // the second client comes into range after those two moves
    let second = simulation.add_client(5678, "second");
    show_cow(&mut simulation, second);
    move_cow(&mut simulation, first);
    move_cow(&mut simulation, second);
    simulation.tick();
    assert_eq!(cow.moved(&simulation), 3.);

    // the first client stops seeing the cow. The second one is two updates
    // behind the entity's count, and applies again after counting those.
    simulation.receive_packet_for(
        first,
        ClientboundRemoveEntities {
            entity_ids: vec![MinecraftEntityId(COW)],
        },
    );
    simulation.tick();
    move_cow(&mut simulation, second);
    move_cow(&mut simulation, second);
    simulation.tick();
    assert_eq!(cow.moved(&simulation), 3.);
    move_cow(&mut simulation, second);
    simulation.tick();
    assert_eq!(cow.moved(&simulation), 4.);
}
