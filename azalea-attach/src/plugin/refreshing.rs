//! The refresh on attach in the proxy run: the decision at R0, the process
//! slot, the writes of L and R through the bot's connection, the restore
//! guard on every way out, and the end into the hold while the bot is not
//! in play. The state machine itself is `crate::refresh`.

use super::*;
use crate::{
    config::RefreshMode,
    refresh::{Act, Conn, Facts, GuardAct, OwnedBusy, Refresh, Skip, View, skip_reason},
};

/// Marks the bot from L until the restore is done: far chunks and
/// entities are gone for a few seconds; skills that look far can check it.
#[derive(Clone, Component, Copy, Debug, Default)]
pub struct ViewRefresh;

pub(super) enum RunState {
    /// Waiting for the bot to be in play to decide (the hold's cap applies).
    Deciding,
    /// Waiting for the process's refresh slot ([`refresh::BUSY_CAP`]).
    WaitBusy {
        since: Instant,
    },
    Running {
        r: Box<Refresh>,
        _busy: OwnedBusy,
    },
    Ended,
}

/// One attach's refresh.
pub(super) struct RefreshRun {
    pub state: RunState,
    /// World changes (`Login`, `Respawn`) the bot had seen at R0.
    pub world_changes_at_r0: u64,
    pub epoch_at_r0: u64,
    /// S0: the chunks loaded at R0 (at most 441 positions, freed at T0).
    pub s0: Vec<ChunkPos>,
    /// The chunk cache radius at R0, before L: the replay's.
    pub radius_r0: u32,
    /// The bot's chunk radius at R0 (r_srv): the S0 check's r_eff.
    pub r_srv0: u32,
    pub sent_l: bool,
    pub outcome: Option<refresh::Outcome>,
    /// Replay storage was kept on since the last attach, which refreshed
    /// completely: nothing to refresh.
    pub warm: bool,
}

impl RefreshRun {
    pub fn new(world_changes: u64, epoch: u64) -> Self {
        Self {
            state: RunState::Deciding,
            world_changes_at_r0: world_changes,
            epoch_at_r0: epoch,
            s0: Vec::new(),
            radius_r0: 0,
            r_srv0: 0,
            sent_l: false,
            outcome: None,
            warm: false,
        }
    }

    /// No refresh: the replay storage is complete already (a spectator
    /// takes control).
    pub fn skipped(&mut self) {
        self.state = RunState::Ended;
        self.outcome = Some(refresh::Outcome::Skipped(Skip::Warm));
    }

    /// The attach ends while the refresh runs: counted as `aborted` with its
    /// phase times; the process slot goes with the run.
    pub fn abort(&mut self, port: &AttachPort, now: Instant) {
        if let RunState::Running { r, .. } = &mut self.state {
            r.stop(now);
            let ms = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
            port.count(&format!("{}{{low}}", ctr::REFRESH_MS), ms(r.low_time));
            port.count(
                &format!("{}{{restore}}", ctr::REFRESH_MS),
                ms(r.restore_time),
            );
            port.count(
                &format!("{}{{{}}}", ctr::REFRESH, refresh::Outcome::Aborted.name()),
                1,
            );
            self.state = RunState::Ended;
            self.outcome = Some(refresh::Outcome::Aborted);
        }
    }

    /// The low or restore phase.
    pub fn running(&mut self) -> Option<&mut Refresh> {
        match &mut self.state {
            RunState::Running { r, .. } => Some(r),
            _ => None,
        }
    }

    /// The `SetChunkCacheRadius` the replay sends: the one recorded at R0 when
    /// this attach sent L in the world it replays, else the current.
    pub fn replay_radius(&self, epoch: u64) -> Option<u32> {
        (self.sent_l && epoch == self.epoch_at_r0).then_some(self.radius_r0)
    }
}

/// The bot's chunk radius: the latest `SetChunkCacheRadius` (else the
/// login's), capped by the bot's own view distance + 1.
pub(super) fn r_srv(spawn: Option<&SpawnInfo>, world: &World, bot: Entity) -> u32 {
    let own = world
        .get::<ClientInformation>(bot)
        .map_or(u32::MAX, |c| u32::from(c.view_distance).saturating_add(1));
    spawn.map_or(0, |s| s.chunk_cache_radius).min(own)
}

fn loaded_count(world: &World, bot: Entity) -> usize {
    world
        .get::<WorldHolder>(bot)
        .map_or(0, |h| h.partial.read().chunks.loaded_count())
}

