//! Allocation checks for the attach hooks.
//!
//! - Without the `ReplayStorage` marker, `update_attributes`, `set_equipment`
//!   and `set_passengers` copy nothing. `block_entity_data` and block updates
//!   queue nothing, because block entity data is kept with the block updates
//!   only under the marker.
//! - With only `KeepOwnState`, only the client's own entity state is kept.
//! - With only `KeepSignBlockEntities`, a chest's data copies nothing.
//! - Turning storage off gives the live bytes back.
//!
//! This is its own test binary because of the counting allocator. It must
//! stay a one-test binary. The process-wide counter checks
//! (`any_replay_counts`, `replay_counts_in_process`) assume no other test's
//! client is counted at the same time.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    sync::atomic::{AtomicBool, AtomicIsize, Ordering},
};

use azalea_client::test_utils::prelude::*;
use azalea_core::entity_id::MinecraftEntityId;
use azalea_inventory::{ItemStack, components::EquipmentSlot};
use azalea_protocol::packets::{
    ConnectionProtocol, Packet,
    game::{
        ClientboundBlockEntityData, ClientboundBlockUpdate, ClientboundGamePacket,
        ClientboundSetChunkCacheCenter, ClientboundSetEquipment, ClientboundSetPassengers,
        ClientboundUpdateAttributes, c_set_equipment::EquipmentSlots,
        c_update_attributes::AttributeSnapshot,
    },
};
use azalea_registry::builtin::{Attribute, BlockEntityKind, BlockKind};
use simdnbt::owned::{BaseNbt, Nbt, NbtCompound, NbtTag};

struct Counting;
/// Allocated minus freed on any thread while on. Bevy's task pool threads can
/// free what this thread allocated, which the per-thread count would miss.
static PROCESS_ON: AtomicBool = AtomicBool::new(false);
static PROCESS_LIVE: AtomicIsize = AtomicIsize::new(0);
thread_local! {
    static ON: Cell<bool> = const { Cell::new(false) };
    static BYTES: Cell<usize> = const { Cell::new(0) };
}
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if ON.with(Cell::get) {
            BYTES.with(|b| b.set(b.get() + l.size()));
        }
        if PROCESS_ON.load(Ordering::Relaxed) {
            PROCESS_LIVE.fetch_add(l.size() as isize, Ordering::Relaxed);
        }
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if PROCESS_ON.load(Ordering::Relaxed) {
            PROCESS_LIVE.fetch_sub(l.size() as isize, Ordering::Relaxed);
        }
        unsafe { System.dealloc(p, l) }
    }
}
#[global_allocator]
static A: Counting = Counting;

/// Bytes allocated on this thread while the app handles `p` (already
/// decoded: injected as a decoded packet, so only the handler counts).
fn bytes_handling(simulation: &mut Simulation, p: ClientboundGamePacket) -> usize {
    let entity = simulation.entity;
    BYTES.with(|b| b.set(0));
    ON.with(|o| o.set(true));
    azalea_client::packet::game::process_packet(simulation.app.world_mut(), entity, &p);
    ON.with(|o| o.set(false));
    BYTES.with(Cell::get)
}

