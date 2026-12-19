//! The inbound frame tap sees every network frame in order, with its state
//! and a stream index, before decoding. Frames that fail to decode are
//! included. Injected packets are never seen. Without the tap component,
//! nothing is recorded.

use std::time::{Duration, Instant};

use azalea_client::{
    attach_hooks::{FRAME_TAP_BYTES_CAP, FRAME_TAP_CAP, InboundFrameTap},
    test_utils::prelude::*,
};
use azalea_protocol::{
    packets::{
        ConnectionProtocol, Packet,
        game::{
            ClientboundGamePacket, ClientboundKeepAlive, ClientboundSetTime, ClientboundSound,
            ServerboundGamePacket,
        },
    },
    write::{encode_to_network_packet, serialize_packet},
};
use azalea_registry::{Holder, builtin::SoundEvent};
use tokio::io::AsyncWriteExt;

fn raw(p: ClientboundGamePacket) -> Box<[u8]> {
    serialize_packet(&p).unwrap()
}

fn time(t: u64) -> ClientboundGamePacket {
    ClientboundSetTime {
        game_time: t,
        day_time: t,
        tick_day_time: true,
    }
    .into_variant()
}

fn sound() -> ClientboundSound {
    ClientboundSound {
        sound: Holder::Reference(SoundEvent::EntityCowAmbient),
        source: azalea_protocol::packets::game::c_sound::SoundSource::Neutral,
        x: 8,
        y: 64,
        z: 8,
        volume: 1.,
        pitch: 1.,
        seed: 7,
    }
}

fn send(simulation: &mut Simulation, server: &mut tokio::net::TcpStream, frames: &[Box<[u8]>]) {
    simulation.rt.block_on(async {
        for f in frames {
            let wire = encode_to_network_packet(f, None, &mut None).unwrap();
            server.write_all(&wire).await.unwrap();
        }
        server.flush().await.unwrap();
    });
}

#[test]
fn tap_sees_every_network_frame_in_order() {
    let _lock = init_expecting_errors();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let mut server = simulation.connect_socket();
    simulation
        .app
        .world_mut()
        .entity_mut(simulation.entity)
        .insert(InboundFrameTap::default());

    let bad = truncated_packet(sound(), 3);
    let frames = [raw(time(1)), bad.clone(), raw(time(2))];
    send(&mut simulation, &mut server, &frames);
    // an injected packet is not a network frame
    simulation.receive_packet(ClientboundSetTime {
        game_time: 9,
        day_time: 9,
        tick_day_time: true,
    });
    let mut seen = Vec::new();
    let t0 = Instant::now();
    while seen.len() < 3 && t0.elapsed() < Duration::from_secs(2) {
        simulation.tick();
        simulation.with_component_mut::<InboundFrameTap>(|t| seen.extend(t.take()));
        std::thread::sleep(Duration::from_millis(5));
    }
    simulation.tick();
    simulation.with_component_mut::<InboundFrameTap>(|t| seen.extend(t.take()));

    assert_eq!(seen.len(), 3, "{seen:?}");
    for (i, f) in seen.iter().enumerate() {
        assert_eq!(f.index, i as u64);
        assert_eq!(f.state, ConnectionProtocol::Game);
        assert_eq!(&*f.raw, &*frames[i]);
    }
    simulation.with_component::<InboundFrameTap>(|t| assert_eq!(t.next_index(), 3));
    // the bad frame went to the bad packet policy as usual (dropped, the
    // connection stays up)
    simulation
        .with_component::<azalea_client::connection::RawConnection>(|c| assert!(c.is_alive()));
}

