use std::{
    fmt::Debug,
    mem,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use azalea_core::tick::GameTick;
use azalea_entity::{
    EntityUpdateSystems, PlayerAbilities, indexing::EntityIdIndex, inventory::Inventory,
};
use azalea_physics::client_movement::ClientMovementState;
use azalea_world::Worlds;
use bevy_app::{App, AppExit, Plugin, PluginsState, SubApp, Update};
use bevy_ecs::{
    message::MessageCursor,
    prelude::*,
    schedule::{InternedScheduleLabel, LogLevel, ScheduleBuildSettings},
};
use parking_lot::RwLock;
use tokio::{
    sync::{Notify, oneshot},
    time,
};
use tracing::{info, warn};

use crate::{
    attack,
    block_update::QueuedServerBlockUpdates,
    chunks::ChunkBatchInfo,
    connection::RawConnection,
    cookies::ServerCookies,
    interact::BlockStatePredictionHandler,
    local_player::{Experience, Hunger, PermissionLevel, TabList, TabListResource, WorldHolder},
    mining,
    movement::LastSentLookDirection,
    player::retroactively_add_game_profile_component,
};
/// A bundle of components that's inserted right when we switch to the `login`
/// state and stay present on our clients until we disconnect.
///
/// For the components that are only present in the `game` state, see
/// [`JoinedClientBundle`].
#[derive(Bundle)]
pub struct LocalPlayerBundle {
    pub raw_connection: RawConnection,
    pub world_holder: WorldHolder,

    pub metadata: azalea_entity::metadata::PlayerMetadataBundle,
}

/// A bundle for the components that are present on a local player that is
/// currently in the `game` protocol state.
///
/// All of these components are also removed when the client disconnects.
///
/// If you want to filter for this, use [`InGameState`].
#[derive(Bundle, Default)]
pub struct JoinedClientBundle {
    // note that WorldHolder isn't here because it's set slightly before we
    // fully join the world
    pub physics_state: ClientMovementState,
    pub inventory: Inventory,
    pub tab_list: TabList,
    pub block_state_prediction_handler: BlockStatePredictionHandler,
    pub queued_server_block_updates: QueuedServerBlockUpdates,
    pub last_sent_direction: LastSentLookDirection,
    pub abilities: PlayerAbilities,
    pub permission_level: PermissionLevel,
    pub chunk_batch_info: ChunkBatchInfo,
    pub hunger: Hunger,
    pub experience: Experience,
    pub cookies: ServerCookies,

    pub entity_id_index: EntityIdIndex,

    pub mining: mining::MineBundle,
    pub attack: attack::AttackBundle,

    pub in_game_state: InGameState,
}

/// A marker component for local players that are currently in the
/// `game` state.
#[derive(Clone, Component, Debug, Default)]
pub struct InGameState;
/// A marker component for local players that are currently in the
/// `configuration` state.
#[derive(Clone, Component, Debug, Default)]
pub struct InConfigState;

pub struct AzaleaPlugin;
impl Plugin for AzaleaPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(
            Update,
            (
                // add GameProfileComponent when we get an AddPlayerEvent
                retroactively_add_game_profile_component
                    .after(EntityUpdateSystems::Index)
                    .after(crate::join::handle_start_join_server_event),
            ),
        )
        .init_resource::<Worlds>()
        .init_resource::<TabListResource>();
    }
}

/// Create the ECS world, and return a function that begins running systems.
/// This exists to allow you to make last-millisecond updates to the world
/// before any systems start running.
///
/// You can create your app with `App::new()`, but don't forget to add
/// [`DefaultPlugins`].
///
/// # Panics
///
/// This function panics if it's called outside of a Tokio `LocalSet` (or
/// `LocalRuntime`). This exists so Azalea doesn't unexpectedly run game ticks
/// in the middle of blocking user code.
#[doc(hidden)]
pub fn start_ecs_runner(
    app: &mut SubApp,
) -> (
    Arc<RwLock<World>>,
    impl FnOnce(),
    oneshot::Receiver<AppExit>,
) {
    // this block is based on Bevy's default runner:
    // https://github.com/bevyengine/bevy/blob/390877cdae7a17095a75c8f9f1b4241fe5047e83/crates/bevy_app/src/schedule_runner.rs#L77-L85
    if app.plugins_state() != PluginsState::Cleaned {
        // Wait for plugins to load
        if app.plugins_state() == PluginsState::Adding {
            info!("Waiting for plugins to load ...");
            while app.plugins_state() == PluginsState::Adding {
                thread::yield_now();
            }
        }
        // Finish adding plugins and cleanup
        app.finish();
        app.cleanup();
    }

    // all resources should have been added by now so we can take the ecs from
    // the app
    let ecs = Arc::new(RwLock::new(mem::take(app.world_mut())));

    let ecs_clone = ecs.clone();
    let outer_schedule_label = *app.update_schedule.as_ref().unwrap();

    let (appexit_tx, appexit_rx) = oneshot::channel();
    let start_running_systems = move || {
        tokio::task::spawn_local(async move {
            let appexit = run_schedule_loop(ecs_clone, outer_schedule_label).await;
            appexit_tx.send(appexit)
        });
    };

    (ecs, start_running_systems, appexit_rx)
}

