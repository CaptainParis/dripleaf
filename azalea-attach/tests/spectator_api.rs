//! Spectators through the public API. In a file of its own: the login rate
//! limit is per process.

use std::{
    io::{ErrorKind, Read, Write},
    net::TcpStream,
    time::{Duration, Instant},
};

use azalea_attach::{
    AttachEvent, AttachHandle, AttachPlugin, ClientAuth, Controller, RefreshSettings,
    codec::{FRAME_CAP, FrameCodec, decode},
};
use azalea_client::test_utils::prelude::*;
use azalea_protocol::{
    common::movements::{PositionMoveRotation, RelativeMovements},
    packets::{
        ClientIntention, ConnectionProtocol, PROTOCOL_VERSION, Packet, ProtocolPacket,
        config::{
            ClientboundConfigPacket, ClientboundFinishConfiguration, ClientboundRegistryData,
            ServerboundConfigPacket, ServerboundFinishConfiguration,
        },
        game::{
            ClientboundGamePacket, ClientboundPlayerPosition, ClientboundSetChunkCacheCenter,
            ServerboundAcceptTeleportation, ServerboundGamePacket,
        },
        handshake::{ServerboundHandshakePacket, ServerboundIntention},
        login::{
            ClientboundLoginPacket, ServerboundHello, ServerboundLoginAcknowledged,
            ServerboundLoginPacket,
        },
    },
    write::{encode_to_network_packet, serialize_packet},
};
use bevy_ecs::prelude::*;
use simdnbt::owned::{NbtCompound, NbtTag};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

#[derive(Default, Resource)]
struct Seen(Vec<AttachEvent>);

fn collect(mut r: MessageReader<AttachEvent>, mut seen: ResMut<Seen>) {
    seen.0.extend(r.read().cloned());
}

fn registry_data() -> ClientboundRegistryData {
    ClientboundRegistryData {
        registry_id: azalea_registry::identifier::Identifier::new("minecraft:dimension_type"),
        entries: vec![(
            azalea_registry::identifier::Identifier::new("minecraft:overworld"),
            Some(NbtCompound::from_values(vec![
                ("height".into(), NbtTag::Int(384)),
                ("logical_height".into(), NbtTag::Int(384)),
                ("min_y".into(), NbtTag::Int(-64)),
            ])),
        )]
        .into_iter()
        .collect(),
    }
}

fn send(
    sim: &mut Simulation,
    server: &mut tokio::net::TcpStream,
    frames: &[ClientboundGamePacket],
) {
    sim.rt.block_on(async {
        for f in frames {
            let raw = serialize_packet(f).unwrap();
            server
                .write_all(&encode_to_network_packet(&raw, None, &mut None).unwrap())
                .await
                .unwrap();
        }
        server.flush().await.unwrap();
    });
}

struct Harness {
    sim: Simulation,
    _server: tokio::net::TcpStream,
    handle: AttachHandle,
}

impl Harness {
    fn new(plugin: AttachPlugin) -> Self {
        let mut sim = Simulation::new(ConnectionProtocol::Configuration);
        let handle = plugin.handle();
        sim.app.add_plugins(plugin);
        sim.app.init_resource::<Seen>();
        sim.app.add_systems(azalea::app::Last, collect);
        sim.reset(ConnectionProtocol::Configuration);
        sim.receive_packet(registry_data());
        sim.receive_packet(ClientboundFinishConfiguration);
        sim.tick();
        let mut server = sim.connect_socket();
        let frames: Vec<ClientboundGamePacket> = vec![
            default_login_packet().into_variant(),
            ClientboundSetChunkCacheCenter { x: 0, z: 0 }.into_variant(),
            make_basic_empty_chunk(azalea_core::position::ChunkPos::new(0, 0), 24).into_variant(),
            ClientboundPlayerPosition {
                id: 1,
                change: PositionMoveRotation {
                    pos: azalea_core::position::Vec3::new(8.5, 70., 8.5),
                    delta: azalea_core::position::Vec3::ZERO,
                    look_direction: Default::default(),
                },
                relative: RelativeMovements::all_absolute(),
            }
            .into_variant(),
        ];
        send(&mut sim, &mut server, &frames);
        let mut r = Self {
            sim,
            _server: server,
            handle,
        };
        for _ in 0..10 {
            r.tick();
        }
        r
    }

