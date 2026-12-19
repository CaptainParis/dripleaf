//! Memory measurements of the replay storage and the T0 encode time.
//!
//! - Tab list: 1 000 synthetic player info entries with chat sessions fed to a
//!   simulated bot. The proxy's term is the bot's live bytes with
//!   `ReplayStorage` minus the same feed without it (Azalea keeps the tab list
//!   either way). Bevy's message buffers don't count (`clear_messages`). At
//!   most 1.2 KB per entry.
//! - With `ReplayStorage` off (`attach.enabled = false`) every replay store
//!   stays empty.
//! - T0 encode: the tab list packet of 1 000 entries and the spawn packets of
//!   500 entities with metadata, equipment and attributes, encoded to frames,
//!   at most 5 ms (median of 9 runs). Debug builds are about 10x slower, so the
//!   time gate is applied in release builds only (`cargo test --release`); a
//!   debug run prints it.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::{
        Arc,
        atomic::{AtomicIsize, Ordering},
    },
    time::{Duration, Instant},
};

use azalea_attach::encode;
use azalea_client::{
    attach_hooks::{ReplayEntityState, ReplayStorage, ReplayTabExtras},
    packet::game::ReceiveGamePacketEvent,
    test_utils::prelude::*,
};
use azalea_protocol::packets::{
    ConnectionProtocol, ProtocolPacket,
    game::{
        ClientboundAddEntity, ClientboundGamePacket, ClientboundPlayerInfoUpdate,
        c_player_info_update::{ActionEnumSet, PlayerInfoEntry},
        s_chat_session_update::{ProfilePublicKeyData, RemoteChatSessionData},
    },
};
use bevy_ecs::{
    change_detection::Tick,
    message::{MessageRegistry, Messages},
    world::Mut,
};
use uuid::Uuid;

struct Live;

static LIVE: AtomicIsize = AtomicIsize::new(0);

// SAFETY: every call goes to System unchanged; only the size is counted
unsafe impl GlobalAlloc for Live {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, Ordering::Relaxed);
        unsafe { System.alloc(l) }
    }

    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, Ordering::Relaxed);
        unsafe { System.alloc_zeroed(l) }
    }

    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Ordering::Relaxed);
        unsafe { System.dealloc(p, l) }
    }

    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        LIVE.fetch_add(n as isize - l.size() as isize, Ordering::Relaxed);
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static A: Live = Live;

const ENTRIES: usize = 1000;

fn entry(i: usize) -> PlayerInfoEntry {
    let uuid = Uuid::from_u128(0x1000_0000_0000_0000_0000_0000_0000_0000 + i as u128);
    PlayerInfoEntry {
        profile: azalea_auth::game_profile::GameProfile::new(uuid, format!("Player{i:05}")),
        // a real session: an X.509 RSA 2048 public key (294 bytes) and
        // Mojang's 4096-bit signature (512 bytes)
        chat_session: Some(RemoteChatSessionData {
            session_id: Uuid::from_u128(i as u128 + 7),
            profile_public_key: ProfilePublicKeyData {
                expires_at: 1_800_000_000_000,
                key: vec![(i % 251) as u8; 294],
                key_signature: vec![(i % 241) as u8; 512],
            },
        }),
        game_mode: azalea_core::game_type::GameMode::Survival,
        listed: true,
        latency: 50,
        display_name: None,
        list_order: i as i32,
        update_hat: true,
    }
}

fn all_actions() -> ActionEnumSet {
    ActionEnumSet {
        add_player: true,
        initialize_chat: true,
        update_game_mode: true,
        update_listed: true,
        update_latency: true,
        update_display_name: true,
        update_list_order: true,
        update_hat: true,
    }
}

/// Clears the messages of every type the app has registered.
///
/// The samples leave the message buffers out on purpose. The test measures
/// what the bot keeps for a tab entry, but these buffers also hold the
/// decoded packets for a while after they are applied. Bevy clears them only
/// after fixed updates, which depend on real time. If only one sample still
/// held the packets, the difference was wrong by about 1 KB per entry: the
/// test could fail, or hide a real cost over the limit.
///
/// This says nothing about how long a running bot keeps them. It clears no
/// components, so what is stored for the replay still counts.
fn clear_messages(simulation: &mut Simulation) {
    let world = simulation.app.world_mut();
    world.resource_scope(|world, mut registry: Mut<MessageRegistry>| {
        // each type has two buffers and an update clears one of them; every
        // change is newer than tick 0, so no type is skipped as unchanged
        for _ in 0..2 {
            registry.run_updates(world, Tick::new(0));
        }
    });
    assert!(
        world
            .resource::<Messages<ReceiveGamePacketEvent>>()
            .is_empty(),
        "the received packets are still in their message buffers"
    );
}

