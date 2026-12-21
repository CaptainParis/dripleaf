//! `ProxyPlugin` on Azalea's simulated bot (no Paper): a real loopback
//! socket under the bot (the "server" side is this test) and a client link
//! handed through the account's `AttachPort` (the "client" side is this test
//! too, on the proxy's own codec). Checks the replay's order, the ledger by
//! position, the handover, passthrough with the mirror, and the detach.

use std::{
    io::{ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    sync::Arc,
    time::{Duration, Instant},
};

use azalea::physics::client_movement::ClientMovementState;
use azalea_attach::{
    codec::{FRAME_CAP, FrameCodec, decode},
    config::{AttachConfig, RefreshMode},
    plugin::{Controller, ProxyPlugin},
    port::{AttachPhase, BotStatus, ClientLink, InterventionKind, Joinable, Registry},
};
use azalea_client::{
    attach_hooks::{AutoReplies, GameplayGate},
    test_utils::prelude::*,
};
use azalea_protocol::{
    common::movements::{MoveFlags, PositionMoveRotation, RelativeMovements},
    packets::{
        ConnectionProtocol, Packet, ProtocolPacket,
        config::{
            ClientboundConfigPacket, ClientboundFinishConfiguration, ClientboundRegistryData,
            ServerboundConfigPacket, ServerboundFinishConfiguration,
        },
        game::{
            ClientboundGamePacket, ClientboundPing, ClientboundPlayerPosition,
            ClientboundSetChunkCacheCenter, ClientboundSetTime, ServerboundAcceptTeleportation,
            ServerboundGamePacket, ServerboundMovePlayerPos, ServerboundPlayerCommand,
            ServerboundPlayerInput, ServerboundPong, s_player_command,
        },
    },
    write::{encode_to_network_packet, serialize_packet},
};
use bevy_ecs::prelude::*;
use simdnbt::owned::{NbtCompound, NbtTag};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

const PILOT: Uuid = Uuid::from_u128(0x77);

struct Harness {
    sim: Simulation,
    server: tokio::net::TcpStream,
    /// Bytes the bot wrote that don't make a whole frame yet.
    inbuf: Vec<u8>,
    client: TcpStream,
    ccodec: FrameCodec,
    port: Arc<azalea_attach::port::AttachPort>,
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

impl Harness {
    fn new() -> Self {
        Self::new_with(Vec::new())
    }

    /// As [`Self::new`], with `pre` sent over the socket after the join and
    /// before the client link is handed over (before R0).
    fn new_with(pre: Vec<ClientboundGamePacket>) -> Self {
        // the refresh off (its own tests below turn it on): the degraded
        // replay at once
        Self::with_config(pre, |c| c.refresh = RefreshMode::Off)
    }

    /// As [`Self::new_with`], with the attach config changed by `f`.
    fn with_config(pre: Vec<ClientboundGamePacket>, f: impl FnOnce(&mut AttachConfig)) -> Self {
        Self::build(pre, f, None, true)
    }

    /// As [`Self::new`], the client link's kernel buffers about `buf` bytes
    /// each way (the proxy's send buffer, the client's receive buffer), so
    /// what the client hasn't read backs up into the proxy's own queue at
    /// once instead of into several MB of loopback buffers.
    fn with_small_buffers(pre: Vec<ClientboundGamePacket>, buf: u32) -> Self {
        Self::build(pre, |c| c.refresh = RefreshMode::Off, Some(buf), true)
    }

    fn build(
        pre: Vec<ClientboundGamePacket>,
        f: impl FnOnce(&mut AttachConfig),
        buf: Option<u32>,
        pilot: bool,
    ) -> Self {
        let mut sim = Simulation::new(ConnectionProtocol::Configuration);
        let registry = Registry::new(2, || true);
        let port = registry.port("azalea");
        let mut cfg = AttachConfig {
            allow: azalea_attach::AllowList::new([PILOT]),
            ..AttachConfig::default()
        };
        f(&mut cfg);
        // alerts reach the port, as the owner wires them
        let mut plugin = ProxyPlugin::new(port.clone(), cfg);
        let alerts = port.clone();
        plugin.alert = Some(Arc::new(move |what: &str, text: String| {
            alerts.alert(format!("{what}: {text}"))
        }));
        sim.app.add_plugins(plugin);
        sim.app.init_resource::<HookStates>();
        sim.app
            .add_systems(azalea::app::First, record_hooks.ambiguous_with_all());
        sim.app
            .add_systems(azalea::app::Update, record_hooks.ambiguous_with_all());
        sim.app
            .add_systems(azalea::app::Last, record_hooks.ambiguous_with_all());
        sim.reset(ConnectionProtocol::Configuration);
        // the configuration as the bot got it (decoded: the shadow's source)
        sim.receive_packet(registry_data());
        sim.receive_packet(ClientboundFinishConfiguration);
        sim.tick();
        let mut server = sim.connect_socket();
        // play over the socket: tapped and handled
        let frames: Vec<ClientboundGamePacket> = vec![
            default_login_packet().into_variant(),
            ClientboundSetChunkCacheCenter { x: 0, z: 0 }.into_variant(),
            make_basic_empty_chunk(azalea_core::position::ChunkPos::new(0, 0), 24).into_variant(),
            make_basic_empty_chunk(azalea_core::position::ChunkPos::new(1, 0), 24).into_variant(),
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
        send(&mut sim, &mut server, &pre);
        for _ in 0..10 {
            sim.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        port.set_status(BotStatus {
            state: "Play".into(),
            joinable: Joinable::Session,
            profile: Some(azalea_auth::game_profile::GameProfile::new(
                Uuid::from_u128(1234),
                "azalea".into(),
            )),
            ..BotStatus::new("azalea")
        });
        // a client link, as the acceptor hands it over
        let (client, proxy_side, peer) = match buf {
            None => {
                let l = TcpListener::bind("127.0.0.1:0").unwrap();
                let client = TcpStream::connect(l.local_addr().unwrap()).unwrap();
                let (proxy_side, peer) = l.accept().unwrap();
                (client, proxy_side, peer)
            }
            Some(buf) => sim.rt.block_on(async {
                // an accepted socket takes its buffer sizes from the listener
                let l = tokio::net::TcpSocket::new_v4().unwrap();
                l.set_send_buffer_size(buf).unwrap();
                l.bind("127.0.0.1:0".parse().unwrap()).unwrap();
                let l = l.listen(1).unwrap();
                let c = tokio::net::TcpSocket::new_v4().unwrap();
                c.set_recv_buffer_size(buf).unwrap();
                let client = c.connect(l.local_addr().unwrap()).await.unwrap();
                let (proxy_side, peer) = l.accept().await.unwrap();
                (
                    client.into_std().unwrap(),
                    proxy_side.into_std().unwrap(),
                    peer,
                )
            }),
        };
        client.set_nonblocking(true).unwrap();
        proxy_side.set_nonblocking(true).unwrap();
        let mut codec = FrameCodec::new(FRAME_CAP);
        codec.threshold = Some(256);
        let mut ccodec = FrameCodec::new(FRAME_CAP);
        ccodec.threshold = Some(256);
        if pilot {
            let r = port.admit(PILOT, "pilot").unwrap();
            r.deliver(ClientLink {
                stream: proxy_side,
                codec,
                peer,
                uuid: PILOT,
                name: "pilot".into(),
            });
        }
        Self {
            sim,
            server,
            inbuf: Vec::new(),
            client,
            ccodec,
            port,
        }
    }

    /// Ticks until the proxy reports a detach; its reason.
    fn take_interventions_until_detach(&mut self) -> String {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(5) {
            self.tick();
            if let Some(i) = self
                .port
                .take_interventions()
                .into_iter()
                .find(|i| i.kind == InterventionKind::Detach)
            {
                assert!(i.reason.contains("detach requested"), "{}", i.reason);
                return i.reason;
            }
        }
        panic!("no detach");
    }

    fn tick(&mut self) {
        self.sim.tick();
        std::thread::sleep(Duration::from_millis(2));
    }

    /// A new client link for the same pilot, as the acceptor hands one over
    /// (after the previous attach ended).
    fn reattach(&mut self) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        client.set_nonblocking(true).unwrap();
        let (proxy_side, peer) = l.accept().unwrap();
        proxy_side.set_nonblocking(true).unwrap();
        let mut codec = FrameCodec::new(FRAME_CAP);
        codec.threshold = Some(256);
        let mut ccodec = FrameCodec::new(FRAME_CAP);
        ccodec.threshold = Some(256);
        let r = self.port.admit(PILOT, "pilot").unwrap();
        r.deliver(ClientLink {
            stream: proxy_side,
            codec,
            peer,
            uuid: PILOT,
            name: "pilot".into(),
        });
        self.client = client;
        self.ccodec = ccodec;
    }

    /// Frames from the proxy toward the client, ticking until `n` came or 3 s.
    fn recv(&mut self, until: impl Fn(&[Box<[u8]>]) -> bool) -> Vec<Box<[u8]>> {
        let mut got = Vec::new();
        let t0 = Instant::now();
        while !until(&got) && t0.elapsed() < Duration::from_secs(3) {
            self.tick();
            let mut buf = [0u8; 65536];
            loop {
                match self.client.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => self.ccodec.feed(&buf[..n]),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) => panic!("{e}"),
                }
            }
            while let Some(f) = self.ccodec.next_frame().unwrap() {
                got.push(f);
            }
        }
        got
    }

    /// One tick, and what reached the client meanwhile.
    fn recv_raw(&mut self) -> Vec<Box<[u8]>> {
        self.tick();
        let mut got = Vec::new();
        let mut buf = [0u8; 65536];
        loop {
            match self.client.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => self.ccodec.feed(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => panic!("{e}"),
            }
        }
        while let Some(f) = self.ccodec.next_frame().unwrap() {
            got.push(f);
        }
        got
    }

    fn send_client<P: ProtocolPacket + std::fmt::Debug>(&mut self, p: &P) {
        let raw = serialize_packet(p).unwrap();
        let wire = self.ccodec.encode(&raw);
        self.client.set_nonblocking(false).unwrap();
        self.client.write_all(&wire).unwrap();
        self.client.set_nonblocking(true).unwrap();
    }

    fn server_send(&mut self, frames: &[ClientboundGamePacket]) {
        send(&mut self.sim, &mut self.server, frames);
    }

    /// Frames the bot wrote to the server, read for `wait`.
    fn server_recv(&mut self, wait: Duration) -> Vec<ServerboundGamePacket> {
        let mut out = Vec::new();
        let t0 = Instant::now();
        while t0.elapsed() < wait {
            self.tick();
            let (frames, _) = self.server_read();
            out.extend(
                frames
                    .iter()
                    .map(|f| decode::<ServerboundGamePacket>(f).unwrap()),
            );
        }
        out
    }

    /// The whole frames the bot has written so far, and whether the socket
    /// closed. Bytes go into a buffer first and frames are cut from it, so
    /// a frame split across reads is never lost (a read cancelled by a
    /// timeout halfway through a frame used to drop its bytes and leave the
    /// stream out of step).
    fn server_read(&mut self) -> (Vec<Vec<u8>>, bool) {
        let (server, inbuf) = (&mut self.server, &mut self.inbuf);
        let closed = self.sim.rt.block_on(async {
            loop {
                match tokio::time::timeout(Duration::from_millis(2), server.readable()).await {
                    Err(_) => return false,
                    Ok(Err(_)) => return true,
                    Ok(Ok(())) => {}
                }
                let mut buf = [0u8; 65536];
                match server.try_read(&mut buf) {
                    Ok(0) => return true,
                    Ok(n) => inbuf.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                    Err(_) => return true,
                }
            }
        });
        let mut out = Vec::new();
        loop {
            let mut len = 0usize;
            let mut at = None;
            for (i, b) in self.inbuf.iter().take(3).enumerate() {
                len |= ((b & 0x7f) as usize) << (7 * i);
                if b & 0x80 == 0 {
                    at = Some(i + 1);
                    break;
                }
            }
            let Some(at) = at else { break };
            if self.inbuf.len() < at + len {
                break;
            }
            out.push(self.inbuf[at..at + len].to_vec());
            self.inbuf.drain(..at + len);
        }
        (out, closed)
    }

    fn controller(&self) -> Controller {
        self.sim.get_component::<Controller>().unwrap_or_default()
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

fn names_game(frames: &[Box<[u8]>]) -> Vec<&'static str> {
    frames
        .iter()
        .map(|f| decode::<ClientboundGamePacket>(f).map_or("?", |p| p.name()))
        .collect()
}

/// Every schedule run's view of the hook components: frozen, gated, muted
/// all on or all off (the handover and the detach change them in one run).
#[derive(Default, Resource)]
struct HookStates {
    seen_on: bool,
    mixed: Vec<(bool, bool, bool)>,
}

type HookQuery<'w, 's> = Query<
    'w,
    's,
    (
        Has<azalea_entity::Frozen>,
        Has<GameplayGate>,
        Option<&'static AutoReplies>,
    ),
    With<azalea_entity::LocalEntity>,
>;

fn record_hooks(mut states: ResMut<HookStates>, q: HookQuery) {
    for (frozen, gated, replies) in &q {
        let muted = replies.is_some_and(|r| r.credits_respawn.muted && r.teleport_accept.muted);
        if frozen && gated && muted {
            states.seen_on = true;
        } else if frozen || gated || muted {
            states.mixed.push((frozen, gated, muted));
        }
    }
}

#[test]
fn replay_handover_passthrough_and_detach() {
    let _lock = init();
    let mut r = Harness::new();
    // the configuration replay
    let cfg = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    let cfg: Vec<_> = cfg
        .iter()
        .map(|f| decode::<ClientboundConfigPacket>(f).unwrap().name())
        .collect();
    assert_eq!(cfg, ["registry_data", "finish_configuration"]);
    assert_eq!(r.port.attached().unwrap().phase, AttachPhase::Config);
    assert_eq!(r.controller(), Controller::Replay);
    // a server ping before T0: the bot answers it (a Bot entry), the replay
    // covers it, it is never delivered
    let _ = r.server_recv(Duration::from_millis(100));
    r.server_send(&[ClientboundPing { id: 41 }.into_variant()]);
    let to_server = r.server_recv(Duration::from_millis(200));
    assert!(
        to_server
            .iter()
            .any(|p| matches!(p, ServerboundGamePacket::Pong(p) if p.id == 41)),
        "{to_server:?}"
    );
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    // T0: the play replay; nothing more comes, so the handover follows
    // (the replay's early position, then the handover position)
    let play = r.recv(|g| {
        names_game(g)
            .iter()
            .filter(|n| **n == "player_position")
            .count()
            == 2
    });
    let n = names_game(&play);
    assert_eq!(&n[..2], ["login", "set_held_slot"], "{n:?}");
    assert!(!n.contains(&"ping"), "{n:?}");
    for want in [
        "player_info_update",
        "set_chunk_cache_center",
        "container_set_content",
    ] {
        assert!(n.contains(&want), "{want} in {n:?}");
    }
    let pos_i = n.iter().position(|x| *x == "player_position").unwrap();
    let chunk_i = n
        .iter()
        .position(|x| *x == "level_chunk_with_light")
        .unwrap();
    assert!(pos_i < chunk_i, "position before the chunks: {n:?}");
    assert_eq!(
        n.iter().filter(|x| **x == "level_chunk_with_light").count(),
        2,
        "{n:?}"
    );
    assert_eq!(r.port.attached().unwrap().phase, AttachPhase::Handover);
    assert_eq!(r.controller(), Controller::Handover);
    assert!(r.sim.has_component::<GameplayGate>());
    assert!(r.sim.has_component::<azalea_entity::Frozen>());
    assert!(r.sim.component::<AutoReplies>().teleport_accept.muted);
    // H-1 with a bot that held no key and wasn't sprinting: the server has
    // that already, and a vanilla client says such things only when they
    // change (a `PlayerInput` and a `StopSprinting` used to go out here
    // regardless)
    let h = r.server_recv(Duration::from_millis(100));
    assert!(
        !h.iter().any(|p| matches!(
            p,
            ServerboundGamePacket::PlayerInput(_) | ServerboundGamePacket::PlayerCommand(_)
        )),
        "{h:?}"
    );
    // the client confirms the early position (swallowed), then the handover's
    r.send_client(&ServerboundGamePacket::AcceptTeleportation(
        ServerboundAcceptTeleportation { id: 1 },
    ));
    r.tick();
    assert_eq!(
        r.controller(),
        Controller::Handover,
        "the early position is not the handover's"
    );
    r.send_client(&ServerboundGamePacket::AcceptTeleportation(
        ServerboundAcceptTeleportation { id: 1 },
    ));
    let msg = r.recv(|g| names_game(g).contains(&"system_chat"));
    assert!(names_game(&msg).contains(&"system_chat"));
    assert_eq!(r.controller(), Controller::Human);
    assert_eq!(r.port.attached().unwrap().phase, AttachPhase::Human);
    let i = r.port.take_interventions();
    assert_eq!(i.len(), 1);
    assert_eq!(i[0].kind, InterventionKind::Attach);
    // under Human: a server ping is the client's to answer
    r.server_send(&[ClientboundPing { id: 42 }.into_variant()]);
    let got = r.recv(|g| names_game(g).contains(&"ping"));
    assert!(names_game(&got).contains(&"ping"));
    let before = r.server_recv(Duration::from_millis(100));
    assert!(
        !before
            .iter()
            .any(|p| matches!(p, ServerboundGamePacket::Pong(_))),
        "the bot's pong is muted: {before:?}"
    );
    r.send_client(&ServerboundGamePacket::Pong(ServerboundPong { id: 42 }));
    let here = *r.sim.component::<azalea_entity::Position>();
    r.send_client(&ServerboundGamePacket::MovePlayerPos(
        ServerboundMovePlayerPos {
            pos: azalea_core::position::Vec3::new(9.5, here.y, 8.5),
            flags: MoveFlags {
                on_ground: true,
                horizontal_collision: false,
            },
        },
    ));
    let fwd = r.server_recv(Duration::from_millis(300));
    assert!(
        fwd.iter()
            .any(|p| matches!(p, ServerboundGamePacket::Pong(p) if p.id == 42)),
        "the client's pong is forwarded: {fwd:?}"
    );
    assert!(
        fwd.iter()
            .any(|p| matches!(p, ServerboundGamePacket::MovePlayerPos(_))),
        "{fwd:?}"
    );
    assert!(
        !fwd.iter()
            .any(|p| matches!(p, ServerboundGamePacket::ClientTickEnd(_))),
        "the bot's tick end is gated or muted under Human: {fwd:?}"
    );
    assert_eq!(
        r.sim.component::<azalea_entity::Position>().x,
        9.5,
        "mirrored"
    );
    // a server teleport the client never confirms, then the client goes
    r.server_send(&[ClientboundPlayerPosition {
        id: 7,
        change: PositionMoveRotation {
            pos: azalea_core::position::Vec3::new(20.5, 70., 8.5),
            delta: azalea_core::position::Vec3::ZERO,
            look_direction: Default::default(),
        },
        relative: RelativeMovements::all_absolute(),
    }
    .into_variant()]);
    let _ = r.recv(|g| names_game(g).contains(&"player_position"));
    r.client.shutdown(std::net::Shutdown::Both).unwrap();
    let after = r.server_recv(Duration::from_millis(400));
    assert!(
        after
            .iter()
            .any(|p| matches!(p, ServerboundGamePacket::AcceptTeleportation(a) if a.id == 7)),
        "the bot answers the open teleport at detach: {after:?}"
    );
    assert_eq!(r.controller(), Controller::Bot);
    assert!(!r.sim.has_component::<GameplayGate>());
    assert!(!r.sim.has_component::<azalea_entity::Frozen>());
    // storage off: the reply switches, the tap, the
    // written report and replay storage went with the attach
    assert!(!r.sim.has_component::<AutoReplies>());
    assert!(
        !r.sim
            .has_component::<azalea_client::attach_hooks::InboundFrameTap>()
    );
    assert!(
        !r.sim
            .has_component::<azalea_client::attach_hooks::WrittenGamePackets>()
    );
    assert!(
        !r.sim
            .has_component::<azalea_client::attach_hooks::ReplayStorage>()
    );
    let w = r
        .sim
        .component::<azalea_client::local_player::WorldHolder>()
        .shared;
    assert_eq!(
        w.read().replay.storage_clients,
        0,
        "storage off counted at once"
    );
    // the hooks went on and off whole: no schedule saw some of them on
    let mixed = r.sim.app.world().resource::<HookStates>().mixed.clone();
    assert!(mixed.is_empty(), "frames with some hooks on: {mixed:?}");
    assert!(
        r.sim.app.world().resource::<HookStates>().seen_on,
        "the hooks were on"
    );
    assert!(r.port.attached().is_none());
    let i = r.port.take_interventions();
    assert_eq!(i.len(), 1);
    assert_eq!(i[0].kind, InterventionKind::Detach);
    assert_eq!(
        r.sim.component::<azalea_entity::Position>().x,
        20.5,
        "the setback's target"
    );
    assert_eq!(r.port.counter("proxy_gate_dropped_total"), 0);
    let _ = ClientboundSetTime {
        game_time: 0,
        day_time: 0,
        tick_day_time: true,
    };
}

/// Configuration, T0 and the handover, to `Human` (as the test above, with
/// its checks left to it). The frames the client got on the way.
fn to_human(r: &mut Harness) -> Vec<Box<[u8]>> {
    let mut all = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    all.extend(r.recv(|g| {
        names_game(g)
            .iter()
            .filter(|n| **n == "player_position")
            .count()
            == 2
    }));
    for _ in 0..2 {
        r.send_client(&ServerboundGamePacket::AcceptTeleportation(
            ServerboundAcceptTeleportation { id: 1 },
        ));
        r.tick();
    }
    all.extend(r.recv(|g| names_game(g).contains(&"system_chat")));
    assert_eq!(r.controller(), Controller::Human);
    all
}

/// What the server believes of the player's input, sprint and shift, from
/// every packet the bot link carried.
#[derive(Debug, Default, PartialEq)]
struct ServerView {
    input: ServerboundPlayerInput,
    sprinting: bool,
    shift: bool,
}

impl ServerView {
    fn apply(&mut self, packets: &[ServerboundGamePacket]) {
        use s_player_command::Action as A;
        for p in packets {
            match p {
                ServerboundGamePacket::PlayerInput(i) => self.input = i.clone(),
                ServerboundGamePacket::PlayerCommand(c) => match c.action {
                    A::StartSprinting => self.sprinting = true,
                    A::StopSprinting => self.sprinting = false,
                    A::PressShiftKey => self.shift = true,
                    A::ReleaseShiftKey => self.shift = false,
                    _ => {}
                },
                _ => {}
            }
        }
    }
}

/// What the bot's senders believe they last sent.
fn bot_view(r: &Harness) -> ServerView {
    let m = r.sim.component::<ClientMovementState>();
    ServerView {
        input: r
            .sim
            .get_component::<azalea_client::movement::LastSentInput>()
            .unwrap_or_default()
            .0,
        sprinting: m.was_sprinting,
        shift: m.was_shift_key_down,
    }
}

/// H-1's neutral input and stop sprinting once went to the server while the
/// bot's senders kept their old "last sent", and the human's sprint and shift
/// commands weren't mirrored: after a detach the bot didn't send what
/// differed from the server's view. The bot sneaks with
/// the sprint key down before the attach; the human starts sprinting by
/// command; after the detach the server's view, the bot's "last sent" and
/// the bot's own intent agree.
#[test]
fn after_detach_the_bots_sends_match_the_servers_view() {
    let _lock = init();
    let mut r = Harness::new();
    r.sim.with_component_mut::<ClientMovementState>(|m| {
        m.trying_to_crouch = true;
        m.trying_to_sprint = true;
    });
    let mut server = ServerView::default();
    for _ in 0..5 {
        r.tick();
    }
    server.apply(&r.server_recv(Duration::from_millis(50)));
    assert!(
        server.shift && server.input.shift && server.input.sprint,
        "{server:?}"
    );
    to_human(&mut r);
    server.apply(&r.server_recv(Duration::from_millis(100)));
    assert_eq!(
        server,
        ServerView::default(),
        "neutral at H-1: input, sprint and shift"
    );
    assert_eq!(bot_view(&r), server, "the bot's senders know it");
    r.send_client(&ServerboundGamePacket::PlayerCommand(
        ServerboundPlayerCommand {
            id: r.sim.minecraft_entity_id(),
            action: s_player_command::Action::StartSprinting,
            data: 0,
        },
    ));
    server.apply(&r.server_recv(Duration::from_millis(200)));
    assert!(server.sprinting, "forwarded");
    assert_eq!(bot_view(&r), server, "mirrored");
    r.client.shutdown(std::net::Shutdown::Both).unwrap();
    server.apply(&r.server_recv(Duration::from_millis(400)));
    assert_eq!(r.controller(), Controller::Bot);
    assert_eq!(bot_view(&r), server, "after the detach");
    let m = r.sim.component::<ClientMovementState>();
    let sprinting = r.sim.component::<azalea_entity::metadata::Sprinting>().0;
    assert_eq!(
        server.sprinting, sprinting,
        "the bot's sprint state reached the server"
    );
    assert_eq!(server.shift, m.trying_to_crouch, "sneaking again");
    assert!(
        server.input.shift && server.input.sprint,
        "the bot's keys again: {server:?}"
    );
}

/// A bot walking a path when a person takes it over: the pathfinder's goal,
/// path and walk key survived the handover (a stop sent then was dropped,
/// the bot being frozen), and after the detach the bot walked on to the old
/// goal. At the handover the pathfinder is stopped outright.
#[test]
fn the_handover_stops_the_bots_pathfinder() {
    use azalea::pathfinder::{ExecutingPath, Pathfinder, goals::BlockPosGoal};
    let _lock = init();
    let mut r = Harness::new();
    let goal = azalea_core::position::BlockPos::new(8, 70, 40);
    let mut p = Pathfinder::default();
    p.goal = Some(std::sync::Arc::new(BlockPosGoal(goal)));
    p.opts = Some(azalea::pathfinder::PathfinderOpts::new());
    let entity = r.sim.entity;
    r.sim.app.world_mut().entity_mut(entity).insert((
        p,
        ExecutingPath {
            path: Default::default(),
            queued_path: None,
            last_reached_node: azalea_core::position::BlockPos::new(8, 70, 8),
            ticks_since_last_node_reached: 0,
            is_path_partial: true,
        },
    ));
    r.sim.with_component_mut::<ClientMovementState>(|m| {
        m.move_direction = azalea::WalkDirection::Forward;
    });
    to_human(&mut r);
    let p = r.sim.component::<Pathfinder>();
    assert!(p.goal.is_none() && p.opts.is_none(), "the goal survived");
    assert!(!r.sim.has_component::<ExecutingPath>(), "the path survived");
    assert_eq!(
        r.sim.component::<ClientMovementState>().move_direction,
        azalea::WalkDirection::None,
        "the walk key is still down"
    );
    r.client.shutdown(std::net::Shutdown::Both).unwrap();
    let _ = r.server_recv(Duration::from_millis(400));
    assert_eq!(r.controller(), Controller::Bot);
    assert!(r.sim.component::<Pathfinder>().goal.is_none());
    assert_eq!(
        r.sim.component::<ClientMovementState>().move_direction,
        azalea::WalkDirection::None,
        "walking after the detach"
    );
}

/// A detach requested in the handover window (the client has its position,
/// the handover confirm not yet answered) is taken and carried out: the
/// client is disconnected, the bot owns again, the slot is free, and the
/// arm is gone with the attach.
#[test]
fn a_detach_in_the_handover_window_is_carried_out() {
    let _lock = init();
    let mut r = Harness::new();
    let _ = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    let _ = r.recv(|g| {
        names_game(g)
            .iter()
            .filter(|n| **n == "player_position")
            .count()
            == 2
    });
    assert_eq!(r.controller(), Controller::Handover);
    assert_eq!(
        r.port.attached().map(|a| a.phase),
        Some(AttachPhase::Handover),
        "attached through the handover"
    );
    assert!(r.port.arm_detach(None), "a client holds the slot");
    let _ = r.take_interventions_until_detach();
    assert_eq!(r.controller(), Controller::Bot);
    assert!(r.port.attached().is_none());
    assert_eq!(r.port.armed(), None);
    assert!(!r.port.arm_detach(None), "nobody attached now");
}

/// A panic in the proxy, then a panic inside
/// the detach that follows (after it took the attach, before the bot owns
/// again). The bot must get its hooks back (`Frozen`, the gate and the muted
/// replies off, `Controller::Bot`), the slot must be free, and both panics
/// must be the proxy's for the process panic hook (not charged to the bot).
#[test]
fn a_panic_inside_the_detach_gives_the_bot_its_hooks_back() {
    use std::sync::Mutex;
    static SEEN: Mutex<Vec<(String, bool)>> = Mutex::new(Vec::new());
    // the alerts are warnings
    let _lock = init_expecting_errors();
    let mut r = Harness::new();
    to_human(&mut r);
    assert!(r.sim.has_component::<azalea_entity::Frozen>());
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|info| {
        SEEN.lock().unwrap().push((
            info.payload()
                .downcast_ref::<&str>()
                .map_or_else(|| format!("{info}"), |s| s.to_string()),
            azalea_attach::plugin::in_proxy_scope(),
        ));
    }));
    let e = r.sim.entity;
    r.sim.app.world_mut().entity_mut(e).insert((
        azalea_attach::plugin::PanicInProxy,
        azalea_attach::plugin::PanicInDetach,
    ));
    r.tick();
    r.tick();
    std::panic::set_hook(prev);
    let seen = SEEN.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(
        seen.iter().all(|(_, proxy)| *proxy),
        "charged to the proxy: {seen:?}"
    );
    assert!(seen[1].0.contains("detach"), "{seen:?}");
    assert_eq!(r.controller(), Controller::Bot);
    assert!(!r.sim.has_component::<azalea_entity::Frozen>());
    assert!(!r.sim.has_component::<GameplayGate>());
    // the fallback's hooks off includes storage off: no switch left muted
    assert!(!r.sim.has_component::<AutoReplies>());
    assert!(
        !r.sim
            .has_component::<azalea_client::attach_hooks::ReplayStorage>()
    );
    assert!(!r.port.mirror_live(), "the mirror went with storage off");
    assert!(r.port.attached().is_none(), "the slot is free");
    assert_eq!(r.port.counter("proxy_panics_total"), 1);
    // the client's link went with the attach
    let t = Instant::now();
    let mut buf = [0u8; 4096];
    loop {
        match r.client.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                assert!(t.elapsed() < Duration::from_secs(3), "link still open");
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => break,
        }
    }
}

