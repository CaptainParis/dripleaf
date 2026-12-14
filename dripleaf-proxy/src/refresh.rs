//! The refresh on attach.
//!
//! A bot keeps block entities and full entity state only while replay
//! storage is on, so at attach start the proxy asks the server to send the
//! world again:
//!
//! 1. The low write (L): the bot sends a `ClientInformation` with a low view
//!    distance (`r_low`, `attach.refresh_view_distance`). The server forgets
//!    the outer chunks and entities.
//! 2. The restore write (R): the bot sends a `ClientInformation` with its own
//!    view distance again. The server resends the chunks and entities, with
//!    their block entities and full entity state, while replay storage is on.
//!
//! Terms used in this crate:
//!
//! - Attach start: the Update in which the bot app takes the client link.
//!   Replay storage goes on, the signature mirror is seeded, and the start
//!   chunks and the chunk cache radius are recorded.
//! - The start chunks: the chunks the bot had loaded at attach start. The
//!   restore is complete when the ones near the bot are loaded again.
//! - The snapshot: the run in which the play replay is encoded from the bot's
//!   state.
//! - `r_srv`: the bot's chunk radius, the server's latest `SetChunkCacheRadius`
//!   (else the login's), capped by the bot's own view distance + 1.
//! - `r_eff`: the effective view distance, the server's radius capped by the
//!   bot's own view distance.
//!
//! Everything here is clock-driven and pure: the proxy feeds it the decoded
//! packets and the world's counts, and carries out what it asks for (writes,
//! the end). The constants were measured on a Paper 1.21.4 server.

use std::{
    collections::{HashMap, VecDeque},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use parking_lot::Mutex;

/// The random delay before L is drawn from 0 to this, so L and R don't come
/// at fixed times.
pub const START_DELAY_MAX: Duration = Duration::from_millis(500);
/// The low phase's floor is drawn from this range.
pub const LOW_FLOOR_MIN: Duration = Duration::from_millis(1000);
pub const LOW_FLOOR_MAX: Duration = Duration::from_millis(1500);
/// No forget for this long (3 server ticks) ends the low phase.
pub const LOW_QUIET: Duration = Duration::from_millis(150);
/// The low phase's cap (at least; see [`low_cap`]).
pub const LOW_CAP: Duration = Duration::from_secs(3);
/// The ignore window at 20 TPS, and its maximum (no `SetTime` measured).
pub const IGNORE_WINDOW: Duration = Duration::from_secs(2);
pub const IGNORE_WINDOW_MAX: Duration = Duration::from_secs(6);
/// TPS is measured over this span of `SetTime` frames.
pub const TPS_SPAN: Duration = Duration::from_secs(10);
/// No chunk frame for this long (5 ticks) in the restore phase.
pub const RESTORE_QUIET: Duration = Duration::from_millis(250);
/// No `AddEntity` for this long in the restore phase. Measured on Paper:
/// entities are paired again within one tick of their chunk or of R.
pub const PAIRING_WINDOW: Duration = Duration::from_millis(250);
/// The restore phase's cap: the attach goes on as `Incomplete`.
pub const RESTORE_CAP: Duration = Duration::from_secs(10);
/// R not confirmed this long after it was written: written once more.
pub const RESEND_AFTER: Duration = Duration::from_secs(10);
/// Still not confirmed: the `refresh_restore_unconfirmed` alert.
pub const ALERT_AFTER: Duration = Duration::from_secs(20);
/// Another bot's refresh holds the process this long at most, then `busy`.
pub const BUSY_CAP: Duration = Duration::from_secs(15);
/// Two ignores in a row are remembered this long (`ignored_recently`).
pub const IGNORED_MEMORY: Duration = Duration::from_secs(3600);
/// The rate limit's window for `refresh_max_per_10min`.
pub const RATE_WINDOW: Duration = Duration::from_secs(600);

/// How long replay storage stays on after a detach, so a quick attach
/// again replays complete data without a refresh.
pub const WARM_FOR: Duration = Duration::from_secs(90);

/// The refresh's caps, from the constants above; tests shorten them (the
/// proxy's fault-injection `RefreshTimes`) so no case sleeps 20 s.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Times {
    pub restore_cap: Duration,
    pub resend_after: Duration,
    pub alert_after: Duration,
    pub busy_cap: Duration,
    /// The hold: how long the link may wait while the bot is in login or
    /// configuration (the proxy's `HOLD_CAP`).
    pub hold_cap: Duration,
    /// The handover wait without progress, and in all (the proxy's
    /// `HANDOVER_CAP`, `HANDOVER_TOTAL`).
    pub handover_cap: Duration,
    pub handover_total: Duration,
    /// The proxy's keep-alive toward the client (`KEEPALIVE_EVERY`).
    pub keepalive_every: Duration,
    /// [`WARM_FOR`].
    pub warm_for: Duration,
}

impl Default for Times {
    fn default() -> Self {
        Self {
            restore_cap: RESTORE_CAP,
            resend_after: RESEND_AFTER,
            alert_after: ALERT_AFTER,
            busy_cap: BUSY_CAP,
            hold_cap: crate::plugin::HOLD_CAP,
            handover_cap: crate::plugin::HANDOVER_CAP,
            handover_total: crate::plugin::HANDOVER_TOTAL,
            keepalive_every: crate::plugin::KEEPALIVE_EVERY,
            warm_for: WARM_FOR,
        }
    }
}

/// The most chunks a bot at view distance `r_low` holds on a Paper 1.21.4
/// server: its loaded square reaches `r_low + 2` (81 at `r_low` 2). The low
/// phase is done at or below it; R is confirmed above it.
pub fn low_count(r_low: u32) -> usize {
    let side = 2 * (r_low as usize + 2) + 1;
    side * side
}

