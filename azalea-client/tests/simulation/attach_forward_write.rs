//! `RawConnection::write_forwarded` writes encoded packet
//! bytes through the connection only in the state it is told, refuses them
//! in any other state, and refuses them without a network connection.

use std::time::Duration;

use azalea_client::{
    connection::{RawConnection, WritePacketError},
    test_utils::prelude::*,
};
use azalea_protocol::{
    packets::{
        ConnectionProtocol, Packet,
        game::{ServerboundGamePacket, ServerboundSwing},
    },
    write::serialize_packet,
};
use tokio::io::AsyncReadExt;

fn swing() -> Box<[u8]> {
    let p: ServerboundGamePacket = ServerboundSwing {
        hand: azalea_protocol::packets::game::s_interact::InteractionHand::MainHand,
    }
    .into_variant();
    serialize_packet(&p).unwrap()
}

async fn read_frame(server: &mut tokio::net::TcpStream) -> Vec<u8> {
    let mut len = 0usize;
    for shift in (0..21).step_by(7) {
        let b = server.read_u8().await.unwrap();
        len |= ((b & 0x7f) as usize) << shift;
        if b & 0x80 == 0 {
            break;
        }
    }
    let mut buf = vec![0; len];
    server.read_exact(&mut buf).await.unwrap();
    buf
}

#[test]
fn forwarded_bytes_go_out_only_in_their_state() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let mut server = simulation.connect_socket();

    let raw = swing();
    let wrong = simulation.query_self::<&mut RawConnection, _>(|mut c| {
        c.write_forwarded(ConnectionProtocol::Configuration, &raw)
    });
    assert!(
        matches!(
            wrong,
            Err(WritePacketError::WrongState {
                expected: ConnectionProtocol::Configuration,
                got: ConnectionProtocol::Game
            })
        ),
        "{wrong:?}"
    );
    simulation
        .query_self::<&mut RawConnection, _>(|mut c| {
            c.write_forwarded(ConnectionProtocol::Game, &raw)
        })
        .unwrap();
    simulation.tick();
    let got = simulation.rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(2), read_frame(&mut server))
            .await
            .expect("a frame")
    });
    // only the forwarded frame, not the refused one
    assert_eq!(got, &*raw);
}

#[test]
fn forwarded_bytes_need_a_network_connection() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    let r = simulation.query_self::<&mut RawConnection, _>(|mut c| {
        c.write_forwarded(ConnectionProtocol::Game, &swing())
    });
    assert!(matches!(r, Err(WritePacketError::NotConnected)), "{r:?}");
}