impl Proxy {
    fn conn(&self, world: &World, bot: Entity) -> Conn {
        if self.ended {
            return Conn::Ended;
        }
        match world.get::<RawConnection>(bot).map(|c| c.state) {
            Some(ConnectionProtocol::Game) => Conn::Play,
            Some(ConnectionProtocol::Configuration) => Conn::Configuration,
            Some(_) => Conn::Login,
            None => Conn::Ended,
        }
    }

    /// `ClientInformation` with `view_distance` through the bot's connection,
    /// in the state's packet (`Origin::Proxy`, before H). The component
    /// itself never changes.
    fn write_client_information(
        &self,
        world: &mut World,
        bot: Entity,
        conn: Conn,
        view_distance: Option<u8>,
    ) {
        let Some(mut ci) = world.get::<ClientInformation>(bot).cloned() else {
            return;
        };
        if let Some(v) = view_distance {
            ci.view_distance = v;
        }
        match conn {
            Conn::Play => world.trigger(SendGamePacketEvent::from_proxy(
                bot,
                ServerboundClientInformation {
                    client_information: ci,
                },
            )),
            Conn::Configuration => {
                world.trigger(azalea::packet::config::SendConfigPacketEvent::new(
                    bot,
                    azalea::protocol::packets::config::ServerboundClientInformation {
                        information: ci,
                    },
                ))
            }
            Conn::Login | Conn::Ended => {}
        }
    }

    /// The restore guard: R, if L is out, in the bot connection's
    /// state now; the restore check is armed from here.
    pub(super) fn write_r(&mut self, world: &mut World, bot: Entity, now: Instant) {
        if !self.guard.l_outstanding() {
            return;
        }
        let conn = self.conn(world, bot);
        if let Some(c) = self.guard.r_due(conn) {
            self.write_client_information(world, bot, c, None);
            info!(account = %self.plugin.port.account, state = ?c, "refresh: R written");
        }
        // after the write: a write that panics leaves L out
        self.guard.wrote_r(conn, now);
    }

    /// The bot's r_srv and chunk cache radius for a decision or R0: the ones
    /// from before L while the guard holds them (Paper's live radius may
    /// still be its answer to L), else the live ones.
    pub(super) fn radius_now(&self, world: &World, bot: Entity) -> refresh::PreL {
        self.guard.pre_l().unwrap_or_else(|| refresh::PreL {
            r_srv: r_srv(self.spawn.as_ref(), world, bot),
            radius: self.spawn.as_ref().map_or(0, |s| s.chunk_cache_radius),
        })
    }

    /// The restore check, each run while armed (it outlives the attach).
    pub(super) fn guard_step(&mut self, world: &mut World, bot: Entity, now: Instant) {
        if !self.guard.armed() {
            return;
        }
        let loaded = loaded_count(world, bot);
        let r_low = u32::from(self.plugin.cfg.refresh_view_distance);
        match self.guard.poll(now, loaded, r_low, &self.times) {
            GuardAct::None => {}
            GuardAct::ResendR => {
                let conn = self.conn(world, bot);
                self.write_client_information(world, bot, conn, None);
                self.plugin.port.count(ctr::REFRESH_RESENT, 1);
                warn!(account = %self.plugin.port.account, loaded, "refresh: R not confirmed after 10 s, written again");
            }
            GuardAct::Alert => {
                self.alert(
                    "refresh_restore_unconfirmed",
                    format!("view distance not back 20 s after R: {loaded} chunks loaded"),
                );
            }
        }
    }

    /// A world change or a transfer reached the bot: a running
    /// refresh ends as `fresh_join`, and R goes out in the state the bot's
    /// connection is in now (play after a `Login` or `Respawn`, configuration
    /// after a `StartConfiguration`).
    pub(super) fn refresh_world_change(&mut self, world: &mut World, bot: Entity, now: Instant) {
        let stopped = self
            .attach
            .as_mut()
            .and_then(|a| a.refresh.running().map(|r| r.stop(now)))
            .is_some();
        if stopped {
            self.end_refresh(world, bot, refresh::Outcome::Skipped(Skip::FreshJoin), now);
        }
        self.write_r(world, bot, now);
    }

    /// R0's records: S0 and the radius before L.
    pub(super) fn refresh_r0(&mut self, world: &World, bot: Entity) {
        let refresh::PreL { r_srv: r, radius } = self.radius_now(world, bot);
        let s0: Vec<ChunkPos> = world
            .get::<WorldHolder>(bot)
            .map(|h| h.partial.read().chunks.loaded_positions().collect())
            .unwrap_or_default();
        if let Some(a) = &mut self.attach {
            a.refresh.s0 = s0;
            a.refresh.radius_r0 = radius;
            a.refresh.r_srv0 = r;
        }
    }