/// The low phase's cap for an ignore window: max(3 s, window + 1 s).
pub fn low_cap(window: Duration) -> Duration {
    LOW_CAP.max(window + Duration::from_secs(1))
}

/// Why a refresh was skipped (`proxy_refresh_skipped_total{reason}`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Skip {
    FreshJoin,
    Off,
    Minimal,
    Queue,
    IgnoredRecently,
    Rate,
    Busy,
    /// The storage stayed on since the last attach's refresh: the data is
    /// complete.
    Warm,
}

impl Skip {
    pub fn name(self) -> &'static str {
        match self {
            Self::FreshJoin => "fresh_join",
            Self::Off => "off",
            Self::Minimal => "minimal",
            Self::Queue => "queue",
            Self::IgnoredRecently => "ignored_recently",
            Self::Rate => "rate",
            Self::Busy => "busy",
            Self::Warm => "warm",
        }
    }
}

/// How a refresh ended (`proxy_refresh_total{result}`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// Lowered and restored within the caps.
    Done,
    /// The low phase hit its cap (a partial lowering), restored in time.
    Partial,
    /// No forget within the ignore window: R at once, degraded replay.
    Ignored,
    /// The restore phase hit its cap.
    Incomplete,
    Skipped(Skip),
    /// The attach ended (detach, abort, session end) while the refresh ran.
    Aborted,
}

impl Outcome {
    pub fn name(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Partial => "partial",
            Self::Ignored => "ignored",
            Self::Incomplete => "incomplete",
            Self::Skipped(_) => "skipped",
            Self::Aborted => "aborted",
        }
    }

    /// The client's notice after the handover, if not `Done`.
    pub fn notice(self) -> Option<String> {
        let what = match self {
            Self::Done | Self::Aborted | Self::Skipped(Skip::Warm) => return None,
            Self::Skipped(s) => format!("skipped ({})", s.name()),
            Self::Ignored => "skipped (ignored)".into(),
            Self::Partial | Self::Incomplete => "incomplete".into(),
        };
        Some(format!(
            "[proxy] world refresh {what}: block entity data and entity details may be missing until the server resends them."
        ))
    }

    /// For the session record (`AttachInfo.refresh`).
    pub fn record(self) -> String {
        match self {
            Self::Done => "Done".into(),
            Self::Partial | Self::Incomplete => "Incomplete".into(),
            Self::Ignored => "Skipped(ignored)".into(),
            Self::Skipped(s) => format!("Skipped({})", s.name()),
            Self::Aborted => "Aborted".into(),
        }
    }
}

/// What the refresh decision looks at, in the order [`skip_reason`] checks
/// it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Facts {
    /// A `Login` or `Respawn` reached the bot after attach start.
    pub world_changed: bool,
    /// `attach.refresh = off`.
    pub off: bool,
    /// The bot's current chunk radius: the latest `SetChunkCacheRadius`
    /// (else the login's), capped by the bot's own view distance + 1.
    pub r_srv: u32,
    /// `attach.refresh_view_distance`.
    pub r_low: u32,
    /// The session is in `Queue` (a server queue).
    pub queue: bool,
    /// The server ignored two refreshes in a row within the hour.
    pub ignored_recently: bool,
    /// The rate limits allow another refresh.
    pub rate_ok: bool,
    /// Replay storage has been on since the last attach (kept warm), whose
    /// refresh was complete.
    pub warm: bool,
}

/// `minimal`: the server sends no more than `r_low + 1` rings (Paper's
/// extra ring), so L lowers nothing.
pub fn is_minimal(r_srv: u32, r_low: u32) -> bool {
    r_srv <= r_low + 1
}

/// The skip reason, if any, checked in a fixed order (`busy` is decided
/// later, by waiting for the process).
pub fn skip_reason(f: &Facts) -> Option<Skip> {
    if f.world_changed {
        Some(Skip::FreshJoin)
    } else if f.off {
        Some(Skip::Off)
    } else if f.warm {
        Some(Skip::Warm)
    } else if is_minimal(f.r_srv, f.r_low) {
        Some(Skip::Minimal)
    } else if f.queue {
        Some(Skip::Queue)
    } else if f.ignored_recently {
        Some(Skip::IgnoredRecently)
    } else if !f.rate_ok {
        Some(Skip::Rate)
    } else {
        None
    }
}

/// The server's tick rate from `SetTime` (game time against wall time over
/// the last [`TPS_SPAN`]). Fixed size, no allocation; kept always (a `SetTime`
/// comes once a second).
#[derive(Clone, Debug, Default)]
pub struct TpsClock {
    samples: [Option<(Instant, i64)>; 16],
    next: usize,
}

impl TpsClock {
    pub fn set_time(&mut self, now: Instant, game_time: u64) {
        let g = i64::try_from(game_time).unwrap_or(i64::MAX);
        self.samples[self.next] = Some((now, g));
        self.next = (self.next + 1) % self.samples.len();
    }

    /// Ticks per second over the samples of the last [`TPS_SPAN`], if they
    /// span at least a second.
    pub fn tps(&self, now: Instant) -> Option<f64> {
        let recent = self
            .samples
            .iter()
            .flatten()
            .filter(|(t, _)| now.saturating_duration_since(*t) <= TPS_SPAN);
        // (arrival, game time)
        type Sample = (Instant, i64);
        let (mut first, mut last): (Option<Sample>, Option<Sample>) = (None, None);
        for &(t, g) in recent {
            if first.is_none_or(|(ft, _)| t < ft) {
                first = Some((t, g));
            }
            if last.is_none_or(|(lt, _)| t > lt) {
                last = Some((t, g));
            }
        }
        let ((t0, g0), (t1, g1)) = (first?, last?);
        let dt = t1.duration_since(t0).as_secs_f64();
        if dt < 1.0 || g1 < g0 {
            return None;
        }
        // network-safe: game time differences over 10 s are small
        Some((g1 - g0) as f64 / dt)
    }

