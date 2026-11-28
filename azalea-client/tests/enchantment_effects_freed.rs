//! Regression test: parsed enchantment effects are freed with their registry.
//! The fields of `EffectComponentUnion` are `ManuallyDrop`. Before
//! `EffectComponent` existed, every effect leaked when the registry was
//! dropped, a few KB per session.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicIsize, Ordering},
};

use azalea_client::test_utils::prelude::*;
use azalea_protocol::packets::{ConnectionProtocol, config::ClientboundRegistryData};
use azalea_registry::identifier::Identifier;
use bevy_ecs::{change_detection::Tick, message::MessageRegistry, world::Mut};
use simdnbt::owned::{NbtCompound, NbtList, NbtTag};

fn list(c: Vec<NbtCompound>) -> NbtTag {
    NbtTag::List(NbtList::from(c))
}

struct Counting;
static LIVE: AtomicIsize = AtomicIsize::new(0);
// SAFETY: forwards to System with the same layout; only counts around it
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, Ordering::Relaxed);
        unsafe { System.alloc(l) }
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
static A: Counting = Counting;

/// Vanilla's `minecraft:wind_burst` (a post_attack effect with nested
/// all_of effects, the case the leak was found on), and an attributes one.
fn enchantments() -> ClientboundRegistryData {
    let wind_burst = NbtCompound::from([(
        "effects",
        [(
            "minecraft:post_attack",
            list(vec![NbtCompound::from([
                ("enchanted", "attacker".into()),
                ("affected", "attacker".into()),
                (
                    "effect",
                    [
                        ("type", "minecraft:all_of".into()),
                        (
                            "effects",
                            list(vec![
                                NbtCompound::from([
                                    ("type", "minecraft:ignite".into()),
                                    ("duration", 4.0f32.into()),
                                ]),
                                NbtCompound::from([
                                    ("type", "minecraft:ignite".into()),
                                    ("duration", 2.0f32.into()),
                                ]),
                            ]),
                        ),
                    ]
                    .into(),
                ),
            ])]),
        )]
        .into(),
    )]);
    let efficiency = NbtCompound::from([(
        "effects",
        [(
            "minecraft:attributes",
            [
                ("operation", "add_value".into()),
                ("attribute", "minecraft:mining_efficiency".into()),
                (
                    "amount",
                    [
                        ("type", "minecraft:levels_squared".into()),
                        ("added", 1.0f32.into()),
                    ]
                    .into(),
                ),
                ("id", "minecraft:enchantment.efficiency".into()),
            ]
            .into(),
        )]
        .into(),
    )]);
    ClientboundRegistryData {
        registry_id: Identifier::new("minecraft:enchantment"),
        entries: vec![
            (Identifier::new("minecraft:wind_burst"), Some(wind_burst)),
            (Identifier::new("minecraft:efficiency"), Some(efficiency)),
        ]
        .into_iter()
        .collect(),
    }
}

/// Drop every buffered message.
///
/// With `TimePlugin`, the message buffers only turn over after a `FixedUpdate`,
/// which runs by wall time (64 Hz). A session here takes about 2 ms, so the
/// messages of about 8 sessions (5.4 KB each) pile up and are freed at once.
/// Where those frees fell in the sampled window would decide the result.
/// Two updates of every buffer empty both halves of each double buffer.
fn drop_messages(s: &mut Simulation) {
    s.app
        .world_mut()
        .resource_scope(|world, mut registry: Mut<MessageRegistry>| {
            registry.run_updates(world, Tick::new(0));
            registry.run_updates(world, Tick::new(0));
        });
}

#[test]
fn enchantment_effects_are_freed_with_their_registry() {
    let _lock = init();
    let mut s = Simulation::new(ConnectionProtocol::Configuration);
    let packet = enchantments();
    let mut samples = Vec::new();
    for _ in 0..60 {
        s.reset(ConnectionProtocol::Configuration);
        s.receive_packet(packet.clone());
        s.tick();
        drop_messages(&mut s);
        samples.push(LIVE.load(Ordering::Relaxed));
    }
    // Each session parses the registry and then drops it. Take the median
    // step over the last 30 sessions. An effect leak adds the same amount
    // every session (about 350 B for these two effects). Occasional capacity
    // growth elsewhere, such as a Vec doubling, is a single step. A leak that
    // shows in only half the sessions or fewer could hide under the median,
    // but the effect leak does not behave that way.
    let mut steps: Vec<isize> = samples[29..].windows(2).map(|w| w[1] - w[0]).collect();
    steps.sort_unstable();
    let per_session = steps[steps.len() / 2];
    assert!(
        per_session < 100,
        "{per_session} B per session stay (steps {steps:?})"
    );
}