/// The owner abandoned the app (it stalled), so the port's generation the
/// proxy read at its first run is stale, and the next app's pilot was
/// admitted. The abandoned app runs again, its proxy panics
/// and the detach panics too: the fallback reads the port's attach, the next
/// app's by then. It must not free it (before: `release_if` without the
/// generation freed the next pilot's slot).
#[test]
fn a_panicking_detach_of_an_abandoned_app_leaves_the_next_attach() {
    let _lock = init_expecting_errors();
    let mut r = Harness::new();
    to_human(&mut r);
    assert_eq!(r.port.attached().map(|a| a.uuid), Some(PILOT));
    // the owner gives the app up: the port moves on and the attach is freed
    assert!(r.port.abandon());
    // the next app's pilot
    let next = Uuid::from_u128(0x78);
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let s = TcpStream::connect(l.local_addr().unwrap()).unwrap();
    r.port.admit(next, "next").unwrap().deliver(ClientLink {
        stream: s,
        codec: FrameCodec::new(FRAME_CAP),
        peer: l.local_addr().unwrap(),
        uuid: next,
        name: "next".into(),
    });
    // the abandoned app wakes; its proxy panics, then its detach
    let e = r.sim.entity;
    r.sim.app.world_mut().entity_mut(e).insert((
        azalea_attach::plugin::PanicInProxy,
        azalea_attach::plugin::PanicInDetach,
    ));
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    r.tick();
    r.tick();
    std::panic::set_hook(prev);
    assert_eq!(r.port.counter("proxy_panics_total"), 1, "the fallback ran");
    assert_eq!(
        r.port.attached().map(|a| a.uuid),
        Some(next),
        "the abandoned app's panic fallback freed the next app's attach"
    );
    assert!(r.port.link_waiting(), "the next app's link was dropped");
    // the bot got its hooks back all the same
    assert_eq!(r.controller(), Controller::Bot);
}

/// An attach-enabled bot keeps its own state, sign-type
/// block entities and tab sessions from connect, counted in its world.
#[test]
fn keep_markers_are_on_from_connect() {
    use azalea_client::attach_hooks::{KeepOwnState, KeepSignBlockEntities, KeepTabSessions};
    let _lock = init();
    let r = Harness::new();
    assert!(r.sim.has_component::<KeepOwnState>());
    assert!(r.sim.has_component::<KeepSignBlockEntities>());
    assert!(r.sim.has_component::<KeepTabSessions>());
    let w = r
        .sim
        .component::<azalea_client::local_player::WorldHolder>()
        .shared;
    assert_eq!(w.read().replay.sign_keepers, 1);
}

fn sig(n: u8) -> azalea_crypto::signing::MessageSignature {
    azalea_crypto::signing::MessageSignature { bytes: [n; 256] }
}

fn chat(
    signature: u8,
    last_seen: Vec<azalea_protocol::packets::game::c_player_chat::PackedMessageSignature>,
) -> ClientboundGamePacket {
    use azalea_protocol::packets::game::{
        ClientboundPlayerChat,
        c_player_chat::{
            ChatTypeBound, FilterMask, PackedLastSeenMessages, PackedSignedMessageBody,
        },
    };
    use azalea_registry::{DataRegistry, Holder, data::ChatKind};
    ClientboundPlayerChat {
        sender: Uuid::from_u128(7),
        index: 0,
        signature: Some(Box::new(sig(signature))),
        body: PackedSignedMessageBody {
            content: "hi".into(),
            timestamp: 0,
            salt: 0,
            last_seen: PackedLastSeenMessages { entries: last_seen },
        },
        unsigned_content: None,
        filter_mask: FilterMask::PassThrough,
        chat_type: ChatTypeBound {
            chat_type: Holder::Reference(ChatKind::new_raw(0)),
            name: "someone".into(),
            target_name: None,
        },
    }
    .into_variant()
}

/// The signature mirror is seeded at R0 from the
/// engine's cache, so a packed signature naming a message from before R0
/// expands toward the client as a mirror fed from connect would.
#[test]
fn the_mirror_seeded_at_r0_expands_signatures_from_before_it() {
    use azalea_protocol::packets::game::c_player_chat::PackedMessageSignature as Packed;
    let _lock = init_expecting_errors();
    // two signed messages before R0: 3 then 4 (4 at cache index 0, 3 at 1)
    let mut r = Harness::new_with(vec![chat(3, vec![]), chat(4, vec![])]);
    to_human(&mut r);
    // after R0: one naming both by id, one by full signature
    r.server_send(&[chat(5, vec![Packed::Id(0), Packed::Id(1)])]);
    let got = r.recv(|g| names_game(g).contains(&"player_chat"));
    let c = got
        .iter()
        .find_map(|f| match decode::<ClientboundGamePacket>(f) {
            Ok(ClientboundGamePacket::PlayerChat(c)) => Some(c),
            _ => None,
        })
        .expect("the chat reached the client");
    let full: Vec<_> = c
        .body
        .last_seen
        .entries
        .iter()
        .map(|e| match e {
            Packed::Signature(s) => s.bytes[0],
            Packed::Id(i) => panic!("id {i} not expanded"),
        })
        .collect();
    assert_eq!(full, [4, 3], "expanded from the messages before R0");
}

/// Before R0 nothing lazy is on the bot;
/// R0 turns replay storage, the tap and the reply hooks on and counts the
/// storage client in the world at once.
#[test]
fn lazy_storage_starts_at_r0() {
    use azalea_client::attach_hooks::{InboundFrameTap, ReplayStorage, WrittenGamePackets};
    let _lock = init();
    let mut r = Harness::new();
    // the link was handed over but no proxy run took it yet: before R0
    assert!(!r.sim.has_component::<ReplayStorage>());
    assert!(!r.sim.has_component::<InboundFrameTap>());
    assert!(!r.sim.has_component::<WrittenGamePackets>());
    assert!(!r.sim.has_component::<AutoReplies>());
    r.tick();
    assert!(r.port.attached().is_some());
    assert!(r.sim.has_component::<ReplayStorage>());
    assert!(r.sim.has_component::<InboundFrameTap>());
    assert!(r.sim.has_component::<WrittenGamePackets>());
    assert!(r.sim.has_component::<AutoReplies>());
    let w = r
        .sim
        .component::<azalea_client::local_player::WorldHolder>()
        .shared;
    assert_eq!(w.read().replay.storage_clients, 1);
}

/// The signature mirror is lazy: absent before R0, seeded at R0, dropped at
/// storage off.
#[test]
fn the_signature_mirror_lives_from_r0_to_storage_off() {
    let _lock = init();
    let mut r = Harness::new();
    assert!(!r.port.mirror_live(), "no mirror before R0");
    r.tick();
    assert!(r.port.attached().is_some());
    assert!(r.port.mirror_live(), "seeded at R0");
    r.port.arm_detach(None);
    r.tick();
    r.tick();
    assert!(r.port.attached().is_none());
    assert!(!r.port.mirror_live(), "dropped at storage off");
}

/// A panic at R0, after the link was taken and
/// before the attach exists, leaves no lazy component on and no storage
/// counted, and frees the slot (no attach stuck in the port).
#[test]
fn a_panic_at_r0_before_the_attach_leaves_storage_off_and_the_slot_free() {
    use azalea_client::attach_hooks::{InboundFrameTap, ReplayStorage, WrittenGamePackets};
    let _lock = init_expecting_errors();
    let mut r = Harness::new();
    let e = r.sim.entity;
    r.sim
        .app
        .world_mut()
        .entity_mut(e)
        .insert(azalea_attach::plugin::PanicAtR0);
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    r.tick();
    r.tick();
    std::panic::set_hook(prev);
    assert_eq!(r.port.counter("proxy_panics_total"), 1);
    assert!(!r.sim.has_component::<ReplayStorage>());
    assert!(!r.sim.has_component::<InboundFrameTap>());
    assert!(!r.sim.has_component::<WrittenGamePackets>());
    assert!(!r.sim.has_component::<AutoReplies>());
    let w = r
        .sim
        .component::<azalea_client::local_player::WorldHolder>()
        .shared;
    assert_eq!(w.read().replay.storage_clients, 0);
    assert!(!r.port.mirror_live());
    assert!(r.port.attached().is_none(), "the slot is free");
    assert_eq!(r.controller(), Controller::Bot);
}

/// The bot's profile is published when the tab
/// list or the profile changes, not compared every `Update`.
#[test]
fn the_profile_is_published_on_change_only() {
    let _lock = init();
    let mut r = Harness::new();
    r.port.set_profile(None);
    for _ in 0..3 {
        r.tick();
    }
    assert!(
        r.port.status().profile.is_none(),
        "not written again without a change"
    );
    let own = r
        .sim
        .component::<azalea_client::player::GameProfileComponent>()
        .0
        .clone();
    let mut profile = own.clone();
    Arc::make_mut(&mut profile.properties).map.insert(
        "textures".into(),
        azalea_auth::game_profile::ProfilePropertyValue {
            value: "v".into(),
            signature: None,
        },
    );
    let p2 = profile.clone();
    r.sim
        .with_component_mut::<azalea_client::local_player::TabList>(move |t| {
            t.insert(
                p2.uuid,
                azalea_client::player::PlayerInfo {
                    profile: p2.clone(),
                    uuid: p2.uuid,
                    gamemode: Default::default(),
                    latency: 0,
                    display_name: None,
                },
            );
        });
    r.tick();
    assert_eq!(
        r.port.status().profile,
        Some(profile),
        "the own tab entry's profile"
    );
}

fn commands() -> ClientboundGamePacket {
    use azalea_protocol::packets::game::c_commands::{
        BrigadierNodeStub, ClientboundCommands, NodeType,
    };
    ClientboundCommands {
        entries: vec![BrigadierNodeStub {
            is_executable: false,
            children: vec![],
            redirect_node: None,
            node_type: NodeType::Root,
        }],
        root_index: 0,
    }
    .into_variant()
}

/// The engine's `CommandTree` outlives a
/// `Login` (a transfer to another backend); the replay sends only a tree
/// received after the bot's latest `Login`.
#[test]
fn the_command_tree_is_replayed_only_after_the_latest_login() {
    let _lock = init();
    // a tree, then a new Login without one: no commands in the replay
    let mut r = Harness::new_with(vec![commands(), default_login_packet().into_variant()]);
    let _ = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    let play = r.recv(|g| names_game(g).contains(&"set_chunk_cache_center"));
    assert!(
        !names_game(&play).contains(&"commands"),
        "{:?}",
        names_game(&play)
    );
    // a tree after the Login: replayed
    let mut r = Harness::new_with(vec![default_login_packet().into_variant(), commands()]);
    let _ = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    let play = r.recv(|g| names_game(g).contains(&"set_chunk_cache_center"));
    assert!(
        names_game(&play).contains(&"commands"),
        "{:?}",
        names_game(&play)
    );
}

/// With nobody attached, a teleport and a
/// `Respawn` move the stream marks through `Proxy::run`'s wiring; the
/// replay then names the latest teleport id and its epoch matches the
/// stream (the chunk stage reads the world and the handover comes).
#[test]
fn stream_marks_reach_the_replay_through_the_run() {
    use azalea_protocol::packets::game::ClientboundRespawn;
    let _lock = init();
    let respawn = ClientboundRespawn {
        common: default_login_packet().common,
        data_to_keep: 0,
    };
    let mut r = Harness::new_with(vec![
        ClientboundPlayerPosition {
            id: 5,
            change: PositionMoveRotation {
                pos: azalea_core::position::Vec3::new(8.5, 70., 8.5),
                delta: azalea_core::position::Vec3::ZERO,
                look_direction: Default::default(),
            },
            relative: RelativeMovements::all_absolute(),
        }
        .into_variant(),
        respawn.into_variant(),
        ClientboundSetChunkCacheCenter { x: 0, z: 0 }.into_variant(),
        make_basic_empty_chunk(azalea_core::position::ChunkPos::new(0, 0), 24).into_variant(),
    ]);
    let _ = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    let play = r.recv(|g| {
        names_game(g)
            .iter()
            .filter(|n| **n == "player_position")
            .count()
            == 2
    });
    let n = names_game(&play);
    assert!(
        n.contains(&"level_chunk_with_light"),
        "the chunk stage read the world: {n:?}"
    );
    let first = play
        .iter()
        .find_map(|f| match decode::<ClientboundGamePacket>(f) {
            Ok(ClientboundGamePacket::PlayerPosition(p)) => Some(p.id),
            _ => None,
        })
        .unwrap();
    assert_eq!(first, 5, "the latest teleport id");
    assert_eq!(
        r.port.attached().unwrap().phase,
        AttachPhase::Handover,
        "the epoch matched"
    );
}

/// Frames the bot wrote to the server, raw, read for `wait`.
fn server_frames(r: &mut Harness, wait: Duration) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let t0 = Instant::now();
    while t0.elapsed() < wait {
        r.tick();
        out.extend(r.server_read().0);
    }
    out
}

/// The view distances of the game-state `ClientInformation`s in `frames`.
fn game_views(frames: &[Vec<u8>]) -> Vec<u8> {
    frames
        .iter()
        .filter_map(|f| match decode::<ServerboundGamePacket>(f) {
            Ok(ServerboundGamePacket::ClientInformation(c)) => {
                Some(c.client_information.view_distance)
            }
            _ => None,
        })
        .collect()
}

fn forget(x: i32, z: i32) -> ClientboundGamePacket {
    azalea_protocol::packets::game::ClientboundForgetLevelChunk {
        pos: azalea_core::position::ChunkPos::new(x, z),
    }
    .into_variant()
}

fn chunk(x: i32, z: i32) -> ClientboundGamePacket {
    make_basic_empty_chunk(azalea_core::position::ChunkPos::new(x, z), 24).into_variant()
}

fn every_attach_refreshes(c: &mut AttachConfig) {
    c.refresh_min_interval = 0;
    c.refresh_max_per_10min = 1000;
}

/// The refresh on the simulated bot: R0, then L (view 2)
/// on the bot link, the server forgets, R (the bot's own view distance), the
/// server resends, the refresh is done, and only then the configuration
/// replay; the tap is empty after each `Refresh` run, the `ClientInformation`
/// component never changes, the result is counted and recorded.
#[test]
fn the_refresh_runs_before_the_configuration_replay() {
    let _lock = init();
    let mut r = Harness::with_config(vec![], every_attach_refreshes);
    let ci0 = r.sim.component::<azalea_client::ClientInformation>();
    let mut views = game_views(&server_frames(&mut r, Duration::from_millis(20)));
    r.tick();
    assert_eq!(r.port.attached().unwrap().phase, AttachPhase::Refresh);
    assert!(
        r.sim
            .has_component::<azalea_client::attach_hooks::ReplayStorage>(),
        "R0 before L"
    );
    // L within the random start (at most 500 ms)
    let t = Instant::now();
    while views.is_empty() && t.elapsed() < Duration::from_secs(2) {
        views = game_views(&server_frames(&mut r, Duration::from_millis(50)));
    }
    assert_eq!(views, [2], "L");
    assert!(r.sim.has_component::<azalea_attach::plugin::ViewRefresh>());
    // nothing reached the client yet: it waits in the hold
    let early = r.recv(|g| !g.is_empty());
    assert!(early.is_empty(), "no replay before the refresh ended");
    // the server forgets both chunks (the count is under 81 at once: R)
    r.server_send(&[forget(0, 0), forget(1, 0)]);
    let views = game_views(&server_frames(&mut r, Duration::from_millis(200)));
    assert_eq!(views, [ci0.view_distance], "R, the bot's own view distance");
    let e = r.sim.entity;
    let tap = |r: &mut Harness| {
        let mut t = r
            .sim
            .app
            .world_mut()
            .get_mut::<azalea_client::attach_hooks::InboundFrameTap>(e)
            .unwrap();
        (t.next_index(), t.take().len())
    };
    let (seen, left) = tap(&mut r);
    assert!(
        seen >= 2 && left == 0,
        "the tap drained every Refresh run ({seen}, {left})"
    );
    assert_eq!(r.port.attached().unwrap().phase, AttachPhase::Refresh);
    // the restore: both chunks again
    r.server_send(&[chunk(0, 0), chunk(1, 0)]);
    let cfg = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    assert!(
        !cfg.is_empty(),
        "the configuration replay after the refresh"
    );
    assert_eq!(r.port.counter("proxy_refresh_total{done}"), 1);
    assert_eq!(r.port.attached().unwrap().refresh.as_deref(), Some("Done"));
    assert!(!r.sim.has_component::<azalea_attach::plugin::ViewRefresh>());
    assert_eq!(
        r.sim.component::<azalea_client::ClientInformation>(),
        ci0,
        "the component never changes"
    );
    // the replay's chunks come from storage: both were resent after R0
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    let _ = r.recv(|g| {
        names_game(g)
            .iter()
            .filter(|n| **n == "player_position")
            .count()
            == 2
    });
    assert_eq!(r.port.counter("proxy_degraded_chunks_total"), 0);
    // nothing more on the bot link
    assert!(game_views(&server_frames(&mut r, Duration::from_millis(100))).is_empty());
}

/// An armed detach at phase `Refresh`, between L and R: R is written once,
/// in game state, then storage off; the slot is freed.
#[test]
fn a_detach_in_the_low_phase_writes_r_once() {
    let _lock = init();
    let mut r = Harness::with_config(vec![], every_attach_refreshes);
    let ci0 = r.sim.component::<azalea_client::ClientInformation>();
    r.tick();
    let mut views = Vec::new();
    let t = Instant::now();
    while views.is_empty() && t.elapsed() < Duration::from_secs(2) {
        views = game_views(&server_frames(&mut r, Duration::from_millis(50)));
    }
    assert_eq!(views, [2]);
    r.port.arm_detach(Some(AttachPhase::Refresh));
    let views = game_views(&server_frames(&mut r, Duration::from_millis(300)));
    assert_eq!(views, [ci0.view_distance], "R once, in play");
    assert!(r.port.attached().is_none());
    assert!(
        !r.sim
            .has_component::<azalea_client::attach_hooks::ReplayStorage>()
    );
    assert!(!r.sim.has_component::<azalea_attach::plugin::ViewRefresh>());
    assert!(
        game_views(&server_frames(&mut r, Duration::from_millis(200))).is_empty(),
        "only once"
    );
    assert_eq!(r.sim.component::<azalea_client::ClientInformation>(), ci0);
    // the aborted refresh is counted, with its low time
    assert_eq!(r.port.counter("proxy_refresh_total{aborted}"), 1);
    assert!(
        r.port
            .counters()
            .contains_key("proxy_refresh_ms_total{low}")
    );
}

/// A bot whose radius is no more than L + 1 (the server sends L's chunks
/// anyway): `minimal`, no L, the degraded replay at once, the notice after
/// the handover names the skip.
#[test]
fn a_minimal_refresh_sends_no_l_and_tells_the_client() {
    let _lock = init();
    let mut r = Harness::with_config(
        vec![
            azalea_protocol::packets::game::ClientboundSetChunkCacheRadius { radius: 3 }
                .into_variant(),
        ],
        every_attach_refreshes,
    );
    r.tick();
    to_human(&mut r);
    assert_eq!(r.port.counter("proxy_refresh_skipped_total{minimal}"), 1);
    assert!(
        game_views(&server_frames(&mut r, Duration::from_millis(100))).is_empty(),
        "no L"
    );
    assert_eq!(
        r.port.attached().unwrap().refresh.as_deref(),
        Some("Skipped(minimal)")
    );
    // the two chunks were never resent: degraded (no block entities to lack)
    assert_eq!(r.port.counter("proxy_degraded_chunks_total"), 2);
}

/// A `StartConfiguration` (a transfer) in the low phase: R goes out at once
/// in configuration state; the refresh ends as `fresh_join`; the client
/// stays in the hold through the new configuration phase (an incomplete
/// login set never reaches it), and the replay after the new `Login` sends
/// the new phase's frames.
#[test]
fn a_transfer_in_the_low_phase_writes_r_in_configuration() {
    use azalea_protocol::packets::game::ClientboundStartConfiguration;
    let _lock = init();
    let mut r = Harness::with_config(vec![], every_attach_refreshes);
    let ci0 = r.sim.component::<azalea_client::ClientInformation>();
    r.tick();
    let mut views = Vec::new();
    let t = Instant::now();
    while views.is_empty() && t.elapsed() < Duration::from_secs(2) {
        views = game_views(&server_frames(&mut r, Duration::from_millis(50)));
    }
    assert_eq!(views, [2]);
    r.server_send(&[ClientboundStartConfiguration.into_variant()]);
    let frames = server_frames(&mut r, Duration::from_millis(200));
    let config_views: Vec<u8> = frames
        .iter()
        .filter_map(|f| match decode::<ServerboundConfigPacket>(f) {
            Ok(ServerboundConfigPacket::ClientInformation(c)) => Some(c.information.view_distance),
            _ => None,
        })
        .collect();
    assert_eq!(
        config_views,
        [ci0.view_distance],
        "R in configuration state: {frames:?}"
    );
    assert_eq!(r.port.counter("proxy_refresh_skipped_total{fresh_join}"), 1);
    // the new phase: a first frame, nothing to the client yet
    let mut other = registry_data();
    other.registry_id = azalea_registry::identifier::Identifier::new("minecraft:worldgen/biome");
    let send_cfg = |r: &mut Harness, p: ClientboundConfigPacket| {
        let raw = serialize_packet(&p).unwrap();
        r.sim.rt.block_on(async {
            r.server
                .write_all(&encode_to_network_packet(&raw, None, &mut None).unwrap())
                .await
                .unwrap();
            r.server.flush().await.unwrap();
        });
    };
    send_cfg(
        &mut r,
        ClientboundConfigPacket::RegistryData(registry_data()),
    );
    send_cfg(&mut r, ClientboundConfigPacket::RegistryData(other));
    let held = r.recv(|g| !g.is_empty());
    assert!(
        held.is_empty(),
        "the hold: no frame of an incomplete login set"
    );
    send_cfg(
        &mut r,
        ClientboundConfigPacket::FinishConfiguration(ClientboundFinishConfiguration),
    );
    let _ = server_frames(&mut r, Duration::from_millis(50));
    r.server_send(&[default_login_packet().into_variant(), chunk(0, 0)]);
    let cfg = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    let names: Vec<_> = cfg
        .iter()
        .map(|f| match decode::<ClientboundConfigPacket>(f).unwrap() {
            ClientboundConfigPacket::RegistryData(d) => d.registry_id.to_string(),
            p => p.name().to_owned(),
        })
        .collect();
    assert_eq!(
        names,
        [
            "minecraft:dimension_type",
            "minecraft:worldgen/biome",
            "finish_configuration"
        ],
        "the new phase's set"
    );
}