    /// The ignore window: 2 s x 20 / TPS, at most 6 s; 6 s with no TPS
    /// measured (so an unknown rate never counts a false ignore). A rate
    /// above 20 counts as 20.
    pub fn ignore_window(&self, now: Instant) -> Duration {
        match self.tps(now) {
            Some(tps) if tps > 0.0 => {
                let w = IGNORE_WINDOW.as_secs_f64() * 20.0 / tps.min(20.0);
                Duration::from_secs_f64(w.min(IGNORE_WINDOW_MAX.as_secs_f64()))
            }
            _ => IGNORE_WINDOW_MAX,
        }
    }
}

/// What the world shows the restore phase, read by the proxy each run.
#[derive(Clone, Copy, Debug, Default)]
pub struct View {
    /// Chunks loaded now.
    pub loaded: usize,
    /// Every start chunk within Chebyshev `r_eff - 1` of the bot's current
    /// chunk is loaded again.
    pub start_chunks_back: bool,
}

/// What the machine asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Act {
    WriteL,
    WriteR,
    End(Outcome),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Delay { until: Instant },
    Low { l_at: Instant },
    Restore { r_at: Instant },
    Ended,
}

/// One refresh, from the decision to refresh to its end.
#[derive(Clone, Debug)]
pub struct Refresh {
    phase: Phase,
    r_low: u32,
    /// The chunk radius before L (`SetChunkCacheRadius` must come back to it).
    radius_before: u32,
    floor: Duration,
    window: Duration,
    forgets: u32,
    last_forget: Option<Instant>,
    last_chunk: Option<Instant>,
    last_add: Option<Instant>,
    /// The latest `SetChunkCacheRadius` after L.
    radius_seen: Option<u32>,
    partial: bool,
    restore_cap: Duration,
    pub low_time: Duration,
    pub restore_time: Duration,
}

impl Refresh {
    /// Start at `now` (the process is held): L after `start_delay`. `floor`
    /// and `start_delay` come from the caller's random draw (bounds above);
    /// `window` from the [`TpsClock`].
    pub fn new(
        now: Instant,
        r_low: u32,
        radius_before: u32,
        start_delay: Duration,
        floor: Duration,
        window: Duration,
    ) -> Self {
        Self {
            phase: Phase::Delay {
                until: now + start_delay.min(START_DELAY_MAX),
            },
            r_low,
            radius_before,
            floor: floor.clamp(LOW_FLOOR_MIN, LOW_FLOOR_MAX),
            window,
            forgets: 0,
            last_forget: None,
            last_chunk: None,
            last_add: None,
            radius_seen: None,
            partial: false,
            restore_cap: RESTORE_CAP,
            low_time: Duration::ZERO,
            restore_time: Duration::ZERO,
        }
    }

    /// Another restore cap (tests).
    pub fn with_restore_cap(mut self, cap: Duration) -> Self {
        self.restore_cap = cap;
        self
    }

    pub fn ended(&self) -> bool {
        self.phase == Phase::Ended
    }

    /// L was written and R not yet (the low phase).
    pub fn in_low(&self) -> bool {
        matches!(self.phase, Phase::Low { .. })
    }

    /// The low or restore phase (the process is held).
    pub fn active(&self) -> bool {
        matches!(self.phase, Phase::Low { .. } | Phase::Restore { .. })
    }

    pub fn on_forget(&mut self, now: Instant) {
        if let Phase::Low { .. } = self.phase {
            self.forgets += 1;
            self.last_forget = Some(now);
        }
    }

    pub fn on_chunk(&mut self, now: Instant) {
        self.last_chunk = Some(now);
    }

    pub fn on_add_entity(&mut self, now: Instant) {
        self.last_add = Some(now);
    }

    pub fn on_chunk_radius(&mut self, r: u32) {
        if matches!(self.phase, Phase::Low { .. } | Phase::Restore { .. }) {
            self.radius_seen = Some(r);
        }
    }

    /// The refresh ends at once (a world change, a transfer, the attach's
    /// end): the proxy's guard writes R if L is out.
    pub fn stop(&mut self, now: Instant) {
        self.close(now);
        self.phase = Phase::Ended;
    }

    fn close(&mut self, now: Instant) {
        match self.phase {
            Phase::Low { l_at } => self.low_time = now.duration_since(l_at),
            Phase::Restore { r_at } => self.restore_time = now.duration_since(r_at),
            _ => {}
        }
    }

    /// One run: what to do now.
    pub fn poll(&mut self, now: Instant, view: View) -> Vec<Act> {
        let mut out = Vec::new();
        match self.phase {
            Phase::Delay { until } => {
                if now >= until {
                    self.phase = Phase::Low { l_at: now };
                    out.push(Act::WriteL);
                }
            }
            Phase::Low { l_at } => {
                let since = now.duration_since(l_at);
                if self.forgets == 0 && since >= self.window {
                    self.close(now);
                    self.phase = Phase::Ended;
                    out.push(Act::WriteR);
                    out.push(Act::End(Outcome::Ignored));
                    return out;
                }
                let quiet = self
                    .last_forget
                    .is_some_and(|f| now.duration_since(f) >= LOW_QUIET);
                // the randomized floor holds on both branches: the count rule
                // ends the phase early only for a server slower than the
                // floor
                let done = self.forgets > 0
                    && since >= self.floor
                    && (quiet || view.loaded <= low_count(self.r_low));
                let cap = since >= low_cap(self.window);
                if done || cap {
                    self.partial = !done;
                    self.close(now);
                    self.phase = Phase::Restore { r_at: now };
                    out.push(Act::WriteR);
                }
            }
            Phase::Restore { r_at } => {
                let since = now.duration_since(r_at);
                let quiet = |t: Option<Instant>, d: Duration| {
                    now.duration_since(t.unwrap_or(r_at).max(r_at)) >= d
                };
                let radius_ok = self.radius_seen.is_none_or(|r| r == self.radius_before);
                if view.start_chunks_back
                    && quiet(self.last_chunk, RESTORE_QUIET)
                    && quiet(self.last_add, PAIRING_WINDOW)
                    && radius_ok
                {
                    self.close(now);
                    self.phase = Phase::Ended;
                    out.push(Act::End(if self.partial {
                        Outcome::Partial
                    } else {
                        Outcome::Done
                    }));
                } else if since >= self.restore_cap {
                    self.close(now);
                    self.phase = Phase::Ended;
                    out.push(Act::End(Outcome::Incomplete));
                }
            }
            Phase::Ended => {}
        }
        out
    }
}

