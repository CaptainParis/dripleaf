//! Connection tasks through the ECS, on a real loopback socket:
//!
//! - The reader task tracks a reconfiguration during play that arrives in one
//!   TCP read, and the ECS answers in order.
//! - The frame hook runs in the reader task and writes through the connection's
//!   writer before any ECS update.
//!
//! azalea-client's own test builds have Bevy's single-threaded task pools
//! (bot builds get `multi_threaded` from the `azalea` crate): IO tasks run
//! when the pools are ticked on this thread. [`pump`] ticks them without an
//! ECS update, as the IO threads would.

use std::{
    io::Cursor,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use azalea_client::{
    connection::{ConnectionWriter, RawConnection, RawFrame, RawFrameHook, Stamp},
    test_utils::prelude::*,
};
use azalea_protocol::{
    packets::{
        ConnectionProtocol, ProtocolPacket,
        config::{self, ClientboundConfigPacket, ServerboundConfigPacket},
        game::{self, ClientboundGamePacket, ServerboundGamePacket},
    },
    read::{deserialize_packet, read_raw_packet_from_buffer},
    write::{encode_to_network_packet, serialize_packet},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, tcp::OwnedReadHalf},
};

/// Run the IO pool's tasks (the reader and writer tasks) on this thread for
/// `d`, without running any schedule.
fn pump(d: Duration) {
    let end = Instant::now() + d;
    while Instant::now() < end {
        bevy_tasks::tick_global_task_pools_on_main_thread();
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn frame<P: ProtocolPacket + std::fmt::Debug>(p: P) -> Vec<u8> {
    encode_to_network_packet(&serialize_packet(&p).unwrap(), None, &mut None).unwrap()
}

/// Read serverbound frames for `within`, decoding each in the state the
/// client is in (following its own switch packets); returns the names.
fn serverbound(sim: &mut Simulation, server: &mut TcpStream, within: Duration) -> Vec<String> {
    let mut buf = Cursor::new(Vec::new());
    let mut state = ConnectionProtocol::Game;
    let mut names = Vec::new();
    let end = Instant::now() + within;
    while Instant::now() < end {
        sim.tick();
        let mut chunk = [0u8; 4096];
        let n = sim.rt.block_on(async {
            tokio::time::timeout(Duration::from_millis(20), server.read(&mut chunk))
                .await
                .unwrap_or(Ok(0))
                .unwrap()
        });
        buf.get_mut().extend_from_slice(&chunk[..n]);
        while let Some(raw) = read_raw_packet_from_buffer::<OwnedReadHalf>(&mut buf, None).unwrap()
        {
            let c = &mut Cursor::new(&raw[..]);
            match state {
                ConnectionProtocol::Game => {
                    let p = deserialize_packet::<ServerboundGamePacket>(c).unwrap();
                    if let ServerboundGamePacket::KeepAlive(k) = &p {
                        names.push(format!("game keep_alive {}", k.id));
                    } else if let ServerboundGamePacket::Pong(k) = &p {
                        names.push(format!("game pong {}", k.id));
                    } else {
                        names.push(format!("game {}", p.name()));
                    }
                    if matches!(p, ServerboundGamePacket::ConfigurationAcknowledged(_)) {
                        state = ConnectionProtocol::Configuration;
                    }
                }
                _ => {
                    let p = deserialize_packet::<ServerboundConfigPacket>(c).unwrap();
                    if let ServerboundConfigPacket::KeepAlive(k) = &p {
                        names.push(format!("config keep_alive {}", k.id));
                    } else {
                        names.push(format!("config {}", p.name()));
                    }
                    if matches!(p, ServerboundConfigPacket::FinishConfiguration(_)) {
                        state = ConnectionProtocol::Game;
                    }
                }
            }
        }
    }
    names
}

fn subsequence(names: &[String], want: &[&str]) -> bool {
    let mut it = names.iter();
    want.iter().all(|w| it.any(|n| n == w))
}

#[test]
fn reconfiguration_during_play_in_one_read_is_answered_in_order() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let mut server = simulation.connect_socket();

    let mut bytes = frame(ClientboundGamePacket::StartConfiguration(
        game::ClientboundStartConfiguration,
    ));
    bytes.extend(frame(ClientboundConfigPacket::KeepAlive(
        config::ClientboundKeepAlive { id: 7 },
    )));
    bytes.extend(frame(ClientboundConfigPacket::FinishConfiguration(
        config::ClientboundFinishConfiguration,
    )));
    bytes.extend(frame(ClientboundGamePacket::KeepAlive(
        game::ClientboundKeepAlive { id: 9 },
    )));
    simulation.rt.block_on(async {
        server.write_all(&bytes).await.unwrap();
        server.flush().await.unwrap();
    });
    let names = serverbound(&mut simulation, &mut server, Duration::from_millis(600));
    assert!(
        subsequence(
            &names,
            &[
                "game configuration_acknowledged",
                "config keep_alive 7",
                "config finish_configuration",
                "game keep_alive 9",
            ]
        ),
        "{names:?}"
    );
    assert!(simulation.has_component::<azalea_client::InGameState>());
    assert_eq!(
        simulation.query_self::<&RawConnection, _>(|c| c.state),
        ConnectionProtocol::Game
    );
}

struct PongOnKeepAlive(Mutex<Vec<(ConnectionProtocol, u64)>>);
impl RawFrameHook for PongOnKeepAlive {
    fn on_frame(&self, frame: &RawFrame<'_>, writer: &ConnectionWriter) {
        self.0.lock().unwrap().push((frame.state, frame.index));
        let keep_alive = serialize_packet(&ClientboundGamePacket::KeepAlive(
            game::ClientboundKeepAlive { id: 77 },
        ))
        .unwrap();
        if frame.raw == &*keep_alive {
            let pong = serialize_packet(&ServerboundGamePacket::Pong(game::ServerboundPong {
                id: 5,
            }))
            .unwrap();
            writer.send(Stamp::immediate(frame.state, 1), pong).unwrap();
        }
    }
}

#[test]
fn the_frame_hook_writes_before_any_ecs_update() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let mut server = simulation.connect_socket();
    let hook = Arc::new(PongOnKeepAlive(Mutex::new(Vec::new())));
    assert!(
        simulation
            .query_self::<&mut RawConnection, _>(|mut c| c.set_frame_hook(Some(hook.clone())))
    );

    simulation.rt.block_on(async {
        server
            .write_all(&frame(ClientboundGamePacket::KeepAlive(
                game::ClientboundKeepAlive { id: 77 },
            )))
            .await
            .unwrap();
    });
    // no tick: only the reader task and the writer task run
    pump(Duration::from_millis(300));
    let pong = simulation.rt.block_on(async {
        let mut b = vec![0u8; 3];
        tokio::time::timeout(Duration::from_secs(2), server.read_exact(&mut b))
            .await
            .expect("the hook's pong, without an ECS update")
            .unwrap();
        b
    });
    let want = frame(ServerboundGamePacket::Pong(game::ServerboundPong { id: 5 }));
    assert_eq!(pong, &want[..3]);
    let mut rest = vec![0u8; want.len() - 3];
    simulation
        .rt
        .block_on(server.read_exact(&mut rest))
        .unwrap();
    assert_eq!(*hook.0.lock().unwrap(), vec![(ConnectionProtocol::Game, 0)]);

    // then the ECS handles the same frame as before
    let names = serverbound(&mut simulation, &mut server, Duration::from_millis(300));
    assert!(names.iter().any(|n| n == "game keep_alive 77"), "{names:?}");
}

