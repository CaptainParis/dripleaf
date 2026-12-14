//! An app the host made in a port generation the port has since left acts
//! in that old generation, and must not take a link delivered for the next
//! app. This happens when the host gives the app up before its first proxy
//! run, for example after a slow connect. A broken version read the port's
//! generation at its first run, so such an app took the current generation,
//! shared it with the next app, and could take its link or free its slot.
//! Without `MadeInGeneration` (no host: benchmarks, and the control case
//! here) the proxy still reads the port's generation at its first run.

use std::net::{TcpListener, TcpStream};

use azalea_client::test_utils::prelude::*;
use azalea_protocol::packets::{
    ConnectionProtocol,
    config::{ClientboundFinishConfiguration, ClientboundRegistryData},
    game::ClientboundSetChunkCacheCenter,
};
use dripleaf_proxy::{
    codec::FrameCodec,
    config::AttachConfig,
    plugin::{MadeInGeneration, ProxyPlugin},
    port::{AttachPort, BotStatus, ClientLink, Joinable, Registry},
};
use simdnbt::owned::{NbtCompound, NbtTag};
use uuid::Uuid;

/// A simulated bot in play with the proxy plugin on `port`; `made_in`: the
/// generation the host made it in, if any. Not run yet.
fn bot(port: &std::sync::Arc<AttachPort>, made_in: Option<u64>) -> Simulation {
    let mut sim = Simulation::new(ConnectionProtocol::Configuration);
    sim.app
        .add_plugins(ProxyPlugin::new(port.clone(), AttachConfig::default()));
    if let Some(g) = made_in {
        sim.app.insert_resource(MadeInGeneration(g));
    }
    sim
}

fn to_play(sim: &mut Simulation) {
    sim.reset(ConnectionProtocol::Configuration);
    sim.receive_packet(ClientboundRegistryData {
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
    });
    sim.receive_packet(ClientboundFinishConfiguration);
    sim.tick();
    sim.receive_packet(default_login_packet());
    sim.receive_packet(ClientboundSetChunkCacheCenter { x: 0, z: 0 });
    for _ in 0..5 {
        sim.tick();
    }
}

fn deliver(port: &std::sync::Arc<AttachPort>, n: u128) {
    port.set_status(BotStatus {
        state: "Play".into(),
        joinable: Joinable::Session,
        profile: Some(azalea_auth::game_profile::GameProfile::new(
            Uuid::from_u128(1),
            "azalea".into(),
        )),
        ..BotStatus::new("azalea")
    });
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let s = TcpStream::connect(l.local_addr().unwrap()).unwrap();
    port.admit(Uuid::from_u128(n), "player")
        .unwrap()
        .deliver(ClientLink {
            stream: s,
            codec: FrameCodec::default(),
            peer: l.local_addr().unwrap(),
            uuid: Uuid::from_u128(n),
            name: "player".into(),
        });
}

#[test]
fn an_app_made_in_a_left_generation_takes_no_link() {
    let _lock = init();
    let registry = Registry::new(2, || true);

    // control: no generation from a host, the proxy reads the port's at its
    // first run and takes the link delivered in it
    let port = registry.port("azalea");
    let mut sim = bot(&port, None);
    to_play(&mut sim);
    deliver(&port, 9);
    for _ in 0..10 {
        sim.tick();
    }
    assert!(
        !port.link_waiting(),
        "the control app never took the link: the case below proves nothing"
    );
    port.release();
    drop(sim);

    // made in generation g, the port moved on (the host gave the app up)
    // before the app's first proxy run; then a link for the next app
    let port = registry.port("azalea2");
    let made_in = port.generation();
    let mut sim = bot(&port, Some(made_in));
    assert!(!port.abandon(), "nothing attached yet");
    assert_eq!(port.generation(), made_in + 1);
    to_play(&mut sim);
    deliver(&port, 10);
    for _ in 0..10 {
        sim.tick();
    }
    assert!(
        port.link_waiting(),
        "the app made in the left generation took the next app's link"
    );
    assert!(
        port.attached().is_some(),
        "the next app's reservation was freed"
    );
}