/// The bot connection's state when R is to be written.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Conn {
    Login,
    Configuration,
    Play,
    /// The session ended.
    Ended,
}

/// What the guard asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuardAct {
    None,
    /// R once more (10 s without confirmation).
    ResendR,
    /// `refresh_restore_unconfirmed` (20 s).
    Alert,
}

/// The bot's chunk radius and its `SetChunkCacheRadius` before L: what the
/// restore check and a re-attach use while Paper's answer to L (radius 3,
/// one tick after L) is the live one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PreL {
    /// r_srv (the radius capped by the bot's own view distance + 1).
    pub r_srv: u32,
    /// The latest `SetChunkCacheRadius` (else the login's).
    pub radius: u32,
}

/// The restore guard: `l_outstanding` from L until R is written in
/// the bot connection's current state, and the restore check after it. It
/// belongs to the bot app, not to the attach: it outlives a detach.
#[derive(Clone, Debug, Default)]
pub struct Guard {
    l_outstanding: bool,
    /// The radius before L, held from L until the check ends.
    pre: Option<PreL>,
    check: Option<Check>,
}

#[derive(Clone, Copy, Debug)]
struct Check {
    r_at: Instant,
    resent: bool,
}

impl Guard {
    /// L was written; `pre` is the bot's radius before it.
    pub fn wrote_l(&mut self, pre: PreL) {
        self.l_outstanding = true;
        self.pre = Some(pre);
        // a check still armed from the previous R is over: this L's own R
        // arms a fresh one (no resend in the middle of the new low phase, no
        // false alert)
        self.check = None;
    }

    /// L is out and R not written yet.
    pub fn l_outstanding(&self) -> bool {
        self.l_outstanding
    }

    /// The restore check is armed (the proxy must keep polling it).
    pub fn armed(&self) -> bool {
        self.check.is_some()
    }

    /// The radius before L while the guard holds one (L out, or the check
    /// armed): Paper's live radius may still be L's.
    pub fn pre_l(&self) -> Option<PreL> {
        (self.l_outstanding || self.check.is_some())
            .then_some(self.pre)
            .flatten()
    }

    /// Whether R must be written now, and in which state's packet: `Some`
    /// for play or configuration, `None` with no L out or in login or after
    /// the session ended (the session's next login sends the component's real
    /// value). Changes nothing: [`Self::wrote_r`] follows the write.
    pub fn r_due(&self, conn: Conn) -> Option<Conn> {
        (self.l_outstanding && matches!(conn, Conn::Play | Conn::Configuration)).then_some(conn)
    }

    /// R went out in `conn` (or there was nothing to write in login or after
    /// the session): L is no longer out; the check is armed in play or
    /// configuration. Called after the write returns, so a write that panics
    /// leaves L out for the next way out.
    pub fn wrote_r(&mut self, conn: Conn, now: Instant) {
        if !self.l_outstanding {
            return;
        }
        self.l_outstanding = false;
        match conn {
            Conn::Play | Conn::Configuration => {
                self.check = Some(Check {
                    r_at: now,
                    resent: false,
                })
            }
            Conn::Login | Conn::Ended => {
                self.check = None;
                self.pre = None;
            }
        }
    }

    /// The restore check, each run while armed: confirmed when the loaded
    /// count is over [`low_count`], skipped when L and R give the same
    /// chunks by the radius before L (never Paper's live answer to L); R once
    /// more at the resend time; the alert at the alert time, then disarmed
    /// (the proxy never waits on it).
    pub fn poll(&mut self, now: Instant, loaded: usize, r_low: u32, times: &Times) -> GuardAct {
        let Some(c) = &mut self.check else {
            return GuardAct::None;
        };
        let r_srv = self.pre.map_or(u32::MAX, |p| p.r_srv);
        if is_minimal(r_srv, r_low) || loaded > low_count(r_low) {
            self.check = None;
            self.pre = None;
            return GuardAct::None;
        }
        let since = now.duration_since(c.r_at);
        if since >= times.alert_after {
            self.check = None;
            self.pre = None;
            return GuardAct::Alert;
        }
        if since >= times.resend_after && !c.resent {
            c.resent = true;
            return GuardAct::ResendR;
        }
        GuardAct::None
    }

    /// The session ended: nothing more to write or check in it.
    pub fn session_ended(&mut self) {
        self.l_outstanding = false;
        self.check = None;
        self.pre = None;
    }
}

/// One refresh at a time per process. Held by a
/// [`BusyToken`] for the low and restore phases; its drop frees it, so a
/// panic or a dropped attach can't keep the process held.
#[derive(Debug, Default)]
pub struct ProcessRefresh {
    busy: AtomicBool,
    /// Per server (address and backend brand): ignores in a row and when the
    /// last came.
    ignores: Mutex<HashMap<String, (u32, Instant)>>,
}