    /// One run of the `Refresh` stage.
    pub(super) fn refresh_step(&mut self, world: &mut World, bot: Entity, now: Instant) {
        enum K {
            Deciding,
            WaitBusy(Instant),
            Running,
            Ended,
        }
        let bot_in_play = self.bot_state == ConnectionProtocol::Game && self.spawn.is_some();
        let Some(a) = &self.attach else { return };
        let changed = self.world_changes > a.refresh.world_changes_at_r0;
        let radius_r0 = a.refresh.radius_r0;
        let a_warm = a.refresh.warm;
        let k = match &a.refresh.state {
            RunState::Deciding => K::Deciding,
            RunState::WaitBusy { since } => K::WaitBusy(*since),
            RunState::Running { .. } => K::Running,
            RunState::Ended => K::Ended,
        };
        match k {
            K::Deciding | K::WaitBusy(_) if changed => {
                self.end_refresh(world, bot, refresh::Outcome::Skipped(Skip::FreshJoin), now);
            }
            K::Deciding => {
                if !bot_in_play {
                    // the hold while the bot is not in play: its 60 s cap
                    // applies
                    return;
                }
                if !self.shadow.login().complete {
                    // the incomplete-login refusal, before any settings
                    // traffic or rate slot: in play without a finished
                    // configuration phase there is nothing complete to
                    // replay (a new phase in progress keeps the bot out of
                    // play: the hold)
                    self.plugin.port.count(ctr::LOGIN_INCOMPLETE, 1);
                    if let Some(a) = &mut self.attach {
                        a.end = Some(DetachReason::from(LOGIN_INCOMPLETE_TEXT));
                    }
                    return;
                }
                let cfg = &self.plugin.cfg;
                let server = self.server_key(world, bot);
                let facts = Facts {
                    world_changed: false,
                    warm: a_warm,
                    off: cfg.refresh == RefreshMode::Off,
                    r_srv: self.radius_now(world, bot).r_srv,
                    r_low: u32::from(cfg.refresh_view_distance),
                    queue: self.plugin.port.status().state == "Queue",
                    ignored_recently: self
                        .plugin
                        .port
                        .process_refresh()
                        .ignored_recently(&server, now),
                    rate_ok: self.plugin.port.refresh_history().allows(
                        now,
                        Duration::from_secs(cfg.refresh_min_interval),
                        cfg.refresh_max_per_10min,
                    ),
                };
                match skip_reason(&facts) {
                    Some(s) => self.end_refresh(world, bot, refresh::Outcome::Skipped(s), now),
                    None => {
                        if let Some(a) = &mut self.attach {
                            a.refresh.state = RunState::WaitBusy { since: now };
                        }
                        self.refresh_step(world, bot, now);
                    }
                }
            }
            K::WaitBusy(since) => {
                if let Some(busy) = self.plugin.port.process_refresh().try_hold_owned() {
                    // the random start and floor, the ignore window
                    // from the server's measured tick rate
                    let start = Duration::from_millis(u64::from(rand::random::<u32>() % 501));
                    let floor =
                        Duration::from_millis(1000 + u64::from(rand::random::<u32>() % 501));
                    let r = Refresh::new(
                        now,
                        u32::from(self.plugin.cfg.refresh_view_distance),
                        radius_r0,
                        start,
                        floor,
                        self.tps.ignore_window(now),
                    )
                    .with_restore_cap(self.times.restore_cap);
                    if let Some(a) = &mut self.attach {
                        a.refresh.state = RunState::Running {
                            r: Box::new(r),
                            _busy: busy,
                        };
                    }
                    self.refresh_step(world, bot, now);
                } else if now.duration_since(since) >= self.times.busy_cap {
                    self.end_refresh(world, bot, refresh::Outcome::Skipped(Skip::Busy), now);
                }
            }
            K::Running => {
                let wants_s0 = self
                    .attach
                    .as_mut()
                    .and_then(|a| a.refresh.running())
                    .is_some_and(|r| r.wants_s0());
                let view = self.refresh_view(world, bot, wants_s0);
                let acts = self
                    .attach
                    .as_mut()
                    .and_then(|a| a.refresh.running().map(|r| r.poll(now, view)))
                    .unwrap_or_default();
                for act in acts {
                    match act {
                        Act::WriteL => {
                            let conn = self.conn(world, bot);
                            if conn != Conn::Play {
                                // L only in play: the bot left play since the
                                // decision
                                if let Some(r) =
                                    self.attach.as_mut().and_then(|a| a.refresh.running())
                                {
                                    r.stop(now);
                                }
                                self.end_refresh(
                                    world,
                                    bot,
                                    refresh::Outcome::Skipped(Skip::FreshJoin),
                                    now,
                                );
                                break;
                            }
                            let l = self.plugin.cfg.refresh_view_distance;
                            self.write_client_information(world, bot, conn, Some(l));
                            let (r_srv0, radius_r0) = self
                                .attach
                                .as_ref()
                                .map_or((0, 0), |a| (a.refresh.r_srv0, a.refresh.radius_r0));
                            self.guard.wrote_l(refresh::PreL {
                                r_srv: r_srv0,
                                radius: radius_r0,
                            });
                            self.plugin.port.refresh_history().wrote_l(now);
                            if let Some(a) = &mut self.attach {
                                a.refresh.sent_l = true;
                            }
                            world.entity_mut(bot).insert(ViewRefresh);
                            info!(account = %self.plugin.port.account, view = l, "refresh: L written");
                        }
                        Act::WriteR => self.write_r(world, bot, now),
                        Act::End(o) => self.end_refresh(world, bot, o, now),
                    }
                }
            }
            K::Ended => {}
        }
    }