#[test]
fn no_tap_component_records_nothing() {
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let mut server = simulation.connect_socket();
    let sent = SentPackets::new(&mut simulation);
    // a keep-alive: handled (answered) without any tap
    send(
        &mut simulation,
        &mut server,
        &[raw(ClientboundKeepAlive { id: 77 }.into_variant())],
    );
    let t0 = Instant::now();
    let mut answered = false;
    while !answered && t0.elapsed() < Duration::from_secs(2) {
        simulation.tick();
        while let Some(p) = sent.next() {
            answered |= matches!(p, ServerboundGamePacket::KeepAlive(k) if k.id == 77);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(answered, "the frame was handled");
    // a tap inserted now starts empty at index 0: the frame handled before
    // was kept nowhere
    simulation
        .app
        .world_mut()
        .entity_mut(simulation.entity)
        .insert(InboundFrameTap::default());
    simulation.tick();
    simulation.with_component::<InboundFrameTap>(|t| {
        assert_eq!((t.len(), t.next_index(), t.bytes()), (0, 0, 0));
    });
}

#[test]
fn a_tap_removed_and_inserted_again_restarts_at_zero() {
    // The proxy inserts the tap when an attach starts and removes it when
    // storage is turned off. The tap for the next attach starts empty at
    // index 0.
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let mut server = simulation.connect_socket();
    let entity = simulation.entity;
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(InboundFrameTap::default());
    let frames = [raw(time(1)), raw(time(2))];
    send(&mut simulation, &mut server, &frames);
    let t0 = Instant::now();
    let mut tapped = 0;
    while tapped < 2 && t0.elapsed() < Duration::from_secs(2) {
        simulation.tick();
        simulation.with_component::<InboundFrameTap>(|t| tapped = t.next_index());
        std::thread::sleep(Duration::from_millis(5));
    }
    simulation.with_component::<InboundFrameTap>(|t| {
        assert_eq!((t.len(), t.next_index()), (2, 2), "frames left untaken")
    });

    // storage off: removed with its frames untaken
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .remove::<InboundFrameTap>();
    // a frame while there is no tap is kept nowhere
    send(&mut simulation, &mut server, &[raw(time(3))]);
    // read and handled within these ticks (frames above took one or two)
    for _ in 0..20 {
        simulation.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!simulation.has_component::<InboundFrameTap>());

    // the next attach: a new tap holds no frame and starts at 0
    simulation
        .app
        .world_mut()
        .entity_mut(entity)
        .insert(InboundFrameTap::default());
    simulation.tick();
    simulation.with_component::<InboundFrameTap>(|t| {
        assert_eq!((t.len(), t.next_index(), t.bytes()), (0, 0, 0));
    });
    send(&mut simulation, &mut server, &[raw(time(4))]);
    let mut seen = Vec::new();
    let t0 = Instant::now();
    while seen.is_empty() && t0.elapsed() < Duration::from_secs(2) {
        simulation.tick();
        simulation.with_component_mut::<InboundFrameTap>(|t| seen.extend(t.take()));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].index, 0);
    assert_eq!(&*seen[0].raw, &*raw(time(4)));
}

#[test]
fn a_full_tap_counts_instead_of_keeping() {
    let mut tap = InboundFrameTap::default();
    for _ in 0..FRAME_TAP_CAP + 3 {
        tap.push_for_test(ConnectionProtocol::Game, std::sync::Arc::from(&[0u8][..]));
    }
    assert_eq!(tap.len(), FRAME_TAP_CAP);
    assert_eq!(tap.overflowed, 3);
    assert_eq!(tap.next_index(), (FRAME_TAP_CAP + 3) as u64);
}

#[test]
fn a_tap_over_its_byte_cap_counts_instead_of_keeping() {
    // Big frames (decoded chunks) reach the byte cap long before the frame
    // cap, so an owner that stalls can't make the tap hold gigabytes.
    let mut tap = InboundFrameTap::default();
    let frame: std::sync::Arc<[u8]> = vec![0u8; 1 << 20].into();
    let fit = FRAME_TAP_BYTES_CAP / frame.len();
    for _ in 0..fit + 2 {
        tap.push_for_test(ConnectionProtocol::Game, frame.clone());
    }
    assert_eq!(tap.len(), fit);
    assert_eq!(tap.bytes(), fit * frame.len());
    assert_eq!(tap.overflowed, 2);
    assert_eq!(tap.next_index(), (fit + 2) as u64);
    // taking frees the budget
    assert_eq!(tap.take().len(), fit);
    assert_eq!(tap.bytes(), 0);
    tap.push_for_test(ConnectionProtocol::Game, frame.clone());
    assert_eq!((tap.len(), tap.overflowed), (1, 2));
}

/// One `read_packets` run takes at most `READ_RUN_FRAMES` frames from a
/// connection. The rest waits for the next run and keeps its order.
#[test]
fn a_read_run_takes_a_bounded_slice_of_the_frames_waiting() {
    use azalea_client::connection::READ_RUN_FRAMES;
    let _lock = init();
    let mut simulation = Simulation::new(ConnectionProtocol::Game);
    simulation.receive_packet(default_login_packet());
    simulation.tick();
    let mut server = simulation.connect_socket();
    simulation
        .app
        .world_mut()
        .entity_mut(simulation.entity)
        .insert(InboundFrameTap::default());
    let n = READ_RUN_FRAMES * 2 + 100;
    let frames: Vec<Box<[u8]>> = (0..n as u64).map(|t| raw(time(t))).collect();
    let mut wire = Vec::new();
    for f in &frames {
        wire.extend(encode_to_network_packet(f, None, &mut None).unwrap());
    }
    // Tick the reader between writes: it runs on this thread's pools here.
    for chunk in wire.chunks(4096) {
        simulation.rt.block_on(async {
            server.write_all(chunk).await.unwrap();
        });
        bevy_tasks::tick_global_task_pools_on_main_thread();
    }
    simulation.rt.block_on(async {
        server.flush().await.unwrap();
    });
    // Give the reader time to forward them all. They are far under its
    // inbound budget. Its task runs on the IO pool, which is ticked here.
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(1500) {
        bevy_tasks::tick_global_task_pools_on_main_thread();
        std::thread::sleep(Duration::from_millis(2));
    }
    simulation.update();
    simulation.with_component::<InboundFrameTap>(|t| {
        assert_eq!(t.next_index(), READ_RUN_FRAMES as u64, "one run")
    });
    simulation.update();
    simulation.with_component::<InboundFrameTap>(|t| {
        assert_eq!(t.next_index(), 2 * READ_RUN_FRAMES as u64, "the next run")
    });
    let mut seen = Vec::new();
    let t0 = Instant::now();
    while seen.len() < n && t0.elapsed() < Duration::from_secs(5) {
        simulation.update();
        simulation.with_component_mut::<InboundFrameTap>(|t| seen.extend(t.take()));
    }
    assert_eq!(seen.len(), n);
    for (i, f) in seen.iter().enumerate() {
        assert_eq!(f.index, i as u64);
        assert_eq!(&*f.raw, &*frames[i]);
    }
}