/// The process's refresh slot, held.
#[derive(Debug)]
pub struct BusyToken<'a> {
    owner: &'a ProcessRefresh,
}

impl Drop for BusyToken<'_> {
    fn drop(&mut self) {
        self.owner.busy.store(false, Ordering::Release);
    }
}

/// An owned [`BusyToken`] (the attach holds it across runs).
#[derive(Debug)]
pub struct OwnedBusy {
    owner: std::sync::Arc<ProcessRefresh>,
}

impl Drop for OwnedBusy {
    fn drop(&mut self) {
        self.owner.busy.store(false, Ordering::Release);
    }
}

impl ProcessRefresh {
    /// Take the process's refresh slot, if free.
    pub fn try_hold(&self) -> Option<BusyToken<'_>> {
        self.busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| BusyToken { owner: self })
    }

    /// [`Self::try_hold`] for an owner that keeps it across runs.
    pub fn try_hold_owned(self: &std::sync::Arc<Self>) -> Option<OwnedBusy> {
        self.busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| OwnedBusy {
                owner: self.clone(),
            })
    }

    pub fn busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    /// Whether `server` ignored two refreshes in a row within the hour.
    pub fn ignored_recently(&self, server: &str, now: Instant) -> bool {
        self.ignores
            .lock()
            .get(server)
            .is_some_and(|(n, at)| *n >= 2 && now.saturating_duration_since(*at) < IGNORED_MEMORY)
    }

    /// A refresh of `server` ended: an ignore counts toward the memory, a
    /// lowering (done, partial, incomplete) clears it; skips change nothing.
    pub fn record(&self, server: &str, outcome: Outcome, now: Instant) {
        let mut m = self.ignores.lock();
        match outcome {
            Outcome::Ignored => {
                let e = m.entry(server.to_owned()).or_insert((0, now));
                if now.saturating_duration_since(e.1) >= IGNORED_MEMORY {
                    e.0 = 0;
                }
                e.0 += 1;
                e.1 = now;
            }
            Outcome::Done | Outcome::Partial | Outcome::Incomplete => {
                m.remove(server);
            }
            Outcome::Skipped(_) | Outcome::Aborted => {}
        }
        // bounded: entries past the memory go
        m.retain(|_, (_, at)| now.saturating_duration_since(*at) < IGNORED_MEMORY);
    }
}

/// A bot's refreshes (the account's port keeps it across its apps): when
/// each sent L, for the rate limits.
#[derive(Clone, Debug, Default)]
pub struct History {
    l_times: VecDeque<Instant>,
}

impl History {
    /// The rate limits: the last refresh at least
    /// `min_interval` ago, and fewer than `max_per_10min` in the last 10 min.
    pub fn allows(&self, now: Instant, min_interval: Duration, max_per_10min: u32) -> bool {
        if self
            .l_times
            .back()
            .is_some_and(|t| now.saturating_duration_since(*t) < min_interval)
        {
            return false;
        }
        let recent = self
            .l_times
            .iter()
            .filter(|t| now.saturating_duration_since(**t) < RATE_WINDOW)
            .count();
        recent < max_per_10min as usize
    }