    fn tick(&mut self) {
        self.sim.tick();
        std::thread::sleep(Duration::from_millis(2));
    }

    fn controller(&self) -> Controller {
        self.sim.get_component::<Controller>().unwrap_or_default()
    }

    fn events(&mut self) -> Vec<AttachEvent> {
        std::mem::take(&mut self.sim.app.world_mut().resource_mut::<Seen>().0)
    }
}

/// A vanilla client's side of the link, on the proxy's codec.
struct Client {
    s: TcpStream,
    c: FrameCodec,
}

impl Client {
    fn send<P: ProtocolPacket + std::fmt::Debug>(&mut self, p: &P) {
        let raw = serialize_packet(p).unwrap();
        let wire = self.c.encode(&raw);
        self.s.set_nonblocking(false).unwrap();
        self.s.write_all(&wire).unwrap();
        self.s.set_nonblocking(true).unwrap();
    }

    /// Frames read so far, ticking the bot until `until` holds or 5 s.
    fn recv(&mut self, r: &mut Harness, until: impl Fn(&[Box<[u8]>]) -> bool) -> Vec<Box<[u8]>> {
        let mut got = Vec::new();
        let t0 = Instant::now();
        while !until(&got) && t0.elapsed() < Duration::from_secs(5) {
            r.tick();
            let mut buf = [0u8; 65536];
            loop {
                match self.s.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => self.c.feed(&buf[..n]),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) => panic!("{e}"),
                }
            }
            while let Ok(Some(f)) = self.c.next_frame() {
                got.push(f);
            }
        }
        got
    }

    /// The next frame, one at a time (the codec's state may change after
    /// it), ticking the bot until one came or 5 s.
    fn next(&mut self, r: &mut Harness) -> Option<Box<[u8]>> {
        let t0 = Instant::now();
        loop {
            if let Ok(Some(f)) = self.c.next_frame() {
                return Some(f);
            }
            if t0.elapsed() > Duration::from_secs(5) {
                return None;
            }
            r.tick();
            let mut buf = [0u8; 65536];
            match self.s.read(&mut buf) {
                Ok(0) => return None,
                Ok(n) => self.c.feed(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => panic!("{e}"),
            }
        }
    }

    /// Log in offline as `name` through the listener; the bot keeps ticking.
    fn login(r: &mut Harness, name: &str) -> Result<Self, String> {
        let addr = r.handle.local_addr().expect("bound");
        let mut cl = Self {
            s: TcpStream::connect(addr).unwrap(),
            c: FrameCodec::new(FRAME_CAP),
        };
        cl.s.set_nonblocking(true).unwrap();
        cl.send(&ServerboundHandshakePacket::Intention(
            ServerboundIntention {
                protocol_version: PROTOCOL_VERSION,
                hostname: "localhost".into(),
                port: addr.port(),
                intention: ClientIntention::Login,
            },
        ));
        cl.send(&ServerboundLoginPacket::Hello(ServerboundHello {
            name: name.into(),
            profile_id: Uuid::nil(),
        }));
        let mut finished = false;
        let t0 = Instant::now();
        while !finished {
            assert!(t0.elapsed() < Duration::from_secs(10), "no login answer");
            if let Some(f) = cl.next(r) {
                match decode::<ClientboundLoginPacket>(&f) {
                    Ok(ClientboundLoginPacket::LoginCompression(c)) => {
                        cl.c.threshold = u32::try_from(c.compression_threshold).ok();
                    }
                    Ok(ClientboundLoginPacket::LoginFinished(_)) => finished = true,
                    Ok(ClientboundLoginPacket::LoginDisconnect(d)) => {
                        return Err(d.reason.to_string());
                    }
                    other => panic!("unexpected login packet {other:?}"),
                }
            }
        }
        cl.send(&ServerboundLoginPacket::LoginAcknowledged(
            ServerboundLoginAcknowledged,
        ));
        Ok(cl)
    }

    /// The configuration replay, T0 and the handover, to `Human`.
    fn take_control(&mut self, r: &mut Harness) {
        let _ = self.recv(r, |g| {
            g.last().is_some_and(|f| {
                matches!(
                    decode::<ClientboundConfigPacket>(f),
                    Ok(ClientboundConfigPacket::FinishConfiguration(_))
                )
            })
        });
        self.send(&ServerboundConfigPacket::FinishConfiguration(
            ServerboundFinishConfiguration,
        ));
        let _ = self.recv(r, |g| {
            names_game(g)
                .iter()
                .filter(|n| **n == "player_position")
                .count()
                == 2
        });
        for _ in 0..2 {
            self.send(&ServerboundGamePacket::AcceptTeleportation(
                ServerboundAcceptTeleportation { id: 1 },
            ));
            r.tick();
        }
        let _ = self.recv(r, |g| names_game(g).contains(&"system_chat"));
    }
}

