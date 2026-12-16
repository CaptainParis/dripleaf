//! With nobody attached, the proxy's run each `Update` is CPU an
//! attach-enabled bot pays for nothing (the budget is at most +1 %
//! instructions). Once warmed up, `proxy_system` must not allocate on the
//! test thread. Allocations on the proxy's other threads aren't counted.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

use azalea_attach::{config::AttachConfig, plugin::ProxyPlugin, port::Registry};
use azalea_client::test_utils::prelude::*;
use azalea_protocol::packets::{
    ConnectionProtocol,
    config::{ClientboundFinishConfiguration, ClientboundRegistryData},
    game::ClientboundSetChunkCacheCenter,
};
use simdnbt::owned::{NbtCompound, NbtTag};

struct Counting;
thread_local! {
    static ON: Cell<bool> = const { Cell::new(false) };
    static BYTES: Cell<usize> = const { Cell::new(0) };
    static COUNT: Cell<usize> = const { Cell::new(0) };
}
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if ON.with(Cell::get) {
            BYTES.with(|b| b.set(b.get() + l.size()));
            COUNT.with(|b| b.set(b.get() + 1));
        }
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static A: Counting = Counting;

#[test]
fn the_proxy_run_allocates_nothing_with_nobody_attached() {
    let _lock = init();
    let mut sim = Simulation::new(ConnectionProtocol::Configuration);
    let registry = Registry::new(2, || true);
    let port = registry.port("azalea");
    sim.app
        .add_plugins(ProxyPlugin::new(port, AttachConfig::default()));
    sim.reset(ConnectionProtocol::Configuration);
    idle_runs_allocate_nothing(&mut sim, None);
}

#[test]
fn two_bots_allocate_nothing_with_nobody_attached() {
    let _lock = init();
    let mut sim = Simulation::new(ConnectionProtocol::Configuration);
    let registry = Registry::new(2, || true);
    for name in ["alice", "bob"] {
        sim.app.add_plugins(
            ProxyPlugin::new(registry.port(name), AttachConfig::default()).account(name),
        );
    }
    sim.reset(ConnectionProtocol::Configuration);
    let bob = sim.add_client(5678, "bob");
    idle_runs_allocate_nothing(&mut sim, Some(bob));
}

fn idle_runs_allocate_nothing(sim: &mut Simulation, bob: Option<bevy_ecs::entity::Entity>) {
    let alice = sim.entity;
    if let Some(bob) = bob {
        let world = sim.app.world_mut();
        world
            .entity_mut(alice)
            .insert(azalea_client::account::Account::offline("alice"));
        world
            .entity_mut(bob)
            .insert(azalea_client::account::Account::offline("bob"));
        sim.receive_packet_for(bob, default_login_packet());
    }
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
    sim.tick();
    for _ in 0..20 {
        sim.tick();
    }
    // The proxy system alone, warmed up once. With Bevy's multi_threaded
    // feature, the default executor allocates on every run, even for an empty
    // system. The single-threaded one doesn't, so only the allocations of
    // `proxy_system` count.
    let bots: Vec<_> = std::iter::once(sim.entity).chain(bob).collect();
    for &bot in &bots {
        sim.app
            .world_mut()
            .entity_mut(bot)
            .remove::<azalea_attach::plugin::Controller>();
    }
    let mut proxy = bevy_ecs::schedule::Schedule::default();
    proxy.set_executor(bevy_ecs::schedule::SingleThreadedExecutor::new());
    proxy.add_systems(azalea_attach::plugin::proxy_system);
    proxy.run(sim.app.world_mut());
    for bot in bots {
        assert!(
            sim.app
                .world()
                .get::<azalea_attach::plugin::Controller>(bot)
                .is_some(),
            "the measured proxy system served no bot"
        );
    }
    BYTES.with(|b| b.set(0));
    COUNT.with(|b| b.set(0));
    ON.with(|o| o.set(true));
    for _ in 0..600 {
        proxy.run(sim.app.world_mut());
    }
    ON.with(|o| o.set(false));
    let (bytes, count) = (BYTES.with(Cell::get), COUNT.with(Cell::get));
    eprintln!("proxy runs with nobody attached: {count} allocations, {bytes} B per 600 runs");
    assert_eq!(
        count, 0,
        "{count} allocations ({bytes} B) per 600 idle proxy runs"
    );
}