/// Called by the ECS runner after every frame with how long the frame took.
///
/// The duration covers the `Update` schedule and the `GameTick` schedule if
/// it ran. The bool is `true` when `GameTick` ran. This is meant for
/// per-client tick time metrics. It runs on the app's thread while the ECS is
/// locked, so it must be quick.
#[derive(Clone, Resource)]
pub struct FrameTimeHook(pub Arc<dyn Fn(Duration, bool) + Send + Sync>);

/// Wakes the ECS runner between game ticks.
///
/// The runner runs one frame per game tick (20 a second), just before the
/// tick, so packets in play are handled once per tick as in vanilla. A wake
/// runs a frame early, at most 60 a second. Reader tasks wake it for login
/// and configuration packets and for chat, and `Client::block_interact`
/// wakes it to send the click. Code that needs frames at the full rate (a
/// proxy with a client attached) holds a [`FullRate`] guard.
#[derive(Clone, Default, Resource)]
pub struct FrameWake(Arc<FrameWakeInner>);

#[derive(Default)]
struct FrameWakeInner {
    notify: Notify,
    full_rate: AtomicUsize,
}

impl FrameWake {
    /// Runs the next frame as soon as the 60 per second limit allows.
    pub fn wake(&self) {
        self.0.notify.notify_one();
    }

    /// Runs frames 60 times a second until the guard drops.
    pub fn full_rate(&self) -> FullRate {
        self.0.full_rate.fetch_add(1, Ordering::Relaxed);
        self.wake();
        FullRate(self.0.clone())
    }

    fn is_full_rate(&self) -> bool {
        self.0.full_rate.load(Ordering::Relaxed) > 0
    }
}

/// Keeps the ECS runner at 60 frames a second while held. See [`FrameWake`].
pub struct FullRate(Arc<FrameWakeInner>);