fn names_game(frames: &[Box<[u8]>]) -> Vec<&'static str> {
    frames
        .iter()
        .map(|f| decode::<ClientboundGamePacket>(f).map_or("?", |p| p.name()))
        .collect()
}

fn loopback() -> std::net::SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

/// Spectators through the public API: a client on the spectator list joins
/// beside the pilot (`Spectating`), the pilot gives control back with
/// `spectate` and shows up as a spectator, and a spectator taken off both
/// lists is disconnected.
#[test]
fn spectators_come_and_go_through_the_handle() {
    let pilot = azalea_attach::allow::offline_uuid("pilot");
    let watcher = azalea_attach::allow::offline_uuid("watcher");
    let mut r = Harness::new(
        AttachPlugin::new(loopback())
            .client_auth(ClientAuth::Offline)
            .allow([pilot])
            .spectator_allow([watcher])
            .refresh(RefreshSettings::off()),
    );
    assert!(!r.handle.spectate(), "nobody controls");
    assert!(!r.handle.take_control(watcher), "nobody watches");
    std::thread::sleep(Duration::from_millis(3100));
    let mut cl = Client::login(&mut r, "pilot").expect("admitted");
    cl.take_control(&mut r);
    assert_eq!(r.controller(), Controller::Human);
    let _ = r.events();

    std::thread::sleep(Duration::from_millis(3100));
    let mut w = Client::login(&mut r, "watcher").expect("admitted");
    let _ = w.recv(&mut r, |g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    w.send(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    let got = w.recv(&mut r, |g| names_game(g).contains(&"add_entity"));
    assert_eq!(names_game(&got)[0], "login");
    let s = r.handle.spectators();
    assert_eq!(s.len(), 1);
    assert_eq!((s[0].uuid, s[0].name.as_str()), (watcher, "watcher"));
    // the pilot is as it was
    assert_eq!(r.handle.attached().map(|a| a.uuid), Some(pilot));
    assert_eq!(r.controller(), Controller::Human);
    let account = r.handle.port().account.clone();
    assert!(r.events().contains(&AttachEvent::Spectating {
        account: account.clone(),
        uuid: watcher,
        name: "watcher".into()
    }));
    assert!(r.handle.spectator_follow());
    r.handle.set_spectator_follow(false);
    assert!(!r.handle.spectator_follow());

    // the pilot gives control back and stays
    assert!(r.handle.spectate());
    let t0 = Instant::now();
    while r.handle.attached().is_some() {
        assert!(t0.elapsed() < Duration::from_secs(5), "still attached");
        let _ = cl.recv(&mut r, |g| names_game(g).contains(&"start_configuration"));
    }
    r.tick();
    assert_eq!(r.controller(), Controller::Bot);
    assert_eq!(r.handle.spectators().len(), 2);
    assert!(r.events().iter().any(|e| matches!(
        e,
        AttachEvent::Spectating { uuid, .. } if *uuid == pilot
    )));
    assert!(!r.handle.spectate(), "nobody controls now");

    // taken off the list, the watcher is disconnected
    r.handle.set_spectator_allow([]);
    let t0 = Instant::now();
    while r.handle.spectators().len() > 1 {
        assert!(t0.elapsed() < Duration::from_secs(10), "still watching");
        let _ = w.recv(&mut r, |_| false);
    }
    let ev = r.events();
    assert!(
        ev.iter().any(|e| matches!(
            e,
            AttachEvent::Detached { uuid, reason, .. }
                if *uuid == watcher && reason.to_string().contains("allow list")
        )),
        "{ev:?}"
    );
    assert_eq!(r.handle.spectators()[0].uuid, pilot);
    assert!(r.handle.detach_spectator(pilot));
}