#[test]
fn no_copies_without_the_marker() {
    // Pin the log filter. A debug! that formats a packet (RUST_LOG=debug)
    // allocates on this thread and would count as a copy.
    // SAFETY: this test binary has one test and no other thread reads the
    // environment yet (the tracing filter reads it in init, below)
    unsafe { std::env::remove_var("RUST_LOG") };
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    single_threaded(&mut simulation);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    // No client keeps anything, so the hot paths skip the world lock.
    assert!(!azalea_client::attach_hooks::any_replay_counts());
    let n = 10_000;
    let packets: [ClientboundGamePacket; 3] = [
        ClientboundUpdateAttributes {
            entity_id: MinecraftEntityId(5),
            values: (0..n)
                .map(|_| AttributeSnapshot {
                    attribute: Attribute::MaxHealth,
                    base: 1.,
                    modifiers: vec![],
                })
                .collect(),
        }
        .into_variant(),
        ClientboundSetEquipment {
            entity_id: MinecraftEntityId(5),
            slots: EquipmentSlots {
                slots: (0..n)
                    .map(|_| (EquipmentSlot::Head, ItemStack::Empty))
                    .collect(),
            },
        }
        .into_variant(),
        ClientboundSetPassengers {
            vehicle: MinecraftEntityId(5),
            passengers: (0..n).map(MinecraftEntityId).collect(),
        }
        .into_variant(),
    ];
    for p in packets.clone() {
        let name = format!("{p:?}").chars().take(30).collect::<String>();
        let bytes = bytes_handling(&mut simulation, p);
        // a copy would be at least n x 4 bytes
        assert!(
            bytes < 4096,
            "{name}: {bytes} B allocated without replay storage"
        );
    }

    // With only KeepOwnState, another entity's packets copy nothing and the
    // client's own entity's packets are kept.
    let entity = simulation.entity;
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(azalea_client::attach_hooks::KeepOwnState);
    for p in packets {
        let name = format!("{p:?}").chars().take(30).collect::<String>();
        let bytes = bytes_handling(&mut simulation, p);
        assert!(
            bytes < 4096,
            "{name}: {bytes} B allocated with only KeepOwnState"
        );
    }
    let own = ClientboundUpdateAttributes {
        entity_id: MinecraftEntityId(0),
        values: vec![AttributeSnapshot {
            attribute: Attribute::MaxHealth,
            base: 24.,
            modifiers: vec![],
        }],
    }
    .into_variant();
    bytes_handling(&mut simulation, own);
    let kept = simulation
        .app
        .world()
        .get::<azalea_client::attach_hooks::ReplayEntityState>(entity)
        .map(|s| s.attributes.len());
    assert_eq!(kept, Some(1), "own attributes kept under KeepOwnState");
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .remove::<azalea_client::attach_hooks::KeepOwnState>();

    // Block entity data and block updates. The queue's capacity is warmed up
    // first, since a push into spare capacity allocates nothing.
    simulation.receive_packet(ClientboundSetChunkCacheCenter { x: 0, z: 0 });
    simulation.receive_packet(make_basic_empty_chunk(
        azalea_core::position::ChunkPos::new(0, 0),
        (384 + 64) / 16,
    ));
    simulation.tick();
    let pos = azalea_core::position::BlockPos::new(1, 70, 1);
    let text = "x".repeat(4096);
    let data = ClientboundBlockEntityData {
        pos,
        block_entity_type: BlockEntityKind::Sign,
        tag: Nbt::Some(BaseNbt::new(
            "",
            NbtCompound::from_values(vec![("text".into(), NbtTag::String(text.as_str().into()))]),
        )),
    }
    .into_variant();
    let update = ClientboundBlockUpdate {
        pos,
        block_state: BlockKind::OakSign.into(),
    }
    .into_variant();
    for _ in 0..64 {
        simulation.receive_packet(update.clone());
    }
    simulation.tick();
    let entity = simulation.entity;
    let queue = |s: &Simulation| {
        s.app
            .world()
            .get::<azalea_client::block_update::QueuedServerBlockUpdates>(entity)
            .unwrap()
            .clone()
    };
    let bytes = bytes_handling(&mut simulation, data.clone());
    assert_eq!(
        bytes, 0,
        "block_entity_data: {bytes} B allocated without replay storage"
    );
    // the handler's own system state (upstream's as_system), no copy
    let bytes = bytes_handling(&mut simulation, update);
    assert!(bytes <= 128, "block_update: {bytes} B allocated");
    assert!(queue(&simulation).block_entities.is_empty());
    simulation.tick();

    // With only KeepSignBlockEntities, a chest's data copies nothing and a
    // sign's data is queued.
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(azalea_client::attach_hooks::KeepSignBlockEntities);
    azalea_client::attach_hooks::reconcile_one(simulation.app.world_mut(), entity);
    let chest = ClientboundBlockEntityData {
        pos,
        block_entity_type: BlockEntityKind::Chest,
        tag: Nbt::Some(BaseNbt::new(
            "",
            NbtCompound::from_values(vec![("text".into(), NbtTag::String(text.as_str().into()))]),
        )),
    }
    .into_variant();
    let bytes = bytes_handling(&mut simulation, chest);
    assert_eq!(
        bytes, 0,
        "a chest's block_entity_data: {bytes} B allocated with only sign keeping"
    );
    assert!(queue(&simulation).block_entities.is_empty());
    let bytes = bytes_handling(&mut simulation, data.clone());
    assert!(bytes > 4096, "a sign's is kept: {bytes} B");
    assert_eq!(queue(&simulation).block_entities.len(), 1);
    simulation.tick();

    // A chunk packet with a sign, a chest and a banner, under only
    // KeepSignBlockEntities, keeps the sign and the banner but not the chest.
    // Nothing else is copied. This measures the chunk handler alone and
    // compares it with the same packet parsed without the marker. The
    // difference is the two small entries, never the chest's 6 KiB.
    let mut chunk_handler = bevy_ecs::schedule::Schedule::default();
    // The counter is per thread: run on this thread even when a workspace build
    // turns on bevy's `multi_threaded` feature.
    chunk_handler.set_executor(bevy_ecs::schedule::SingleThreadedExecutor::new());
    chunk_handler.add_systems(azalea_client::chunks::handle_receive_chunk_event);
    chunk_handler.run(simulation.app.world_mut());
    let small = "s".repeat(100);
    let big = "c".repeat(6 * 1024);
    let packet = |x: i32| {
        use azalea_protocol::packets::game::c_level_chunk_with_light::BlockEntity;
        let tag = |t: &str| {
            Nbt::Some(BaseNbt::new(
                "",
                NbtCompound::from_values(vec![("text".into(), NbtTag::String(t.into()))]),
            ))
        };
        let mut c =
            make_basic_empty_chunk(azalea_core::position::ChunkPos::new(x, 0), (384 + 64) / 16);
        c.chunk_data.block_entities = vec![
            BlockEntity {
                packed_xz: 0x11,
                y: 70,
                kind: BlockEntityKind::Sign,
                data: tag(&small),
            },
            BlockEntity {
                packed_xz: 0x22,
                y: 70,
                kind: BlockEntityKind::Chest,
                data: tag(&big),
            },
            BlockEntity {
                packed_xz: 0x33,
                y: 70,
                kind: BlockEntityKind::Banner,
                data: tag(&small),
            },
        ];
        c.into_variant()
    };
    let parse = |simulation: &mut Simulation,
                 handler: &mut bevy_ecs::schedule::Schedule,
                 p: ClientboundGamePacket| {
        azalea_client::packet::game::process_packet(simulation.app.world_mut(), entity, &p);
        BYTES.with(|b| b.set(0));
        ON.with(|o| o.set(true));
        handler.run(simulation.app.world_mut());
        ON.with(|o| o.set(false));
        BYTES.with(Cell::get)
    };
    let keep_signs = |simulation: &mut Simulation, on: bool| {
        let mut e = simulation.app.world_mut().entity_mut(entity);
        if on {
            e.insert(azalea_client::attach_hooks::KeepSignBlockEntities);
        } else {
            e.remove::<azalea_client::attach_hooks::KeepSignBlockEntities>();
        }
        azalea_client::attach_hooks::reconcile_one(simulation.app.world_mut(), entity);
    };
    keep_signs(&mut simulation, false);
    let without = parse(&mut simulation, &mut chunk_handler, packet(1));
    keep_signs(&mut simulation, true);
    let with = parse(&mut simulation, &mut chunk_handler, packet(2));
    let entries = |x: i32| {
        let c = simulation
            .chunk(azalea_core::position::ChunkPos::new(x, 0))
            .unwrap();
        let mut kinds: Vec<_> = c
            .read()
            .block_entities
            .iter()
            .map(|(_, e)| e.kind)
            .collect();
        kinds.sort_by_key(|k| *k as u32);
        kinds
    };
    assert!(entries(1).is_empty());
    let mut kept = vec![BlockEntityKind::Sign, BlockEntityKind::Banner];
    kept.sort_by_key(|k| *k as u32);
    assert_eq!(entries(2), kept, "sign and banner kept, chest not");
    eprintln!("chunk packet: {without} B parsed without markers, {with} B with the sign marker");
    assert!(
        with > without && with - without < 2048,
        "sign keeping copied {} B more (the chest is 6 KiB)",
        with as isize - without as isize
    );
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .remove::<azalea_client::attach_hooks::KeepSignBlockEntities>();
    azalea_client::attach_hooks::reconcile_one(simulation.app.world_mut(), entity);

    // With the marker, printed for reference. The data's NBT is written as
    // network bytes into a growing Vec (about 5x the NBT in allocations, 1x
    // live), then moved into the queue and from there into the chunk.
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(azalea_client::attach_hooks::ReplayStorage);
    // Count it in the world at once, as the start of an attach does.
    azalea_client::attach_hooks::reconcile_one(simulation.app.world_mut(), entity);
    let bytes = bytes_handling(&mut simulation, data);
    eprintln!("block_entity_data with replay storage, 4 KiB text: {bytes} B allocated");
    assert!(bytes > 4096 && bytes < 8 * 4096, "{bytes} B");
    assert_eq!(queue(&simulation).block_entities.len(), 1);

    // Turning storage off clears what storage kept. The client thread's live
    // bytes return to the figure from before storage was on.
    use azalea_client::attach_hooks::{ReplayEntityState, ReplayStorage, reconcile_one};
    let chunk = simulation
        .chunk(azalea_core::position::ChunkPos::new(0, 0))
        .unwrap();
    simulation.receive_packet(make_basic_add_entity(
        azalea_registry::builtin::EntityKind::Zombie,
        77,
        (1.5, 70., 1.5),
    ));
    let off = |simulation: &mut Simulation| {
        simulation
            .app
            .world_mut()
            .entity_mut(entity)
            .remove::<ReplayStorage>();
        for _ in 0..40 {
            simulation.tick();
        }
        // Messages (the decoded packets in ReceiveGamePacketEvent) are
        // dropped only by message updates. Bevy runs those after a fixed
        // timestep has passed in real time. A release build ticks 40 times in
        // well under one timestep and would count the messages as kept.
        for _ in 0..3 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            simulation.tick();
        }
    };
    off(&mut simulation);
    let chest_kept = |chunk: &std::sync::Arc<parking_lot::RwLock<azalea_world::Chunk>>| {
        chunk
            .read()
            .block_entities
            .get(&azalea_core::position::ChunkBlockPos::from(CHEST_AT))
            .is_some()
    };
    // The sign kept under KeepSignBlockEntities above stays with its chunk.
    // Nothing else stays.
    assert!(!chest_kept(&chunk));
    // warmed up: message buffers and system state at their working size
    for _ in 0..40 {
        simulation.tick();
    }
    let mob_state = |simulation: &Simulation| {
        let mob = simulation
            .app
            .world()
            .get::<azalea_entity::indexing::EntityIdIndex>(entity)
            .unwrap()
            .get_by_minecraft_entity(MinecraftEntityId(77))
            .unwrap();
        simulation
            .app
            .world()
            .get::<ReplayEntityState>(mob)
            .is_some()
    };
    let metadata = azalea_protocol::packets::game::ClientboundSetEntityData {
        id: MinecraftEntityId(77),
        packed_items: azalea_entity::EntityMetadataItems(vec![azalea_entity::EntityDataItem {
            index: 9,
            value: azalea_entity::EntityDataValue::Float(3.),
        }]),
    };
    // Run one cycle, then measure the second. The first cycle creates the
    // archetypes and tables for the new component sets, and bevy keeps those
    // for good.
    let cycle = |simulation: &mut Simulation, measure: bool| {
        PROCESS_LIVE.store(0, Ordering::Relaxed);
        PROCESS_ON.store(measure, Ordering::Relaxed);
        simulation
            .app
            .world_mut()
            .entity_mut(entity)
            .insert(ReplayStorage);
        reconcile_one(simulation.app.world_mut(), entity);
        simulation.receive_packet(chest_data("y".repeat(6 * 1024).as_str()));
        simulation.receive_packet(metadata.clone());
        for _ in 0..3 {
            simulation.tick();
        }
        assert!(azalea_client::attach_hooks::any_replay_counts());
        let stored = chest_kept(&chunk) && mob_state(simulation);
        off(simulation);
        PROCESS_ON.store(false, Ordering::Relaxed);
        (stored, PROCESS_LIVE.load(Ordering::Relaxed))
    };
    cycle(&mut simulation, false);
    // Buffers in the app grow and shrink by a few KiB from one cycle to the
    // next. Anything storage kept (a 6 KiB chest and the entity state) would
    // stay every cycle, 48 KiB over 8.
    let mut live = 0;
    let mut stored = true;
    for _ in 0..8 {
        let (s, l) = cycle(&mut simulation, true);
        stored &= s;
        live += l;
    }
    assert!(stored, "kept while storage was on");
    assert!(!chest_kept(&chunk), "cleared");
    assert!(!mob_state(&simulation), "entity state removed");
    eprintln!("live bytes after 8 storage on and off cycles: {live} B");
    assert!(
        live.abs() < 16 * 1024,
        "{live} B still live after 8 storage off"
    );

    // Once warmed up, the per-frame attach hook systems (the count catch-all
    // and the clear) allocate nothing for a client without markers.
    let mut hooks = bevy_ecs::schedule::Schedule::default();
    // The counter is per thread: run on this thread even when a workspace build
    // turns on bevy's `multi_threaded` feature.
    hooks.set_executor(bevy_ecs::schedule::SingleThreadedExecutor::new());
    hooks.add_systems((
        azalea_client::attach_hooks::reconcile_counts,
        azalea_client::attach_hooks::replay_clear_system,
    ));
    hooks.run(simulation.app.world_mut());
    BYTES.with(|b| b.set(0));
    ON.with(|o| o.set(true));
    for _ in 0..10 {
        hooks.run(simulation.app.world_mut());
    }
    ON.with(|o| o.set(false));
    let bytes = BYTES.with(Cell::get);
    assert_eq!(
        bytes, 0,
        "attach hook systems: {bytes} B allocated per 10 runs without markers"
    );
    assert!(
        !azalea_client::attach_hooks::any_replay_counts(),
        "every marker gone: nothing counted in the process"
    );

    // An app dropped while a client is counted gives its share back. Bevy
    // runs no remove hooks when a World drops.
    let start = azalea_client::attach_hooks::replay_counts_in_process();
    {
        let mut other = Simulation::new(ConnectionProtocol::Game);
        single_threaded(&mut other);
        other.receive_packet(default_login_packet());
        other.tick();
        let e = other.entity;
        other.app.world_mut().entity_mut(e).insert((
            azalea_client::attach_hooks::ReplayStorage,
            azalea_client::attach_hooks::KeepSignBlockEntities,
        ));
        other.tick();
        assert_eq!(
            azalea_client::attach_hooks::replay_counts_in_process(),
            start + 2
        );
    }
    assert_eq!(
        azalea_client::attach_hooks::replay_counts_in_process(),
        start,
        "the dropped app's share stayed in the process count"
    );
}

/// A lazy (non-sign) entry: storage off clears it.
const CHEST_AT: azalea_core::position::BlockPos =
    azalea_core::position::BlockPos { x: 2, y: 70, z: 2 };

fn chest_data(text: &str) -> ClientboundBlockEntityData {
    ClientboundBlockEntityData {
        pos: CHEST_AT,
        block_entity_type: BlockEntityKind::Chest,
        tag: Nbt::Some(BaseNbt::new(
            "",
            NbtCompound::from_values(vec![("text".into(), NbtTag::String(text.into()))]),
        )),
    }
}

/// Runs every schedule of the app on the calling thread. The counter is per
/// thread, and a workspace build turns on bevy's `multi_threaded` feature
/// (through `azalea`'s default features), which would move systems to pool
/// threads.
fn single_threaded(simulation: &mut Simulation) {
    let mut schedules = simulation
        .app
        .world_mut()
        .resource_mut::<bevy_ecs::schedule::Schedules>();
    for (_, schedule) in schedules.iter_mut() {
        schedule.set_executor(bevy_ecs::schedule::SingleThreadedExecutor::new());
    }
}