#[test]
fn the_writer_handle_dies_with_the_connection() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let _server = simulation.connect_socket();
    let writer = simulation
        .query_self::<&RawConnection, _>(|c| c.writer())
        .expect("a writer with a network connection");
    assert!(!writer.is_closed());
    simulation.query_self::<&mut RawConnection, _>(|mut c| c.close("test".into()));
    // the writer task is dropped with the connection (at once, or after the
    // poll it is in)
    let t0 = Instant::now();
    while !writer.is_closed() && t0.elapsed() < Duration::from_secs(2) {
        pump(Duration::from_millis(5));
    }
    assert!(writer.is_closed());
    assert!(
        writer
            .send(Stamp::ecs(ConnectionProtocol::Game), vec![0].into())
            .is_err()
    );
    assert!(
        !simulation.query_self::<&mut RawConnection, _>(|mut c| c.set_frame_hook(None)),
        "no hook without a network connection"
    );
}

/// Tick the client and read the server's end for at most `within`, until
/// `buf` holds a whole frame; then split it with `threshold`.
fn next_serverbound_frame(
    sim: &mut Simulation,
    server: &mut TcpStream,
    buf: &mut Cursor<Vec<u8>>,
    threshold: Option<u32>,
    cipher: &mut Option<azalea_crypto::Aes128CfbDec>,
    within: Duration,
) -> Box<[u8]> {
    let end = Instant::now() + within;
    loop {
        if let Some(f) = read_raw_packet_from_buffer::<OwnedReadHalf>(buf, threshold).unwrap() {
            return f;
        }
        assert!(
            Instant::now() < end,
            "no serverbound frame within {within:?}"
        );
        sim.tick();
        let mut chunk = [0u8; 4096];
        let n = sim.rt.block_on(async {
            tokio::time::timeout(Duration::from_millis(20), server.read(&mut chunk))
                .await
                .unwrap_or(Ok(0))
                .unwrap()
        });
        let bytes = &mut chunk[..n];
        if let Some(c) = cipher {
            azalea_crypto::decrypt_packet(c, bytes);
        }
        buf.get_mut().extend_from_slice(bytes);
    }
}