/// The refresh's caps shortened for a test (the restore check's resend and
/// alert at 1 s and 2 s, the restore cap at 1.5 s).
fn short_times(r: &mut Harness) {
    let e = r.sim.entity;
    r.sim
        .app
        .world_mut()
        .entity_mut(e)
        .insert(azalea_attach::plugin::RefreshTimes(
            azalea_attach::refresh::Times {
                restore_cap: Duration::from_millis(1500),
                resend_after: Duration::from_secs(1),
                alert_after: Duration::from_secs(2),
                ..Default::default()
            },
        ));
}

fn radius(r: u32) -> ClientboundGamePacket {
    azalea_protocol::packets::game::ClientboundSetChunkCacheRadius { radius: r }.into_variant()
}

/// Wait for L on the bot link (at most 2 s).
fn wait_l(r: &mut Harness) {
    let mut views = Vec::new();
    let t = Instant::now();
    while views.is_empty() && t.elapsed() < Duration::from_secs(2) {
        views = game_views(&server_frames(r, Duration::from_millis(50)));
    }
    assert_eq!(views, [2], "L");
}

/// In play: Paper answers L with `SetChunkCacheRadius 3`
/// and forgets, then never restores (R lost or ignored). The restore check
/// must stay armed on the pre-L radius, not the live one: R again at the
/// resend, then `refresh_restore_unconfirmed`.
#[test]
fn the_restore_check_stays_armed_when_paper_lowered_the_radius() {
    let _lock = init_expecting_errors();
    let mut r = Harness::with_config(vec![], every_attach_refreshes);
    short_times(&mut r);
    let own = r
        .sim
        .component::<azalea_client::ClientInformation>()
        .view_distance;
    r.tick();
    wait_l(&mut r);
    r.server_send(&[radius(3), forget(0, 0), forget(1, 0)]);
    let views = game_views(&server_frames(&mut r, Duration::from_millis(3500)));
    assert_eq!(views, [own, own], "R, then R again at the resend");
    let alerts = r.port.take_alerts();
    assert!(
        alerts
            .iter()
            .any(|a| a.contains("refresh_restore_unconfirmed")),
        "{alerts:?}"
    );
    assert_eq!(r.port.counter("proxy_refresh_r_resent_total"), 1);
}

/// Through a transfer: `SetChunkCacheRadius 3`, then
/// a `StartConfiguration` in the low phase: R in configuration state, the
/// check stays armed (no world, so nothing confirms it), R again in
/// configuration at the resend, then the alert.
#[test]
fn the_restore_check_stays_armed_through_a_transfer_after_a_low_radius() {
    use azalea_protocol::packets::game::ClientboundStartConfiguration;
    let _lock = init_expecting_errors();
    let mut r = Harness::with_config(vec![], every_attach_refreshes);
    short_times(&mut r);
    let own = r
        .sim
        .component::<azalea_client::ClientInformation>()
        .view_distance;
    r.tick();
    wait_l(&mut r);
    r.server_send(&[radius(3), ClientboundStartConfiguration.into_variant()]);
    let frames = server_frames(&mut r, Duration::from_millis(3500));
    let config_views: Vec<u8> = frames
        .iter()
        .filter_map(|f| match decode::<ServerboundConfigPacket>(f) {
            Ok(ServerboundConfigPacket::ClientInformation(c)) => Some(c.information.view_distance),
            _ => None,
        })
        .collect();
    assert_eq!(
        config_views,
        [own, own],
        "R in configuration, then again at the resend"
    );
    let alerts = r.port.take_alerts();
    assert!(
        alerts
            .iter()
            .any(|a| a.contains("refresh_restore_unconfirmed")),
        "{alerts:?}"
    );
}

/// Frames the bot wrote, raw, for `wait`, tolerating a closed socket.
fn server_frames_until_closed(r: &mut Harness, wait: Duration) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let t0 = Instant::now();
    while t0.elapsed() < wait {
        r.tick();
        let (frames, closed) = r.server_read();
        out.extend(frames);
        if closed {
            break;
        }
    }
    out
}

fn times(r: &mut Harness, t: azalea_attach::refresh::Times) {
    let e = r.sim.entity;
    r.sim
        .app
        .world_mut()
        .entity_mut(e)
        .insert(azalea_attach::plugin::RefreshTimes(t));
}

/// After an `Incomplete` T0 the replayed chunk
/// cache radius is the one from before L (Paper's 3 still live at T0).
#[test]
fn the_replay_sends_the_pre_l_radius_after_an_incomplete_refresh() {
    let _lock = init_expecting_errors();
    let mut r = Harness::with_config(vec![], every_attach_refreshes);
    short_times(&mut r);
    r.tick();
    wait_l(&mut r);
    r.server_send(&[radius(3), forget(0, 0), forget(1, 0)]);
    let _ = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    assert_eq!(r.port.counter("proxy_refresh_total{incomplete}"), 1);
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    let play = r.recv(|g| names_game(g).contains(&"set_chunk_cache_center"));
    let radii: Vec<u32> = play
        .iter()
        .filter_map(|f| match decode::<ClientboundGamePacket>(f) {
            Ok(ClientboundGamePacket::SetChunkCacheRadius(c)) => Some(c.radius),
            _ => None,
        })
        .collect();
    assert_eq!(radii, [8], "the radius recorded at R0, not Paper's 3");
}

/// A panic in the low phase writes R once, in play, and the
/// restore check stays armed (R again at the resend).
#[test]
fn a_panic_in_the_low_phase_writes_r_once() {
    let _lock = init_expecting_errors();
    let mut r = Harness::with_config(vec![], every_attach_refreshes);
    short_times(&mut r);
    let own = r
        .sim
        .component::<azalea_client::ClientInformation>()
        .view_distance;
    r.tick();
    wait_l(&mut r);
    let e = r.sim.entity;
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    r.sim
        .app
        .world_mut()
        .entity_mut(e)
        .insert(azalea_attach::plugin::PanicInProxy);
    let first = game_views(&server_frames(&mut r, Duration::from_millis(500)));
    std::panic::set_hook(prev);
    assert_eq!(first, [own], "R once, in play");
    assert!(r.port.attached().is_none());
    let later = game_views(&server_frames(&mut r, Duration::from_millis(1200)));
    assert_eq!(later, [own], "the check armed: R again at the resend");
}

/// The client goes in the low phase: R once.
#[test]
fn the_client_leaving_in_the_low_phase_writes_r_once() {
    let _lock = init();
    let mut r = Harness::with_config(vec![], every_attach_refreshes);
    let own = r
        .sim
        .component::<azalea_client::ClientInformation>()
        .view_distance;
    r.tick();
    wait_l(&mut r);
    r.client.shutdown(std::net::Shutdown::Both).unwrap();
    let views = game_views(&server_frames(&mut r, Duration::from_millis(500)));
    assert_eq!(views, [own]);
    assert!(r.port.attached().is_none());
}

/// A `Respawn` in the low phase: R in play right after it, the
/// refresh `fresh_join`, the check armed (the world's two chunks don't
/// confirm R: again at the resend).
#[test]
fn a_respawn_in_the_low_phase_writes_r_in_play() {
    use azalea_protocol::packets::game::ClientboundRespawn;
    let _lock = init_expecting_errors();
    let mut r = Harness::with_config(vec![], every_attach_refreshes);
    short_times(&mut r);
    let own = r
        .sim
        .component::<azalea_client::ClientInformation>()
        .view_distance;
    r.tick();
    wait_l(&mut r);
    r.server_send(&[ClientboundRespawn {
        common: default_login_packet().common,
        data_to_keep: 0,
    }
    .into_variant()]);
    let first = game_views(&server_frames(&mut r, Duration::from_millis(500)));
    assert_eq!(first, [own], "R in play after the Respawn");
    assert_eq!(r.port.counter("proxy_refresh_skipped_total{fresh_join}"), 1);
    let later = game_views(&server_frames(&mut r, Duration::from_millis(1200)));
    assert_eq!(later, [own], "the check armed through the world change");
}

/// The session ends in the low phase: nothing written (the next
/// session's login sends the component's real value).
#[test]
fn a_session_end_in_the_low_phase_writes_nothing() {
    let _lock = init_expecting_errors();
    let mut r = Harness::with_config(vec![], every_attach_refreshes);
    r.tick();
    wait_l(&mut r);
    r.server_send(&[azalea_protocol::packets::game::ClientboundDisconnect {
        reason: "bye".into(),
    }
    .into_variant()]);
    let frames = server_frames_until_closed(&mut r, Duration::from_millis(500));
    assert!(
        game_views(&frames).is_empty(),
        "no R after the session ended"
    );
    assert!(r.port.attached().is_none());
}

/// The bot disconnects and reconnects in the same app (a new entity): the
/// proxy serves the next session, an attach gets its replay.
#[test]
fn a_client_can_attach_after_the_bot_reconnected() {
    let _lock = init_expecting_errors();
    let mut r = Harness::new();
    r.recv(|g| !g.is_empty());
    assert!(r.port.attached().is_some());
    r.server_send(&[azalea_protocol::packets::game::ClientboundDisconnect {
        reason: "bye".into(),
    }
    .into_variant()]);
    let frames = server_frames_until_closed(&mut r, Duration::from_millis(500));
    drop(frames);
    assert!(r.port.attached().is_none());
    // the host reconnects the bot: a new entity, a new configuration and login
    r.sim.reset(ConnectionProtocol::Configuration);
    r.sim.receive_packet(registry_data());
    r.sim.receive_packet(ClientboundFinishConfiguration);
    r.sim.tick();
    r.server = r.sim.connect_socket();
    let login: Vec<ClientboundGamePacket> = vec![default_login_packet().into_variant()];
    r.server_send(&login);
    for _ in 0..10 {
        r.tick();
    }
    r.reattach();
    let cfg = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    assert!(!cfg.is_empty(), "no replay after the reconnect");
    assert!(r.port.attached().is_some());
}

/// The process's refresh slot held by another bot: the attach
/// waits, then at the busy cap skips as `busy` and goes on (the
/// configuration replay comes); no L.
#[test]
fn the_busy_cap_skips_the_refresh() {
    let _lock = init();
    let mut r = Harness::with_config(vec![], every_attach_refreshes);
    times(
        &mut r,
        azalea_attach::refresh::Times {
            busy_cap: Duration::from_millis(800),
            ..Default::default()
        },
    );
    let slot = r.port.process_refresh().clone();
    let held = slot.try_hold().expect("the slot");
    r.tick();
    let cfg = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    drop(held);
    assert!(!cfg.is_empty());
    assert_eq!(r.port.counter("proxy_refresh_skipped_total{busy}"), 1);
    assert!(
        game_views(&server_frames(&mut r, Duration::from_millis(100))).is_empty(),
        "no L"
    );
}

/// The hold cap firing while the refresh waits (here for the
/// process slot): the attach ends with the refresh's own text; no L, nothing
/// to write.
#[test]
fn the_hold_cap_during_the_refresh_ends_the_attach() {
    let _lock = init();
    let mut r = Harness::with_config(vec![], every_attach_refreshes);
    times(
        &mut r,
        azalea_attach::refresh::Times {
            hold_cap: Duration::from_millis(800),
            ..Default::default()
        },
    );
    let slot = r.port.process_refresh().clone();
    let held = slot.try_hold().expect("the slot");
    r.tick();
    let got = r.recv(|g| {
        g.iter().any(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::Disconnect(_))
            )
        })
    });
    drop(held);
    let text = got
        .iter()
        .find_map(|f| match decode::<ClientboundConfigPacket>(f) {
            Ok(ClientboundConfigPacket::Disconnect(d)) => Some(d.reason.to_string()),
            _ => None,
        })
        .expect("a disconnect");
    assert!(
        text.contains("world refresh"),
        "the refresh's text, not the bot-not-in-play one: {text}"
    );
    assert!(r.port.attached().is_none());
    assert!(
        game_views(&server_frames(&mut r, Duration::from_millis(100))).is_empty(),
        "no L, no R"
    );
}

/// The bot's own view distance 2 caps r_srv
/// at 3 against a server radius of 8: `minimal`, no L.
#[test]
fn a_bot_at_view_distance_2_is_minimal() {
    let _lock = init();
    let mut r = Harness::with_config(vec![], every_attach_refreshes);
    r.sim
        .with_component_mut::<azalea_client::ClientInformation>(|c| c.view_distance = 2);
    r.tick();
    let _ = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    assert_eq!(r.port.counter("proxy_refresh_skipped_total{minimal}"), 1);
    assert!(
        game_views(&server_frames(&mut r, Duration::from_millis(100)))
            .iter()
            .all(|v| *v != 2),
        "no L"
    );
}

/// A transfer (`StartConfiguration`) while the refresh
/// waits for the process slot ends it as `fresh_join`; when the slot frees,
/// no L goes into the new backend's configuration phase.
#[test]
fn a_transfer_while_waiting_for_the_slot_sends_no_l() {
    use azalea_protocol::packets::game::ClientboundStartConfiguration;
    let _lock = init();
    let mut r = Harness::with_config(vec![], every_attach_refreshes);
    let slot = r.port.process_refresh().clone();
    let held = slot.try_hold().expect("the slot");
    r.tick();
    let _ = server_frames(&mut r, Duration::from_millis(100));
    r.server_send(&[ClientboundStartConfiguration.into_variant()]);
    let _ = server_frames(&mut r, Duration::from_millis(200));
    drop(held);
    let frames = server_frames(&mut r, Duration::from_millis(800));
    let config_l = frames
        .iter()
        .filter(|f| matches!(decode::<ServerboundConfigPacket>(f), Ok(ServerboundConfigPacket::ClientInformation(c)) if c.information.view_distance == 2))
        .count();
    assert_eq!(config_l, 0, "no L into the new configuration phase");
    assert!(game_views(&frames).iter().all(|v| *v != 2));
    assert_eq!(r.port.counter("proxy_refresh_skipped_total{fresh_join}"), 1);
}

/// In play without a complete login set (the fault
/// `ForgetLoginSet` drops the shadow's, as if the proxy never saw a
/// configuration phase), the attach is refused before the refresh: no
/// L, the refusal text, the counter.
#[test]
fn an_incomplete_login_set_is_refused_before_the_refresh() {
    let _lock = init();
    let mut r = Harness::with_config(vec![], every_attach_refreshes);
    let e = r.sim.entity;
    r.sim
        .app
        .world_mut()
        .entity_mut(e)
        .insert(azalea_attach::plugin::ForgetLoginSet);
    r.tick();
    let got = r.recv(|g| {
        g.iter().any(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::Disconnect(_))
            )
        })
    });
    let text = got
        .iter()
        .find_map(|f| match decode::<ClientboundConfigPacket>(f) {
            Ok(ClientboundConfigPacket::Disconnect(d)) => Some(d.reason.to_string()),
            _ => None,
        })
        .unwrap_or_else(|| {
            panic!(
                "refused: {:?} attached {:?} frames {}",
                r.port.counters(),
                r.port.attached(),
                got.len()
            )
        });
    assert!(text.contains("login data is incomplete"), "{text}");
    assert_eq!(r.port.counter("proxy_login_set_incomplete_total"), 1);
    let views = game_views(&server_frames(&mut r, Duration::from_millis(300)));
    assert!(
        views.iter().all(|v| *v != 2),
        "no L before the refusal: {views:?}"
    );
    assert!(
        r.port
            .counters()
            .keys()
            .all(|k| !k.starts_with("proxy_refresh_total")),
        "no refresh"
    );
}

/// A detach in the low phase after Paper answered L
/// with radius 3, then an immediate re-attach: its decision reads the radius
/// from before L (8), not Paper's 3, so it refreshes again (no false
/// `minimal`; the replayed radius after an `Incomplete` T0 is the
/// `the_replay_sends_the_pre_l_radius_after_an_incomplete_refresh` case).
#[test]
fn a_re_attach_after_a_low_phase_reads_the_radius_from_before_l() {
    let _lock = init_expecting_errors();
    let mut r = Harness::with_config(vec![], every_attach_refreshes);
    let own = r
        .sim
        .component::<azalea_client::ClientInformation>()
        .view_distance;
    r.tick();
    wait_l(&mut r);
    r.server_send(&[radius(3)]);
    let _ = server_frames(&mut r, Duration::from_millis(50));
    r.port.arm_detach(None);
    let views = game_views(&server_frames(&mut r, Duration::from_millis(200)));
    assert_eq!(views, [own], "R at the detach");
    assert!(r.port.attached().is_none());
    // the re-attach while the restore check is armed (Paper's 3 still live)
    r.reattach();
    r.tick();
    wait_l(&mut r);
    assert_eq!(
        r.port.counter("proxy_refresh_skipped_total{minimal}"),
        0,
        "no false minimal"
    );
    assert_eq!(r.port.counter("proxy_refresh_total{aborted}"), 1);
}

/// A pilot that reads steadily, but slower than the server
/// streams, keeps more than `HANDOVER_QUEUE` unsent toward it once the
/// replay is done; no stall cap fires (its reads make progress), the queue
/// cap is far off, and the handover never comes. The no-stall rule: the
/// wait ends, and reaches the owner (a detach, its intervention),
/// within 30 s. Production timings, so this runs about 20 s.
#[test]
fn a_pilot_reading_slower_than_the_server_streams_is_detached_within_30_s() {
    use azalea_protocol::packets::game::{ClientboundCustomPayload, ServerboundKeepAlive};
    let _lock = init();
    // 8 KiB kernel buffers each way
    let mut r = Harness::with_small_buffers(Vec::new(), 8 << 10);
    let _ = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    // the chunk stage holds 2 s from T0, so the live queue fills before the
    // replay is done (it is otherwise over in milliseconds, before any
    // backlog could build)
    let e = r.sim.entity;
    r.sim
        .app
        .world_mut()
        .entity_mut(e)
        .insert(azalea_attach::plugin::HoldReplay::new(Duration::from_secs(
            2,
        )));
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    // T0 (the snapshot drops what the live queue held before it)
    let t = Instant::now();
    while r
        .port
        .attached()
        .is_some_and(|a| a.phase == AttachPhase::Config)
        && t.elapsed() < Duration::from_secs(3)
    {
        r.tick();
    }
    // the server sends 600 KB at once (inside the hold), then streams
    // 300 KB/s; the client reads 100 KB/s (the link's 10 s stall cap never
    // fires) and sends a frame each second (the 30 s silence cap never
    // fires); the backlog grows 200 KB/s, over the 256 KiB handover bound
    // throughout and nowhere near the 16 MiB queue cap in 32 s
    const BURST: usize = 600_000;
    const SERVER_PER_S: usize = 300_000;
    const CLIENT_PER_S: usize = 100_000;
    // incompressible (the client link compresses frames over 256 bytes)
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let chunk: Vec<u8> = (0..4000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    let fill = ClientboundCustomPayload {
        identifier: azalea_registry::identifier::Identifier::new("dripleaf:fill"),
        data: chunk.into(),
    }
    .into_variant();
    let t0 = Instant::now();
    let (mut sent, mut read) = (0usize, 0usize);
    let mut last_client_frame = t0;
    let mut rest_at: Option<Instant> = None;
    let mut phases = Vec::new();
    let mut buf = vec![0u8; 64 << 10];
    let ended_at = loop {
        let now = Instant::now();
        let elapsed = now.duration_since(t0).as_secs_f64();
        // at most 40 KB per tick (the bot reads what the test writes)
        let mut this_tick = 0;
        while sent < BURST + (elapsed * SERVER_PER_S as f64) as usize && this_tick < 10 {
            r.server_send(std::slice::from_ref(&fill));
            sent += 4000;
            this_tick += 1;
        }
        r.tick();
        let budget = ((elapsed * CLIENT_PER_S as f64) as usize).saturating_sub(read);
        if budget > 0 {
            match r.client.read(&mut buf[..budget.min(64 << 10)]) {
                Ok(n) => read += n,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => panic!("{e}"),
            }
        }
        if now.duration_since(last_client_frame) >= Duration::from_secs(1) {
            last_client_frame = now;
            if r.port.attached().is_some() {
                r.send_client(&ServerboundGamePacket::KeepAlive(ServerboundKeepAlive {
                    id: 0,
                }));
            }
        }
        match r.port.attached() {
            None => break now,
            Some(a) => {
                if phases.last() != Some(&a.phase) {
                    phases.push(a.phase);
                }
                if a.phase == AttachPhase::Rest {
                    rest_at.get_or_insert(now);
                }
            }
        }
        if rest_at.is_some_and(|t| now.duration_since(t) > Duration::from_secs(32)) {
            panic!(
                "still attached 32 s after the replay was done: phases {phases:?}, the client read {read} of the {sent} bytes the server sent, controller {:?}",
                r.controller()
            );
        }
    };
    let i = r.port.take_interventions();
    let Some(rest_at) = rest_at else {
        panic!("ended before Rest: phases {phases:?}, {i:?}");
    };
    assert!(
        ended_at.duration_since(rest_at) <= Duration::from_secs(30),
        "ended {:?} after Rest",
        ended_at.duration_since(rest_at)
    );
    assert!(
        !phases.contains(&AttachPhase::Handover),
        "never handed over: {phases:?}"
    );
    assert!(read > 1_500_000, "the client kept reading: {read} bytes");
    assert_eq!(i.len(), 1, "{i:?}");
    assert_eq!(i[0].kind, InterventionKind::Detach);
    assert!(
        i[0].reason.starts_with("the handover is not converging: ")
            && i[0].reason.contains(" KiB 20 s ago ("),
        "{}",
        i[0].reason
    );
    assert_eq!(r.controller(), Controller::Bot);
}

/// The replaced case: the server reconfigures during the replay (the client
/// follows live) and its configuration phase never
/// ends; the client answers, so no silence cap fires. The handover wait
/// (shortened here to 1 s) ends the attach.
#[test]
fn a_replaced_replay_whose_server_never_rejoins_ends_at_the_handover_cap() {
    use azalea_protocol::packets::{
        config::ServerboundKeepAlive,
        game::{ClientboundStartConfiguration, ServerboundConfigurationAcknowledged},
    };
    let _lock = init();
    let mut r = Harness::new();
    times(
        &mut r,
        azalea_attach::refresh::Times {
            handover_cap: Duration::from_secs(1),
            ..Default::default()
        },
    );
    let e = r.sim.entity;
    r.sim
        .app
        .world_mut()
        .entity_mut(e)
        .insert(azalea_attach::plugin::HoldReplay::new(Duration::from_secs(
            2,
        )));
    let _ = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    // inside the held chunk stage: the server's StartConfiguration replaces
    // the replay; it reaches the client, which acknowledges it
    let t = Instant::now();
    while !r_phase_is(&r, AttachPhase::Chunks) && t.elapsed() < Duration::from_secs(3) {
        r.tick();
    }
    assert!(r_phase_is(&r, AttachPhase::Chunks));
    r.server_send(&[ClientboundStartConfiguration.into_variant()]);
    let got = r.recv(|g| names_game(g).contains(&"start_configuration"));
    assert!(
        names_game(&got).contains(&"start_configuration"),
        "{:?}",
        names_game(&got)
    );
    r.send_client(&ServerboundGamePacket::ConfigurationAcknowledged(
        ServerboundConfigurationAcknowledged,
    ));
    // the client keeps answering in configuration; the server never rejoins
    let t0 = Instant::now();
    while r.port.attached().is_some() && t0.elapsed() < Duration::from_secs(5) {
        r.send_client(&ServerboundConfigPacket::KeepAlive(ServerboundKeepAlive {
            id: 0,
        }));
        let _ = r.recv(|_| true);
        for _ in 0..20 {
            r.tick();
        }
    }
    assert!(
        r.port.attached().is_none(),
        "still attached 5 s into a 1 s handover wait"
    );
    let i = r.port.take_interventions();
    assert_eq!(i.len(), 1, "{i:?}");
    assert_eq!(i[0].kind, InterventionKind::Detach);
    assert!(
        i[0].reason.contains(
            "no handover progress for 1 s (Replaced; the bot's world or the client not yet in play)"
        ),
        "{}",
        i[0].reason
    );
    assert_eq!(r.controller(), Controller::Bot);
}

fn r_phase_is(r: &Harness, p: AttachPhase) -> bool {
    r.port.attached().is_some_and(|a| a.phase == p)
}

/// The wait in `Rest`: the client stops reading once the
/// configuration is done, so the replay's own frames never leave the proxy
/// (kernel buffers at their minimum, 81 chunks to replay); the handover
/// wait (1 s here) ends the attach long before the link's 10 s stall cap
/// would.
#[test]
fn a_replay_stuck_in_rest_ends_at_the_handover_cap() {
    let _lock = init();
    let pre = (-4..=4)
        .flat_map(|x| (-4..=4).map(move |z| chunk(x, z)))
        .collect();
    let mut r = Harness::with_small_buffers(pre, 1);
    times(
        &mut r,
        azalea_attach::refresh::Times {
            handover_cap: Duration::from_secs(1),
            ..Default::default()
        },
    );
    let _ = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    let t0 = Instant::now();
    let mut phases = Vec::new();
    while let Some(a) = r.port.attached() {
        if phases.last() != Some(&a.phase) {
            phases.push(a.phase);
        }
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "still attached: {phases:?}"
        );
        r.tick();
    }
    assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
    let i = r.port.take_interventions();
    assert_eq!(i.len(), 1, "{i:?}");
    assert!(
        i[0].reason.starts_with("the handover is not converging: ")
            && i[0].reason.contains(" KiB 1 s ago (Rest)"),
        "{} after {phases:?}",
        i[0].reason
    );
}