impl Drop for FullRate {
    fn drop(&mut self) {
        self.0.full_rate.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Runs the `GameTick` schedule 20 times per second and the `Update`
/// schedule once per tick, or up to 60 times per second when woken (see
/// [`FrameWake`]).
///
/// Exits when we receive an `AppExit` event.
async fn run_schedule_loop(
    ecs: Arc<RwLock<World>>,
    outer_schedule_label: InternedScheduleLabel,
) -> AppExit {
    let mut pacer = FramePacer::new(UPDATE_DURATION_TARGET);
    let mut last_tick: Option<Instant> = None;

    // azalea runs the Update schedule at most 60 times per second to simulate
    // framerate. unlike vanilla though, we also only handle packets during
    // Updates due to everything running in ecs systems.
    const UPDATE_DURATION_TARGET: Duration = Duration::from_micros(1_000_000 / 60);
    // minecraft runs at 20 tps
    const GAME_TICK_DURATION_TARGET: Duration = Duration::from_micros(1_000_000 / 20);

    let wake = {
        let mut ecs = ecs.write();
        ecs.get_resource_or_insert_with(FrameWake::default).clone()
    };

    loop {
        // sleep until the next update if necessary
        let now = Instant::now();
        let sleep = pacer.begin(now);
        if !sleep.is_zero() {
            time::sleep(sleep).await;
        }
        // then wait for the next tick or a wake, whichever comes first
        if let Some(last) = last_tick
            && !wake.is_full_rate()
        {
            let due = last + GAME_TICK_DURATION_TARGET;
            if Instant::now() < due {
                tokio::select! {
                    _ = time::sleep_until(due.into()) => {}
                    _ = wake.0.notify.notified() => {}
                }
                pacer.restart(Instant::now());
            }
        }

        let mut ecs = ecs.write();
        let frame_start = Instant::now();
        let mut ticked = false;

        // if last tick is None or more than 50ms ago, run the GameTick schedule
        ecs.run_schedule(outer_schedule_label);
        if last_tick
            .map(|last_tick| last_tick.elapsed() >= GAME_TICK_DURATION_TARGET)
            .unwrap_or(true)
        {
            if let Some(last_tick) = &mut last_tick {
                *last_tick += GAME_TICK_DURATION_TARGET;

                // if we're more than 10 ticks behind, set last_tick to now.
                // vanilla doesn't do it in exactly the same way but it
                // shouldn't really matter
                if (now - *last_tick) > GAME_TICK_DURATION_TARGET * 10 {
                    warn!(
                        "GameTick is more than 10 ticks behind, skipping ticks so we don't have to burst too much"
                    );
                    *last_tick = now;
                }
            } else {
                last_tick = Some(now);
            }
            ecs.run_schedule(GameTick);
            ticked = true;
        }

        ecs.clear_trackers();
        if let Some(hook) = ecs.get_resource::<FrameTimeHook>() {
            (hook.0)(frame_start.elapsed(), ticked);
        }
        if let Some(exit) = should_exit(&mut ecs) {
            // it's possible for references to the World to stay around, so we
            // clear the ecs
            ecs.clear_all();
            // ^ note that this also forcefully disconnects all of our bots
            // without sending a disconnect packet (which is fine
            // because we want to disconnect immediately)

            return exit;
        }
    }
}

/// Decides when the ECS runner starts its next `Update` frame.
///
/// Frames start on a fixed grid of deadlines, `target` apart, so a late
/// wake-up doesn't push later frames back. A frame that starts past its
/// deadline moves the grid to now instead of catching up with a burst.
struct FramePacer {
    target: Duration,
    next: Option<Instant>,
}

impl FramePacer {
    fn new(target: Duration) -> Self {
        Self { target, next: None }
    }

    /// Starts the grid again from a frame that starts at `now`.
    fn restart(&mut self, now: Instant) {
        self.next = Some(now + self.target);
    }

    /// Returns how long to sleep before the frame that is about to start at
    /// `now`.
    fn begin(&mut self, now: Instant) -> Duration {
        let start = self.next.map_or(now, |next| next.max(now));
        self.next = Some(start + self.target);
        start - now
    }
}

/// Checks whether the [`AppExit`] event was sent, and if so returns it.
///
/// This is based on Bevy's `should_exit` function: https://github.com/bevyengine/bevy/blob/b9fd7680e78c4073dfc90fcfdc0867534d92abe0/crates/bevy_app/src/app.rs#L1292
fn should_exit(ecs: &mut World) -> Option<AppExit> {
    let mut reader = MessageCursor::default();

    let events = ecs.get_resource::<Messages<AppExit>>()?;
    let mut events = reader.read(events);

    if events.len() != 0 {
        return Some(
            events
                .find(|exit| exit.is_error())
                .cloned()
                .unwrap_or(AppExit::Success),
        );
    }

    None
}

pub struct AmbiguityLoggerPlugin;
impl Plugin for AmbiguityLoggerPlugin {
    fn build(&self, app: &mut App) {
        app.edit_schedule(Update, |schedule| {
            schedule.set_build_settings(ScheduleBuildSettings {
                ambiguity_detection: LogLevel::Warn,
                ..Default::default()
            });
        });
        app.edit_schedule(GameTick, |schedule| {
            schedule.set_build_settings(ScheduleBuildSettings {
                ambiguity_detection: LogLevel::Warn,
                ..Default::default()
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frames per second the pacer gives on a fake clock: each frame costs
    /// 0.2 ms and every sleep wakes 0.5 ms late (tokio rounds sleeps up to
    /// its 1 ms timer wheel).
    fn simulated_rate(seconds: u64) -> f64 {
        let cost = Duration::from_micros(200);
        let overshoot = Duration::from_micros(500);
        let start = Instant::now();
        let end = start + Duration::from_secs(seconds);
        let mut pacer = FramePacer::new(Duration::from_micros(1_000_000 / 60));
        let mut t = start;
        let mut frames = 0u64;
        while t < end {
            let sleep = pacer.begin(t);
            if !sleep.is_zero() {
                t += sleep + overshoot;
            }
            frames += 1;
            t += cost;
        }
        frames as f64 / seconds as f64
    }

    // 60 frames a second, whatever the sleep overshoot and the frame cost.
    // Pacing measured from before the sleep gave pairs of frames, about 115
    // a second.
    #[test]
    fn pacer_rate() {
        let rate = simulated_rate(10);
        assert!((59.0..=61.0).contains(&rate), "{rate} frames per second");
    }

    // an overrun frame is followed at once, then the grid restarts from it
    #[test]
    fn pacer_overrun_does_not_burst() {
        let target = Duration::from_micros(1_000_000 / 60);
        let mut pacer = FramePacer::new(target);
        let t0 = Instant::now();
        assert_eq!(pacer.begin(t0), Duration::ZERO);
        // the frame took 100 ms: no sleep, and the next deadline is one
        // target after this late start, not a run of missed ones
        let late = t0 + Duration::from_millis(100);
        assert_eq!(pacer.begin(late), Duration::ZERO);
        assert_eq!(
            pacer.begin(late + Duration::from_millis(1)),
            target - Duration::from_millis(1)
        );
    }
}