    pub fn wrote_l(&mut self, now: Instant) {
        while self
            .l_times
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= RATE_WINDOW)
        {
            self.l_times.pop_front();
        }
        self.l_times.push_back(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    fn view(loaded: usize, start_chunks_back: bool) -> View {
        View {
            loaded,
            start_chunks_back,
        }
    }

    /// A refresh started at `t0` with no start delay and a 1.2 s floor.
    fn started(t0: Instant, window: Duration) -> Refresh {
        Refresh::new(t0, 2, 8, Duration::ZERO, 1200 * MS, window)
    }

    #[test]
    fn the_rig_constants() {
        assert_eq!(low_count(2), 81);
        assert_eq!(low_cap(IGNORE_WINDOW), LOW_CAP);
        assert_eq!(low_cap(IGNORE_WINDOW_MAX), Duration::from_secs(7));
    }

    /// The done path: L, forgets, the floor and the quiet time, R, the start
    /// chunks back and the frames quiet: `Done`.
    #[test]
    fn the_done_path() {
        let t0 = Instant::now();
        let mut r = started(t0, IGNORE_WINDOW);
        assert_eq!(r.poll(t0, view(329, true)), [Act::WriteL]);
        assert!(r.in_low());
        r.on_forget(t0 + 35 * MS);
        r.on_forget(t0 + 36 * MS);
        // the floor not passed yet (count still over 81: Paper's burst came
        // but the bot's count is checked separately)
        assert!(r.poll(t0 + 500 * MS, view(200, true)).is_empty());
        assert_eq!(r.poll(t0 + 1200 * MS, view(200, true)), [Act::WriteR]);
        assert!(r.active() && !r.in_low());
        // the restore: chunks come, then the start chunks are back
        r.on_chunk(t0 + 1300 * MS);
        assert!(r.poll(t0 + 1400 * MS, view(150, false)).is_empty());
        r.on_chunk(t0 + 4500 * MS);
        r.on_add_entity(t0 + 4500 * MS);
        assert!(
            r.poll(t0 + 4600 * MS, view(329, true)).is_empty(),
            "not quiet yet"
        );
        assert_eq!(
            r.poll(t0 + 4750 * MS, view(329, true)),
            [Act::End(Outcome::Done)]
        );
        assert!(r.ended());
        assert_eq!(r.low_time, 1200 * MS);
        assert_eq!(r.restore_time, 3550 * MS);
    }

    /// The low phase is also done by the count (at most 81 on a Paper 1.21.4
    /// server), once a forget came, but never before the randomized floor (L
    /// and R a tick apart are not what a player's client does). Forgets that
    /// keep coming don't hold it past the floor either.
    #[test]
    fn the_low_phase_ends_on_the_count_after_the_floor() {
        let t0 = Instant::now();
        let mut r = started(t0, IGNORE_WINDOW);
        r.poll(t0, view(329, true));
        assert!(
            r.poll(t0 + 100 * MS, view(81, true)).is_empty(),
            "no forget yet"
        );
        r.on_forget(t0 + 100 * MS);
        assert!(
            r.poll(t0 + 110 * MS, view(81, true)).is_empty(),
            "the count alone, before the floor"
        );
        r.on_forget(t0 + 1150 * MS);
        assert!(r.poll(t0 + 1199 * MS, view(81, true)).is_empty());
        assert_eq!(
            r.poll(t0 + 1200 * MS, view(81, true)),
            [Act::WriteR],
            "the count at the floor, not quiet"
        );
    }

    /// Ignored: no forget within the window, R at once, `Ignored`; the window
    /// scales with a measured TPS of 10 (4 s).
    #[test]
    fn ignored_with_the_window_scaled_by_tps() {
        let t0 = Instant::now();
        let mut clock = TpsClock::default();
        for i in 0..11u32 {
            // 10 ticks per second
            clock.set_time(t0 + Duration::from_secs(u64::from(i)), u64::from(i) * 10);
        }
        let now = t0 + Duration::from_secs(10);
        let w = clock.ignore_window(now);
        assert!((w.as_secs_f64() - 4.0).abs() < 0.01, "{w:?}");
        let mut r = started(now, w);
        r.poll(now, view(329, true));
        assert!(r.poll(now + 3900 * MS, view(329, true)).is_empty());
        assert_eq!(
            r.poll(now + 4000 * MS, view(329, true)),
            [Act::WriteR, Act::End(Outcome::Ignored)]
        );
        // no SetTime in the last 10 s: the 6 s maximum
        assert_eq!(
            clock.ignore_window(now + Duration::from_secs(30)),
            IGNORE_WINDOW_MAX
        );
        assert_eq!(TpsClock::default().ignore_window(now), IGNORE_WINDOW_MAX);
        // at 20 TPS (or a jittery 21): 2 s
        let mut c = TpsClock::default();
        for i in 0..6u32 {
            c.set_time(t0 + Duration::from_secs(u64::from(i)), u64::from(i) * 21);
        }
        assert_eq!(c.ignore_window(t0 + Duration::from_secs(5)), IGNORE_WINDOW);
    }

    /// The server is remembered for an hour only after two ignores in a row;
    /// a lowering in between resets it.
    #[test]
    fn two_ignores_in_a_row_are_remembered_for_an_hour() {
        let p = ProcessRefresh::default();
        let t0 = Instant::now();
        let s = "10.0.0.1:25565 Paper";
        p.record(s, Outcome::Ignored, t0);
        assert!(!p.ignored_recently(s, t0), "one ignore is not remembered");
        p.record(s, Outcome::Done, t0);
        p.record(s, Outcome::Ignored, t0);
        assert!(!p.ignored_recently(s, t0), "a done in between");
        p.record(s, Outcome::Skipped(Skip::Rate), t0);
        p.record(s, Outcome::Ignored, t0 + Duration::from_secs(1));
        assert!(
            p.ignored_recently(s, t0 + Duration::from_secs(2)),
            "two in a row"
        );
        assert!(!p.ignored_recently("other", t0), "per server");
        assert!(
            !p.ignored_recently(s, t0 + Duration::from_secs(3602)),
            "an hour later"
        );
    }

    /// The low cap at 3 s gives a partial lowering; the restore cap at 10 s
    /// gives `Incomplete`.
    #[test]
    fn the_low_cap_and_the_restore_cap() {
        let t0 = Instant::now();
        let mut r = started(t0, IGNORE_WINDOW);
        r.poll(t0, view(329, true));
        // forgets keep coming (never quiet), the count stays high
        for i in 0..30u64 {
            r.on_forget(t0 + Duration::from_millis(100 * i));
            assert!(
                r.poll(t0 + Duration::from_millis(100 * i), view(300, true))
                    .is_empty()
            );
        }
        assert_eq!(r.poll(t0 + 3000 * MS, view(300, true)), [Act::WriteR]);
        assert_eq!(r.low_time, 3000 * MS);
        // the start chunks never come back
        assert!(r.poll(t0 + 12_900 * MS, view(150, false)).is_empty());
        assert_eq!(
            r.poll(t0 + 13_000 * MS, view(150, false)),
            [Act::End(Outcome::Incomplete)]
        );
        // the same partial lowering restored in time: Partial
        let mut r = started(t0, IGNORE_WINDOW);
        r.poll(t0, view(329, true));
        r.on_forget(t0 + 2990 * MS);
        r.poll(t0 + 3000 * MS, view(300, true));
        assert_eq!(
            r.poll(t0 + 4000 * MS, view(329, true)),
            [Act::End(Outcome::Partial)]
        );
    }

    /// The restore waits for Paper's restoring `SetChunkCacheRadius` once a
    /// radius frame came during the refresh.
    #[test]
    fn the_restore_waits_for_the_radius_to_come_back() {
        let t0 = Instant::now();
        let mut r = started(t0, IGNORE_WINDOW);
        r.poll(t0, view(329, true));
        r.on_chunk_radius(3);
        r.on_forget(t0 + 35 * MS);
        r.poll(t0 + 1300 * MS, view(81, true));
        assert!(
            r.poll(t0 + 2000 * MS, view(329, true)).is_empty(),
            "radius still 3"
        );
        r.on_chunk_radius(8);
        assert_eq!(
            r.poll(t0 + 2100 * MS, view(329, true)),
            [Act::End(Outcome::Done)]
        );
    }

    /// The random delays' bounds: the start at most 500 ms, the floor in
    /// 1.0 to 1.5 s, whatever the draw.
    #[test]
    fn the_random_delays_are_bounded() {
        let t0 = Instant::now();
        let mut r = Refresh::new(
            t0,
            2,
            8,
            Duration::from_secs(9),
            Duration::from_secs(9),
            IGNORE_WINDOW,
        );
        assert!(r.poll(t0 + 499 * MS, view(329, true)).is_empty());
        assert_eq!(r.poll(t0 + 500 * MS, view(329, true)), [Act::WriteL]);
        r.on_forget(t0 + 600 * MS);
        assert!(
            r.poll(t0 + 1999 * MS, view(300, true)).is_empty(),
            "floor clamped to 1.5 s"
        );
        assert_eq!(r.poll(t0 + 2000 * MS, view(300, true)), [Act::WriteR]);
        let mut r = Refresh::new(t0, 2, 8, Duration::ZERO, Duration::ZERO, IGNORE_WINDOW);
        r.poll(t0, view(329, true));
        r.on_forget(t0);
        assert!(
            r.poll(t0 + 999 * MS, view(300, true)).is_empty(),
            "floor at least 1 s"
        );
        assert_eq!(r.poll(t0 + 1000 * MS, view(300, true)), [Act::WriteR]);
    }

    /// Each skip reason, in the checked order; `minimal` against the
    /// server's radius with Paper's extra ring (r_srv 3, L 2).
    #[test]
    fn skip_reasons_in_order() {
        let go = Facts {
            r_srv: 8,
            r_low: 2,
            rate_ok: true,
            ..Facts::default()
        };
        assert_eq!(skip_reason(&go), None);
        assert_eq!(
            skip_reason(&Facts { r_srv: 3, ..go }),
            Some(Skip::Minimal),
            "r_srv 3 at L 2"
        );
        assert_eq!(skip_reason(&Facts { r_srv: 4, ..go }), None);
        assert_eq!(skip_reason(&Facts { off: true, ..go }), Some(Skip::Off));
        assert_eq!(skip_reason(&Facts { queue: true, ..go }), Some(Skip::Queue));
        assert_eq!(
            skip_reason(&Facts {
                ignored_recently: true,
                ..go
            }),
            Some(Skip::IgnoredRecently)
        );
        assert_eq!(
            skip_reason(&Facts {
                rate_ok: false,
                ..go
            }),
            Some(Skip::Rate)
        );
        let all = Facts {
            world_changed: true,
            off: true,
            r_srv: 1,
            queue: true,
            ignored_recently: true,
            rate_ok: false,
            ..go
        };
        assert_eq!(skip_reason(&all), Some(Skip::FreshJoin));
        assert_eq!(
            skip_reason(&Facts {
                world_changed: false,
                ..all
            }),
            Some(Skip::Off)
        );
    }

    /// The rate limits: 60 s apart, at most 3 in 10 min.
    #[test]
    fn rate_limits() {
        let t0 = Instant::now();
        let mut h = History::default();
        let (min, max) = (Duration::from_secs(60), 3);
        assert!(h.allows(t0, min, max));
        h.wrote_l(t0);
        assert!(!h.allows(t0 + Duration::from_secs(59), min, max));
        assert!(h.allows(t0 + Duration::from_secs(60), min, max));
        h.wrote_l(t0 + Duration::from_secs(60));
        h.wrote_l(t0 + Duration::from_secs(120));
        assert!(
            !h.allows(t0 + Duration::from_secs(300), min, max),
            "3 in 10 min"
        );
        assert!(
            h.allows(t0 + Duration::from_secs(600), min, max),
            "the first left the window"
        );
        // min interval 0, a high max: every attach refreshes
        assert!(h.allows(t0 + Duration::from_secs(121), Duration::ZERO, 100));
    }

    /// One refresh per process; the slot is freed by the token's drop.
    #[test]
    fn one_refresh_per_process() {
        let p = std::sync::Arc::new(ProcessRefresh::default());
        let a = p.try_hold_owned().expect("free");
        assert!(p.try_hold().is_none() && p.try_hold_owned().is_none());
        assert!(p.busy());
        drop(a);
        assert!(!p.busy());
        let b = p.try_hold();
        assert!(b.is_some());
        drop(b);
        assert!(!p.busy());
    }

    /// Every way out writes R exactly once, in the bot connection's state:
    /// game state in play, configuration state after a
    /// `StartConfiguration`, nothing in login or after the session ended.
    #[test]
    fn the_guard_writes_r_once_in_the_current_state() {
        let t0 = Instant::now();
        let pre = PreL {
            r_srv: 8,
            radius: 8,
        };
        for (conn, want) in [
            (Conn::Play, Some(Conn::Play)),
            (Conn::Configuration, Some(Conn::Configuration)),
            (Conn::Login, None),
            (Conn::Ended, None),
        ] {
            let mut g = Guard::default();
            assert_eq!(g.r_due(conn), None, "nothing before L");
            g.wrote_l(pre);
            assert!(g.l_outstanding());
            assert_eq!(g.pre_l(), Some(pre));
            assert_eq!(g.r_due(conn), want, "{conn:?}");
            // a write that panicked leaves L out: nothing changed yet
            assert!(g.l_outstanding());
            g.wrote_r(conn, t0);
            assert_eq!(g.r_due(conn), None, "once");
            assert!(!g.l_outstanding());
            assert_eq!(g.armed(), want.is_some(), "{conn:?}");
            assert_eq!(
                g.pre_l().is_some(),
                want.is_some(),
                "the pre-L radius held while armed"
            );
        }
    }

    /// The restore check: R once more at 10 s, the alert at 20 s, confirmed
    /// by a loaded count over 81, skipped when L and R are the same by the
    /// radius before L.
    #[test]
    fn the_restore_check_resends_then_alerts() {
        let t0 = Instant::now();
        let t = Times::default();
        let s = Duration::from_secs(1);
        let armed = |r_srv: u32| {
            let mut g = Guard::default();
            g.wrote_l(PreL {
                r_srv,
                radius: r_srv,
            });
            g.wrote_r(Conn::Play, t0);
            g
        };
        let mut g = armed(8);
        assert_eq!(g.poll(t0 + 9 * s, 81, 2, &t), GuardAct::None);
        assert_eq!(g.poll(t0 + 10 * s, 81, 2, &t), GuardAct::ResendR);
        assert_eq!(g.poll(t0 + 11 * s, 81, 2, &t), GuardAct::None, "once");
        assert_eq!(g.poll(t0 + 20 * s, 81, 2, &t), GuardAct::Alert);
        assert!(!g.armed(), "the proxy never waits on it");
        assert_eq!(g.pre_l(), None);
        assert_eq!(g.poll(t0 + 30 * s, 81, 2, &t), GuardAct::None);
        // confirmed
        let mut g = armed(8);
        assert_eq!(g.poll(t0 + s, 82, 2, &t), GuardAct::None);
        assert!(!g.armed());
        // L and R the same (r_srv 3 at L 2, before L): skipped
        let mut g = armed(3);
        g.poll(t0, 10, 2, &t);
        assert!(!g.armed());
    }

    /// Paper answers L with radius 3; the check decides by
    /// the radius before L (8), so it stays armed and resends.
    #[test]
    fn the_restore_check_ignores_papers_low_radius() {
        let t0 = Instant::now();
        let t = Times::default();
        let mut g = Guard::default();
        g.wrote_l(PreL {
            r_srv: 8,
            radius: 8,
        });
        g.wrote_r(Conn::Play, t0);
        // whatever the live radius is now, the poll doesn't see it
        assert_eq!(
            g.poll(t0 + Duration::from_millis(50), 49, 2, &t),
            GuardAct::None
        );
        assert!(g.armed());
        assert_eq!(
            g.poll(t0 + Duration::from_secs(10), 49, 2, &t),
            GuardAct::ResendR
        );
    }

    /// A re-attach's L within 20 s of the previous R (a low
    /// `refresh_min_interval`) disarms the old check: no resend in the middle
    /// of the new low phase, no false alert, and the remembered radius stays
    /// (the new R arms a fresh check).
    #[test]
    fn a_new_l_disarms_the_previous_check() {
        let t0 = Instant::now();
        let t = Times::default();
        let pre = PreL {
            r_srv: 8,
            radius: 8,
        };
        let mut g = Guard::default();
        g.wrote_l(pre);
        g.wrote_r(Conn::Play, t0);
        assert!(g.armed());
        // the re-attach: attach start read the held radius, then its L at 5 s
        assert_eq!(g.pre_l(), Some(pre));
        g.wrote_l(pre);
        assert!(!g.armed(), "the old check is off");
        for s in [10, 20, 25] {
            assert_eq!(
                g.poll(t0 + Duration::from_secs(s), 49, 2, &t),
                GuardAct::None,
                "at {s} s"
            );
        }
        assert_eq!(
            g.pre_l(),
            Some(pre),
            "the remembered radius kept while L is out"
        );
        // the new R arms a fresh check, timed from it
        g.wrote_r(Conn::Play, t0 + Duration::from_secs(27));
        assert_eq!(
            g.poll(t0 + Duration::from_secs(36), 49, 2, &t),
            GuardAct::None
        );
        assert_eq!(
            g.poll(t0 + Duration::from_secs(37), 49, 2, &t),
            GuardAct::ResendR
        );
    }

    /// After a transfer in the low phase, R goes in configuration state and
    /// the restore check stays armed for the new backend: the empty world of
    /// the configuration phase doesn't confirm it, the new world's chunks do.
    #[test]
    fn the_restore_check_stays_armed_through_a_transfer() {
        let t0 = Instant::now();
        let t = Times::default();
        let mut r = started(t0, IGNORE_WINDOW);
        let mut g = Guard::default();
        assert_eq!(r.poll(t0, view(329, true)), [Act::WriteL]);
        g.wrote_l(PreL {
            r_srv: 8,
            radius: 8,
        });
        // StartConfiguration in the low phase
        r.stop(t0 + 100 * MS);
        assert_eq!(g.r_due(Conn::Configuration), Some(Conn::Configuration));
        g.wrote_r(Conn::Configuration, t0 + 100 * MS);
        assert!(g.armed());
        assert_eq!(
            g.poll(t0 + Duration::from_secs(2), 0, 2, &t),
            GuardAct::None
        );
        assert!(g.armed(), "no world yet");
        assert_eq!(
            g.poll(t0 + Duration::from_secs(4), 329, 2, &t),
            GuardAct::None
        );
        assert!(!g.armed(), "the new backend's chunks confirm R");
    }

    #[test]
    fn notices_and_records() {
        assert_eq!(Outcome::Done.notice(), None);
        assert!(
            Outcome::Skipped(Skip::Rate)
                .notice()
                .unwrap()
                .starts_with("[proxy] world refresh skipped (rate): ")
        );
        assert!(
            Outcome::Incomplete
                .notice()
                .unwrap()
                .starts_with("[proxy] world refresh incomplete: ")
        );
        assert_eq!(Outcome::Skipped(Skip::Busy).record(), "Skipped(busy)");
        assert_eq!(Outcome::Partial.record(), "Incomplete");
    }
}