/// A pilot catching up: the server sends 2 MB inside the held chunk stage
/// and then nothing; the client reads 100 KB/s from `Rest` on, so the queue
/// toward it shrinks steadily but needs ~18 s to get under the handover
/// bound: three window comparisons (6 s window here) each find it at least
/// 64 KiB under the queue a window earlier. The whole
/// wait is bounded by `total`. `late`: 720 KB inside the hold and 280 KB
/// over the first ticks of `Rest` (arriving inside the first window, less
/// than the client reads in one; ~8 s to drain, one comparison).
/// Returns the phases seen, the interventions and the time from `Rest` to
/// the end of the run (handover or detach).
fn catching_up(
    total: Duration,
    late: bool,
) -> (
    Vec<AttachPhase>,
    Vec<azalea_attach::port::Intervention>,
    Duration,
) {
    use azalea_protocol::packets::game::ClientboundCustomPayload;
    let mut r = Harness::with_small_buffers(Vec::new(), 8 << 10);
    times(
        &mut r,
        azalea_attach::refresh::Times {
            handover_cap: Duration::from_secs(6),
            handover_total: total,
            ..Default::default()
        },
    );
    let e = r.sim.entity;
    r.sim
        .app
        .world_mut()
        .entity_mut(e)
        .insert(azalea_attach::plugin::HoldReplay::new(Duration::from_secs(
            2,
        )));
    let _ = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    let t = Instant::now();
    while !r_phase_is(&r, AttachPhase::Chunks) && t.elapsed() < Duration::from_secs(3) {
        r.tick();
    }
    let mut x = 0x2545_f491_4f6c_dd1du64;
    let data: Vec<u8> = (0..4000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    let fill = ClientboundCustomPayload {
        identifier: azalea_registry::identifier::Identifier::new("dripleaf:fill"),
        data: data.into(),
    }
    .into_variant();
    let early = if late { 18 } else { 50 };
    for _ in 0..early {
        r.server_send(&vec![fill.clone(); 10]);
        r.tick();
    }
    assert!(r_phase_is(&r, AttachPhase::Chunks), "sent inside the hold");
    let mut late_left = if late { 7 } else { 0 };
    let t0 = Instant::now();
    let mut read = 0usize;
    let mut buf = vec![0u8; 64 << 10];
    let mut phases = Vec::new();
    let mut rest_at = None;
    loop {
        let now = Instant::now();
        if rest_at.is_some() && late_left > 0 {
            r.server_send(&vec![fill.clone(); 10]);
            late_left -= 1;
        }
        r.tick();
        // the client reads from `Rest` on (the backlog is all there by then)
        let budget = rest_at.map_or(0, |ra| {
            ((now.duration_since(ra).as_secs_f64() * 100_000.) as usize).saturating_sub(read)
        });
        if budget > 0 {
            match r.client.read(&mut buf[..budget.min(64 << 10)]) {
                Ok(n) => read += n,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => panic!("{e}"),
            }
        }
        let Some(a) = r.port.attached() else { break };
        if phases.last() != Some(&a.phase) {
            phases.push(a.phase);
        }
        if a.phase == AttachPhase::Rest {
            rest_at.get_or_insert(now);
        }
        if a.phase == AttachPhase::Handover {
            break;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(40),
            "{phases:?}, read {read}"
        );
    }
    let rest_at = rest_at.expect("Rest");
    (phases, r.port.take_interventions(), rest_at.elapsed())
}

/// A backlog that keeps shrinking is not a stall; the
/// pilot gets control after ~18 s, three times the 6 s window.
#[test]
fn a_pilot_catching_up_slowly_still_gets_the_handover() {
    let _lock = init();
    let (phases, i, after) = catching_up(Duration::from_secs(120), false);
    assert_eq!(
        phases.last(),
        Some(&AttachPhase::Handover),
        "{phases:?}, {i:?}"
    );
    assert!(i.is_empty(), "{i:?}");
    assert!(
        after > Duration::from_secs(13),
        "two or more window comparisons passed: {after:?}"
    );
}

/// The whole handover wait is bounded (`HANDOVER_TOTAL`, 5 s here),
/// shrinking or not.
#[test]
fn the_handover_wait_is_bounded_in_all() {
    let _lock = init();
    let (phases, i, after) = catching_up(Duration::from_secs(5), false);
    assert!(!phases.contains(&AttachPhase::Handover), "{phases:?}");
    assert_eq!(i.len(), 1, "{i:?}");
    assert!(
        i[0].reason.contains("no handover within 5 s ("),
        "{}",
        i[0].reason
    );
    assert!(after < Duration::from_secs(7), "{after:?}");
}

/// The regrowth case: part of the backlog arrives after the
/// wait began, less than the pilot reads in one window; the pilot still
/// gets control.
#[test]
fn a_backlog_arriving_after_the_wait_began_is_absorbed_within_the_window() {
    let _lock = init();
    let (phases, i, after) = catching_up(Duration::from_secs(120), true);
    assert_eq!(
        phases.last(),
        Some(&AttachPhase::Handover),
        "{phases:?}, {i:?}"
    );
    assert!(i.is_empty(), "{i:?}");
    assert!(
        after > Duration::from_secs(6),
        "one window comparison passed: {after:?}"
    );
}

/// The replaced case: the server reconfigures inside the
/// held chunk stage and rejoins at once with 1 MB of the new world queued
/// before the client finishes its configuration; the client then reads 300
/// KB/s, absorbing it within the window (6 s here) that started with the
/// replaced wait (the replay's own queue dropped at the
/// `StartConfiguration`); the pilot gets control.
#[test]
fn a_replaced_replay_with_a_rejoin_backlog_still_gets_the_handover() {
    use azalea_protocol::packets::{
        config::ClientboundFinishConfiguration,
        game::{ClientboundStartConfiguration, ServerboundConfigurationAcknowledged},
    };
    let _lock = init();
    let mut r = Harness::with_small_buffers(Vec::new(), 8 << 10);
    times(
        &mut r,
        azalea_attach::refresh::Times {
            handover_cap: Duration::from_secs(6),
            ..Default::default()
        },
    );
    let e = r.sim.entity;
    r.sim
        .app
        .world_mut()
        .entity_mut(e)
        .insert(azalea_attach::plugin::HoldReplay::new(Duration::from_secs(
            2,
        )));
    let _ = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    let t = Instant::now();
    while !r_phase_is(&r, AttachPhase::Chunks) && t.elapsed() < Duration::from_secs(3) {
        r.tick();
    }
    assert!(r_phase_is(&r, AttachPhase::Chunks));
    r.server_send(&[ClientboundStartConfiguration.into_variant()]);
    let got = r.recv(|g| names_game(g).contains(&"start_configuration"));
    assert!(
        names_game(&got).contains(&"start_configuration"),
        "{:?}",
        names_game(&got)
    );
    r.send_client(&ServerboundGamePacket::ConfigurationAcknowledged(
        ServerboundConfigurationAcknowledged,
    ));
    // the server's new configuration and join, to the bot
    for p in [
        ClientboundConfigPacket::RegistryData(registry_data()),
        ClientboundConfigPacket::FinishConfiguration(ClientboundFinishConfiguration),
    ] {
        let raw = serialize_packet(&p).unwrap();
        r.sim.rt.block_on(async {
            r.server
                .write_all(&encode_to_network_packet(&raw, None, &mut None).unwrap())
                .await
                .unwrap();
            r.server.flush().await.unwrap();
        });
    }
    let _ = server_frames(&mut r, Duration::from_millis(100));
    r.server_send(&[
        default_login_packet().into_variant(),
        ClientboundSetChunkCacheCenter { x: 0, z: 0 }.into_variant(),
        chunk(0, 0),
        ClientboundPlayerPosition {
            id: 7,
            change: PositionMoveRotation {
                pos: azalea_core::position::Vec3::new(8.5, 70., 8.5),
                delta: azalea_core::position::Vec3::ZERO,
                look_direction: Default::default(),
            },
            relative: RelativeMovements::all_absolute(),
        }
        .into_variant(),
    ]);
    let fill = noise_fill(0x1234_5678_9abc_def1);
    for _ in 0..25 {
        r.server_send(&vec![fill.clone(); 10]);
        r.tick();
    }
    // only now the client takes the configuration and finishes it
    let cfg = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    assert!(
        !cfg.is_empty(),
        "the server's configuration reached the client"
    );
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    let t0 = Instant::now();
    let (mut read, mut buf, mut phases) = (0usize, vec![0u8; 64 << 10], Vec::new());
    loop {
        let now = Instant::now();
        r.tick();
        let budget =
            ((now.duration_since(t0).as_secs_f64() * 300_000.) as usize).saturating_sub(read);
        if budget > 0 {
            match r.client.read(&mut buf[..budget.min(64 << 10)]) {
                Ok(n) => read += n,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => panic!("{e}"),
            }
        }
        let Some(a) = r.port.attached() else { break };
        if phases.last() != Some(&a.phase) {
            phases.push(a.phase);
        }
        if a.phase == AttachPhase::Handover {
            break;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(25),
            "{phases:?}, read {read}"
        );
    }
    let i = r.port.take_interventions();
    assert_eq!(
        phases.last(),
        Some(&AttachPhase::Handover),
        "{phases:?}, {i:?}"
    );
    assert!(i.is_empty(), "{i:?}");
    assert!(
        t0.elapsed() > Duration::from_secs(2),
        "the backlog took a while: {:?}",
        t0.elapsed()
    );
}

/// The handover wait is the replay's; a pilot in control is
/// never ended by it, however long it plays.
#[test]
fn a_pilot_in_control_is_not_ended_by_the_handover_wait() {
    use azalea_protocol::packets::game::ServerboundKeepAlive;
    let _lock = init();
    let mut r = Harness::new();
    times(
        &mut r,
        azalea_attach::refresh::Times {
            handover_cap: Duration::from_millis(500),
            handover_total: Duration::from_millis(500),
            ..Default::default()
        },
    );
    to_human(&mut r);
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(2) {
        r.send_client(&ServerboundGamePacket::KeepAlive(ServerboundKeepAlive {
            id: 0,
        }));
        for _ in 0..20 {
            r.tick();
        }
    }
    assert_eq!(r.port.attached().map(|a| a.phase), Some(AttachPhase::Human));
    assert_eq!(
        r.port
            .take_interventions()
            .iter()
            .filter(|i| i.kind == InterventionKind::Detach)
            .count(),
        0
    );
}

/// A replay restart (a `Respawn` while the replay is in
/// `Rest`) starts a fresh handover wait at its T0. The first wait lasts 6 s
/// (the client reads nothing; 81 chunks over minimum kernel buffers, sent
/// again for the new world before the second T0), the second 6 s: each
/// under the 8 s window (2 s margin), together over the 9 s total (3 s).
#[test]
fn a_replay_restart_starts_a_fresh_handover_wait() {
    use azalea_protocol::packets::game::{
        ClientboundRespawn, ServerboundConfigurationAcknowledged,
    };
    let _lock = init();
    let pre = (-4..=4)
        .flat_map(|x| (-4..=4).map(move |z| chunk(x, z)))
        .collect();
    let mut r = Harness::with_small_buffers(pre, 1);
    times(
        &mut r,
        azalea_attach::refresh::Times {
            handover_cap: Duration::from_secs(8),
            handover_total: Duration::from_secs(9),
            ..Default::default()
        },
    );
    let finish = |g: &[Box<[u8]>]| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    };
    let _ = r.recv(finish);
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    // the first wait: in Rest, the client reading nothing
    let t = Instant::now();
    while !r_phase_is(&r, AttachPhase::Rest) && t.elapsed() < Duration::from_secs(3) {
        r.tick();
    }
    assert!(r_phase_is(&r, AttachPhase::Rest));
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(6) {
        r.tick();
    }
    assert!(
        r_phase_is(&r, AttachPhase::Rest),
        "{:?}",
        r.port.take_interventions()
    );
    // the restart: the proxy's own configuration, then T0 again
    r.server_send(&[ClientboundRespawn {
        common: default_login_packet().common,
        data_to_keep: 0,
    }
    .into_variant()]);
    let got = r.recv(|g| names_game(g).contains(&"start_configuration"));
    assert!(
        names_game(&got).contains(&"start_configuration"),
        "{:?}",
        r.port.take_interventions()
    );
    r.send_client(&ServerboundGamePacket::ConfigurationAcknowledged(
        ServerboundConfigurationAcknowledged,
    ));
    let cfg = r.recv(finish);
    assert!(finish(&cfg), "the restart's configuration replay");
    // the new world's chunks, so the second replay is as long as the first
    let chunks: Vec<_> = (-4..=4)
        .flat_map(|x| (-4..=4).map(move |z| chunk(x, z)))
        .collect();
    r.server_send(&chunks);
    for _ in 0..20 {
        r.tick();
    }
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    // the second wait: Rest again, the client reading nothing for 5 s
    let t = Instant::now();
    while !r_phase_is(&r, AttachPhase::Rest) && t.elapsed() < Duration::from_secs(3) {
        r.tick();
    }
    assert!(
        r_phase_is(&r, AttachPhase::Rest),
        "{:?}",
        r.port.take_interventions()
    );
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(6) {
        r.tick();
    }
    assert!(
        r_phase_is(&r, AttachPhase::Rest),
        "a fresh wait: {:?}",
        r.port.take_interventions()
    );
    assert_eq!(r.port.counter("proxy_replay_restarts_total"), 1);
}

/// Incompressible filler (the client link compresses frames over 256
/// bytes): one 4000-byte custom payload.
fn noise_fill(mut x: u64) -> ClientboundGamePacket {
    use azalea_protocol::packets::game::ClientboundCustomPayload;
    let data: Vec<u8> = (0..4000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    ClientboundCustomPayload {
        identifier: azalea_registry::identifier::Identifier::new("dripleaf:fill"),
        data: data.into(),
    }
    .into_variant()
}

/// What the server sends after the hold: `per_s` bytes a second, smoothly,
/// or in one burst at the start of every second.
#[derive(Clone, Copy)]
enum Stream {
    Smooth(usize),
    Bursts(usize),
}

/// Production timings, 8 KiB kernel buffers: `held` bytes queued inside a
/// held chunk stage (so they are there when the wait starts), then the
/// server's `stream`; the client reads `client_per_s` from `Rest` on and
/// sends a keep-alive each second. Runs until the handover, the
/// end of the attach or 60 s after `Rest`; returns the phases, the
/// interventions and the time from `Rest` to that end.
fn stream_case(
    held: usize,
    stream: Stream,
    client_per_s: usize,
) -> (
    Vec<AttachPhase>,
    Vec<azalea_attach::port::Intervention>,
    Duration,
) {
    use azalea_protocol::packets::game::ServerboundKeepAlive;
    let mut r = Harness::with_small_buffers(Vec::new(), 8 << 10);
    let e = r.sim.entity;
    r.sim
        .app
        .world_mut()
        .entity_mut(e)
        .insert(azalea_attach::plugin::HoldReplay::new(Duration::from_secs(
            4,
        )));
    let _ = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    let t = Instant::now();
    while !r_phase_is(&r, AttachPhase::Chunks) && t.elapsed() < Duration::from_secs(3) {
        r.tick();
    }
    let fill = noise_fill(0x0bad_5eed_1234_5678);
    for _ in 0..held.div_ceil(40_000) {
        r.server_send(&vec![fill.clone(); 10]);
        r.tick();
    }
    assert!(
        r_phase_is(&r, AttachPhase::Chunks),
        "{held} bytes sent inside the hold"
    );
    let t0 = Instant::now();
    let (mut sent, mut read) = (0usize, 0usize);
    let mut buf = vec![0u8; 64 << 10];
    let mut phases = Vec::new();
    let mut rest_at: Option<Instant> = None;
    let mut last_ka = t0;
    loop {
        let now = Instant::now();
        let secs = now.duration_since(t0).as_secs_f64();
        let due = match stream {
            Stream::Smooth(per_s) => (secs * per_s as f64) as usize,
            Stream::Bursts(per_s) => (secs.floor() as usize + 1) * per_s,
        };
        let mut this_tick = 0;
        while sent < due && this_tick < 10 {
            r.server_send(std::slice::from_ref(&fill));
            sent += 4000;
            this_tick += 1;
        }
        r.tick();
        let budget = rest_at.map_or(0, |ra| {
            ((now.duration_since(ra).as_secs_f64() * client_per_s as f64) as usize)
                .saturating_sub(read)
        });
        if budget > 0 {
            match r.client.read(&mut buf[..budget.min(64 << 10)]) {
                Ok(n) => read += n,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => panic!("{e}"),
            }
        }
        if now.duration_since(last_ka) >= Duration::from_secs(1) && r.port.attached().is_some() {
            last_ka = now;
            r.send_client(&ServerboundGamePacket::KeepAlive(ServerboundKeepAlive {
                id: 0,
            }));
        }
        let Some(a) = r.port.attached() else { break };
        if phases.last() != Some(&a.phase) {
            phases.push(a.phase);
        }
        if a.phase == AttachPhase::Rest {
            rest_at.get_or_insert(now);
        }
        if a.phase == AttachPhase::Handover {
            break;
        }
        if rest_at.is_some_and(|t| now.duration_since(t) > Duration::from_secs(60)) {
            break;
        }
    }
    let rest_at = rest_at.expect("Rest");
    (phases, r.port.take_interventions(), rest_at.elapsed())
}

/// A queue growing in bursts, 152 KB
/// once a second against a client reading 100 KB/s, is not converging and
/// ends at about the 20 s window, the reason naming the queue now and 20 s
/// ago.
#[test]
fn a_queue_growing_in_bursts_ends_at_the_window() {
    let _lock = init();
    let (phases, i, after) = stream_case(600_000, Stream::Bursts(152_000), 100_000);
    assert!(!phases.contains(&AttachPhase::Handover), "{phases:?}");
    assert_eq!(i.len(), 1, "{i:?}");
    assert!(
        i[0].reason.starts_with("the handover is not converging: "),
        "{}",
        i[0].reason
    );
    assert!(
        i[0].reason.contains(" KiB 20 s ago (") && i[0].reason.ends_with("attach again"),
        "{}",
        i[0].reason
    );
    assert!(
        after >= Duration::from_secs(19) && after <= Duration::from_secs(25),
        "{after:?}"
    );
}

/// A 3 MB backlog already queued when the wait
/// starts, the pilot draining it at 300 KB/s net (reading 400 KB/s while
/// the server streams 100 KB/s), is never detached: it gets control.
#[test]
fn a_3_mb_backlog_drained_at_300_kb_s_gets_the_handover() {
    let _lock = init();
    let (phases, i, after) = stream_case(3_000_000, Stream::Smooth(100_000), 400_000);
    assert_eq!(
        phases.last(),
        Some(&AttachPhase::Handover),
        "{phases:?}, {i:?}"
    );
    assert!(i.is_empty(), "{i:?}");
    assert!(
        after > Duration::from_secs(4),
        "the backlog took a while: {after:?}"
    );
}

/// Frames from the proxy toward the client for `wait`, raw (any state).
fn client_frames_for(r: &mut Harness, wait: Duration) -> Vec<Box<[u8]>> {
    let mut got = Vec::new();
    let t0 = Instant::now();
    let mut buf = [0u8; 65536];
    while t0.elapsed() < wait {
        r.tick();
        loop {
            match r.client.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => r.ccodec.feed(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => panic!("{e}"),
            }
        }
        while let Some(f) = r.ccodec.next_frame().unwrap() {
            got.push(f);
        }
    }
    got
}

/// A configuration frame from the server to the bot.
fn server_config(r: &mut Harness, p: ClientboundConfigPacket) {
    let raw = serialize_packet(&p).unwrap();
    r.sim.rt.block_on(async {
        r.server
            .write_all(&encode_to_network_packet(&raw, None, &mut None).unwrap())
            .await
            .unwrap();
        r.server.flush().await.unwrap();
    });
}

fn short_keepalive(r: &mut Harness) {
    times(
        r,
        azalea_attach::refresh::Times {
            keepalive_every: Duration::from_secs(1),
            ..Default::default()
        },
    );
}

/// Under Human, once the server's `StartConfiguration` is
/// delivered the vanilla client reads what follows as configuration; the
/// proxy's own play frames (its keep-alive) must wait for the client's
/// `ConfigurationAcknowledged`. The client withholds the ack for 3 s with
/// the keep-alive every 1 s.
#[test]
fn a_play_keep_alive_never_follows_an_unacked_start_configuration() {
    use azalea_protocol::packets::game::ClientboundStartConfiguration;
    let _lock = init();
    let mut r = Harness::new();
    short_keepalive(&mut r);
    to_human(&mut r);
    r.server_send(&[ClientboundStartConfiguration.into_variant()]);
    let first = r.recv(|g| names_game(g).contains(&"start_configuration"));
    let names = names_game(&first);
    let start = names
        .iter()
        .position(|n| *n == "start_configuration")
        .expect("start_configuration delivered");
    // an owner's notice for the attached client (the port's other play frame)
    r.port.notice("[attach] a note".into());
    let frames = client_frames_for(&mut r, Duration::from_secs(3));
    let mut after: Vec<_> = names[start + 1..].to_vec();
    after.extend(names_game(&frames));
    assert!(
        !after.contains(&"keep_alive") && !after.contains(&"system_chat"),
        "play frames after the unacked StartConfiguration: {after:?}"
    );
    assert!(
        r.port.attached().is_some(),
        "{:?}",
        r.port.take_interventions()
    );
}

/// Under Human the server's configuration phase lasts 35 s
/// (over the 30 s client-silence cap). The proxy keeps the client alive in
/// configuration, and the client, answering every keep-alive and sending
/// nothing else (as the vanilla client), stays attached. Production timings.
#[test]
fn a_configuration_phase_over_30_s_under_human_keeps_the_pilot() {
    use azalea_protocol::packets::{
        config::ServerboundKeepAlive,
        game::{ClientboundStartConfiguration, ServerboundConfigurationAcknowledged},
    };
    let _lock = init();
    let mut r = Harness::new();
    to_human(&mut r);
    r.server_send(&[ClientboundStartConfiguration.into_variant()]);
    let got = r.recv(|g| names_game(g).contains(&"start_configuration"));
    assert!(names_game(&got).contains(&"start_configuration"));
    r.send_client(&ServerboundGamePacket::ConfigurationAcknowledged(
        ServerboundConfigurationAcknowledged,
    ));
    let t0 = Instant::now();
    let mut answered = 0;
    while t0.elapsed() < Duration::from_secs(35) && r.port.attached().is_some() {
        for f in client_frames_for(&mut r, Duration::from_millis(200)) {
            if let Ok(ClientboundConfigPacket::KeepAlive(k)) = decode::<ClientboundConfigPacket>(&f)
            {
                r.send_client(&ServerboundConfigPacket::KeepAlive(ServerboundKeepAlive {
                    id: k.id,
                }));
                answered += 1;
            }
        }
    }
    let i = r.port.take_interventions();
    assert!(
        r.port
            .attached()
            .is_some_and(|a| a.phase == AttachPhase::Human),
        "detached after {:?}: {i:?}",
        t0.elapsed()
    );
    assert!(
        answered >= 2,
        "keep-alives answered in configuration: {answered}"
    );
}

/// The guard the two tests above share: while the server's
/// `FinishConfiguration` waits for the client's own, the client reads what
/// follows as play; no configuration keep-alive goes out (the keep-alive every
/// 1 s, the client withholding its finish 3 s).
#[test]
fn no_configuration_keep_alive_follows_an_unacked_finish_configuration() {
    use azalea_protocol::packets::{
        config::ClientboundFinishConfiguration,
        game::{ClientboundStartConfiguration, ServerboundConfigurationAcknowledged},
    };
    let _lock = init();
    let mut r = Harness::new();
    short_keepalive(&mut r);
    to_human(&mut r);
    r.server_send(&[ClientboundStartConfiguration.into_variant()]);
    let got = r.recv(|g| names_game(g).contains(&"start_configuration"));
    assert!(names_game(&got).contains(&"start_configuration"));
    r.send_client(&ServerboundGamePacket::ConfigurationAcknowledged(
        ServerboundConfigurationAcknowledged,
    ));
    let _ = client_frames_for(&mut r, Duration::from_millis(1500));
    server_config(
        &mut r,
        ClientboundConfigPacket::RegistryData(registry_data()),
    );
    server_config(
        &mut r,
        ClientboundConfigPacket::FinishConfiguration(ClientboundFinishConfiguration),
    );
    let frames = client_frames_for(&mut r, Duration::from_secs(3));
    let cfg: Vec<&str> = frames
        .iter()
        .map(|f| decode::<ClientboundConfigPacket>(f).map_or("?", |p| p.name()))
        .collect();
    let finish = cfg
        .iter()
        .position(|n| *n == "finish_configuration")
        .expect("the server's finish delivered");
    let after = &cfg[finish + 1..];
    assert!(
        !after.contains(&"keep_alive"),
        "configuration frames after the unacked FinishConfiguration: {after:?}"
    );
    assert!(
        r.port.attached().is_some(),
        "{:?}",
        r.port.take_interventions()
    );
    // the client's own finish: settled in play, the play keep-alive resumes
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    let play = client_frames_for(&mut r, Duration::from_secs(3));
    assert!(
        names_game(&play).contains(&"keep_alive"),
        "{:?}",
        names_game(&play)
    );
}

/// The proxy's other play frame: the chat-rate notice. The
/// client sends a burst of six chats (the sixth over the burst of five) right
/// after the server's `StartConfiguration` reached it, before its ack: the
/// drop is counted, its notice not sent into the configuration stream.
#[test]
fn no_chat_notice_follows_an_unacked_start_configuration() {
    use azalea_protocol::packets::game::{ClientboundStartConfiguration, ServerboundChat};
    // the bot is in configuration: its chat path logs an error per chat
    let _lock = init_expecting_errors();
    let mut r = Harness::new();
    to_human(&mut r);
    r.server_send(&[ClientboundStartConfiguration.into_variant()]);
    let got = r.recv(|g| names_game(g).contains(&"start_configuration"));
    assert!(names_game(&got).contains(&"start_configuration"));
    for i in 0..6 {
        r.send_client(&ServerboundGamePacket::Chat(ServerboundChat {
            message: format!("hi {i}"),
            timestamp: 0,
            salt: 0,
            signature: None,
            last_seen_messages: Default::default(),
        }));
    }
    let frames = client_frames_for(&mut r, Duration::from_secs(1));
    assert!(
        r.port.counter("proxy_chat_dropped_total") >= 1,
        "the sixth chat dropped"
    );
    assert!(
        !names_game(&frames).contains(&"system_chat"),
        "{:?}",
        names_game(&frames)
    );
}

/// The pilot's app commands (`/pp ...`, a listed `/status`, `!status` in
/// chat) and their tab completion never reach the server; a command name
/// that isn't listed and plain chat do.
#[test]
fn app_commands_and_chat_never_reach_the_server() {
    use azalea_protocol::packets::game::{
        ServerboundChat, ServerboundChatCommand, ServerboundCommandSuggestion,
    };
    let _lock = init();
    let mut r = Harness::new();
    r.port.set_command_prefix(Some("pp".into()));
    r.port.set_app_commands(["status".to_owned()]);
    r.port.set_chat_prefix(Some("!".into()));
    to_human(&mut r);
    let _ = r.server_recv(Duration::from_millis(100));
    let chat = |m: &str| {
        ServerboundGamePacket::Chat(ServerboundChat {
            message: m.to_owned(),
            timestamp: 0,
            salt: 0,
            signature: None,
            last_seen_messages: Default::default(),
        })
    };
    let command = |c: &str| {
        ServerboundGamePacket::ChatCommand(ServerboundChatCommand {
            command: c.to_owned(),
        })
    };
    let suggest = |c: &str| {
        ServerboundGamePacket::CommandSuggestion(ServerboundCommandSuggestion {
            id: 1,
            command: c.to_owned(),
        })
    };
    for p in [
        command("pp help"),
        command("STATUS on"),
        chat("!killaura off"),
        suggest("status "),
        suggest("/pp "),
        command("home"),
        suggest("home "),
        chat("hello"),
    ] {
        r.send_client(&p);
        r.tick();
    }
    let seen = r.server_recv(Duration::from_millis(400));
    // the bot sends its own chat and commands on its own schedule
    let mut said: Vec<String> = seen
        .iter()
        .filter_map(|p| match p {
            ServerboundGamePacket::Chat(c) => Some(format!("chat {}", c.message)),
            ServerboundGamePacket::ChatCommand(c) => Some(format!("command {}", c.command)),
            ServerboundGamePacket::ChatCommandSigned(c) => Some(format!("command {}", c.command)),
            ServerboundGamePacket::CommandSuggestion(c) => Some(format!("suggest {}", c.command)),
            _ => None,
        })
        .collect();
    said.sort();
    assert_eq!(said, ["chat hello", "command home", "suggest home "]);
    assert_eq!(
        r.port.take_commands(),
        ["pp help", "STATUS on", "killaura off"]
    );
    assert_eq!(r.port.counter("proxy_app_commands_total"), 3);
}

fn cfg_names(frames: &[Box<[u8]>]) -> Vec<&'static str> {
    frames
        .iter()
        .map(|f| decode::<ClientboundConfigPacket>(f).map_or("?", |p| p.name()))
        .collect()
}

