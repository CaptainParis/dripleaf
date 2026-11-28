//! The ECS runner (`start_ecs_runner`) runs `Update` 60 times a second and
//! `GameTick` 20 times a second, on the real clock. The bounds are wide
//! because the test uses wall-clock time. The old pacing gave 113 to 115
//! updates a second.
//!
//! The test is ignored in `cargo test --workspace`. Run it alone on a quiet
//! host with `cargo test -p azalea-client --test frame_rate -- --ignored`.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use azalea_client::start_ecs_runner;
use azalea_core::tick::GameTick;
use bevy_app::{App, AppExit, Update};
use bevy_ecs::prelude::*;

#[derive(Resource)]
struct Counts {
    updates: Arc<AtomicU64>,
    ticks: Arc<AtomicU64>,
    start: Instant,
}

const RUN: Duration = Duration::from_secs(3);

fn count_update(counts: Res<Counts>, mut exit: MessageWriter<AppExit>) {
    counts.updates.fetch_add(1, Ordering::Relaxed);
    if counts.start.elapsed() >= RUN {
        exit.write(AppExit::Success);
    }
}

fn count_tick(counts: Res<Counts>) {
    counts.ticks.fetch_add(1, Ordering::Relaxed);
}

#[test]
#[ignore = "wall-clock: run alone on a quiet host"]
fn update_at_60_and_game_tick_at_20_per_second() {
    let updates = Arc::new(AtomicU64::new(0));
    let ticks = Arc::new(AtomicU64::new(0));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let local = tokio::task::LocalSet::new();
    let start = Instant::now();
    let (u, t) = (updates.clone(), ticks.clone());
    local.block_on(&rt, async move {
        let mut app = App::new();
        app.insert_resource(Counts {
            updates: u,
            ticks: t,
            start: Instant::now(),
        })
        .add_systems(Update, count_update)
        .add_systems(GameTick, count_tick);
        let (_ecs, start_running_systems, appexit_rx) = start_ecs_runner(app.main_mut());
        start_running_systems();
        appexit_rx.await.unwrap();
    });
    let secs = start.elapsed().as_secs_f64();
    let updates = updates.load(Ordering::Relaxed) as f64 / secs;
    let ticks = ticks.load(Ordering::Relaxed);
    println!("{updates:.1} updates per second, {ticks} game ticks in {secs:.2} s");
    assert!(
        (50.0..=70.0).contains(&updates),
        "{updates:.1} updates per second (want 60)"
    );
    assert!(
        (57..=63).contains(&ticks),
        "{ticks} game ticks in 3 s (want 60)"
    );
}