#[test]
fn the_key_goes_out_plain_then_both_directions_are_encrypted() {
    use azalea_protocol::packets::login::{
        ClientboundHello, ClientboundLoginCompression, ClientboundLoginFinished,
        ClientboundLoginPacket, ServerboundLoginPacket,
    };
    use rsa::pkcs8::EncodePublicKey;

    // the client has no ConnectOpts here (no join): the Hello handler warns
    let _lock = init_with_level(tracing::Level::ERROR);
    let (mut simulation, mut server) =
        Simulation::new_login_over_socket(azalea_client::account::Account::offline("bot"));
    let private = rsa::RsaPrivateKey::new(&mut rand::rng(), 1024).unwrap();
    let public_key = private
        .to_public_key()
        .to_public_key_der()
        .unwrap()
        .as_bytes()
        .to_vec();
    let challenge = vec![9, 8, 7, 6];
    simulation.rt.block_on(async {
        server
            .write_all(&frame(ClientboundLoginPacket::Hello(ClientboundHello {
                server_id: String::new(),
                public_key,
                challenge: challenge.clone(),
                // offline: the key without a sessionserver join
                should_authenticate: false,
            })))
            .await
            .unwrap();
    });

    // the Key, unencrypted
    let mut buf = Cursor::new(Vec::new());
    let mut dec = None;
    let raw = next_serverbound_frame(
        &mut simulation,
        &mut server,
        &mut buf,
        None,
        &mut dec,
        Duration::from_secs(5),
    );
    let ServerboundLoginPacket::Key(key) =
        deserialize_packet::<ServerboundLoginPacket>(&mut Cursor::new(&raw[..])).unwrap()
    else {
        panic!("the first frame is not the key");
    };
    let secret = private
        .decrypt(rsa::Pkcs1v15Encrypt, &key.key_bytes)
        .unwrap();
    assert_eq!(
        private
            .decrypt(rsa::Pkcs1v15Encrypt, &key.encrypted_challenge)
            .unwrap(),
        challenge
    );
    let (mut enc, d) = azalea_crypto::create_cipher(&secret);
    // anything after the key is encrypted
    let start = buf.position() as usize;
    let mut d = d;
    azalea_crypto::decrypt_packet(&mut d, &mut buf.get_mut()[start..]);
    dec = Some(d);

    // the server answers encrypted, compression and finish in one write
    let mut bytes = encode_to_network_packet(
        &serialize_packet(&ClientboundLoginPacket::LoginCompression(
            ClientboundLoginCompression {
                compression_threshold: 256,
            },
        ))
        .unwrap(),
        None,
        &mut None,
    )
    .unwrap();
    bytes.extend(
        encode_to_network_packet(
            &serialize_packet(&ClientboundLoginPacket::LoginFinished(
                ClientboundLoginFinished {
                    game_profile: azalea_auth::game_profile::GameProfile::new(
                        Default::default(),
                        "bot".into(),
                    ),
                },
            ))
            .unwrap(),
            Some(256),
            &mut None,
        )
        .unwrap(),
    );
    azalea_crypto::encrypt_packet(&mut enc, &mut bytes);
    simulation.rt.block_on(async {
        server.write_all(&bytes).await.unwrap();
    });

    // the client read both (decrypted, then decompressed) and answers
    // encrypted and in the compressed format
    let raw = next_serverbound_frame(
        &mut simulation,
        &mut server,
        &mut buf,
        Some(256),
        &mut dec,
        Duration::from_secs(5),
    );
    assert!(matches!(
        deserialize_packet::<ServerboundLoginPacket>(&mut Cursor::new(&raw[..])).unwrap(),
        ServerboundLoginPacket::LoginAcknowledged(_)
    ));
    assert_eq!(
        simulation.query_self::<&RawConnection, _>(|c| c.state),
        ConnectionProtocol::Configuration
    );
}

