//! A rotation from the network that is not finite is discarded and
//! the entity keeps its own, as vanilla 1.21.4's `Entity.setYRot` / `setXRot`:
//! an entity's position sync (`handleEntityPositionSync`) and our own teleport
//! (`ClientboundPlayerPosition`).

use azalea_client::test_utils::prelude::*;
use azalea_core::{
    entity_id::MinecraftEntityId,
    position::{ChunkPos, Vec3},
};
use azalea_entity::{LookDirection, indexing::EntityIdIndex, metadata::Cow};
use azalea_protocol::{
    common::movements::{PositionMoveRotation, RelativeMovements},
    packets::{
        ConnectionProtocol,
        game::{ClientboundEntityPositionSync, ClientboundPlayerPosition},
    },
};
use azalea_registry::builtin::EntityKind;
use bevy_ecs::prelude::*;

const COW: i32 = 77;

fn cow_look(simulation: &mut Simulation) -> LookDirection {
    let mut q = simulation
        .app
        .world_mut()
        .query_filtered::<&LookDirection, With<Cow>>();
    *q.single(simulation.app.world()).expect("one cow")
}

#[test]
fn a_non_finite_rotation_from_the_network_is_discarded() {
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    simulation.tick();
    simulation.receive_packet(make_basic_add_entity(EntityKind::Cow, COW, (0.5, 64., 0.5)));
    simulation.tick();
    let _ = simulation.query_self::<&EntityIdIndex, _>(|i| {
        i.get_by_minecraft_entity(MinecraftEntityId(COW))
            .expect("indexed")
    });
    let sync = |look: LookDirection| ClientboundEntityPositionSync {
        id: MinecraftEntityId(COW),
        values: PositionMoveRotation {
            pos: Vec3::new(0.5, 64., 0.5),
            delta: Vec3::ZERO,
            look_direction: look,
        },
        on_ground: true,
    };
    simulation.receive_packet(sync(LookDirection::new(40., 20.)));
    simulation.tick();
    assert_eq!(cow_look(&mut simulation), LookDirection::new(40., 20.));
    simulation.receive_packet(sync(LookDirection::from((f32::NAN, f32::INFINITY))));
    simulation.tick();
    let l = cow_look(&mut simulation);
    assert_eq!(
        (l.y_rot(), l.x_rot()),
        (40., 20.),
        "the cow keeps its rotation: {l:?}"
    );

    // our own teleport
    simulation.receive_packet(ClientboundPlayerPosition {
        id: 1,
        change: PositionMoveRotation {
            pos: Vec3::new(0.5, 64., 0.5),
            delta: Vec3::ZERO,
            look_direction: LookDirection::new(10., 5.),
        },
        relative: RelativeMovements::all_absolute(),
    });
    simulation.tick();
    simulation.receive_packet(ClientboundPlayerPosition {
        id: 2,
        change: PositionMoveRotation {
            pos: Vec3::new(0.5, 64., 0.5),
            delta: Vec3::ZERO,
            look_direction: LookDirection::from((f32::NAN, f32::NAN)),
        },
        relative: RelativeMovements::all_absolute(),
    });
    simulation.tick();
    let me = simulation.query_self::<&LookDirection, _>(|l| *l);
    assert_eq!(
        (me.y_rot(), me.x_rot()),
        (10., 5.),
        "our rotation kept: {me:?}"
    );
}