/// The hold's own configuration replay ends in a `FinishConfiguration`; until
/// the client's own, no configuration keep-alive (keep-alive every 1 s, the
/// client never finishing for 3 s).
#[test]
fn no_configuration_keep_alive_follows_the_holds_unacked_finish() {
    let _lock = init();
    let mut r = Harness::new();
    short_keepalive(&mut r);
    let got = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    assert!(cfg_names(&got).contains(&"finish_configuration"));
    let frames = client_frames_for(&mut r, Duration::from_secs(3));
    let n = cfg_names(&frames);
    assert!(
        !n.contains(&"keep_alive"),
        "configuration keep-alive after the hold's unacked finish: {n:?}"
    );
    assert!(r.port.attached().is_some());
}

/// A replay restart (a `Respawn` in the chunk stage) sends the proxy's own
/// `StartConfiguration`, then after the client's ack its own configuration
/// replay and `FinishConfiguration`: no keep-alive of either state crosses
/// an unanswered terminal frame.
#[test]
fn no_keep_alive_crosses_the_restarts_terminal_frames() {
    use azalea_protocol::packets::game::{
        ClientboundRespawn, ServerboundConfigurationAcknowledged,
    };
    let _lock = init();
    let mut r = Harness::new();
    short_keepalive(&mut r);
    let e = r.sim.entity;
    r.sim
        .app
        .world_mut()
        .entity_mut(e)
        .insert(azalea_attach::plugin::HoldReplay::new(Duration::from_secs(
            2,
        )));
    let finish = |g: &[Box<[u8]>]| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    };
    let _ = r.recv(finish);
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    let t = Instant::now();
    while !r_phase_is(&r, AttachPhase::Chunks) && t.elapsed() < Duration::from_secs(3) {
        r.tick();
    }
    assert!(r_phase_is(&r, AttachPhase::Chunks));
    r.server_send(&[ClientboundRespawn {
        common: default_login_packet().common,
        data_to_keep: 0,
    }
    .into_variant()]);
    let got = r.recv(|g| names_game(g).contains(&"start_configuration"));
    let names = names_game(&got);
    let start = names
        .iter()
        .position(|n| *n == "start_configuration")
        .expect("the proxy's own StartConfiguration");
    let mut after: Vec<_> = names[start + 1..].to_vec();
    after.extend(names_game(&client_frames_for(
        &mut r,
        Duration::from_millis(2500),
    )));
    assert!(
        !after.contains(&"keep_alive"),
        "play frames after the unacked StartConfiguration: {after:?}"
    );
    r.send_client(&ServerboundGamePacket::ConfigurationAcknowledged(
        ServerboundConfigurationAcknowledged,
    ));
    let cfg = r.recv(finish);
    assert!(
        finish(&cfg),
        "the restart's replay: {:?}",
        r.port.take_interventions()
    );
    let n = cfg_names(&client_frames_for(&mut r, Duration::from_secs(3)));
    assert!(
        !n.contains(&"keep_alive"),
        "configuration keep-alive after the restart's unacked finish: {n:?}"
    );
    assert!(
        r.port.attached().is_some(),
        "{:?}",
        r.port.take_interventions()
    );
}

/// A notice raised while the client is not settled waits, and reaches it
/// once settled in play again.
#[test]
fn a_notice_raised_while_unsettled_arrives_once_settled() {
    use azalea_protocol::packets::{
        config::ClientboundFinishConfiguration,
        game::{ClientboundStartConfiguration, ServerboundConfigurationAcknowledged},
    };
    let _lock = init();
    let mut r = Harness::new();
    to_human(&mut r);
    r.server_send(&[ClientboundStartConfiguration.into_variant()]);
    let got = r.recv(|g| names_game(g).contains(&"start_configuration"));
    assert!(names_game(&got).contains(&"start_configuration"));
    r.port.notice("[attach] a note".into());
    let _ = client_frames_for(&mut r, Duration::from_millis(300));
    r.send_client(&ServerboundGamePacket::ConfigurationAcknowledged(
        ServerboundConfigurationAcknowledged,
    ));
    server_config(
        &mut r,
        ClientboundConfigPacket::RegistryData(registry_data()),
    );
    server_config(
        &mut r,
        ClientboundConfigPacket::FinishConfiguration(ClientboundFinishConfiguration),
    );
    let f = r.recv(|g| cfg_names(g).contains(&"finish_configuration"));
    assert!(cfg_names(&f).contains(&"finish_configuration"));
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    let play = client_frames_for(&mut r, Duration::from_secs(2));
    assert!(
        names_game(&play).contains(&"system_chat"),
        "the notice was lost: {:?}",
        names_game(&play)
    );
}

/// A detach while the server's `StartConfiguration`
/// waits for the client's ack: the client reads configuration, so the
/// reason comes as a configuration `Disconnect` (a play one would not
/// decode there).
#[test]
fn a_detach_before_the_clients_ack_disconnects_in_configuration() {
    use azalea_protocol::packets::game::ClientboundStartConfiguration;
    let _lock = init();
    let mut r = Harness::new();
    to_human(&mut r);
    r.server_send(&[ClientboundStartConfiguration.into_variant()]);
    let got = r.recv(|g| names_game(g).contains(&"start_configuration"));
    assert!(names_game(&got).contains(&"start_configuration"));
    r.port.arm_detach(None);
    let frames = client_frames_for(&mut r, Duration::from_secs(1));
    let reasons: Vec<String> = frames
        .iter()
        .filter_map(|f| match decode::<ClientboundConfigPacket>(f) {
            Ok(ClientboundConfigPacket::Disconnect(d)) => Some(d.reason.to_string()),
            _ => None,
        })
        .collect();
    assert!(r.port.attached().is_none(), "detached");
    assert!(
        reasons.iter().any(|t| t.contains("[attach] detached")),
        "{reasons:?}, {:?}",
        cfg_names(&frames)
    );
}

struct Swarm {
    sim: Simulation,
    alice: Entity,
    bob: Entity,
    alice_port: Arc<azalea_attach::port::AttachPort>,
    bob_port: Arc<azalea_attach::port::AttachPort>,
    /// The client ends of the links, kept open.
    clients: Vec<TcpStream>,
}

impl Swarm {
    fn new() -> Self {
        let mut sim = Simulation::new(ConnectionProtocol::Game);
        let alice = sim.entity;
        let bob = sim.add_client(5678, "bob");
        let registry = Registry::new(2, || true);
        let mut ports = Vec::new();
        for (entity, name) in [(alice, "alice"), (bob, "bob")] {
            sim.app
                .world_mut()
                .entity_mut(entity)
                .insert(azalea::account::Account::offline(name));
            let port = registry.port(name);
            let cfg = AttachConfig {
                allow: azalea_attach::AllowList::new([PILOT]),
                refresh: RefreshMode::Off,
                ..AttachConfig::default()
            };
            sim.app
                .add_plugins(ProxyPlugin::new(port.clone(), cfg).account(name));
            ports.push(port);
        }
        sim.receive_packet(default_login_packet());
        sim.receive_packet_for(bob, default_login_packet());
        sim.tick();
        let mut swarm = Self {
            sim,
            alice,
            bob,
            bob_port: ports.pop().unwrap(),
            alice_port: ports.pop().unwrap(),
            clients: Vec::new(),
        };
        for _ in 0..3 {
            swarm.sim.tick();
        }
        swarm
    }

    fn link(&mut self, bob: bool) {
        let port = if bob {
            &self.bob_port
        } else {
            &self.alice_port
        };
        port.set_status(BotStatus {
            state: "Play".into(),
            joinable: Joinable::Session,
            profile: Some(azalea_auth::game_profile::GameProfile::new(
                Uuid::from_u128(1),
                "bot".into(),
            )),
            ..BotStatus::new("bot")
        });
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (stream, peer) = l.accept().unwrap();
        stream.set_nonblocking(true).unwrap();
        port.admit(PILOT, "pilot").unwrap().deliver(ClientLink {
            stream,
            codec: FrameCodec::new(FRAME_CAP),
            peer,
            uuid: PILOT,
            name: "pilot".into(),
        });
        self.clients.push(client);
        for _ in 0..5 {
            self.sim.tick();
        }
    }

    fn proxied(&self, e: Entity) -> bool {
        use azalea_client::attach_hooks::{InboundFrameTap, ReplayStorage};
        let w = self.sim.app.world();
        w.get::<ReplayStorage>(e).is_some()
            || w.get::<InboundFrameTap>(e).is_some()
            || w.get::<Controller>(e)
                .is_some_and(|c| *c != Controller::Bot)
    }
}

#[test]
fn a_link_on_bobs_port_attaches_bob_only() {
    let _lock = init();
    let mut s = Swarm::new();
    s.link(true);
    assert!(s.bob_port.attached().is_some());
    assert!(s.proxied(s.bob));
    assert!(s.alice_port.attached().is_none());
    assert!(!s.proxied(s.alice));
}

#[test]
fn alices_disconnect_does_not_detach_bob() {
    let _lock = init();
    let mut s = Swarm::new();
    s.link(true);
    s.sim.disconnect();
    for _ in 0..5 {
        s.sim.tick();
    }
    assert!(s.bob_port.attached().is_some());
    assert!(s.proxied(s.bob));
}

#[test]
fn a_panic_in_alices_proxy_leaves_bobs_attach() {
    let _lock = init_expecting_errors();
    let mut s = Swarm::new();
    s.link(true);
    s.link(false);
    let alice = s.alice;
    s.sim
        .app
        .world_mut()
        .entity_mut(alice)
        .insert(azalea_attach::plugin::PanicInProxy);
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    s.sim.tick();
    s.sim.tick();
    std::panic::set_hook(prev);
    assert_eq!(s.alice_port.counter("proxy_panics_total"), 1);
    assert!(s.alice_port.attached().is_none());
    assert_eq!(s.bob_port.counter("proxy_panics_total"), 0);
    assert!(s.bob_port.attached().is_some());
    assert!(s.proxied(s.bob));
}

fn server_got<T>(
    packets: &[ServerboundGamePacket],
    pick: impl Fn(&ServerboundGamePacket) -> Option<T>,
) -> Vec<T> {
    packets.iter().filter_map(pick).collect()
}

fn player_action(
    action: azalea_protocol::packets::game::s_player_action::Action,
    seq: u32,
) -> ServerboundGamePacket {
    ServerboundGamePacket::PlayerAction(azalea_protocol::packets::game::ServerboundPlayerAction {
        action,
        pos: azalea_core::position::BlockPos::new(8, 69, 8),
        direction: azalea_core::direction::Direction::Up,
        seq,
    })
}

/// A vanilla client answers the replay's own packets like any others: a
/// `MovePlayerPosRot` (both flags off) behind each teleport accept, and a
/// `PlayerLoaded` once its level has loaded, often after the handover. Both
/// used to go on to the server, which had asked for neither (a move with
/// `onGround=false` from a player standing on the ground; a second
/// `PlayerLoaded`). And every `PlayerAction` got the block sequence offset,
/// also those a vanilla client sends with sequence 0, and the offset
/// outlived the level it was made in.
#[test]
fn the_clients_answers_to_the_replay_stay_with_the_proxy() {
    use azalea_protocol::packets::game::{
        ServerboundMovePlayerPosRot, ServerboundPlayerLoaded, s_player_action::Action,
    };
    let _lock = init();
    let mut r = Harness::new();
    // the bot has used block sequences up to 5 before the attach
    r.sim
        .with_component_mut::<azalea_client::interact::BlockStatePredictionHandler>(|h| {
            h.set_seq_at_least(5)
        });
    to_human(&mut r);
    let _ = r.server_recv(Duration::from_millis(100));
    let here = *r.sim.component::<azalea_entity::Position>();
    let echo = ServerboundGamePacket::MovePlayerPosRot(ServerboundMovePlayerPosRot {
        pos: azalea_core::position::Vec3::new(here.x, here.y, here.z),
        look_direction: Default::default(),
        flags: MoveFlags::default(),
    });
    let loaded = ServerboundGamePacket::PlayerLoaded(ServerboundPlayerLoaded);
    let echoes = |got: &[ServerboundGamePacket]| {
        got.iter()
            .filter(|p| {
                matches!(
                    p,
                    ServerboundGamePacket::MovePlayerPosRot(_)
                        | ServerboundGamePacket::PlayerLoaded(_)
                )
            })
            .count()
    };
    // right behind the handover's accept
    r.send_client(&echo);
    r.send_client(&loaded);
    let got = r.server_recv(Duration::from_millis(200));
    assert_eq!(echoes(&got), 0, "{got:?}");
    // only those: the same packets again are the client's own
    r.send_client(&echo);
    r.send_client(&loaded);
    let got = r.server_recv(Duration::from_millis(200));
    assert_eq!(echoes(&got), 2, "{got:?}");

    // sequence 0 is no sequence; a block sequence is offset by the bot's
    let actions = |got: &[ServerboundGamePacket]| {
        server_got(got, |p| match p {
            ServerboundGamePacket::PlayerAction(a) => Some((a.action, a.seq)),
            _ => None,
        })
    };
    r.send_client(&player_action(Action::DropItem, 0));
    r.send_client(&player_action(Action::StartDestroyBlock, 1));
    r.send_client(&player_action(Action::AbortDestroyBlock, 0));
    let got = r.server_recv(Duration::from_millis(200));
    assert_eq!(
        actions(&got),
        [
            (Action::DropItem, 0),
            (Action::StartDestroyBlock, 6),
            (Action::AbortDestroyBlock, 0)
        ]
    );

    // a respawn under the human: the client makes a new level (its block
    // sequence starts again, as the bot's does), and its `PlayerLoaded` for
    // it is the server's answer
    r.server_send(&[make_basic_respawn_packet(
        <azalea_registry::data::DimensionKind as azalea_registry::DataRegistry>::new_raw(0),
        azalea_registry::identifier::Identifier::new("minecraft:overworld"),
    )
    .into_variant()]);
    let got = r.recv(|g| names_game(g).contains(&"respawn"));
    assert!(names_game(&got).contains(&"respawn"));
    r.send_client(&loaded);
    r.send_client(&player_action(Action::StartDestroyBlock, 1));
    let got = r.server_recv(Duration::from_millis(300));
    assert_eq!(echoes(&got), 1, "the client's own PlayerLoaded: {got:?}");
    assert_eq!(actions(&got), [(Action::StartDestroyBlock, 1)]);
}

/// What the client did while it was in control is what the bot's model has
/// at the detach, and what the client left open is closed the way its own
/// game would close it. The detach used to send a click on slot -1 with a
/// stale state id and a close of container 0 instead (to make the server
/// resend everything), left the client's block being broken and its item in
/// use, and set the body's velocity over a knockback.
#[test]
fn the_detach_leaves_the_bot_what_the_client_did() {
    use azalea::inventory::{ItemStack, operations::ClickType};
    use azalea_protocol::packets::game::{
        ClientboundContainerSetContent, ClientboundOpenScreen, ClientboundPlayerAbilities,
        ClientboundSetEntityMotion, ServerboundClientTickEnd, ServerboundContainerClick,
        ServerboundPlayerAbilities, ServerboundUseItem, c_player_abilities::PlayerAbilitiesFlags,
        s_interact::InteractionHand, s_player_action::Action,
    };
    use azalea_registry::builtin::{ItemKind, MenuKind};
    let _lock = init();
    let dirt = ItemStack::new(ItemKind::Dirt, 32);
    let mut items = vec![ItemStack::Empty; 46];
    items[9] = dirt.clone();
    let mut r = Harness::new_with(vec![
        ClientboundPlayerAbilities {
            flags: PlayerAbilitiesFlags {
                invulnerable: false,
                flying: false,
                can_fly: true,
                instant_break: false,
            },
            flying_speed: 0.05,
            walking_speed: 0.1,
        }
        .into_variant(),
        ClientboundContainerSetContent {
            container_id: 0,
            state_id: 1,
            items,
            carried_item: ItemStack::Empty,
        }
        .into_variant(),
    ]);
    to_human(&mut r);
    let own = r.sim.minecraft_entity_id();
    // the server opens a chest for the human
    r.server_send(&[ClientboundOpenScreen {
        container_id: 3,
        menu_type: MenuKind::Generic9x3,
        title: Default::default(),
    }
    .into_variant()]);
    let _ = r.recv(|g| names_game(g).contains(&"open_screen"));
    let _ = r.server_recv(Duration::from_millis(100));

    // the human picks the dirt up (slot 27 of the chest menu is the
    // player's first), flies, sneaks, runs into a wall, breaks a block and
    // uses an item
    r.send_client(&ServerboundGamePacket::ContainerClick(Box::new(
        ServerboundContainerClick {
            container_id: 3,
            state_id: 0,
            slot_num: 27,
            button_num: 0,
            click_type: ClickType::Pickup,
            changed_slots: [(27u16, ItemStack::Empty)].into_iter().collect(),
            carried_item: dirt.clone(),
        },
    )));
    r.send_client(&ServerboundGamePacket::PlayerAbilities(
        ServerboundPlayerAbilities { is_flying: true },
    ));
    r.send_client(&ServerboundGamePacket::PlayerCommand(
        ServerboundPlayerCommand {
            id: own,
            action: s_player_command::Action::PressShiftKey,
            data: 0,
        },
    ));
    let here = *r.sim.component::<azalea_entity::Position>();
    r.send_client(&ServerboundGamePacket::MovePlayerPos(
        ServerboundMovePlayerPos {
            pos: azalea_core::position::Vec3::new(here.x + 0.5, here.y, here.z),
            flags: MoveFlags {
                on_ground: true,
                horizontal_collision: true,
            },
        },
    ));
    for _ in 0..3 {
        r.send_client(&ServerboundGamePacket::ClientTickEnd(
            ServerboundClientTickEnd,
        ));
    }
    r.send_client(&player_action(Action::StartDestroyBlock, 1));
    r.send_client(&ServerboundGamePacket::UseItem(ServerboundUseItem {
        hand: InteractionHand::MainHand,
        seq: 2,
        y_rot: 0.,
        x_rot: 0.,
    }));
    let got = r.server_recv(Duration::from_millis(300));
    assert!(
        got.iter()
            .any(|p| matches!(p, ServerboundGamePacket::UseItem(_))),
        "forwarded: {got:?}"
    );

    // mirrored while the human plays
    let inventory = r.sim.component::<azalea_entity::inventory::Inventory>();
    assert_eq!(inventory.id, 3);
    assert_eq!(inventory.carried, dirt);
    assert_eq!(inventory.inventory_menu.slot(9), Some(&ItemStack::Empty));
    assert!(r.sim.component::<azalea_entity::PlayerAbilities>().flying);
    assert_eq!(
        r.sim.component::<azalea_entity::Pose>(),
        azalea_entity::Pose::Crouching
    );
    let physics = r.sim.component::<azalea_entity::Physics>();
    assert!(physics.horizontal_collision && physics.on_ground() && physics.last_on_ground());
    let movement = r.sim.component::<ClientMovementState>();
    assert!(movement.last_horizontal_collision);
    assert_eq!(
        movement.position_remainder, 2,
        "ticks since the client's last position"
    );

    // the server pushes the player, and the client goes before it moved
    r.server_send(&[ClientboundSetEntityMotion {
        id: own,
        delta: azalea_core::delta::QuantizedVelocity::from_vec3(azalea_core::position::Vec3::new(
            0.4, 0., 0.,
        )),
    }
    .into_variant()]);
    let _ = r.recv(|g| names_game(g).contains(&"set_entity_motion"));
    let _ = r.server_recv(Duration::from_millis(50));
    r.client.shutdown(std::net::Shutdown::Both).unwrap();
    let mut after = Vec::new();
    let mut velocity_at_detach = None;
    for _ in 0..500 {
        r.tick();
        let (frames, _) = r.server_read();
        after.extend(
            frames
                .iter()
                .map(|f| decode::<ServerboundGamePacket>(f).unwrap()),
        );
        if r.controller() == Controller::Bot {
            velocity_at_detach = Some(r.sim.component::<azalea_entity::Physics>().velocity);
            break;
        }
    }
    after.extend(r.server_recv(Duration::from_millis(200)));
    let velocity = velocity_at_detach.expect("detached");
    assert!(
        velocity.x > 0.05,
        "the knockback is the body's: {velocity:?}"
    );

    // the client's open hands, closed as its own game would
    assert_eq!(
        server_got(&after, |p| match p {
            ServerboundGamePacket::PlayerAction(a) => Some((a.action, a.pos, a.seq)),
            _ => None,
        }),
        [
            (
                Action::AbortDestroyBlock,
                azalea_core::position::BlockPos::new(8, 69, 8),
                0
            ),
            (
                Action::ReleaseUseItem,
                azalea_core::position::BlockPos::new(0, 0, 0),
                0
            ),
        ],
        "{after:?}"
    );
    assert_eq!(
        server_got(&after, |p| match p {
            ServerboundGamePacket::ContainerClose(c) => Some(c.container_id),
            _ => None,
        }),
        [3],
        "only the open container is closed: {after:?}"
    );
    assert!(
        !after
            .iter()
            .any(|p| matches!(p, ServerboundGamePacket::ContainerClick(_))),
        "no resync click: {after:?}"
    );
    let inventory = r.sim.component::<azalea_entity::inventory::Inventory>();
    assert_eq!(inventory.id, 0);
    assert!(inventory.container_menu.is_none());
    assert_eq!(
        inventory.carried, dirt,
        "what the client left on its cursor"
    );
}