    fn refresh_view(&self, world: &World, bot: Entity, wants_s0: bool) -> View {
        let Some(a) = &self.attach else {
            return View::default();
        };
        let Some(h) = world.get::<WorldHolder>(bot) else {
            return View::default();
        };
        let partial = h.partial.read();
        let center = world.get::<Position>(bot).map_or_else(
            || partial.chunks.view_center(),
            // network-safe: a position in the world's range
            |p| ChunkPos::new((p.x.floor() as i32) >> 4, (p.z.floor() as i32) >> 4),
        );
        // r_eff - 1, r_eff the effective view distance: the server's radius
        // capped by the bot's own view distance (on a default Paper
        // min(8, 7) = 7, so the S0 positions within 6)
        let own = world
            .get::<ClientInformation>(bot)
            .map_or(u32::MAX, |c| u32::from(c.view_distance));
        let r_eff = a.refresh.r_srv0.min(own);
        let reach = i32::try_from(r_eff.saturating_sub(1)).unwrap_or(i32::MAX);
        let s0_back = wants_s0
            && a.refresh
                .s0
                .iter()
                .filter(|p| (p.x - center.x).abs() <= reach && (p.z - center.z).abs() <= reach)
                .all(|p| partial.chunks.limited_get(p).is_some());
        View {
            loaded: partial.chunks.loaded_count(),
            s0_back,
        }
    }

    /// The server for `ignored_recently`: the account's server address and
    /// the backend's brand.
    fn server_key(&self, world: &World, bot: Entity) -> String {
        let addr = world
            .get::<azalea::join::ConnectOpts>(bot)
            .map_or_else(String::new, |o| o.address.socket.to_string());
        format!(
            "{addr} {}",
            self.shadow.login().brand.as_deref().unwrap_or("")
        )
    }

    /// The refresh ended: counted, remembered, the bot's view marker off,
    /// the process slot freed; the attach goes on in the hold.
    pub(super) fn end_refresh(
        &mut self,
        world: &mut World,
        bot: Entity,
        o: refresh::Outcome,
        now: Instant,
    ) {
        let server = self.server_key(world, bot);
        let port = self.plugin.port.clone();
        let Some(a) = &mut self.attach else { return };
        if let RunState::Running { r, .. } = &a.refresh.state {
            let ms = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
            port.count(&format!("{}{{low}}", ctr::REFRESH_MS), ms(r.low_time));
            port.count(
                &format!("{}{{restore}}", ctr::REFRESH_MS),
                ms(r.restore_time),
            );
            info!(account = %port.account, outcome = o.name(), low = ?r.low_time, restore = ?r.restore_time, "refresh ended");
        } else {
            info!(account = %port.account, outcome = ?o, "refresh ended");
        }
        // drops the process slot with the machine
        a.refresh.state = RunState::Ended;
        a.refresh.outcome = Some(o);
        port.count(&format!("{}{{{}}}", ctr::REFRESH, o.name()), 1);
        if let refresh::Outcome::Skipped(s) = o {
            port.count(&format!("{}{{{}}}", ctr::REFRESH_SKIPPED, s.name()), 1);
        }
        port.process_refresh().record(&server, o, now);
        port.set_refresh_for(self.generation, &o.record());
        if a.replay.stage == Stage::Refresh {
            a.replay.stage = Stage::Hold;
        }
        if let Ok(mut e) = world.get_entity_mut(bot) {
            e.remove::<ViewRefresh>();
        }
        self.set_phase(AttachPhase::Config);
    }
}