/// Live bytes the feed of `ENTRIES` adds to a fresh simulated bot.
fn tab_feed(replay_storage: bool) -> (isize, usize) {
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let entity = simulation.entity;
    if replay_storage {
        // tab extras are kept under KeepTabSessions
        simulation
            .app
            .world_mut()
            .entity_mut(entity)
            .insert((ReplayStorage, azalea_client::attach_hooks::KeepTabSessions));
    }
    simulation.tick();
    // the packets are built before the first sample, so only what the bot
    // keeps of them counts
    let packets: Vec<ClientboundPlayerInfoUpdate> = (0..ENTRIES / 100)
        .map(|b| ClientboundPlayerInfoUpdate {
            actions: all_actions(),
            entries: (b * 100..(b + 1) * 100).map(entry).collect(),
        })
        .collect();
    for _ in 0..3 {
        simulation.tick();
    }
    clear_messages(&mut simulation);
    let before = LIVE.load(Ordering::Relaxed);
    for p in packets {
        simulation.receive_packet(p);
    }
    for _ in 0..3 {
        simulation.tick();
    }
    clear_messages(&mut simulation);
    let after = LIVE.load(Ordering::Relaxed);
    let extras = simulation
        .app
        .world()
        .get::<ReplayTabExtras>(entity)
        .map_or(0, |x| x.0.len());
    (after - before, extras)
}

#[test]
fn tab_list_term_and_replay_storage_off() {
    let _lock = init();
    // one warm-up feed (registries, lazy statics, the first world)
    let _ = tab_feed(true);
    let (without, extras_off) = tab_feed(false);
    let (with, extras_on) = tab_feed(true);
    let per_entry = (with - without) as f64 / ENTRIES as f64;
    eprintln!(
        "tab list: {with} B with ReplayStorage, {without} B without, proxy term {per_entry:.0} B per entry \
         ({} B per 1 000)",
        with - without
    );
    assert_eq!(extras_off, 0, "attach off: no tab extras kept");
    assert_eq!(extras_on, ENTRIES);
    assert!(per_entry <= 1200., "{per_entry} B per tab entry");
}

#[test]
fn replay_stores_stay_empty_without_replay_storage() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    simulation.receive_packet(ClientboundPlayerInfoUpdate {
        actions: all_actions(),
        entries: (0..10).map(entry).collect(),
    });
    let mut add = add_entity(1);
    add.id = azalea_core::entity_id::MinecraftEntityId(4242);
    simulation.receive_packet(add);
    for _ in 0..3 {
        simulation.tick();
    }
    let entity = simulation.entity;
    let world = simulation.app.world_mut();
    let n = world.query::<&ReplayEntityState>().iter(world).count();
    assert_eq!(n, 0, "no entity replay state without the marker");
    assert!(
        world
            .get::<ReplayTabExtras>(entity)
            .is_none_or(|x| x.0.is_empty())
    );
}

fn add_entity(i: u32) -> ClientboundAddEntity {
    ClientboundAddEntity {
        id: azalea_core::entity_id::MinecraftEntityId(1000 + i as i32),
        uuid: Uuid::from_u128(0x2000_0000_0000_0000_0000_0000_0000_0000 + u128::from(i)),
        entity_type: azalea_registry::builtin::EntityKind::Zombie,
        position: azalea_core::position::Vec3::new(f64::from(i % 32), 64., f64::from(i / 32)),
        movement: Default::default(),
        x_rot: 0,
        y_rot: 0,
        y_head_rot: 0,
        data: 0,
    }
}

fn frame_len(p: &ClientboundGamePacket) -> usize {
    let mut buf = Vec::new();
    p.write(&mut buf).unwrap();
    buf.len()
}

#[test]
fn t0_encode_of_1000_tab_entries_and_500_entities() {
    // the lock also keeps the other tests' allocation counts apart
    let _lock = init();
    let entries: Vec<PlayerInfoEntry> = (0..ENTRIES).map(entry).collect();
    let states: Vec<ReplayEntityState> = (0..500)
        .map(|i| {
            let mut s = ReplayEntityState {
                spawn: Some(add_entity(i)),
                head_yaw: Some(12),
                ..Default::default()
            };
            for idx in 0..16u8 {
                s.metadata
                    .insert(idx, azalea_entity::EntityDataValue::Int(i32::from(idx)));
            }
            s
        })
        .collect();
    let mut times = Vec::new();
    let mut bytes = 0;
    for _ in 0..9 {
        let t0 = Instant::now();
        let mut out: Vec<Arc<[u8]>> = Vec::new();
        for part in encode::tab_list(entries.clone(), azalea_attach::plugin::TAB_LIST_PART) {
            let tab = ClientboundGamePacket::PlayerInfoUpdate(part);
            let mut buf = Vec::with_capacity(frame_len(&tab));
            tab.write(&mut buf).unwrap();
            out.push(buf.into());
        }
        for s in &states {
            for p in encode::entity_packets(&encode::EntityNow {
                state: s,
                position: azalea_core::position::Vec3::new(1., 64., 1.),
                y_rot: 10.,
                x_rot: 5.,
                velocity: azalea_core::position::Vec3::ZERO,
            }) {
                let mut buf = Vec::new();
                p.write(&mut buf).unwrap();
                out.push(buf.into());
            }
        }
        times.push(t0.elapsed());
        bytes = out.iter().map(|b| b.len()).sum::<usize>();
    }
    times.sort();
    let median = times[times.len() / 2];
    eprintln!(
        "T0 encode (1 000 tab entries, 500 entities): median {median:?}, {bytes} B of frames"
    );
    if !cfg!(debug_assertions) {
        assert!(median <= Duration::from_millis(5), "{median:?}");
    }
}
