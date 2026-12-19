use azalea_client::test_utils::prelude::*;
use azalea_core::position::{BlockPos, ChunkPos, Vec3};
use azalea_entity::LookDirection;
use azalea_protocol::{
    common::movements::{MoveFlags, PositionMoveRotation, RelativeMovements},
    packets::{
        ConnectionProtocol, Packet,
        game::{
            ClientboundBlockUpdate, ClientboundPlayerPosition, ClientboundPlayerRotation,
            ServerboundGamePacket, ServerboundMovePlayerRot,
        },
    },
};
use azalea_registry::builtin::BlockKind;

// 1.21.4 handleRotatePlayer: the player faces where the server says and
// answers at once with a rotation that has both flags off. `yRotLast` isn't
// touched, so the tick's own movement packet carries the rotation again, with
// the real flags. The packet used to be ignored.
#[test]
fn a_rotation_from_the_server_is_taken_and_answered() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let sent_packets = SentPackets::new(&mut simulation);
    simulation.receive_packet(default_login_packet());
    simulation.receive_packet(make_basic_empty_chunk(ChunkPos::new(0, 0), (384 + 64) / 16));
    simulation.tick();
    let floor = BlockPos::new(0, 2, 0);
    simulation.receive_packet(ClientboundBlockUpdate {
        pos: floor,
        block_state: BlockKind::Stone.into(),
    });
    simulation.receive_packet(ClientboundPlayerPosition {
        id: 1,
        change: PositionMoveRotation {
            pos: floor.up(1).center_bottom(),
            delta: Vec3::ZERO,
            look_direction: LookDirection::default(),
        },
        relative: RelativeMovements::all_absolute(),
    });
    for _ in 0..4 {
        simulation.tick();
    }
    sent_packets.clear();

    simulation.receive_packet(ClientboundPlayerRotation {
        y_rot: 135.,
        x_rot: -20.,
    });
    simulation.update();
    let look = LookDirection::new(135., -20.);
    assert_eq!(simulation.component::<LookDirection>(), look);
    sent_packets.expect("the answer, with both flags off", |p| {
        p == &ServerboundMovePlayerRot {
            look_direction: look,
            flags: MoveFlags {
                on_ground: false,
                horizontal_collision: false,
            },
        }
        .into_variant()
    });
    sent_packets.expect_empty();

    simulation.tick();
    sent_packets.expect("the tick's rotation, on the ground", |p| {
        matches!(
            p,
            ServerboundGamePacket::MovePlayerRot(p)
                if p.look_direction == look && p.flags.on_ground
        )
    });
    sent_packets.expect_tick_end();
    sent_packets.expect_empty();

    // a rotation that isn't a number is ignored (Entity.setYRot), and the
    // answer has the rotation that stays
    simulation.receive_packet(ClientboundPlayerRotation {
        y_rot: f32::NAN,
        x_rot: 0.,
    });
    tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), || {
        simulation.update();
    });
    assert_eq!(simulation.component::<LookDirection>(), look);
    sent_packets.expect("the answer", |p| {
        matches!(
            p,
            ServerboundGamePacket::MovePlayerRot(p) if p.look_direction == look
        )
    });
}
