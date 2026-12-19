//! The public API end to end on Azalea's simulated bot: `AttachPlugin`
//! binds a loopback listener, the bot's connection state reaches it, a
//! client logs in through it (offline, loopback), takes control, and the
//! handle detaches it; the attach and the detach come out as
//! `AttachEvent`s. Plus the settings checks.

use std::{
    io::{ErrorKind, Read, Write},
    net::TcpStream,
    time::{Duration, Instant},
};

use azalea_attach::{
    AttachEvent, AttachHandle, AttachPhase, AttachPlugin, BotAttach, ClientAuth, Controller,
    RefreshSettings,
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

#[test]
fn attach_through_the_listener_then_detach_by_the_handle() {
    let pilot = azalea_attach::allow::offline_uuid("pilot");
    let mut r = Harness::new(
        AttachPlugin::new(loopback())
            .client_auth(ClientAuth::Offline)
            .allow([pilot])
            .refresh(RefreshSettings::off()),
    );
    assert!(
        r.handle
            .local_addr()
            .is_some_and(|a| a.ip().is_loopback() && a.port() != 0)
    );
    assert!(r.handle.attached().is_none());
    assert!(!r.handle.detach(), "nothing to detach");
    assert_eq!(r.controller(), Controller::Bot);

    // somebody off the list is refused at login
    let e = Client::login(&mut r, "stranger").err().expect("refused");
    assert_eq!(e, azalea_attach::acceptor::NOT_ALLOWED);

    // the pilot gets in and takes control
    std::thread::sleep(Duration::from_millis(3100));
    let mut cl = Client::login(&mut r, "pilot").expect("admitted");
    cl.take_control(&mut r);
    assert_eq!(r.controller(), Controller::Human);
    assert!(r.sim.has_component::<azalea_entity::Frozen>());
    assert!(
        r.sim
            .has_component::<azalea_client::attach_hooks::GameplayGate>()
    );
    let a = r.handle.attached().expect("attached");
    assert_eq!(
        (a.uuid, a.name.as_str(), a.phase),
        (pilot, "pilot", AttachPhase::Human)
    );
    r.tick();
    let ev = r.events();
    assert_eq!(
        ev,
        [AttachEvent::Attached {
            account: r.handle.port().account.clone(),
            uuid: pilot,
            name: "pilot".into()
        }]
    );

    // the handle detaches it: the client is told, the bot owns again
    assert!(r.handle.detach());
    let got = cl.recv(&mut r, |g| {
        g.iter().any(|f| {
            matches!(
                decode::<ClientboundGamePacket>(f),
                Ok(ClientboundGamePacket::Disconnect(_))
            )
        })
    });
    assert!(
        names_game(&got).contains(&"disconnect"),
        "{:?}",
        names_game(&got)
    );
    r.tick();
    assert_eq!(r.controller(), Controller::Bot);
    assert!(!r.sim.has_component::<azalea_entity::Frozen>());
    assert!(
        !r.sim
            .has_component::<azalea_client::attach_hooks::GameplayGate>()
    );
    assert!(r.handle.attached().is_none());
    let ev = r.events();
    assert!(
        matches!(&ev[..], [AttachEvent::Detached { uuid, reason, .. }] if *uuid == pilot && reason.to_string().contains("detach requested")),
        "{ev:?}"
    );
    assert!(!r.handle.detach());

    // the list can change at runtime: the pilot is refused once taken off
    r.handle.set_allow([]);
    std::thread::sleep(Duration::from_millis(3100));
    let e = Client::login(&mut r, "pilot").err().expect("refused");
    assert_eq!(e, azalea_attach::acceptor::NOT_ALLOWED);
}

#[test]
fn a_pilot_taken_off_the_list_is_detached() {
    let pilot = azalea_attach::allow::offline_uuid("pilot");
    let mut r = Harness::new(
        AttachPlugin::new(loopback())
            .client_auth(ClientAuth::Offline)
            .allow([pilot])
            .refresh(RefreshSettings::off()),
    );
    let mut cl = Client::login(&mut r, "pilot").expect("admitted");
    cl.take_control(&mut r);
    assert_eq!(r.controller(), Controller::Human);
    r.handle.set_allow([]);
    let t0 = Instant::now();
    while r.handle.attached().is_some() {
        assert!(t0.elapsed() < Duration::from_secs(10), "still attached");
        // the client keeps answering nothing; the recheck is every 5 s
        let _ = cl.recv(&mut r, |_| false);
    }
    r.tick();
    assert_eq!(r.controller(), Controller::Bot);
    let ev = r.events();
    assert!(
        ev.iter().any(
            |e| matches!(e, AttachEvent::Detached { reason, .. } if reason.to_string().contains("allow list"))
        ),
        "{ev:?}"
    );
}

#[test]
fn has_joined_must_be_https_unless_loopback() {
    let with = |url: &str| AttachPlugin::new(loopback()).has_joined_url(url).check();
    assert!(with(azalea_attach::MOJANG_HAS_JOINED).is_ok());
    assert!(with("https://sessions.example/hasJoined").is_ok());
    assert!(
        with("http://127.0.0.1:8080/hasJoined").is_ok(),
        "a local fake"
    );
    assert!(with("http://[::1]:8080/hasJoined").is_ok());
    assert!(with("http://localhost:8080/hasJoined").is_ok());
    let e = with("http://sessions.example/hasJoined").unwrap_err();
    assert!(e.to_string().contains("https"), "{e}");
    assert!(
        with("http://10.0.0.5/hasJoined").is_err(),
        "private is not loopback"
    );
    assert!(with("ftp://127.0.0.1/x").is_err());
    assert!(with("not a url").is_err());
}

/// A client the bot never takes (here: an app with no bot) is refused after
/// the waiting time and reported as detached.
#[test]
fn an_expired_waiting_client_is_reported_detached() {
    let plugin = AttachPlugin::new(loopback()).waiting_ttl(Duration::from_millis(50));
    let handle = plugin.handle();
    let mut app = azalea::app::App::new();
    app.add_plugins(plugin);
    app.init_resource::<Seen>();
    app.add_systems(azalea::app::Last, collect);
    app.update();
    let port = handle.port();
    port.set_status(azalea_attach::port::BotStatus {
        state: "Play".into(),
        joinable: azalea_attach::port::Joinable::Session,
        profile: Some(azalea_auth::game_profile::GameProfile::new(
            Uuid::from_u128(1),
            "bot".into(),
        )),
        ..azalea_attach::port::BotStatus::new("bot")
    });
    let pilot = Uuid::from_u128(0x77);
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = TcpStream::connect(l.local_addr().unwrap()).unwrap();
    let (proxy_side, peer) = l.accept().unwrap();
    proxy_side.set_nonblocking(true).unwrap();
    port.admit(pilot, "pilot")
        .unwrap()
        .deliver(azalea_attach::port::ClientLink {
            stream: proxy_side,
            codec: FrameCodec::new(FRAME_CAP),
            peer,
            uuid: pilot,
            name: "pilot".into(),
        });
    assert!(handle.attached().is_some());
    app.update();
    assert!(handle.attached().is_some(), "not yet");
    std::thread::sleep(Duration::from_millis(80));
    app.update();
    assert!(handle.attached().is_none(), "the slot is free again");
    let seen = std::mem::take(&mut app.world_mut().resource_mut::<Seen>().0);
    assert!(
        matches!(&seen[..], [AttachEvent::Detached { uuid, reason, .. }]
            if *uuid == pilot && reason.to_string().contains("not in play")),
        "{seen:?}"
    );
    // the client was told
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut buf = [0u8; 256];
    assert!(client.read(&mut buf).unwrap() > 0, "a disconnect frame");
}

/// The refresh's view distance is checked against the bot's once the bot
/// has its client information: one alert when it isn't under it.
#[test]
fn a_refresh_view_distance_not_under_the_bots_raises_an_alert() {
    let bot_vd = azalea::ClientInformation::default().view_distance;
    let mut r = Harness::new(AttachPlugin::new(loopback()).refresh(RefreshSettings {
        view_distance: bot_vd,
        ..RefreshSettings::default()
    }));
    let about_vd = |e: &AttachEvent| matches!(e, AttachEvent::Alert { text, .. } if text.contains("refresh view distance"));
    let n = r.events().iter().filter(|e| about_vd(e)).count();
    assert_eq!(n, 1);
    for _ in 0..5 {
        r.tick();
    }
    assert!(!r.events().iter().any(about_vd), "once");

    let mut r = Harness::new(AttachPlugin::new(loopback()));
    assert!(!r.events().iter().any(about_vd));
}

#[test]
fn unsafe_settings_are_refused() {
    let public: std::net::SocketAddr = "8.8.8.8:25565".parse().unwrap();
    let e = AttachPlugin::new(public).check().unwrap_err();
    assert!(e.to_string().contains("not loopback or private"), "{e}");
    assert!(
        AttachPlugin::new(public)
            .allow_public_bind(true)
            .check()
            .is_ok()
    );
    let lan: std::net::SocketAddr = "192.168.1.5:25565".parse().unwrap();
    assert!(
        AttachPlugin::new(lan).check().is_ok(),
        "private ranges are fine"
    );
    let e = AttachPlugin::new(lan)
        .client_auth(ClientAuth::Offline)
        .check()
        .unwrap_err();
    assert!(e.to_string().contains("offline needs a loopback"), "{e}");
    let e = AttachPlugin::new(public)
        .allow_public_bind(true)
        .client_auth(ClientAuth::Offline)
        .check()
        .unwrap_err();
    assert!(e.to_string().contains("offline needs a loopback"), "{e}");
    let e = AttachPlugin::new(loopback())
        .refresh(RefreshSettings {
            view_distance: 1,
            ..RefreshSettings::default()
        })
        .check()
        .unwrap_err();
    assert!(e.to_string().contains("at least 2"), "{e}");
}

#[test]
#[should_panic(expected = "AttachPlugin refuses to start")]
fn building_with_unsafe_settings_panics() {
    let mut app = azalea::app::App::new();
    app.add_plugins(AttachPlugin::new("0.0.0.0:0".parse().unwrap()));
}

/// `build` runs the plugin's whole check. It used to run only the config's
/// part, so a plain-http `hasJoined` URL to another host (which lets anyone
/// on the path answer who a client is) started anyway.
#[test]
#[should_panic(expected = "must be https")]
fn building_with_a_plain_http_has_joined_url_panics() {
    let mut app = azalea::app::App::new();
    app.add_plugins(
        AttachPlugin::new(loopback()).has_joined_url("http://sessions.example/hasJoined"),
    );
}

/// The listener goes with the app.
#[test]
fn the_listener_stops_with_the_app() {
    let plugin = AttachPlugin::new(loopback());
    let handle = plugin.handle();
    let mut app = azalea::app::App::new();
    app.add_plugins(plugin);
    let addr = handle.local_addr().unwrap();
    assert!(TcpStream::connect(addr).is_ok());
    drop(app);
    let t0 = Instant::now();
    while TcpStream::connect(addr).is_ok() {
        assert!(t0.elapsed() < Duration::from_secs(5), "still listening");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_swarm_bot_carries_its_handle() {
    let bob = AttachPlugin::for_account("azalea", loopback());
    let bob_handle = bob.handle();
    let mut r = Harness::new(bob);
    r.sim
        .app
        .add_plugins(AttachPlugin::for_account("swarm-alice", loopback()));
    let bot = r.sim.entity;
    r.sim
        .app
        .world_mut()
        .entity_mut(bot)
        .insert(azalea_client::account::Account::offline("azalea"));
    for _ in 0..3 {
        r.tick();
    }
    let carried = r
        .sim
        .get_component::<BotAttach>()
        .expect("BotAttach on the bot");
    assert!(std::sync::Arc::ptr_eq(bob_handle.port(), carried.0.port()));
}

#[test]
#[should_panic(expected = "needs an account")]
fn a_second_plugin_without_an_account_is_refused() {
    let mut app = azalea::app::App::new();
    app.add_plugins(AttachPlugin::for_account("single-a", loopback()));
    app.add_plugins(AttachPlugin::new(loopback()));
}

#[test]
#[should_panic(expected = "needs an account")]
fn a_plugin_without_an_account_refuses_a_second() {
    let mut app = azalea::app::App::new();
    app.add_plugins(AttachPlugin::new(loopback()));
    app.add_plugins(AttachPlugin::for_account("single-b", loopback()));
}

#[test]
#[should_panic(expected = "added twice")]
fn a_duplicate_account_is_refused() {
    let mut app = azalea::app::App::new();
    app.add_plugins(AttachPlugin::for_account("twice", loopback()));
    app.add_plugins(AttachPlugin::for_account("twice", loopback()));
}

#[test]
#[should_panic(expected = "needs an account")]
fn the_proxy_plugin_refuses_a_second_without_an_account() {
    use azalea_attach::{config::AttachConfig, plugin::ProxyPlugin, port::Registry};
    let registry = Registry::new(2, || true);
    let mut app = azalea::app::App::new();
    app.add_plugins(ProxyPlugin::new(
        registry.port("a"),
        AttachConfig::default(),
    ));
    app.add_plugins(ProxyPlugin::new(registry.port("b"), AttachConfig::default()).account("b"));
}

#[cfg(target_os = "linux")]
#[test]
fn plugins_share_one_acceptor_thread() {
    let threads = || {
        let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
            return 0;
        };
        tasks
            .flatten()
            .filter(|t| {
                std::fs::read_to_string(t.path().join("comm"))
                    .is_ok_and(|n| n.trim() == "attach-acceptor")
            })
            .count()
    };
    let (a, b) = (
        AttachPlugin::for_account("shared-a", loopback()),
        AttachPlugin::for_account("shared-b", loopback()),
    );
    let (ha, hb) = (a.handle(), b.handle());
    let (mut app_a, mut app_b) = (azalea::app::App::new(), azalea::app::App::new());
    app_a.add_plugins(a);
    app_b.add_plugins(b);
    let (addr_a, addr_b) = (ha.local_addr().unwrap(), hb.local_addr().unwrap());
    assert_ne!(addr_a, addr_b);
    let t0 = Instant::now();
    while threads() != 1 {
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "{} threads",
            threads()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(app_a);
    let t0 = Instant::now();
    while TcpStream::connect(addr_a).is_ok() {
        assert!(t0.elapsed() < Duration::from_secs(5), "still listening");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(TcpStream::connect(addr_b).is_ok());
}