/// A negative compression threshold turns compression off, as vanilla's
/// `Connection.setupCompression` does (threshold < 0: no compressor). It was
/// read as `threshold as u32` (about 4 G), which turned compression on and
/// framed every packet with a data-length prefix the server does not expect.
#[test]
fn a_negative_compression_threshold_leaves_compression_off() {
    use azalea_protocol::packets::login::{
        ClientboundLoginCompression, ClientboundLoginFinished, ClientboundLoginPacket,
        ServerboundLoginPacket,
    };
    let _lock = init_with_level(tracing::Level::ERROR);
    let (mut simulation, mut server) =
        Simulation::new_login_over_socket(azalea_client::account::Account::offline("bot"));
    let mut bytes = encode_to_network_packet(
        &serialize_packet(&ClientboundLoginPacket::LoginCompression(
            ClientboundLoginCompression {
                compression_threshold: -1,
            },
        ))
        .unwrap(),
        None,
        &mut None,
    )
    .unwrap();
    bytes.extend(
        encode_to_network_packet(
            &serialize_packet(&ClientboundLoginPacket::LoginFinished(
                ClientboundLoginFinished {
                    game_profile: azalea_auth::game_profile::GameProfile::new(
                        Default::default(),
                        "bot".into(),
                    ),
                },
            ))
            .unwrap(),
            None,
            &mut None,
        )
        .unwrap(),
    );
    simulation.rt.block_on(async {
        server.write_all(&bytes).await.unwrap();
    });
    // both read uncompressed, and the answer goes uncompressed
    let mut buf = Cursor::new(Vec::new());
    let mut dec = None;
    let raw = next_serverbound_frame(
        &mut simulation,
        &mut server,
        &mut buf,
        None,
        &mut dec,
        Duration::from_secs(5),
    );
    assert!(
        matches!(
            deserialize_packet::<ServerboundLoginPacket>(&mut Cursor::new(&raw[..])),
            Ok(ServerboundLoginPacket::LoginAcknowledged(_))
        ),
        "the acknowledgement uncompressed: {raw:?}"
    );
    assert_eq!(
        simulation.query_self::<&RawConnection, _>(|c| c.state),
        ConnectionProtocol::Configuration
    );
}