/// The bot rides a boat and stands next to an armoured zombie and an item
/// frame when the client attaches; none of them is re-tracked (no refresh
/// brought them back). The replay left the client standing inside the boat,
/// the zombie bare and the frame out; a reload's tags weren't replayed; and
/// the client's `MoveVehicle` moved nothing in the bot's model.
#[test]
fn the_replay_mounts_the_client_and_shows_what_the_shadow_kept() {
    use azalea::inventory::{ItemStack, components::EquipmentSlot};
    use azalea_protocol::packets::game::{
        ClientboundSetEquipment, ClientboundSetPassengers, ClientboundUpdateTags,
        ServerboundMoveVehicle, c_set_equipment::EquipmentSlots,
    };
    use azalea_registry::builtin::{EntityKind, ItemKind};
    let _lock = init_expecting_errors();
    let at = azalea_core::position::Vec3::new(8.5, 70., 8.5);
    let helmet = ItemStack::new(ItemKind::IronHelmet, 1);
    let own = azalea_core::entity_id::MinecraftEntityId(0);
    let boat = azalea_core::entity_id::MinecraftEntityId(50);
    let zombie = azalea_core::entity_id::MinecraftEntityId(51);
    let frame = azalea_core::entity_id::MinecraftEntityId(52);
    let mut r = Harness::new_with(vec![
        make_basic_add_entity(EntityKind::OakBoat, 50, at).into_variant(),
        make_basic_add_entity(EntityKind::Zombie, 51, at).into_variant(),
        make_basic_add_entity(EntityKind::ItemFrame, 52, at).into_variant(),
        ClientboundSetPassengers {
            vehicle: boat,
            passengers: vec![own],
        }
        .into_variant(),
        ClientboundSetEquipment {
            entity_id: zombie,
            slots: EquipmentSlots {
                slots: vec![(EquipmentSlot::Head, helmet.clone())],
            },
        }
        .into_variant(),
        ClientboundUpdateTags {
            tags: azalea_protocol::common::tags::TagMap(Default::default()),
        }
        .into_variant(),
    ]);
    assert_eq!(r.sim.minecraft_entity_id(), own);
    let _ = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    let play = r.recv(|g| {
        names_game(g)
            .iter()
            .filter(|n| **n == "player_position")
            .count()
            == 2
    });
    let packets: Vec<ClientboundGamePacket> = play
        .iter()
        .filter_map(|f| decode::<ClientboundGamePacket>(f).ok())
        .collect();
    let n = names_game(&play);
    assert!(n.contains(&"update_tags"), "{n:?}");
    let spawned: Vec<_> = packets
        .iter()
        .filter_map(|p| match p {
            ClientboundGamePacket::AddEntity(a) => Some(a.id),
            _ => None,
        })
        .collect();
    for id in [boat, zombie, frame] {
        assert!(spawned.contains(&id), "{id:?} in {spawned:?}");
    }
    let worn: Vec<_> = packets
        .iter()
        .filter_map(|p| match p {
            ClientboundGamePacket::SetEquipment(e) => Some((e.entity_id, e.slots.slots.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(worn, [(zombie, vec![(EquipmentSlot::Head, helmet)])]);
    let mounts: Vec<_> = packets
        .iter()
        .filter_map(|p| match p {
            ClientboundGamePacket::SetPassengers(p) => Some((p.vehicle, p.passengers.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(mounts, [(boat, vec![own])]);
    let last_spawn = n.iter().rposition(|x| *x == "add_entity").unwrap();
    let mount = n.iter().position(|x| *x == "set_passengers").unwrap();
    assert!(last_spawn < mount, "mounted after every spawn: {n:?}");

    // under the human: the boat goes where the client steers it, and the
    // rider with it
    for _ in 0..2 {
        r.send_client(&ServerboundGamePacket::AcceptTeleportation(
            ServerboundAcceptTeleportation { id: 1 },
        ));
        r.tick();
    }
    let _ = r.recv(|g| names_game(g).contains(&"system_chat"));
    assert_eq!(r.controller(), Controller::Human);
    let rider = *r.sim.component::<azalea_entity::Position>();
    let to = azalea_core::position::Vec3::new(at.x + 2., at.y, at.z + 1.);
    r.send_client(&ServerboundGamePacket::MoveVehicle(
        ServerboundMoveVehicle {
            pos: to,
            look_direction: Default::default(),
            on_ground: true,
        },
    ));
    let got = r.server_recv(Duration::from_millis(200));
    assert!(
        got.iter()
            .any(|p| matches!(p, ServerboundGamePacket::MoveVehicle(m) if m.pos == to)),
        "forwarded: {got:?}"
    );
    let world = r.sim.app.world();
    let boat_entity = world
        .get::<azalea_entity::indexing::EntityIdIndex>(r.sim.entity)
        .unwrap()
        .get_by_minecraft_entity(boat)
        .unwrap();
    assert_eq!(
        **world.get::<azalea_entity::Position>(boat_entity).unwrap(),
        to
    );
    let moved = *r.sim.component::<azalea_entity::Position>();
    assert_eq!(
        (moved.x - rider.x, moved.z - rider.z),
        (2., 1.),
        "the rider keeps its seat"
    );
    // a vehicle move that isn't one detaches like any absurd move
    r.send_client(&ServerboundGamePacket::MoveVehicle(
        ServerboundMoveVehicle {
            pos: azalea_core::position::Vec3::new(f64::NAN, 0., 0.),
            look_direction: Default::default(),
            on_ground: true,
        },
    ));
    let got = r.server_recv(Duration::from_millis(300));
    assert!(
        !got.iter().any(|p| matches!(
            p,
            ServerboundGamePacket::MoveVehicle(m) if m.pos.x.is_nan()
        )),
        "not forwarded: {got:?}"
    );
    assert_eq!(r.controller(), Controller::Bot);
}

/// A vanilla client's tab list goes with its play listener at a
/// `StartConfiguration`. The extras kept for the replay (chat sessions,
/// listed, order, hat) stayed, and a player listed again by the next play
/// phase with fewer actions was replayed with the old phase's session.
#[test]
fn a_start_configuration_clears_the_kept_tab_extras() {
    use azalea_client::attach_hooks::{ReplayTabExtras, TabExtras};
    let _lock = init();
    let mut r = Harness::new();
    let mut extras = ReplayTabExtras::default();
    extras.0.insert(
        Uuid::from_u128(9),
        TabExtras {
            listed: true,
            ..TabExtras::default()
        },
    );
    let bot = r.sim.entity;
    r.sim.app.world_mut().entity_mut(bot).insert(extras);
    r.tick();
    assert_eq!(r.sim.component::<ReplayTabExtras>().0.len(), 1);
    r.server_send(&[azalea_protocol::packets::game::ClientboundStartConfiguration.into_variant()]);
    for _ in 0..10 {
        r.tick();
    }
    assert!(
        r.sim
            .get_component::<ReplayTabExtras>()
            .is_none_or(|e| e.0.is_empty())
    );
}

// --- spectators ---

const SPEC: Uuid = Uuid::from_u128(0x51);
const SPEC2: Uuid = Uuid::from_u128(0x52);

/// A second client link (a spectator's), on the same bot.
struct Extra {
    client: TcpStream,
    ccodec: FrameCodec,
}

impl Extra {
    fn send<P: ProtocolPacket + std::fmt::Debug>(&mut self, p: &P) {
        let raw = serialize_packet(p).unwrap();
        let wire = self.ccodec.encode(&raw);
        self.client.set_nonblocking(false).unwrap();
        self.client.write_all(&wire).unwrap();
        self.client.set_nonblocking(true).unwrap();
    }

    /// What arrived so far, without ticking.
    fn read(&mut self) -> Vec<Box<[u8]>> {
        let mut got = Vec::new();
        let mut buf = [0u8; 65536];
        loop {
            match self.client.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => self.ccodec.feed(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
        while let Some(f) = self.ccodec.next_frame().unwrap_or(None) {
            got.push(f);
        }
        got
    }
}

impl Harness {
    /// A harness whose spectator list holds `SPEC` and `SPEC2`; `pilot`:
    /// the pilot's link is handed over at the start.
    fn with_spectators(
        pre: Vec<ClientboundGamePacket>,
        pilot: bool,
        f: impl FnOnce(&mut AttachConfig),
    ) -> Self {
        Self::build(
            pre,
            |c| {
                c.refresh = RefreshMode::Off;
                c.spectator_allow = azalea_attach::AllowList::new([SPEC, SPEC2]);
                f(c);
            },
            None,
            pilot,
        )
    }

    /// A client link as the acceptor hands it over, admitted with the
    /// roles the allow lists give `uuid`. `buf`: the kernel buffers.
    fn join(&mut self, uuid: Uuid, name: &str, buf: Option<u32>) -> Extra {
        let (client, proxy_side, peer) = match buf {
            None => {
                let l = TcpListener::bind("127.0.0.1:0").unwrap();
                let client = TcpStream::connect(l.local_addr().unwrap()).unwrap();
                let (proxy_side, peer) = l.accept().unwrap();
                (client, proxy_side, peer)
            }
            Some(buf) => self.sim.rt.block_on(async {
                let l = tokio::net::TcpSocket::new_v4().unwrap();
                l.set_send_buffer_size(buf).unwrap();
                l.bind("127.0.0.1:0".parse().unwrap()).unwrap();
                let l = l.listen(1).unwrap();
                let c = tokio::net::TcpSocket::new_v4().unwrap();
                c.set_recv_buffer_size(buf).unwrap();
                let client = c.connect(l.local_addr().unwrap()).await.unwrap();
                let (proxy_side, peer) = l.accept().await.unwrap();
                (
                    client.into_std().unwrap(),
                    proxy_side.into_std().unwrap(),
                    peer,
                )
            }),
        };
        client.set_nonblocking(true).unwrap();
        proxy_side.set_nonblocking(true).unwrap();
        let mut codec = FrameCodec::new(FRAME_CAP);
        codec.threshold = Some(256);
        let mut ccodec = FrameCodec::new(FRAME_CAP);
        ccodec.threshold = Some(256);
        let control = uuid == PILOT;
        let spectate = uuid == SPEC || uuid == SPEC2 || uuid == PILOT;
        let r = self
            .port
            .admit_client(uuid, name, control, spectate, 4)
            .unwrap();
        r.deliver(ClientLink {
            stream: proxy_side,
            codec,
            peer,
            uuid,
            name: name.into(),
        });
        Extra { client, ccodec }
    }

    /// Ticks until `until` holds for what `x` received (or 3 s).
    fn recv_extra(
        &mut self,
        x: &mut Extra,
        until: impl Fn(&[Box<[u8]>]) -> bool,
    ) -> Vec<Box<[u8]>> {
        let mut got = Vec::new();
        let t0 = Instant::now();
        while !until(&got) && t0.elapsed() < Duration::from_secs(3) {
            self.tick();
            got.extend(x.read());
        }
        got
    }

    /// A spectator's join: its configuration replay, its finish, the
    /// replay of the bot's world with the bot as another player.
    fn spectator_in(&mut self, x: &mut Extra) -> Vec<Box<[u8]>> {
        let cfg = self.recv_extra(x, |g| {
            g.last().is_some_and(|f| {
                matches!(
                    decode::<ClientboundConfigPacket>(f),
                    Ok(ClientboundConfigPacket::FinishConfiguration(_))
                )
            })
        });
        assert_eq!(
            cfg_names(&cfg).last().copied(),
            Some("finish_configuration"),
            "{:?}",
            cfg_names(&cfg)
        );
        x.send(&ServerboundConfigPacket::FinishConfiguration(
            ServerboundFinishConfiguration,
        ));
        self.recv_extra(x, |g| {
            names_game(g).contains(&"add_entity")
                && names_game(g).contains(&"level_chunk_with_light")
                && names_game(g).contains(&"system_chat")
        })
    }
}

/// The client's own reconfiguration into a new view: the `StartConfiguration`,
/// the client's ack, the configuration replay up to its finish, the client's
/// finish; the play frames of the new view until `until`.
fn reconfigure(r: &mut Harness, until: impl Fn(&[Box<[u8]>]) -> bool) -> Vec<Box<[u8]>> {
    use azalea_protocol::packets::game::ServerboundConfigurationAcknowledged;
    let start = r.recv(|g| names_game(g).contains(&"start_configuration"));
    assert!(
        names_game(&start).contains(&"start_configuration"),
        "{:?}",
        names_game(&start)
    );
    r.send_client(&ServerboundGamePacket::ConfigurationAcknowledged(
        ServerboundConfigurationAcknowledged,
    ));
    let cfg = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    assert_eq!(
        cfg_names(&cfg),
        ["registry_data", "finish_configuration"],
        "the configuration replayed"
    );
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    r.recv(until)
}

fn decoded(frames: &[Box<[u8]>]) -> Vec<ClientboundGamePacket> {
    frames
        .iter()
        .filter_map(|f| decode::<ClientboundGamePacket>(f).ok())
        .collect()
}

fn swing(id: i32) -> ClientboundGamePacket {
    use azalea_core::entity_id::MinecraftEntityId;
    use azalea_protocol::packets::game::{ClientboundAnimate, c_animate::AnimationAction};
    ClientboundAnimate {
        id: MinecraftEntityId(id),
        action: AnimationAction::SwingMainHand,
    }
    .into_variant()
}

/// The entity id of the first swing in `frames`.
fn swung(frames: &[Box<[u8]>]) -> Option<i32> {
    decoded(frames).iter().find_map(|p| match p {
        ClientboundGamePacket::Animate(a) => Some(a.id.0),
        _ => None,
    })
}

/// The proxy's own `to_human` for a client link other than the harness's.
fn extra_to_human(r: &mut Harness, x: &mut Extra) {
    let _ = r.recv_extra(x, |g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    x.send(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    let _ = r.recv_extra(x, |g| {
        names_game(g)
            .iter()
            .filter(|n| **n == "player_position")
            .count()
            == 2
    });
    for _ in 0..2 {
        x.send(&ServerboundGamePacket::AcceptTeleportation(
            ServerboundAcceptTeleportation { id: 1 },
        ));
        r.tick();
    }
    let _ = r.recv_extra(x, |g| names_game(g).contains(&"system_chat"));
    assert_eq!(r.controller(), Controller::Human);
}

fn is_chat_frame(f: &[u8], text: &str) -> bool {
    matches!(
        decode::<ClientboundGamePacket>(f),
        Ok(ClientboundGamePacket::SystemChat(c)) if c.content.to_string().contains(text)
    )
}

/// Spectate and control again: the bot gets control back as at a
/// detach and the client stays, moved into a spectator's view (a login of
/// its own, spectator mode, the bot as another player with an unlisted tab
/// entry); the server's packets for the bot reach that player; nothing the
/// client sends reaches the server but app commands are taken; then the
/// spectator takes control again through a fresh replay and handover.
#[test]
fn spectate_and_take_control_again() {
    use azalea_attach::spectator::{FAKE_BOT_ID, SPECTATOR_ID, fake_uuid};
    use azalea_core::{entity_id::MinecraftEntityId, game_type::GameMode};
    use azalea_protocol::packets::game::ServerboundChatCommand;
    let _lock = init();
    let mut r = Harness::new();
    r.port.set_command_prefix(Some("pp".into()));
    to_human(&mut r);
    let _ = r.port.take_interventions();
    let bot_uuid = r
        .sim
        .component::<azalea_client::player::GameProfileComponent>()
        .0
        .uuid;
    assert!(r.port.request_spectate());

    // the client's view: a login of its own in spectator mode, its own tab
    // entry in spectator mode, the bot as another player
    let view = reconfigure(&mut r, |g| {
        names_game(g).contains(&"add_entity") && names_game(g).contains(&"level_chunk_with_light")
    });
    let packets = decoded(&view);
    let n = names_game(&view);
    assert_eq!(n[0], "login", "{n:?}");
    let ClientboundGamePacket::Login(login) = &packets[0] else {
        panic!()
    };
    assert_eq!(login.player_id, MinecraftEntityId(SPECTATOR_ID));
    assert_ne!(login.player_id, MinecraftEntityId(0), "not the bot's id");
    assert_eq!(login.common.game_type, GameMode::Spectator);
    let fake = fake_uuid(bot_uuid);
    let tab: Vec<_> = packets
        .iter()
        .filter_map(|p| match p {
            ClientboundGamePacket::PlayerInfoUpdate(u) => Some(u.entries.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    let fake_entry = tab
        .iter()
        .find(|e| e.profile.uuid == fake)
        .expect("the bot's player's tab entry");
    assert!(!fake_entry.listed, "unlisted");
    assert_eq!(fake_entry.profile.name, "azalea");
    if let Some(own) = tab.iter().find(|e| e.profile.uuid == bot_uuid) {
        assert_eq!(own.game_mode, GameMode::Spectator);
    }
    let add = packets
        .iter()
        .find_map(|p| match p {
            ClientboundGamePacket::AddEntity(a) if a.id.0 == FAKE_BOT_ID => Some(a),
            _ => None,
        })
        .expect("the bot's player spawned");
    assert_eq!(add.uuid, fake);
    assert_eq!(
        add.entity_type,
        azalea_registry::builtin::EntityKind::Player
    );
    let tab_at = n.iter().position(|x| *x == "player_info_update").unwrap();
    let add_at = n.iter().position(|x| *x == "add_entity").unwrap();
    assert!(tab_at < add_at, "the tab entry first: {n:?}");
    for own in ["set_health", "container_set_content", "set_held_slot"] {
        assert!(!n.contains(&own), "{own} is the client's own: {n:?}");
    }
    // its camera follows the bot's player
    assert!(
        packets.iter().any(|p| matches!(
            p,
            ClientboundGamePacket::SetCamera(c) if c.camera_id.0 == FAKE_BOT_ID
        )),
        "{n:?}"
    );
    // the bot has control again; the app sees nobody attached
    assert_eq!(r.controller(), Controller::Bot);
    assert!(!r.sim.has_component::<GameplayGate>());
    assert!(!r.sim.has_component::<azalea_entity::Frozen>());
    assert!(!r.sim.component::<AutoReplies>().teleport_accept.muted);
    assert!(r.port.attached().is_none(), "the control slot is free");
    let s = r.port.spectators();
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].uuid, PILOT);
    let i = r.port.take_interventions();
    assert!(
        i.iter().any(|i| i.kind == InterventionKind::Spectate),
        "{i:?}"
    );
    // the spectator confirms its place: swallowed
    r.send_client(&ServerboundGamePacket::AcceptTeleportation(
        ServerboundAcceptTeleportation { id: 1 },
    ));

    // the server's packets for the bot reach the bot's player; a ping is
    // the bot's to answer
    let _ = r.server_recv(Duration::from_millis(100));
    r.server_send(&[swing(0), ClientboundPing { id: 77 }.into_variant()]);
    let got = r.recv(|g| names_game(g).contains(&"animate"));
    assert_eq!(swung(&got), Some(FAKE_BOT_ID));
    assert!(
        !names_game(&got).contains(&"ping"),
        "{:?}",
        names_game(&got)
    );

    // nothing the client sends reaches the server; app commands are taken
    r.send_client(&ServerboundGamePacket::MovePlayerPos(
        ServerboundMovePlayerPos {
            pos: azalea_core::position::Vec3::new(1234.5, 70., 8.5),
            flags: MoveFlags::default(),
        },
    ));
    r.send_client(&ServerboundGamePacket::ChatCommand(
        ServerboundChatCommand {
            command: "tp 1 2 3".into(),
        },
    ));
    r.send_client(&ServerboundGamePacket::Pong(ServerboundPong { id: 77 }));
    r.send_client(&ServerboundGamePacket::ChatCommand(
        ServerboundChatCommand {
            command: "pp status".into(),
        },
    ));
    let sent = r.server_recv(Duration::from_millis(400));
    assert_eq!(
        sent.iter()
            .filter(|p| matches!(p, ServerboundGamePacket::Pong(p) if p.id == 77))
            .count(),
        1,
        "the bot answers the ping, once: {sent:?}"
    );
    assert!(
        !sent.iter().any(|p| matches!(
            p,
            ServerboundGamePacket::MovePlayerPos(m) if m.pos.x == 1234.5
        ) || matches!(p, ServerboundGamePacket::ChatCommand(_))),
        "nothing of the spectator's: {sent:?}"
    );
    assert_eq!(r.port.take_commands(), ["pp status"]);
    assert_eq!(r.port.spectators().len(), 1, "still connected");
    assert_eq!(r.controller(), Controller::Bot);

    // the bot respawns: the spectator's respawn stays in spectator mode, its
    // teleport is the bot's (not shown), then the spectator is placed at the
    // bot's new position and the bot's player spawned again
    r.server_send(&[
        azalea_protocol::packets::game::ClientboundRespawn {
            common: default_login_packet().common,
            data_to_keep: 0,
        }
        .into_variant(),
        ClientboundPlayerPosition {
            id: 9,
            change: PositionMoveRotation {
                pos: azalea_core::position::Vec3::new(30.5, 72., 8.5),
                delta: azalea_core::position::Vec3::ZERO,
                look_direction: Default::default(),
            },
            relative: RelativeMovements::all_absolute(),
        }
        .into_variant(),
    ]);
    let got = r.recv(|g| names_game(g).contains(&"add_entity"));
    let got = decoded(&got);
    let respawn = got.iter().position(|p| {
        matches!(p, ClientboundGamePacket::Respawn(r) if r.common.game_type == GameMode::Spectator)
    });
    let placed = got.iter().position(|p| {
        matches!(p, ClientboundGamePacket::PlayerPosition(t)
            if t.change.pos == azalea_core::position::Vec3::new(30.5, 72., 8.5) && t.id != 9)
    });
    let spawned = got
        .iter()
        .position(|p| matches!(p, ClientboundGamePacket::AddEntity(a) if a.id.0 == FAKE_BOT_ID));
    assert!(
        respawn.is_some() && respawn < placed && placed < spawned,
        "{got:?}"
    );
    // (a follow update of the camera may come before the respawn, by time)
    assert_eq!(
        got.iter()
            .filter(|p| matches!(p, ClientboundGamePacket::PlayerPosition(t)
                if t.change.pos == azalea_core::position::Vec3::new(30.5, 72., 8.5)))
            .count(),
        1,
        "the bot's own teleport is not the spectator's"
    );
    assert!(
        !got.iter()
            .any(|p| matches!(p, ClientboundGamePacket::PlayerPosition(t) if t.id == 9)),
        "the bot's own teleport is not the spectator's"
    );
    r.send_client(&ServerboundGamePacket::AcceptTeleportation(
        ServerboundAcceptTeleportation { id: 2 },
    ));
    let sent = r.server_recv(Duration::from_millis(300));
    assert!(
        sent.iter()
            .any(|p| matches!(p, ServerboundGamePacket::AcceptTeleportation(a) if a.id == 9)),
        "the bot confirms its teleport: {sent:?}"
    );
    assert!(
        !sent
            .iter()
            .any(|p| matches!(p, ServerboundGamePacket::AcceptTeleportation(a) if a.id == 2)),
        "{sent:?}"
    );

    // the spectator takes control again: a fresh replay as the bot's player
    // and the handover
    assert!(r.port.request_control(PILOT));
    let pilot = reconfigure(&mut r, |g| {
        names_game(g)
            .iter()
            .filter(|n| **n == "player_position")
            .count()
            == 2
    });
    let n = names_game(&pilot);
    assert_eq!(n[0], "login", "{n:?}");
    assert!(matches!(
        decode::<ClientboundGamePacket>(&pilot[0]),
        Ok(ClientboundGamePacket::Login(l)) if l.player_id == MinecraftEntityId(0)
    ));
    assert_eq!(r.controller(), Controller::Handover);
    for _ in 0..2 {
        r.send_client(&ServerboundGamePacket::AcceptTeleportation(
            ServerboundAcceptTeleportation { id: 1 },
        ));
        r.tick();
    }
    let _ = r.recv(|g| names_game(g).contains(&"system_chat"));
    assert_eq!(r.controller(), Controller::Human);
    assert_eq!(r.port.attached().unwrap().phase, AttachPhase::Human);
    assert!(r.port.spectators().is_empty(), "it controls now");
    assert!(r.sim.has_component::<GameplayGate>());
    assert!(
        r.port
            .take_interventions()
            .iter()
            .any(|i| i.kind == InterventionKind::Attach)
    );
    // and the client's moves reach the server again
    let here = *r.sim.component::<azalea_entity::Position>();
    r.send_client(&ServerboundGamePacket::MovePlayerPos(
        ServerboundMovePlayerPos {
            pos: azalea_core::position::Vec3::new(9.5, here.y, 8.5),
            flags: MoveFlags {
                on_ground: true,
                horizontal_collision: false,
            },
        },
    ));
    let fwd = r.server_recv(Duration::from_millis(300));
    assert!(
        fwd.iter()
            .any(|p| matches!(p, ServerboundGamePacket::MovePlayerPos(m) if m.pos.x == 9.5)),
        "{fwd:?}"
    );
    // a detach still disconnects
    r.port.arm_detach(None);
    let _ = r.take_interventions_until_detach();
    assert!(r.port.attached().is_none());
    assert_eq!(r.controller(), Controller::Bot);
}

/// A panic in the proxy while a client spectates: the client is
/// disconnected, the bot keeps control and its session, storage goes off.
#[test]
fn a_panic_while_spectating_disconnects_the_spectator() {
    // the alerts are warnings
    let _lock = init_expecting_errors();
    let mut r = Harness::new();
    to_human(&mut r);
    assert!(r.port.request_spectate());
    let _ = reconfigure(&mut r, |g| names_game(g).contains(&"add_entity"));
    assert_eq!(r.port.spectators().len(), 1);
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let e = r.sim.entity;
    r.sim
        .app
        .world_mut()
        .entity_mut(e)
        .insert(azalea_attach::plugin::PanicInProxy);
    r.tick();
    r.tick();
    std::panic::set_hook(prev);
    assert_eq!(r.port.counter("proxy_panics_total"), 1);
    assert!(r.port.spectators().is_empty(), "the spectator went");
    assert_eq!(r.controller(), Controller::Bot);
    assert!(
        !r.sim
            .has_component::<azalea_client::attach_hooks::ReplayStorage>()
    );
    // its link was closed: the client reads to the end
    let frames = client_frames_for(&mut r, Duration::from_millis(300));
    assert!(
        names_game(&frames).contains(&"disconnect"),
        "{:?}",
        names_game(&frames)
    );
    // the bot's session goes on
    r.server_send(&[ClientboundPing { id: 5 }.into_variant()]);
    let sent = r.server_recv(Duration::from_millis(300));
    assert!(
        sent.iter()
            .any(|p| matches!(p, ServerboundGamePacket::Pong(p) if p.id == 5)),
        "{sent:?}"
    );
}

/// The app's commands and chat prefix are taken from a spectator as from
/// the pilot, and nothing else it says reaches the server; the app's
/// notices and packets reach it.
#[test]
fn app_commands_chat_notices_and_packets_work_while_spectating() {
    use azalea_protocol::packets::game::{
        ClientboundSetChunkCacheCenter, ServerboundChat, ServerboundChatCommand,
        ServerboundCommandSuggestion,
    };
    let _lock = init();
    let mut r = Harness::new();
    r.port.set_command_prefix(Some("pp".into()));
    r.port.set_app_commands(["status".to_owned()]);
    r.port.set_chat_prefix(Some("!".into()));
    to_human(&mut r);
    assert!(r.port.request_spectate());
    let _ = reconfigure(&mut r, |g| {
        names_game(g).contains(&"add_entity") && names_game(g).contains(&"system_chat")
    });
    let _ = r.server_recv(Duration::from_millis(100));
    let chat = |m: &str| {
        ServerboundGamePacket::Chat(ServerboundChat {
            message: m.to_owned(),
            timestamp: 0,
            salt: 0,
            signature: None,
            last_seen_messages: Default::default(),
        })
    };
    let command = |c: &str| {
        ServerboundGamePacket::ChatCommand(ServerboundChatCommand {
            command: c.to_owned(),
        })
    };
    for p in [
        command("pp help"),
        command("STATUS on"),
        chat("!killaura off"),
        ServerboundGamePacket::CommandSuggestion(ServerboundCommandSuggestion {
            id: 1,
            command: "home ".to_owned(),
        }),
        command("home"),
        chat("hello"),
    ] {
        r.send_client(&p);
        r.tick();
    }
    let seen = r.server_recv(Duration::from_millis(400));
    assert!(
        !seen.iter().any(|p| matches!(
            p,
            ServerboundGamePacket::Chat(_)
                | ServerboundGamePacket::ChatCommand(_)
                | ServerboundGamePacket::ChatCommandSigned(_)
                | ServerboundGamePacket::CommandSuggestion(_)
        )),
        "{seen:?}"
    );
    let cmds = r.port.take_app_commands();
    assert_eq!(
        cmds.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
        ["pp help", "STATUS on", "killaura off"]
    );
    assert!(cmds.iter().all(|c| c.spectator && c.uuid == PILOT));
    assert_eq!(r.port.counter("proxy_app_commands_total"), 3);
    assert_eq!(
        r.port.counter("proxy_spectator_client_dropped_total{chat}"),
        2
    );
    // told once that chat doesn't go anywhere
    let told = r.recv(|g| g.iter().any(|f| is_chat_frame(f, "don't reach the server")));
    assert!(
        told.iter()
            .any(|f| is_chat_frame(f, "don't reach the server"))
    );

    // the app's notice and packet reach the spectator
    r.port.notice("hello spectators".into());
    r.port
        .send_to_client([ClientboundSetChunkCacheCenter { x: 3, z: 4 }.into_variant()]);
    let got = r.recv(|g| {
        g.iter().any(|f| is_chat_frame(f, "hello spectators"))
            && names_game(g).contains(&"set_chunk_cache_center")
    });
    assert!(got.iter().any(|f| is_chat_frame(f, "hello spectators")));
    assert!(decoded(&got).iter().any(|p| matches!(
        p,
        ClientboundGamePacket::SetChunkCacheCenter(c) if c.x == 3 && c.z == 4
    )));
}

/// Another allowed client joins as a spectator while the pilot controls:
/// the pilot's attach is as it was, the spectator gets a view of its own
/// (several can), the server's packets reach both, and nothing the
/// spectator sends reaches the server. The pilot leaving leaves the
/// spectators; the last spectator leaving turns the storage off.
#[test]
fn spectators_join_while_a_pilot_controls() {
    use azalea_attach::spectator::{FAKE_BOT_ID, SPECTATOR_ID};
    use azalea_core::{entity_id::MinecraftEntityId, game_type::GameMode};
    use azalea_protocol::packets::game::ServerboundChatCommand;
    let _lock = init();
    let mut r = Harness::with_spectators(Vec::new(), true, |_| {});
    r.port.set_command_prefix(Some("pp".into()));
    to_human(&mut r);

    let mut s = r.join(SPEC, "watcher", None);
    let view = r.spectator_in(&mut s);
    let packets = decoded(&view);
    let ClientboundGamePacket::Login(login) = &packets[0] else {
        panic!("{:?}", names_game(&view))
    };
    assert_eq!(login.player_id, MinecraftEntityId(SPECTATOR_ID));
    assert_eq!(login.common.game_type, GameMode::Spectator);
    assert!(
        packets
            .iter()
            .any(|p| matches!(p, ClientboundGamePacket::AddEntity(a) if a.id.0 == FAKE_BOT_ID))
    );
    // the pilot is as it was
    assert_eq!(r.controller(), Controller::Human);
    let a = r.port.attached().unwrap();
    assert_eq!((a.uuid, a.phase), (PILOT, AttachPhase::Human));
    let sp = r.port.spectators();
    assert_eq!(sp.len(), 1);
    assert_eq!(sp[0].uuid, SPEC);
    assert!(r.sim.has_component::<GameplayGate>());

    // a second spectator
    let mut s2 = r.join(SPEC2, "watcher2", None);
    let _ = r.spectator_in(&mut s2);
    assert_eq!(r.port.spectators().len(), 2);

    // what the server sends reaches the pilot as it is and the spectators
    // with the bot's entity id mapped to its player
    let _ = r.server_recv(Duration::from_millis(100));
    r.server_send(&[swing(0)]);
    let pilot_got = r.recv(|g| names_game(g).contains(&"animate"));
    assert_eq!(swung(&pilot_got), Some(0));
    for x in [&mut s, &mut s2] {
        let got = r.recv_extra(x, |g| names_game(g).contains(&"animate"));
        assert_eq!(swung(&got), Some(FAKE_BOT_ID));
    }

    // nothing a spectator sends reaches the server; its app commands do
    // reach the app
    s.send(&ServerboundGamePacket::MovePlayerPos(
        ServerboundMovePlayerPos {
            pos: azalea_core::position::Vec3::new(1234.5, 70., 8.5),
            flags: MoveFlags::default(),
        },
    ));
    s.send(&ServerboundGamePacket::ChatCommand(
        ServerboundChatCommand {
            command: "tp 1 2 3".into(),
        },
    ));
    s.send(&ServerboundGamePacket::ChatCommand(
        ServerboundChatCommand {
            command: "pp status".into(),
        },
    ));
    let sent = r.server_recv(Duration::from_millis(400));
    assert!(
        !sent.iter().any(|p| matches!(
            p,
            ServerboundGamePacket::MovePlayerPos(m) if m.pos.x == 1234.5
        ) || matches!(p, ServerboundGamePacket::ChatCommand(_))),
        "{sent:?}"
    );
    let cmds = r.port.take_app_commands();
    assert_eq!(cmds.len(), 1);
    assert_eq!((cmds[0].text.as_str(), cmds[0].uuid), ("pp status", SPEC));
    assert!(cmds[0].spectator);
    // the pilot still plays
    let here = *r.sim.component::<azalea_entity::Position>();
    r.send_client(&ServerboundGamePacket::MovePlayerPos(
        ServerboundMovePlayerPos {
            pos: azalea_core::position::Vec3::new(9.5, here.y, 8.5),
            flags: MoveFlags {
                on_ground: true,
                horizontal_collision: false,
            },
        },
    ));
    let fwd = r.server_recv(Duration::from_millis(300));
    assert!(
        fwd.iter()
            .any(|p| matches!(p, ServerboundGamePacket::MovePlayerPos(m) if m.pos.x == 9.5)),
        "{fwd:?}"
    );

    // the pilot detaches: the spectators stay, storage with them
    r.port.arm_detach(None);
    let _ = r.take_interventions_until_detach();
    assert!(r.port.attached().is_none());
    assert_eq!(r.port.spectators().len(), 2);
    assert!(
        r.sim
            .has_component::<azalea_client::attach_hooks::ReplayStorage>()
    );
    assert_eq!(r.controller(), Controller::Bot);
    r.server_send(&[swing(0)]);
    let got = r.recv_extra(&mut s, |g| names_game(g).contains(&"animate"));
    assert_eq!(swung(&got), Some(FAKE_BOT_ID));

    // a spectator disconnected by the owner; the last one's leaving turns
    // the storage off
    assert!(r.port.request_kick(SPEC));
    assert!(!r.port.request_kick(PILOT), "not a spectator");
    let _ = r.recv_extra(&mut s, |_| false);
    assert_eq!(r.port.spectators().len(), 1);
    drop(s2);
    let t0 = Instant::now();
    while !r.port.spectators().is_empty() && t0.elapsed() < Duration::from_secs(3) {
        r.tick();
    }
    assert!(r.port.spectators().is_empty());
    r.tick();
    assert!(
        !r.sim
            .has_component::<azalea_client::attach_hooks::ReplayStorage>()
    );
}

/// A client that may only spectate: it watches with nobody in control and
/// while someone is, and it cannot take control, however it asks. A client
/// that may control still attaches while spectators watch.
#[test]
fn a_spectator_only_client_cannot_take_control() {
    let _lock = init();
    let mut r = Harness::with_spectators(Vec::new(), false, |_| {});
    // nobody controls: the spectator is taken, gets its view, and the slot
    // and the bot are free
    let mut s = r.join(SPEC, "watcher", None);
    assert!(r.port.attached().is_some_and(|a| a.spectator_only));
    let view = r.spectator_in(&mut s);
    assert_eq!(names_game(&view)[0], "login");
    assert!(r.port.attached().is_none(), "the slot is free");
    assert_eq!(r.port.spectators().len(), 1);
    assert_eq!(r.controller(), Controller::Bot);
    assert!(!r.sim.has_component::<GameplayGate>());

    // it asks for control with nobody in the way: refused, told
    assert!(r.port.request_control(SPEC));
    let got = r.recv_extra(&mut s, |g| {
        g.iter().any(|f| is_chat_frame(f, "only spectate"))
    });
    assert!(got.iter().any(|f| is_chat_frame(f, "only spectate")));
    assert!(r.port.attached().is_none());
    assert_eq!(r.controller(), Controller::Bot);
    assert_eq!(r.port.spectators().len(), 1);

    // the pilot attaches while it watches, with no refresh
    let mut p = r.join(PILOT, "pilot", None);
    extra_to_human(&mut r, &mut p);
    assert_eq!(r.port.attached().unwrap().uuid, PILOT);
    assert_eq!(r.port.spectators().len(), 1);
    // and the spectator still cannot take over
    assert!(r.port.request_control(SPEC));
    for _ in 0..30 {
        r.tick();
    }
    assert_eq!(r.port.attached().unwrap().uuid, PILOT);
    assert_eq!(r.controller(), Controller::Human);
    assert_eq!(r.port.spectators()[0].uuid, SPEC);
}

/// A spectator that doesn't read is dropped once its queue is over the cap;
/// the bot, the pilot and the other spectator don't wait for it.
#[test]
fn a_slow_spectator_is_dropped_and_nobody_waits_for_it() {
    let _lock = init();
    let mut r = Harness::with_spectators(Vec::new(), true, |c| {
        c.spectator_queue_cap = 256 << 10;
    });
    to_human(&mut r);
    // 8 KiB kernel buffers, so what it doesn't read backs up at once
    let mut slow = r.join(SPEC, "slow", Some(8192));
    let _ = r.spectator_in(&mut slow);
    let mut fast = r.join(SPEC2, "fast", None);
    let _ = r.spectator_in(&mut fast);
    assert_eq!(r.port.spectators().len(), 2);
    let _ = r.port.take_interventions();

    let t0 = Instant::now();
    let mut n = 0;
    while r.port.spectators().len() == 2 && t0.elapsed() < Duration::from_secs(10) {
        let batch: Vec<_> = (0..20).map(|_| noise_fill(n + 1)).collect();
        n += 20;
        r.server_send(&batch);
        // the others read
        let _ = r.recv(|_| true);
        let _ = fast.read();
        r.tick();
    }
    let left = r.port.spectators();
    assert_eq!(left.len(), 1, "after {n} frames");
    assert_eq!(left[0].uuid, SPEC2);
    let i = r.port.take_interventions();
    let gone = i
        .iter()
        .find(|i| i.kind == InterventionKind::Detach && i.uuid == SPEC)
        .expect("the slow spectator's detach");
    assert!(gone.reason.contains("too slow"), "{}", gone.reason);
    // the pilot and the bot go on
    assert_eq!(r.controller(), Controller::Human);
    assert_eq!(r.port.attached().unwrap().uuid, PILOT);
    let _ = r.server_recv(Duration::from_millis(100));
    r.server_send(&[ClientboundPing { id: 99 }.into_variant()]);
    let got = r.recv(|g| names_game(g).contains(&"ping"));
    assert!(names_game(&got).contains(&"ping"), "the pilot's ping");
    r.send_client(&ServerboundGamePacket::Pong(ServerboundPong { id: 99 }));
    let sent = r.server_recv(Duration::from_millis(300));
    assert!(
        sent.iter()
            .any(|p| matches!(p, ServerboundGamePacket::Pong(p) if p.id == 99)),
        "{sent:?}"
    );
    // the fast one still gets the stream
    r.server_send(&[swing(0)]);
    let got = r.recv_extra(&mut fast, |g| names_game(g).contains(&"animate"));
    assert!(names_game(&got).contains(&"animate"));
}

/// The camera: locked to the bot's player by default, free flight on
/// request (and the spectator placed at the bot), locked again later.
#[test]
fn the_spectators_camera_follows_the_bot_or_flies_free() {
    use azalea_attach::spectator::{FAKE_BOT_ID, SPECTATOR_ID};
    let _lock = init();
    let mut r = Harness::with_spectators(Vec::new(), true, |_| {});
    to_human(&mut r);
    let cams = |frames: &[Box<[u8]>]| -> Vec<i32> {
        decoded(frames)
            .iter()
            .filter_map(|p| match p {
                ClientboundGamePacket::SetCamera(c) => Some(c.camera_id.0),
                _ => None,
            })
            .collect()
    };
    let mut s = r.join(SPEC, "watcher", None);
    let view = r.spectator_in(&mut s);
    assert_eq!(cams(&view), [FAKE_BOT_ID]);

    r.port.set_follow(false);
    let got = r.recv_extra(&mut s, |g| !cams(g).is_empty());
    assert_eq!(cams(&got), [SPECTATOR_ID]);
    assert!(
        names_game(&got).contains(&"player_position"),
        "free flight starts at the bot: {:?}",
        names_game(&got)
    );
    r.port.set_follow(true);
    let got = r.recv_extra(&mut s, |g| !cams(g).is_empty());
    assert_eq!(cams(&got), [FAKE_BOT_ID]);

    // a spectator joining later gets the current setting
    r.port.set_follow(false);
    let mut s2 = r.join(SPEC2, "second", None);
    let view = r.spectator_in(&mut s2);
    assert!(
        cams(&view).iter().all(|c| *c == SPECTATOR_ID),
        "{:?}",
        cams(&view)
    );
}

// --- action limiter, chat history, coordinate obfuscation ---

use azalea_attach::{CoordObf, Limits};

fn refusals(r: &Harness) -> u64 {
    r.port
        .counters()
        .iter()
        .filter(|(k, _)| k.starts_with("proxy_limit_refused_total"))
        .map(|(_, v)| *v)
        .sum()
}

fn limiter_chat(m: &str) -> ServerboundGamePacket {
    ServerboundGamePacket::Chat(azalea_protocol::packets::game::ServerboundChat {
        message: m.to_owned(),
        timestamp: 0,
        salt: 0,
        signature: None,
        last_seen_messages: Default::default(),
    })
}

fn limiter_command(c: &str) -> ServerboundGamePacket {
    ServerboundGamePacket::ChatCommand(azalea_protocol::packets::game::ServerboundChatCommand {
        command: c.to_owned(),
    })
}

fn refused_notices(frames: &[Box<[u8]>]) -> usize {
    frames
        .iter()
        .filter(|f| is_chat_frame(f, "[attach] refused"))
        .count()
}

/// A move past the distance is not forwarded, the client is teleported back
/// (with its rotation left alone), its accept stays with the proxy, and
/// moves inside the distance go on.
#[test]
fn the_limiter_holds_the_pilot_to_its_distance() {
    use azalea_core::position::Vec3;
    let _lock = init();
    let mut r = Harness::new();
    to_human(&mut r);
    r.port.set_limits(
        Some(PILOT),
        Limits {
            movement_distance: Some(5.),
            ..Limits::default()
        },
    );
    let _ = r.server_recv(Duration::from_millis(100));
    let mv = |x: f64| {
        ServerboundGamePacket::MovePlayerPos(ServerboundMovePlayerPos {
            pos: Vec3::new(x, 70., 8.5),
            flags: MoveFlags::default(),
        })
    };
    r.send_client(&mv(10.5));
    r.tick();
    let seen = r.server_recv(Duration::from_millis(200));
    assert!(
        seen.iter()
            .any(|p| matches!(p, ServerboundGamePacket::MovePlayerPos(m) if m.pos.x == 10.5))
    );

    r.send_client(&mv(20.5));
    r.send_client(&mv(21.5));
    let frames = r.recv(|g| names_game(g).contains(&"player_position"));
    let seen = r.server_recv(Duration::from_millis(200));
    assert!(
        !seen
            .iter()
            .any(|p| matches!(p, ServerboundGamePacket::MovePlayerPos(m) if m.pos.x > 11.)),
        "{seen:?}"
    );
    let fixes: Vec<_> = decoded(&frames)
        .into_iter()
        .filter_map(|p| match p {
            ClientboundGamePacket::PlayerPosition(p) => Some(p),
            _ => None,
        })
        .collect();
    assert_eq!(fixes.len(), 1, "one correction while it is open");
    assert_eq!(fixes[0].change.pos.x, 10.5, "back to what the server has");
    assert!(fixes[0].relative.y_rot && fixes[0].relative.x_rot);
    assert_eq!(refused_notices(&frames), 1);
    // the accept and the echo behind it stay with the proxy
    r.send_client(&ServerboundGamePacket::AcceptTeleportation(
        ServerboundAcceptTeleportation { id: fixes[0].id },
    ));
    r.tick();
    r.send_client(&mv(11.5));
    let seen = r.server_recv(Duration::from_millis(300));
    assert!(
        !seen
            .iter()
            .any(|p| matches!(p, ServerboundGamePacket::AcceptTeleportation(_))),
        "{seen:?}"
    );
    assert!(
        seen.iter()
            .any(|p| matches!(p, ServerboundGamePacket::MovePlayerPos(m) if m.pos.x == 11.5))
    );
    assert!(refusals(&r) >= 2);
}

/// `allow_movement: false` refuses any position change; looking around and
/// a position repeated as it is go on.
#[test]
fn the_limiter_can_forbid_movement_and_height() {
    use azalea_core::position::Vec3;
    let _lock = init();
    let mut r = Harness::new();
    to_human(&mut r);
    r.port.set_limits(
        None,
        Limits {
            allow_movement: false,
            ..Limits::default()
        },
    );
    let _ = r.server_recv(Duration::from_millis(100));
    r.send_client(&ServerboundGamePacket::MovePlayerPos(
        ServerboundMovePlayerPos {
            pos: Vec3::new(9.5, 70., 8.5),
            flags: MoveFlags::default(),
        },
    ));
    let frames = r.recv(|g| names_game(g).contains(&"player_position"));
    let home = decoded(&frames)
        .into_iter()
        .find_map(|p| match p {
            ClientboundGamePacket::PlayerPosition(p) => Some(p.change.pos),
            _ => None,
        })
        .expect("a correction");
    r.send_client(&ServerboundGamePacket::AcceptTeleportation(
        ServerboundAcceptTeleportation { id: 1 },
    ));
    r.tick();
    r.send_client(&ServerboundGamePacket::MovePlayerPos(
        ServerboundMovePlayerPos {
            pos: home,
            flags: MoveFlags::default(),
        },
    ));
    let seen = r.server_recv(Duration::from_millis(300));
    let at: Vec<f64> = seen
        .iter()
        .filter_map(|p| match p {
            ServerboundGamePacket::MovePlayerPos(m) => Some(m.pos.x),
            _ => None,
        })
        .collect();
    assert_eq!(at, [home.x], "only the position it already had");
    // the lowest y
    r.port.set_limits(
        None,
        Limits {
            movement_min_y: Some(69.),
            ..Limits::default()
        },
    );
    r.send_client(&ServerboundGamePacket::MovePlayerPos(
        ServerboundMovePlayerPos {
            pos: Vec3::new(8.5, 60., 8.5),
            flags: MoveFlags::default(),
        },
    ));
    let frames = r.recv(|g| names_game(g).contains(&"player_position"));
    assert!(names_game(&frames).contains(&"player_position"));
}

/// Chat, server commands, book signing and respawn are refused and never
/// reach the server; the app's commands and chat prefix still work with
/// every limit on, and the notice comes at most once a second.
#[test]
fn the_limiter_refuses_chat_and_commands_but_not_the_apps() {
    use azalea_protocol::packets::game::{
        ServerboundClientCommand, ServerboundEditBook, s_client_command::Action,
    };
    let _lock = init();
    let mut r = Harness::new();
    r.port.set_command_prefix(Some("pp".into()));
    r.port.set_app_commands(["status".to_owned()]);
    r.port.set_chat_prefix(Some("!".into()));
    to_human(&mut r);
    r.port.set_limits(
        None,
        Limits {
            allow_movement: false,
            allow_inventory: false,
            allow_block_breaking: false,
            allow_interact: false,
            allow_ender_chest: false,
            allow_use_item: false,
            allow_book_signing: false,
            allow_chat: false,
            allow_server_commands: false,
            allow_respawn: false,
            ..Limits::default()
        },
    );
    let _ = r.server_recv(Duration::from_millis(100));
    for p in [
        limiter_chat("hello"),
        limiter_command("home"),
        limiter_command("pp help"),
        limiter_command("STATUS on"),
        limiter_chat("!tool x"),
        ServerboundGamePacket::EditBook(ServerboundEditBook {
            slot: 36,
            pages: vec!["a".into()],
            title: Some("t".into()),
        }),
        ServerboundGamePacket::ClientCommand(ServerboundClientCommand {
            action: Action::PerformRespawn,
        }),
    ] {
        r.send_client(&p);
        r.tick();
    }
    let seen = r.server_recv(Duration::from_millis(400));
    assert!(
        !seen.iter().any(|p| matches!(
            p,
            ServerboundGamePacket::Chat(_)
                | ServerboundGamePacket::ChatCommand(_)
                | ServerboundGamePacket::ChatCommandSigned(_)
                | ServerboundGamePacket::EditBook(_)
                | ServerboundGamePacket::ClientCommand(_)
        )),
        "{seen:?}"
    );
    assert_eq!(r.port.take_commands(), ["pp help", "STATUS on", "tool x"]);
    assert_eq!(refusals(&r), 4);
    let frames = r.recv(|g| refused_notices(g) >= 1);
    assert_eq!(refused_notices(&frames), 1, "one notice for the burst");
    // writing without signing is not limited
    r.send_client(&ServerboundGamePacket::EditBook(ServerboundEditBook {
        slot: 36,
        pages: vec!["a".into()],
        title: None,
    }));
    let seen = r.server_recv(Duration::from_millis(300));
    assert!(
        seen.iter()
            .any(|p| matches!(p, ServerboundGamePacket::EditBook(_)))
    );
}

/// Breaking a block is refused: no packet to the server, the block and the
/// sequence come back to the client.
#[test]
fn the_limiter_refuses_block_breaking_and_resends_the_block() {
    use azalea_protocol::packets::game::s_player_action::Action;
    let _lock = init();
    let mut r = Harness::new();
    to_human(&mut r);
    r.port.set_limits(
        None,
        Limits {
            allow_block_breaking: false,
            ..Limits::default()
        },
    );
    let _ = r.server_recv(Duration::from_millis(100));
    r.send_client(&player_action(Action::StartDestroyBlock, 7));
    let frames = r.recv(|g| names_game(g).contains(&"block_changed_ack"));
    let got = decoded(&frames);
    assert!(got.iter().any(|p| matches!(
        p,
        ClientboundGamePacket::BlockUpdate(u) if u.pos == azalea_core::position::BlockPos::new(8, 69, 8)
    )));
    assert!(got.iter().any(|p| matches!(
        p,
        ClientboundGamePacket::BlockChangedAck(a) if a.seq == 7
    )));
    let seen = r.server_recv(Duration::from_millis(200));
    assert!(
        !seen
            .iter()
            .any(|p| matches!(p, ServerboundGamePacket::PlayerAction(_))),
        "{seen:?}"
    );
    // allowed again: it goes on
    r.port.set_limits(None, Limits::default());
    r.send_client(&player_action(Action::StartDestroyBlock, 8));
    let seen = r.server_recv(Duration::from_millis(300));
    assert!(
        seen.iter()
            .any(|p| matches!(p, ServerboundGamePacket::PlayerAction(_)))
    );
}

fn use_item_on(pos: azalea_core::position::BlockPos, seq: u32) -> ServerboundGamePacket {
    use azalea_protocol::packets::game::{ServerboundUseItemOn, s_use_item_on::BlockHit};
    ServerboundGamePacket::UseItemOn(ServerboundUseItemOn {
        hand: Default::default(),
        block_hit: BlockHit {
            block_pos: pos,
            direction: azalea_core::direction::Direction::Up,
            location: azalea_core::position::Vec3::new(
                f64::from(pos.x) + 0.5,
                f64::from(pos.y) + 1.,
                f64::from(pos.z) + 0.5,
            ),
            inside: false,
            world_border: false,
        },
        seq,
    })
}

/// An ender chest is not opened with `allow_ender_chest` off; another block
/// is used as usual.
#[test]
fn the_limiter_refuses_an_ender_chest_only() {
    use azalea_core::position::BlockPos;
    use azalea_protocol::packets::game::ClientboundBlockUpdate;
    use azalea_registry::builtin::BlockKind;
    let _lock = init();
    let chest = BlockPos::new(8, 69, 8);
    let mut r = Harness::new_with(vec![
        ClientboundBlockUpdate {
            pos: chest,
            block_state: azalea::block::BlockState::from(BlockKind::EnderChest),
        }
        .into_variant(),
    ]);
    to_human(&mut r);
    r.port.set_limits(
        None,
        Limits {
            allow_ender_chest: false,
            ..Limits::default()
        },
    );
    let _ = r.server_recv(Duration::from_millis(100));
    r.send_client(&use_item_on(chest, 3));
    let frames = r.recv(|g| names_game(g).contains(&"block_changed_ack"));
    assert!(decoded(&frames).iter().any(|p| matches!(
        p,
        ClientboundGamePacket::BlockUpdate(u)
            if u.pos == chest && u.block_state == azalea::block::BlockState::from(BlockKind::EnderChest)
    )));
    let seen = r.server_recv(Duration::from_millis(200));
    assert!(
        !seen
            .iter()
            .any(|p| matches!(p, ServerboundGamePacket::UseItemOn(_))),
        "{seen:?}"
    );
    r.send_client(&use_item_on(BlockPos::new(9, 69, 8), 4));
    let seen = r.server_recv(Duration::from_millis(300));
    assert!(
        seen.iter()
            .any(|p| matches!(p, ServerboundGamePacket::UseItemOn(_)))
    );
}

/// A blacklisted item can't be used or placed; with another item in hand
/// the same packets go on. Using items and interacting can also be turned
/// off whole.
#[test]
fn the_limiter_refuses_a_blacklisted_item_and_interaction() {
    use azalea::inventory::ItemStack;
    use azalea_core::position::BlockPos;
    use azalea_protocol::packets::game::{ClientboundContainerSetSlot, ServerboundUseItem};
    use azalea_registry::builtin::ItemKind;
    let _lock = init();
    let held = |kind| {
        ClientboundContainerSetSlot {
            container_id: 0,
            state_id: 0,
            slot: 36,
            item_stack: ItemStack::new(kind, 1),
        }
        .into_variant()
    };
    let mut r = Harness::new_with(vec![held(ItemKind::EnderPearl)]);
    to_human(&mut r);
    r.port.set_limits(
        None,
        Limits {
            items_blacklist: vec![ItemKind::EnderPearl],
            ..Limits::default()
        },
    );
    let _ = r.server_recv(Duration::from_millis(100));
    let use_item = |seq| {
        ServerboundGamePacket::UseItem(ServerboundUseItem {
            hand: Default::default(),
            seq,
            y_rot: 0.,
            x_rot: 0.,
        })
    };
    r.send_client(&use_item(5));
    r.send_client(&use_item_on(BlockPos::new(9, 69, 8), 6));
    let frames = r.recv(|g| {
        decoded(g)
            .iter()
            .filter(|p| matches!(p, ClientboundGamePacket::BlockChangedAck(_)))
            .count()
            >= 2
    });
    assert!(decoded(&frames).iter().any(|p| matches!(
        p,
        ClientboundGamePacket::ContainerSetContent(c) if c.container_id == 0
    )));
    let seen = r.server_recv(Duration::from_millis(200));
    assert!(
        !seen.iter().any(|p| matches!(
            p,
            ServerboundGamePacket::UseItem(_) | ServerboundGamePacket::UseItemOn(_)
        )),
        "{seen:?}"
    );
    // another blacklist: the pearl goes on
    r.port.set_limits(
        None,
        Limits {
            items_blacklist: vec![ItemKind::Dirt],
            ..Limits::default()
        },
    );
    r.send_client(&use_item(7));
    let seen = r.server_recv(Duration::from_millis(300));
    assert!(
        seen.iter()
            .any(|p| matches!(p, ServerboundGamePacket::UseItem(_)))
    );
    // use item and interact off
    r.port.set_limits(
        None,
        Limits {
            allow_use_item: false,
            allow_interact: false,
            ..Limits::default()
        },
    );
    r.send_client(&use_item(8));
    r.send_client(&use_item_on(BlockPos::new(9, 69, 8), 9));
    let seen = r.server_recv(Duration::from_millis(300));
    assert!(
        !seen.iter().any(|p| matches!(
            p,
            ServerboundGamePacket::UseItem(_) | ServerboundGamePacket::UseItemOn(_)
        )),
        "{seen:?}"
    );
}

/// Container clicks are refused; the menu is sent again.
#[test]
fn the_limiter_refuses_inventory_clicks_and_resends_the_menu() {
    use azalea::inventory::{ItemStack, operations::ClickType};
    use azalea_protocol::packets::game::ServerboundContainerClick;
    let _lock = init();
    let mut r = Harness::new();
    to_human(&mut r);
    r.port.set_limits(
        None,
        Limits {
            allow_inventory: false,
            ..Limits::default()
        },
    );
    let _ = r.server_recv(Duration::from_millis(100));
    r.send_client(&ServerboundGamePacket::ContainerClick(Box::new(
        ServerboundContainerClick {
            container_id: 0,
            state_id: 0,
            slot_num: 9,
            button_num: 0,
            click_type: ClickType::Pickup,
            changed_slots: Default::default(),
            carried_item: ItemStack::Empty,
        },
    )));
    let frames = r.recv(|g| names_game(g).contains(&"container_set_content"));
    assert!(names_game(&frames).contains(&"container_set_content"));
    let seen = r.server_recv(Duration::from_millis(200));
    assert!(
        !seen
            .iter()
            .any(|p| matches!(p, ServerboundGamePacket::ContainerClick(_))),
        "{seen:?}"
    );
}

fn server_chat(text: &str) -> ClientboundGamePacket {
    azalea_protocol::packets::game::ClientboundSystemChat {
        content: text.into(),
        overlay: false,
    }
    .into_variant()
}

/// The last messages (by count) go to a client that attaches later, before
/// the control notice, oldest first; off by default.
#[test]
fn chat_history_reaches_a_client_after_it_attaches() {
    let _lock = init();
    let mut r = Harness::build(Vec::new(), |c| c.refresh = RefreshMode::Off, None, false);
    r.port.set_chat_history(60, 3, false);
    r.server_send(
        &(0..5)
            .map(|i| server_chat(&format!("line {i}")))
            .collect::<Vec<_>>(),
    );
    for _ in 0..10 {
        r.tick();
    }
    r.reattach();
    let frames = to_human(&mut r);
    let lines: Vec<String> = decoded(&frames)
        .iter()
        .filter_map(|p| match p {
            ClientboundGamePacket::SystemChat(c) => Some(c.content.to_string()),
            _ => None,
        })
        .collect();
    let at = lines
        .iter()
        .position(|l| l.contains("you control"))
        .unwrap();
    assert_eq!(&lines[..at], ["line 2", "line 3", "line 4"], "{lines:?}");
}

#[test]
fn chat_history_is_off_unless_set() {
    let _lock = init();
    let mut r = Harness::build(Vec::new(), |c| c.refresh = RefreshMode::Off, None, false);
    r.server_send(&[server_chat("old line")]);
    for _ in 0..10 {
        r.tick();
    }
    r.reattach();
    let frames = to_human(&mut r);
    assert!(!frames.iter().any(|f| is_chat_frame(f, "old line")));
}

/// Spectators get the history only when asked for.
#[test]
fn chat_history_reaches_spectators_when_asked() {
    let _lock = init();
    for with in [false, true] {
        let mut r = Harness::with_spectators(Vec::new(), false, |_| {});
        r.port.set_chat_history(60, 10, with);
        r.server_send(&[server_chat("seen before"), server_chat("seen too")]);
        for _ in 0..10 {
            r.tick();
        }
        let mut s = r.join(SPEC, "watcher", None);
        let mut view = r.spectator_in(&mut s);
        view.extend(r.recv_extra(&mut s, |_| false).into_iter().take(0));
        for _ in 0..20 {
            r.tick();
            view.extend(s.read());
        }
        let got = view.iter().filter(|f| is_chat_frame(f, "seen ")).count();
        assert_eq!(got, if with { 2 } else { 0 }, "spectators: {with}");
    }
}

/// With a constant offset the client sees chunks and positions shifted, the
/// server gets the real coordinates back, and live frames are shifted too.
#[test]
fn coordinate_obfuscation_shifts_what_the_client_sees_and_sends() {
    use azalea_core::position::{BlockPos, Vec3};
    use azalea_protocol::packets::game::ClientboundBlockUpdate;
    let _lock = init();
    let mut r = Harness::new();
    r.port
        .set_obf(None, CoordObf::constant(1600, -320).unwrap());
    let frames = to_human(&mut r);
    let got = decoded(&frames);
    let chunks: Vec<(i32, i32)> = got
        .iter()
        .filter_map(|p| match p {
            ClientboundGamePacket::LevelChunkWithLight(c) => Some((c.x, c.z)),
            _ => None,
        })
        .collect();
    assert!(
        chunks.contains(&(100, -20)) && chunks.contains(&(101, -20)),
        "{chunks:?}"
    );
    assert!(!chunks.contains(&(0, 0)), "{chunks:?}");
    assert!(got.iter().any(|p| matches!(
        p,
        ClientboundGamePacket::PlayerPosition(t) if t.change.pos.x == 1608.5 && t.change.pos.z == -311.5
    )));
    assert!(got.iter().any(|p| matches!(
        p,
        ClientboundGamePacket::SetChunkCacheCenter(c) if (c.x, c.z) == (100, -20)
    )));
    // a live frame
    let _ = r.server_recv(Duration::from_millis(100));
    r.server_send(&[ClientboundBlockUpdate {
        pos: BlockPos::new(9, 70, 9),
        block_state: azalea::block::BlockState::AIR,
    }
    .into_variant()]);
    let frames = r.recv(|g| names_game(g).contains(&"block_update"));
    assert!(decoded(&frames).iter().any(|p| matches!(
        p,
        ClientboundGamePacket::BlockUpdate(u) if u.pos == BlockPos::new(1609, 70, -311)
    )));
    // the client's coordinates go back
    r.send_client(&ServerboundGamePacket::MovePlayerPos(
        ServerboundMovePlayerPos {
            pos: Vec3::new(1610.5, 70., -311.5),
            flags: MoveFlags::default(),
        },
    ));
    r.send_client(&player_action_at(BlockPos::new(1608, 69, -312)));
    let seen = r.server_recv(Duration::from_millis(400));
    assert!(
        seen.iter().any(|p| matches!(
            p,
            ServerboundGamePacket::MovePlayerPos(m) if m.pos == Vec3::new(10.5, 70., 8.5)
        )),
        "{seen:?}"
    );
    assert!(
        seen.iter().any(|p| matches!(
            p,
            ServerboundGamePacket::PlayerAction(a) if a.pos == BlockPos::new(8, 69, 8)
        )),
        "{seen:?}"
    );
}

fn player_action_at(pos: azalea_core::position::BlockPos) -> ServerboundGamePacket {
    ServerboundGamePacket::PlayerAction(azalea_protocol::packets::game::ServerboundPlayerAction {
        action: azalea_protocol::packets::game::s_player_action::Action::StartDestroyBlock,
        pos,
        direction: azalea_core::direction::Direction::Up,
        seq: 1,
    })
}

/// A spectator's view is shifted too.
#[test]
fn coordinate_obfuscation_covers_spectators() {
    let _lock = init();
    let mut r = Harness::with_spectators(Vec::new(), false, |_| {});
    r.port
        .set_obf(Some(SPEC), CoordObf::constant(-1600, 160).unwrap());
    let mut s = r.join(SPEC, "watcher", None);
    let view = r.spectator_in(&mut s);
    let chunks: Vec<(i32, i32)> = decoded(&view)
        .iter()
        .filter_map(|p| match p {
            ClientboundGamePacket::LevelChunkWithLight(c) => Some((c.x, c.z)),
            _ => None,
        })
        .collect();
    assert!(
        chunks.contains(&(-100, 10)) && chunks.contains(&(-99, 10)),
        "{chunks:?}"
    );
}

/// The packet with this id from an all-zero body.
fn zero_packet(id: u8) -> ServerboundGamePacket {
    (0..64)
        .find_map(|n| {
            let mut f = vec![id];
            f.extend(vec![0u8; n]);
            decode::<ServerboundGamePacket>(&f).ok()
        })
        .unwrap_or_else(|| panic!("serverbound {id:#x} does not decode from zeros"))
}

/// A client that may only spectate and sends `FinishConfiguration` before
/// the proxy asked for it gets neither control nor a place.
#[test]
fn a_spectator_only_client_that_finishes_early_is_dropped() {
    let _lock = init();
    let mut r = Harness::with_spectators(Vec::new(), false, |_| {});
    let mut s = r.join(SPEC, "watcher", None);
    s.send(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    for _ in 0..60 {
        r.tick();
    }
    assert!(r.port.attached().is_none());
    assert!(r.port.spectators().is_empty());
    assert_eq!(r.controller(), Controller::Bot);
    assert!(!r.sim.has_component::<GameplayGate>());
}

/// With every limit off, none of the packets that act on the world, the
/// inventory or the ride reaches the server.
#[test]
fn the_limiter_refuses_every_packet_that_acts_on_the_world() {
    let _lock = init();
    let mut r = Harness::new();
    to_human(&mut r);
    r.port.set_limits(
        None,
        Limits {
            allow_movement: false,
            allow_inventory: false,
            allow_block_breaking: false,
            allow_interact: false,
            allow_ender_chest: false,
            allow_use_item: false,
            allow_book_signing: false,
            allow_chat: false,
            allow_server_commands: false,
            allow_respawn: false,
            ..Limits::default()
        },
    );
    let _ = r.server_recv(Duration::from_millis(100));
    // PlayerInput, PaddleBoat, PlayerAbilities, TeleportToEntity,
    // PickItemFromBlock, PickItemFromEntity, BundleItemSelected, SetBeacon,
    // SetCommandBlock, SetCommandMinecart, SetJigsawBlock,
    // SetStructureBlock, JigsawGenerate, SignUpdate, SelectTrade,
    // RenameItem, PlaceRecipe, SetCreativeModeSlot, ContainerButtonClick
    let ids = [
        0x29, 0x21, 0x26, 0x3b, 0x22, 0x23, 0x02, 0x32, 0x34, 0x35, 0x37, 0x38, 0x19, 0x39, 0x31,
        0x2e, 0x25, 0x36, 0x0f,
    ];
    for id in ids {
        r.send_client(&zero_packet(id));
    }
    for command in [
        azalea_protocol::packets::game::s_player_command::Action::OpenInventory,
        azalea_protocol::packets::game::s_player_command::Action::StartFallFlying,
        azalea_protocol::packets::game::s_player_command::Action::StartRidingJump,
        azalea_protocol::packets::game::s_player_command::Action::StopSleeping,
    ] {
        r.send_client(&ServerboundGamePacket::PlayerCommand(
            azalea_protocol::packets::game::ServerboundPlayerCommand {
                id: azalea_core::entity_id::MinecraftEntityId(0),
                action: command,
                data: 0,
            },
        ));
    }
    let seen = r.server_recv(Duration::from_millis(400));
    let names: Vec<_> = seen.iter().map(|p| p.name()).collect();
    assert!(
        !names.iter().any(|n| [
            "player_input",
            "paddle_boat",
            "player_abilities",
            "teleport_to_entity",
            "pick_item_from_block",
            "pick_item_from_entity",
            "bundle_item_selected",
            "set_beacon",
            "set_command_block",
            "set_command_minecart",
            "set_jigsaw_block",
            "set_structure_block",
            "jigsaw_generate",
            "sign_update",
            "select_trade",
            "rename_item",
            "place_recipe",
            "set_creative_mode_slot",
            "container_button_click",
            "player_command",
        ]
        .contains(n)),
        "{names:?}"
    );
    // the same packets go on with the limits off
    r.port.set_limits(None, Limits::default());
    r.send_client(&zero_packet(0x29));
    let seen = r.server_recv(Duration::from_millis(300));
    assert!(
        seen.iter()
            .any(|p| matches!(p, ServerboundGamePacket::PlayerInput(_))),
        "{seen:?}"
    );
}

/// `allow_movement: false` holds the pilot at one place: steps under the
/// still threshold don't add up.
#[test]
fn forbidden_movement_does_not_creep() {
    use azalea_core::position::Vec3;
    let _lock = init();
    let mut r = Harness::new();
    to_human(&mut r);
    r.port.set_limits(
        None,
        Limits {
            allow_movement: false,
            ..Limits::default()
        },
    );
    let _ = r.server_recv(Duration::from_millis(100));
    let mv = |pos: Vec3| {
        ServerboundGamePacket::MovePlayerPos(ServerboundMovePlayerPos {
            pos,
            flags: MoveFlags::default(),
        })
    };
    r.send_client(&mv(Vec3::new(30.5, 70., 8.5)));
    let frames = r.recv(|g| names_game(g).contains(&"player_position"));
    let (id, home) = decoded(&frames)
        .into_iter()
        .find_map(|p| match p {
            ClientboundGamePacket::PlayerPosition(p) => Some((p.id, p.change.pos)),
            _ => None,
        })
        .expect("a correction");
    r.send_client(&ServerboundGamePacket::AcceptTeleportation(
        ServerboundAcceptTeleportation { id },
    ));
    r.tick();
    let _ = r.server_recv(Duration::from_millis(100));
    for i in 1..=6 {
        r.send_client(&mv(Vec3::new(
            home.x + 0.0009 * f64::from(i),
            home.y,
            home.z,
        )));
    }
    let seen = r.server_recv(Duration::from_millis(400));
    let far = seen
        .iter()
        .filter(|p| matches!(p, ServerboundGamePacket::MovePlayerPos(m) if (m.pos.x - home.x).abs() > 0.001))
        .count();
    assert_eq!(far, 0, "{seen:?}");
}

/// A pilot already outside the distance is not corrected in a loop: its
/// resend and a jump go on, a step outward is refused once, and the echo of
/// the correction is not judged again.
#[test]
fn a_pilot_outside_the_distance_is_corrected_once() {
    use azalea_core::position::Vec3;
    let _lock = init();
    let mut r = Harness::new();
    to_human(&mut r);
    r.port.set_limits(
        None,
        Limits {
            movement_distance: Some(5.),
            movement_home: Some((100., 100.)),
            ..Limits::default()
        },
    );
    let _ = r.server_recv(Duration::from_millis(100));
    let mv = |x: f64, y: f64| {
        ServerboundGamePacket::MovePlayerPos(ServerboundMovePlayerPos {
            pos: Vec3::new(x, y, 8.5),
            flags: MoveFlags::default(),
        })
    };
    // toward home: fine
    r.send_client(&mv(20.5, 70.));
    // a resend and a jump from there
    r.send_client(&mv(20.5, 70.));
    r.send_client(&mv(20.5, 71.));
    let seen = r.server_recv(Duration::from_millis(300));
    assert_eq!(
        seen.iter()
            .filter(|p| matches!(p, ServerboundGamePacket::MovePlayerPos(_)))
            .count(),
        3,
        "{seen:?}"
    );
    // away from home: refused, corrected once
    r.send_client(&mv(12.5, 71.));
    let frames = r.recv(|g| names_game(g).contains(&"player_position"));
    let fixes: Vec<_> = decoded(&frames)
        .into_iter()
        .filter_map(|p| match p {
            ClientboundGamePacket::PlayerPosition(p) => Some(p),
            _ => None,
        })
        .collect();
    assert_eq!(fixes.len(), 1);
    r.send_client(&ServerboundGamePacket::AcceptTeleportation(
        ServerboundAcceptTeleportation { id: fixes[0].id },
    ));
    r.tick();
    // the echo of the correction
    r.send_client(&ServerboundGamePacket::MovePlayerPosRot(
        azalea_protocol::packets::game::ServerboundMovePlayerPosRot {
            pos: fixes[0].change.pos,
            look_direction: Default::default(),
            flags: MoveFlags::default(),
        },
    ));
    let mut more = Vec::new();
    for _ in 0..30 {
        more.extend(r.recv_raw());
    }
    assert!(
        !names_game(&more).contains(&"player_position"),
        "{:?}",
        names_game(&more)
    );
}

/// A blacklisted item is refused in clicks, throws, creative slots and
/// attacks, and a click that claims the slot is empty doesn't hide it from
/// the next use.
#[test]
fn the_blacklist_holds_for_clicks_throws_creative_and_attacks() {
    use azalea::inventory::{ItemStack, operations::ClickType};
    use azalea_core::entity_id::MinecraftEntityId;
    use azalea_protocol::packets::game::{
        ClientboundContainerSetSlot, ServerboundContainerClick, ServerboundInteract,
        ServerboundSetCreativeModeSlot, ServerboundUseItem, s_interact::ActionType,
    };
    use azalea_registry::builtin::ItemKind;
    let _lock = init();
    let pearl = ClientboundContainerSetSlot {
        container_id: 0,
        state_id: 0,
        slot: 36,
        item_stack: ItemStack::new(ItemKind::EnderPearl, 4),
    }
    .into_variant();
    let mut r = Harness::new_with(vec![pearl]);
    to_human(&mut r);
    r.port.set_limits(
        None,
        Limits {
            items_blacklist: vec![ItemKind::EnderPearl],
            ..Limits::default()
        },
    );
    let _ = r.server_recv(Duration::from_millis(100));
    let click = |slot_num, click_type, changed: Vec<(u16, ItemStack)>| {
        ServerboundGamePacket::ContainerClick(Box::new(ServerboundContainerClick {
            container_id: 0,
            state_id: 0,
            slot_num,
            button_num: 0,
            click_type,
            changed_slots: changed.into_iter().collect(),
            carried_item: ItemStack::Empty,
        }))
    };
    r.send_client(&click(36, ClickType::Throw, vec![]));
    r.send_client(&click(10, ClickType::Pickup, vec![(36, ItemStack::Empty)]));
    r.send_client(&ServerboundGamePacket::UseItem(ServerboundUseItem {
        hand: Default::default(),
        seq: 3,
        y_rot: 0.,
        x_rot: 0.,
    }));
    r.send_client(&ServerboundGamePacket::SetCreativeModeSlot(
        ServerboundSetCreativeModeSlot {
            slot_num: 37,
            item_stack: ItemStack::new(ItemKind::EnderPearl, 1),
        },
    ));
    r.send_client(&ServerboundGamePacket::Interact(ServerboundInteract {
        entity_id: MinecraftEntityId(5),
        action: ActionType::Attack,
        using_secondary_action: false,
    }));
    let seen = r.server_recv(Duration::from_millis(400));
    assert!(
        !seen.iter().any(|p| matches!(
            p,
            ServerboundGamePacket::ContainerClick(_)
                | ServerboundGamePacket::UseItem(_)
                | ServerboundGamePacket::SetCreativeModeSlot(_)
                | ServerboundGamePacket::Interact(_)
        )),
        "{seen:?}"
    );
    // an unrelated click still goes on
    r.send_client(&click(10, ClickType::Pickup, vec![]));
    let seen = r.server_recv(Duration::from_millis(300));
    assert!(
        seen.iter()
            .any(|p| matches!(p, ServerboundGamePacket::ContainerClick(_)))
    );
}

fn player_chat_of(kind: u32, text: &str) -> ClientboundGamePacket {
    use azalea_protocol::packets::game::{
        ClientboundPlayerChat,
        c_player_chat::{
            ChatTypeBound, FilterMask, PackedLastSeenMessages, PackedSignedMessageBody,
        },
    };
    use azalea_registry::{DataRegistry, Holder, data::ChatKind};
    ClientboundPlayerChat {
        sender: Uuid::from_u128(7),
        index: 0,
        signature: None,
        body: PackedSignedMessageBody {
            content: text.into(),
            timestamp: 0,
            salt: 0,
            last_seen: PackedLastSeenMessages { entries: vec![] },
        },
        unsigned_content: None,
        filter_mask: FilterMask::PassThrough,
        chat_type: ChatTypeBound {
            chat_type: Holder::Reference(ChatKind::new_raw(kind)),
            name: "someone".into(),
            target_name: None,
        },
    }
    .into_variant()
}

/// Whispers and team messages are never kept, as player chat or as the
/// system chat some servers send them as.
#[test]
fn chat_history_never_keeps_private_messages() {
    let _lock = init();
    let mut r = Harness::with_spectators(Vec::new(), false, |_| {});
    r.port.set_chat_history(60, 20, true);
    r.server_send(&[
        player_chat_of(0, "public line"),
        // msg_command_incoming, team_msg_command_incoming
        player_chat_of(2, "whisper secret"),
        player_chat_of(5, "team secret"),
        server_chat("Steve whispers: system secret"),
        server_chat("[Steve -> me] other secret"),
        server_chat("plain system line"),
    ]);
    for _ in 0..10 {
        r.tick();
    }
    let mut s = r.join(SPEC, "watcher", None);
    let mut view = r.spectator_in(&mut s);
    for _ in 0..20 {
        r.tick();
        view.extend(s.read());
    }
    let text: Vec<String> = decoded(&view)
        .iter()
        .filter_map(|p| match p {
            ClientboundGamePacket::SystemChat(c) => Some(c.content.to_string()),
            _ => None,
        })
        .collect();
    assert!(text.iter().any(|l| l.contains("public line")), "{text:?}");
    assert!(
        text.iter().any(|l| l.contains("plain system line")),
        "{text:?}"
    );
    assert!(!text.iter().any(|l| l.contains("secret")), "{text:?}");
}

/// A line that arrives while the replay runs is sent once: live, not again
/// from the history.
#[test]
fn chat_during_the_replay_is_not_replayed_from_the_history() {
    let _lock = init();
    let mut r = Harness::build(Vec::new(), |c| c.refresh = RefreshMode::Off, None, false);
    r.port.set_chat_history(60, 10, false);
    r.server_send(&[server_chat("before attach")]);
    for _ in 0..10 {
        r.tick();
    }
    r.reattach();
    let mut all = r.recv(|g| {
        g.last().is_some_and(|f| {
            matches!(
                decode::<ClientboundConfigPacket>(f),
                Ok(ClientboundConfigPacket::FinishConfiguration(_))
            )
        })
    });
    r.send_client(&ServerboundConfigPacket::FinishConfiguration(
        ServerboundFinishConfiguration,
    ));
    all.extend(r.recv(|g| names_game(g).contains(&"level_chunk_with_light")));
    r.server_send(&[server_chat("during replay")]);
    all.extend(r.recv(|g| {
        names_game(g)
            .iter()
            .filter(|n| **n == "player_position")
            .count()
            == 1
    }));
    for _ in 0..2 {
        r.send_client(&ServerboundGamePacket::AcceptTeleportation(
            ServerboundAcceptTeleportation { id: 1 },
        ));
        r.tick();
    }
    all.extend(r.recv(|g| g.iter().any(|f| is_chat_frame(f, "you control"))));
    let count = |t: &str| all.iter().filter(|f| is_chat_frame(f, t)).count();
    assert_eq!(count("during replay"), 1);
    assert_eq!(count("before attach"), 1);
}

/// A spectator that takes control while an `AcceptTeleportation` of its view
/// is still on the way is not disconnected for it.
#[test]
fn taking_control_with_an_accept_in_flight_keeps_the_client() {
    let _lock = init();
    let mut r = Harness::new();
    to_human(&mut r);
    assert!(r.port.request_spectate());
    let _ = reconfigure(&mut r, |g| names_game(g).contains(&"add_entity"));
    assert_eq!(r.port.spectators().len(), 1);
    assert!(r.port.request_control(PILOT));
    r.send_client(&ServerboundGamePacket::AcceptTeleportation(
        ServerboundAcceptTeleportation { id: 3 },
    ));
    let pilot = reconfigure(&mut r, |g| {
        names_game(g)
            .iter()
            .filter(|n| **n == "player_position")
            .count()
            == 2
    });
    assert_eq!(names_game(&pilot)[0], "login");
    for _ in 0..2 {
        r.send_client(&ServerboundGamePacket::AcceptTeleportation(
            ServerboundAcceptTeleportation { id: 1 },
        ));
        r.tick();
    }
    let _ = r.recv(|g| names_game(g).contains(&"system_chat"));
    assert_eq!(r.controller(), Controller::Human);
    assert_eq!(r.port.attached().unwrap().uuid, PILOT);
}
