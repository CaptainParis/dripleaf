//! Schedule test: every system that applies packet effects runs before
//! `ProxySystems`. So when the proxy runs, every frame read in this Update
//! has been applied, and the snapshot is consistent.
//!
//! `read_packets` and the handlers run in `PreUpdate` and `Update`, which come
//! before `PostUpdate` (the proxy's schedule). Systems that read packet
//! events or the block update queue in `PostUpdate` must be ordered before
//! the proxy system in the flattened dependency graph; any in `Last` (after
//! the proxy) fails. A build pass records each schedule's systems, their
//! access and the flattened system graph when the schedule is built.
//! Inventory updates are observers (they run inside the packet handler), so
//! they need no ordering.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex},
};

use azalea_client::{
    chunks::{ChunkBatchFinishedEvent, ChunkBatchStartEvent, ReceiveChunkEvent},
    packet::{
        config::ReceiveConfigPacketEvent,
        game::{
            AddPlayerEvent, DeathEvent, ReceiveGamePacketEvent, RemovePlayerEvent,
            UpdatePlayerEvent,
        },
    },
    test_utils::prelude::*,
};
use azalea_protocol::packets::ConnectionProtocol;
use bevy_ecs::{
    component::ComponentId,
    message::Messages,
    prelude::*,
    schedule::{
        FlattenedDependencies, NodeId, ScheduleBuildError, ScheduleBuildPass, ScheduleGraph,
        ScheduleLabel, SystemKey, graph::Direction,
    },
    system::SystemAccess,
};
use dripleaf_proxy::{config::AttachConfig, plugin::ProxyPlugin, port::Registry};

/// What the pass saw of one schedule.
#[derive(Debug, Default)]
struct Seen {
    /// Systems that read a packet effect (by name), and whether each is
    /// before the proxy system.
    readers: Vec<(String, bool)>,
    has_proxy: bool,
    systems: usize,
}

type Report = Arc<Mutex<HashMap<String, Seen>>>;

#[derive(Debug)]
struct Record {
    label: String,
    report: Report,
}

fn effect_ids(world: &mut World) -> Vec<(ComponentId, &'static str)> {
    fn id<T: Component>(world: &mut World, name: &'static str) -> (ComponentId, &'static str) {
        (world.register_component::<T>(), name)
    }
    vec![
        id::<Messages<ReceiveGamePacketEvent>>(world, "ReceiveGamePacketEvent"),
        id::<Messages<ReceiveConfigPacketEvent>>(world, "ReceiveConfigPacketEvent"),
        id::<Messages<ReceiveChunkEvent>>(world, "ReceiveChunkEvent"),
        id::<Messages<ChunkBatchStartEvent>>(world, "ChunkBatchStartEvent"),
        id::<Messages<ChunkBatchFinishedEvent>>(world, "ChunkBatchFinishedEvent"),
        id::<Messages<AddPlayerEvent>>(world, "AddPlayerEvent"),
        id::<Messages<RemovePlayerEvent>>(world, "RemovePlayerEvent"),
        id::<Messages<UpdatePlayerEvent>>(world, "UpdatePlayerEvent"),
        id::<Messages<DeathEvent>>(world, "DeathEvent"),
        id::<azalea_client::block_update::QueuedServerBlockUpdates>(
            world,
            "QueuedServerBlockUpdates",
        ),
    ]
}

impl ScheduleBuildPass for Record {
    type EdgeOptions = ();

    fn add_dependency(&mut self, _: NodeId, _: NodeId, _: Option<&Self::EdgeOptions>) {}

    fn collapse_set(
        &mut self,
        _: bevy_ecs::schedule::SystemSetKey,
        _: &indexmap::IndexSet<SystemKey, bevy_platform::hash::FixedHasher>,
        _: &bevy_ecs::schedule::graph::DiGraph<NodeId>,
    ) -> impl Iterator<Item = (NodeId, NodeId)> {
        std::iter::empty()
    }

    fn build(
        &mut self,
        world: &mut World,
        graph: &mut ScheduleGraph,
        flat: FlattenedDependencies<'_>,
    ) -> Result<(), ScheduleBuildError> {
        let ids = effect_ids(world);
        let mut names: HashMap<SystemKey, String> = HashMap::new();
        let mut reads: Vec<SystemKey> = Vec::new();
        let mut proxy = None;
        for (key, system, _) in graph.systems.iter() {
            let name = system.name().to_string();
            if name.contains("dripleaf_proxy::plugin::proxy_system") {
                proxy = Some(key);
            }
            let access = graph.systems.get(key).map(|s| s.access());
            let reader = match access {
                Some(SystemAccess::Shared(set)) => {
                    let a = set.combined_access();
                    ids.iter().any(|(id, _)| a.has_read(*id))
                }
                // an exclusive system other than the proxy could read anything
                // (bevy's apply_deferred sync points only apply commands)
                // ... except the engine's count catch-all. Its PostUpdate run
                // must follow the disconnect cleanup, which follows the proxy.
                // It only moves replay counts, and the proxy reconciles inline
                // at attach start and at storage off.
                Some(SystemAccess::Exclusive) => {
                    proxy != Some(key)
                        && !name.contains("proxy_system")
                        && name != "bevy_ecs::apply_deferred"
                        && name != "azalea_client::plugins::attach_hooks::reconcile_counts"
                }
                _ => false,
            };
            if reader {
                reads.push(key);
            }
            names.insert(key, name);
        }
        // reachability to the proxy in the flattened system graph
        let before_proxy = |from: SystemKey| -> bool {
            let Some(p) = proxy else { return false };
            let mut seen = HashSet::new();
            let mut q = VecDeque::from([from]);
            while let Some(n) = q.pop_front() {
                if n == p {
                    return true;
                }
                for m in flat.graph().neighbors_directed(n, Direction::Outgoing) {
                    if seen.insert(m) {
                        q.push_back(m);
                    }
                }
            }
            false
        };
        let seen = Seen {
            readers: reads
                .iter()
                .map(|k| (names[k].clone(), before_proxy(*k)))
                .collect(),
            has_proxy: proxy.is_some(),
            systems: names.len(),
        };
        self.report.lock().unwrap().insert(self.label.clone(), seen);
        Ok(())
    }
}

#[test]
fn packet_effects_are_applied_before_proxy_systems() {
    let _lock = init();
    let mut sim = Simulation::new(ConnectionProtocol::Configuration);
    let registry = Registry::new(2, || true);
    let port = registry.port("azalea");
    sim.app
        .add_plugins(ProxyPlugin::new(port, AttachConfig::default()));
    let report: Report = Arc::default();
    for (label, l) in [
        ("PostUpdate", azalea::app::PostUpdate.intern()),
        ("Last", azalea::app::Last.intern()),
    ] {
        sim.app.edit_schedule(l, |s| {
            s.add_build_pass(Record {
                label: label.into(),
                report: report.clone(),
            });
        });
    }
    sim.reset(ConnectionProtocol::Configuration);
    sim.tick();
    let report = report.lock().unwrap();
    eprintln!("{report:#?}");
    let post = report.get("PostUpdate").expect("PostUpdate built");
    assert!(post.has_proxy, "the proxy system is in PostUpdate");
    assert!(post.systems > 1);
    let late: Vec<_> = post.readers.iter().filter(|(_, before)| !before).collect();
    assert!(
        late.is_empty(),
        "packet effects applied after ProxySystems: {late:?}"
    );
    if let Some(last) = report.get("Last") {
        assert!(
            last.readers.is_empty(),
            "packet effects applied in Last: {:?}",
            last.readers
        );
    }
}