#[derive(Default)]
struct Sources(Mutex<Vec<(azalea_client::connection::WriteSource, u8)>>);
impl azalea_client::connection::EnqueueTap for Sources {
    fn on_enqueue(&self, stamp: &Stamp, packets: &[Box<[u8]>]) {
        for p in packets {
            self.0.lock().unwrap().push((stamp.source, p[0]));
        }
    }
}

/// A game packet an attach proxy sends for the human through the send
/// observer (`Origin::Proxy`: the human's re-signed chat, the handover's
/// neutral input) is stamped `Forwarded`, like `write_forwarded`, so a tap at
/// enqueue tells it from the bot's own packets.
#[test]
fn proxy_origin_sends_are_stamped_forwarded() {
    use azalea_client::{connection::WriteSource, packet::game::SendGamePacketEvent};
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let _server = simulation.connect_socket();
    let writer = simulation
        .query_self::<&RawConnection, _>(|c| c.writer())
        .expect("a writer");
    let tap = Arc::new(Sources::default());
    writer.set_enqueue_tap(Some(tap.clone()));
    let pong = |id| game::ServerboundPong { id };
    let entity = simulation.entity;
    simulation.trigger(SendGamePacketEvent::from_proxy(entity, pong(1)));
    simulation.trigger(SendGamePacketEvent::new(entity, pong(2)));
    let id = ServerboundGamePacket::Pong(pong(0)).id() as u8;
    let seen = tap.0.lock().unwrap().clone();
    let pongs: Vec<_> = seen
        .into_iter()
        .filter(|(_, i)| *i == id)
        .map(|(s, _)| s)
        .collect();
    assert_eq!(pongs, vec![WriteSource::Forwarded, WriteSource::Ecs]);
}

/// When the writer task ends because its queue is full, both halves of the
/// socket are shut down. The server sees the end of the stream at once, even
/// if the program holds a duplicate of the socket.
#[test]
fn a_writer_that_ended_shuts_the_socket_down() {
    let _lock = init_expecting_errors();
    let mut sim = Simulation::new(ConnectionProtocol::Game);
    sim.receive_packet(default_login_packet());
    sim.tick();
    let mut server = sim.connect_socket();
    let e = sim.entity;
    // a duplicate of the socket, which only a shutdown can end
    let socket = sim
        .app
        .world()
        .get::<azalea_client::connection::ConnectionSocket>(e);
    let _host_dup = socket.unwrap().0.try_clone().unwrap();
    let big = vec![0u8; 64 << 10];
    let mut refused = false;
    for _ in 0..2000 {
        let wrote = {
            let mut conn = sim.app.world_mut().get_mut::<RawConnection>(e).unwrap();
            conn.net_conn()
                .map(|c| c.write_raw(ConnectionProtocol::Game, &big))
        };
        if !matches!(wrote, Some(Ok(()))) {
            refused = true;
            break;
        }
        pump(Duration::from_millis(1));
    }
    assert!(refused, "the write queue never filled");
    let alive = |sim: &Simulation| {
        sim.app
            .world()
            .get::<RawConnection>(e)
            .is_some_and(|c| c.is_alive())
    };
    let t0 = Instant::now();
    while alive(&sim) && t0.elapsed() < Duration::from_secs(5) {
        sim.tick();
        pump(Duration::from_millis(5));
    }
    assert!(!alive(&sim), "the writer's end closed the connection");
    // the server reads to the end of the stream
    let eof = sim.rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut b = vec![0u8; 1 << 20];
            loop {
                match server.read(&mut b).await {
                    Ok(0) | Err(_) => return true,
                    Ok(_) => {}
                }
            }
        })
        .await
        .unwrap_or(false)
    });
    assert!(eof, "the server saw no end of the stream within 5 s");
}
