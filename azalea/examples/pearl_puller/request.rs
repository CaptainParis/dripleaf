//! Parsing and authorising pull requests, and the job queue.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};

use azalea::BlockPos;
use parking_lot::Mutex;
use uuid::Uuid;

use crate::{
    chat::{Commands, Word},
    registry::Registry,
};

#[derive(Debug, PartialEq)]
pub enum Command {
    /// `pull [label]`
    Pull(Option<String>),
    /// `label <name>`: name your newest chamber.
    Label(String),
    /// `forget [label]`: drop one of your chambers (e.g. a stale one).
    Forget(Option<String>),
}

pub fn parse(content: &str, words_for: &Commands) -> Option<Command> {
    let mut words = content.split_whitespace();
    let cmd = words_for.word(words.next()?)?;
    let arg = words.next().map(str::to_owned);
    if words.next().is_some() {
        return None;
    }
    match cmd {
        Word::Pull => Some(Command::Pull(arg)),
        Word::Label => arg.map(Command::Label),
        Word::Forget => Some(Command::Forget(arg)),
    }
}

/// An empty whitelist lets everyone pull their own chambers; otherwise only
/// the listed players may use the bot at all.
pub fn whitelisted(whitelist: &HashSet<Uuid>, sender: Uuid) -> bool {
    whitelist.is_empty() || whitelist.contains(&sender)
}

#[derive(Debug, PartialEq)]
pub enum Deny {
    Cooldown(u64),
    AlreadyQueued,
    QueueFull,
    /// Too many armed pulls waiting (each can hold the bot 2 minutes).
    TooManyArmed,
    /// A hold was extended less than [`HOLD_EXTEND_GAP`] ago.
    TooSoon,
    /// A hold can't be kept past [`HOLD_LIMIT`] after it was made.
    HoldLimit,
}

impl fmt::Display for Deny {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Deny::Cooldown(s) => write!(f, "wait {s}s"),
            Deny::AlreadyQueued => write!(f, "already queued"),
            Deny::QueueFull => write!(f, "queue full, try later"),
            Deny::TooManyArmed => write!(f, "too many holds waiting, try later"),
            Deny::TooSoon => write!(f, "too soon"),
            Deny::HoldLimit => write!(f, "hold limit"),
        }
    }
}

/// Why a pull request (whisper or API) wasn't queued.
#[derive(Debug, PartialEq)]
pub enum Refusal {
    NotOnline,
    /// The player has no chamber here at all.
    NoChamber,
    /// They have chambers, but none by the label they asked for.
    UnknownChamber,
    Denied(Deny),
    /// A person is attached to the bot: no pulls until they detach.
    Busy,
}

impl Refusal {
    /// The HTTP status the API answers with.
    pub fn status(&self) -> u16 {
        match self {
            Refusal::NotOnline | Refusal::Denied(Deny::AlreadyQueued | Deny::HoldLimit) => 409,
            Refusal::NoChamber | Refusal::UnknownChamber => 404,
            Refusal::Denied(Deny::Cooldown(_) | Deny::TooSoon) => 429,
            Refusal::Denied(Deny::QueueFull | Deny::TooManyArmed) | Refusal::Busy => 503,
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Refusal::NotOnline => write!(f, "you must be online"),
            Refusal::NoChamber => write!(f, "you own no pearl here"),
            Refusal::UnknownChamber => write!(f, "no chamber of yours by that name"),
            Refusal::Denied(deny) => deny.fmt(f),
            Refusal::Busy => write!(f, "busy"),
        }
    }
}

/// Queue a pull of `player`'s chamber (the one `pull [label]` picks). The
/// one path for whispers and the API. Returns the queue position.
/// Pull requests made while a person is attached to the bot are refused.
pub fn not_attached(attach_active: bool) -> Result<(), Refusal> {
    if attach_active {
        Err(Refusal::Busy)
    } else {
        Ok(())
    }
}

pub fn request_pull(
    registry: &Registry,
    queue: &mut Queue,
    (player, name): (Uuid, String),
    label: Option<&str>,
    from: BlockPos,
    now: Instant,
    hold: Option<Arc<Hold>>,
) -> Result<usize, Refusal> {
    let c = registry
        .choose_to_pull(player, label, from)
        .ok_or_else(|| {
            if registry.chambers.iter().any(|c| c.owner == player) {
                Refusal::UnknownChamber
            } else {
                Refusal::NoChamber
            }
        })?;
    let job = Job {
        player: name,
        uuid: player,
        trapdoor: c.trapdoor,
        pearl_uuid: c.pearl_uuid,
        label: c.label.clone(),
        hold,
    };
    queue.push(job, now).map_err(Refusal::Denied)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    pub player: String,
    pub uuid: Uuid,
    pub trapdoor: BlockPos,
    pub pearl_uuid: Uuid,
    pub label: Option<String>,
    /// An armed pull or a standby: it may start with the owner offline and
    /// holds at the chamber until it fires, runs out or is cancelled.
    pub hold: Option<Arc<Hold>>,
}

/// How long one extension of a hold may be apart from the last.
pub const HOLD_EXTEND_GAP: Duration = Duration::from_secs(10);
/// No hold is kept longer than this after it was made, extensions included.
pub const HOLD_LIMIT: Duration = Duration::from_secs(15 * 60);

/// An armed pull's or a standby's shared state: the queue, the running job
/// and the API all hold it, so the API can extend, fire or cancel a job
/// that is queued or already running.
#[derive(Debug)]
pub struct Hold(Mutex<HoldState>);

#[derive(Clone, Copy, Debug)]
pub struct HoldState {
    pub created: Instant,
    /// The hold runs out at this moment (wall clock).
    pub until: Instant,
    pub last_extended: Option<Instant>,
    /// A standby: hold even while the owner is online, until it is fired.
    /// Turns false (an armed pull) once the owner is seen offline.
    pub standby: bool,
    /// The owner asked to pull now.
    pub fire: bool,
    pub cancelled: bool,
    /// The first click is under way: no more cancelling or extending.
    pub clicking: bool,
}

/// Holds are only ever compared by identity (a job's equality in tests).
impl PartialEq for Hold {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Hold {
    pub fn new(now: Instant, window: Duration, standby: bool) -> Arc<Self> {
        Arc::new(Self(Mutex::new(HoldState {
            created: now,
            until: now + window,
            last_extended: None,
            standby,
            fire: false,
            cancelled: false,
            clicking: false,
        })))
    }

    pub fn get(&self) -> HoldState {
        *self.0.lock()
    }

    fn open(h: &HoldState) -> bool {
        !h.cancelled && !h.clicking
    }

    /// Run out `window` from `now` instead. At most once per
    /// [`HOLD_EXTEND_GAP`], never past [`HOLD_LIMIT`] after it was made.
    pub fn extend(&self, now: Instant, window: Duration) -> Result<(), Deny> {
        let mut h = self.0.lock();
        if !Self::open(&h) {
            return Err(Deny::AlreadyQueued);
        }
        if h.last_extended.is_some_and(|t| now < t + HOLD_EXTEND_GAP) {
            return Err(Deny::TooSoon);
        }
        if now + window > h.created + HOLD_LIMIT {
            return Err(Deny::HoldLimit);
        }
        h.until = now + window;
        h.last_extended = Some(now);
        Ok(())
    }

    /// Pull as soon as the owner and their pearl are there. False if the
    /// job is clicking or cancelled already.
    pub fn fire(&self) -> bool {
        let mut h = self.0.lock();
        let open = Self::open(&h);
        h.fire |= open;
        open
    }

    /// False if the first click started already (or it was cancelled).
    pub fn cancel(&self) -> bool {
        let mut h = self.0.lock();
        let open = Self::open(&h);
        h.cancelled |= open;
        open
    }

    /// The job is about to click: false if it was cancelled first.
    pub fn start_clicking(&self) -> bool {
        let mut h = self.0.lock();
        h.clicking = !h.cancelled;
        h.clicking
    }

    /// The owner went offline during a standby: it is an armed pull now.
    pub fn to_arm(&self) {
        self.0.lock().standby = false;
    }
}

/// Past this many tracked players, entries whose cooldown is over are
/// dropped (they no longer change any answer).
const PRUNE_AT: usize = 1024;

/// Whole seconds left of `d`, rounded up.
fn secs_left(d: Duration) -> u64 {
    u64::try_from(d.as_millis().div_ceil(1000)).unwrap_or(u64::MAX)
}

/// FIFO queue with a cap and a per-player cooldown, in wall-clock time (it
/// runs on while the bot is offline).
#[derive(Default)]
pub struct Queue {
    jobs: VecDeque<Job>,
    last_request: HashMap<Uuid, Instant>,
    cap: usize,
    cooldown: Duration,
}

impl Queue {
    pub fn new(cap: usize, cooldown: Duration) -> Self {
        Self {
            jobs: VecDeque::new(),
            last_request: HashMap::new(),
            cap,
            cooldown,
        }
    }

    /// Queue a job. Returns its 1-based position.
    pub fn push(&mut self, job: Job, now: Instant) -> Result<usize, Deny> {
        if self.jobs.iter().any(|j| j.uuid == job.uuid) {
            return Err(Deny::AlreadyQueued);
        }
        if let Some(&last) = self.last_request.get(&job.uuid) {
            let ready_at = last + self.cooldown;
            if now < ready_at {
                return Err(Deny::Cooldown(secs_left(ready_at - now)));
            }
        }
        if self.jobs.len() >= self.cap {
            return Err(Deny::QueueFull);
        }
        if self.last_request.len() >= PRUNE_AT {
            let cooldown = self.cooldown;
            self.last_request.retain(|_, t| now < *t + cooldown);
        }
        self.last_request.insert(job.uuid, now);
        self.jobs.push_back(job);
        Ok(self.jobs.len())
    }

    pub fn pop(&mut self) -> Option<Job> {
        self.jobs.pop_front()
    }

    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    pub fn len(&self) -> usize {
        self.jobs.len()
    }

    /// The newest job.
    pub fn last(&self) -> Option<&Job> {
        self.jobs.back()
    }

    /// Armed pulls and standbys waiting.
    pub fn armed(&self) -> usize {
        self.jobs.iter().filter(|j| j.hold.is_some()).count()
    }

    /// `player`'s queued job and its 1-based place.
    pub fn find(&self, player: Uuid) -> Option<(usize, &Job)> {
        self.jobs
            .iter()
            .enumerate()
            .find(|(_, j)| j.uuid == player)
            .map(|(i, j)| (i + 1, j))
    }

    /// Take `player`'s job out of the queue.
    pub fn remove(&mut self, player: Uuid) -> Option<Job> {
        let i = self.jobs.iter().position(|j| j.uuid == player)?;
        self.jobs.remove(i)
    }

    pub fn contains(&self, player: Uuid) -> bool {
        self.jobs.iter().any(|j| j.uuid == player)
    }

    /// Take out the armed pulls and standbys that ran out while waiting in
    /// line (a running job reports its own), so they don't hold a place or
    /// an arm slot until the bot gets to them.
    pub fn take_expired(&mut self, now: Instant) -> Vec<Job> {
        let expired = |j: &Job| j.hold.as_ref().is_some_and(|h| now >= h.get().until);
        if !self.jobs.iter().any(expired) {
            return Vec::new();
        }
        let (gone, kept): (Vec<_>, Vec<_>) = self.jobs.drain(..).partition(expired);
        self.jobs = kept.into();
        gone
    }
}

/// At most one command reply per player per cooldown, so nobody can make
/// the bot spam (and get it kicked for spam); a request inside the cooldown
/// gets one short "cooldown Ns" instead, once. Wall-clock time.
#[derive(Default)]
pub struct Replies {
    last: HashMap<Uuid, Instant>,
    /// When a player last got the cooldown notice.
    noticed: HashMap<Uuid, Instant>,
    cooldown: Duration,
}

/// What a command gets back.
#[derive(Debug, PartialEq, Eq)]
pub enum Reply {
    /// The answer.
    Full,
    /// Inside the cooldown, the first time: the seconds left.
    Cooldown(u64),
    /// Inside the cooldown, told already: nothing.
    Quiet,
}

impl Reply {
    /// The whisper to send for `answer`, if any.
    /// `cooldown` is the template for the short notice (`{seconds}`).
    pub fn text(&self, answer: &str, cooldown: &str) -> Option<String> {
        match self {
            Reply::Full => Some(answer.to_owned()),
            Reply::Cooldown(s) => Some(crate::messages::fill(cooldown, &[("seconds", s)])),
            Reply::Quiet => None,
        }
    }
}

impl Replies {
    pub fn new(cooldown: Duration) -> Self {
        Self {
            last: HashMap::new(),
            noticed: HashMap::new(),
            cooldown,
        }
    }

    pub fn reply(&mut self, player: Uuid, now: Instant) -> Reply {
        if self.last.len() >= PRUNE_AT {
            let cooldown = self.cooldown;
            self.last.retain(|_, t| now < *t + cooldown);
            let last = &self.last;
            self.noticed.retain(|p, _| last.contains_key(p));
        }
        let Some(&last) = self.last.get(&player) else {
            self.last.insert(player, now);
            return Reply::Full;
        };
        let ready_at = last + self.cooldown;
        if now >= ready_at {
            self.last.insert(player, now);
            return Reply::Full;
        }
        if self.noticed.get(&player).is_some_and(|&n| n >= last) {
            return Reply::Quiet;
        }
        self.noticed.insert(player, now);
        Reply::Cooldown(secs_left(ready_at - now))
    }
}

/// Replies held while a person is attached: the attach drops every chat
/// line the bot itself sends while a person drives, so a "busy" or a late
/// "failed: bot is being controlled" would be lost. Held up to [`OUTBOX_CAP`] (later ones
/// dropped) and sent after the detach, one per [`OUTBOX_GAP`] ticks.
#[derive(Default)]
pub struct Outbox {
    held: VecDeque<String>,
    dropped: u64,
    last_release: Option<u64>,
}

pub const OUTBOX_CAP: usize = 8;
/// Ticks between two held replies sent after a detach.
pub const OUTBOX_GAP: u64 = 20;

impl Outbox {
    /// The line to send now, if any (none while attached, or while held
    /// lines wait to go out first).
    pub fn send(&mut self, attached: bool, line: String) -> Option<String> {
        if !attached && self.held.is_empty() {
            return Some(line);
        }
        if self.held.len() < OUTBOX_CAP {
            self.held.push_back(line);
        } else {
            self.dropped += 1;
        }
        None
    }

    /// The next held line to send at `tick` (none while attached).
    pub fn release(&mut self, attached: bool, tick: u64) -> Option<String> {
        if attached
            || self.held.is_empty()
            || self.last_release.is_some_and(|t| tick < t + OUTBOX_GAP)
        {
            return None;
        }
        self.last_release = Some(tick);
        self.held.pop_front()
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_wait_for_the_detach_and_go_out_spaced() {
        let mut o = Outbox::default();
        // not attached: straight out
        assert_eq!(o.send(false, "a".into()), Some("a".to_owned()));
        // attached: held (the bot's chat would be dropped), up to the cap
        for i in 0..OUTBOX_CAP + 3 {
            assert_eq!(o.send(true, format!("m{i}")), None);
        }
        assert_eq!(o.dropped(), 3);
        assert_eq!(o.release(true, 100), None, "still attached");
        // after the detach, oldest first, one per gap
        assert_eq!(o.release(false, 200), Some("m0".to_owned()));
        assert_eq!(o.release(false, 201), None);
        // a new reply queues behind the held ones
        assert_eq!(o.send(false, "late".into()), None);
        let mut out = Vec::new();
        for t in 200 + OUTBOX_GAP..200 + OUTBOX_GAP * 20 {
            out.extend(o.release(false, t));
        }
        let want: Vec<String> = (1..OUTBOX_CAP)
            .map(|i| format!("m{i}"))
            .chain(["late".to_owned()])
            .collect();
        assert_eq!(out, want);
        assert_eq!(o.send(false, "b".into()), Some("b".to_owned()));
    }

    fn job(n: u128) -> Job {
        Job {
            player: format!("p{n}"),
            uuid: Uuid::from_u128(n),
            trapdoor: BlockPos::new(0, 0, 0),
            pearl_uuid: Uuid::from_u128(n + 100),
            label: None,
            hold: None,
        }
    }

    #[test]
    fn holds_extend_fire_and_cancel_within_limits() {
        let t0 = Instant::now();
        let w = Duration::from_secs(120);
        let h = Hold::new(t0, w, true);
        assert!(h.get().standby && h.get().until == t0 + w);
        // the first extension may come at once, then one per 10 s
        assert_eq!(h.extend(t0 + secs(1.), w), Ok(()));
        assert_eq!(h.get().until, t0 + secs(121.));
        assert_eq!(h.extend(t0 + secs(10.9), w), Err(Deny::TooSoon));
        assert_eq!(h.extend(t0 + secs(11.), w), Ok(()));
        // never past 15 minutes after it was made
        assert_eq!(h.extend(t0 + secs(780.), w), Ok(()));
        assert_eq!(h.extend(t0 + secs(790.), w), Err(Deny::HoldLimit));
        assert_eq!(Refusal::Denied(Deny::HoldLimit).status(), 409);
        assert_eq!(Refusal::Denied(Deny::TooSoon).status(), 429);
        assert_eq!(Refusal::Denied(Deny::TooSoon).to_string(), "too soon");
        h.to_arm();
        assert!(!h.get().standby);
        // fire, then the click starts: nothing can be cancelled or extended
        assert!(h.fire() && h.get().fire);
        assert!(h.start_clicking());
        assert!(!h.cancel() && !h.get().cancelled);
        assert_eq!(h.extend(t0 + secs(800.), w), Err(Deny::AlreadyQueued));
        assert!(!h.fire());
        // cancelled before the click: the click never starts
        let h = Hold::new(t0, w, false);
        assert!(h.cancel());
        assert!(!h.start_clicking() && !h.fire());
    }

    #[test]
    fn expired_holds_leave_the_queue() {
        let t0 = Instant::now();
        let w = Duration::from_secs(120);
        let mut q = Queue::new(8, Duration::ZERO);
        let held = |n, standby| Job {
            hold: Some(Hold::new(t0, w, standby)),
            ..job(n)
        };
        q.push(job(1), t0).unwrap();
        q.push(held(2, false), t0).unwrap();
        q.push(held(3, true), t0).unwrap();
        assert!(q.take_expired(t0 + secs(119.)).is_empty());
        // one of them was extended: it stays
        let extended = q.find(Uuid::from_u128(3)).unwrap().1.hold.clone().unwrap();
        extended.extend(t0 + secs(60.), w).unwrap();
        let gone = q.take_expired(t0 + secs(120.));
        assert_eq!(
            gone.iter().map(|j| j.uuid).collect::<Vec<_>>(),
            [Uuid::from_u128(2)]
        );
        assert_eq!((q.len(), q.armed()), (2, 1));
        assert_eq!(
            q.find(Uuid::from_u128(3)).map(|(i, _)| i),
            Some(2),
            "order kept"
        );
        assert_eq!(q.take_expired(t0 + secs(180.)).len(), 1);
        assert_eq!(q.pop().map(|j| j.uuid), Some(Uuid::from_u128(1)));
    }

    #[test]
    fn queue_finds_and_removes_one_player() {
        let t0 = Instant::now();
        let mut q = Queue::new(8, Duration::ZERO);
        q.push(job(1), t0).unwrap();
        q.push(job(2), t0).unwrap();
        q.push(job(3), t0).unwrap();
        assert_eq!(q.find(Uuid::from_u128(2)).map(|(i, _)| i), Some(2));
        assert_eq!(
            q.remove(Uuid::from_u128(2)).map(|j| j.uuid),
            Some(Uuid::from_u128(2))
        );
        assert_eq!(q.find(Uuid::from_u128(3)).map(|(i, _)| i), Some(2));
        assert!(q.remove(Uuid::from_u128(2)).is_none());
        assert_eq!(q.len(), 2);
    }

    #[test]
    fn parses_commands() {
        assert_eq!(
            parse("pull", &Commands::default()),
            Some(Command::Pull(None))
        );
        assert_eq!(
            parse("  PULL base ", &Commands::default()),
            Some(Command::Pull(Some("base".into())))
        );
        assert_eq!(
            parse("label home", &Commands::default()),
            Some(Command::Label("home".into()))
        );
        for alias in ["pearl", "tp", "teleport", "warp", "home", "load"] {
            assert_eq!(
                parse(alias, &Commands::default()),
                Some(Command::Pull(None)),
                "{alias}"
            );
        }
        assert_eq!(
            parse("load base", &Commands::default()),
            Some(Command::Pull(Some("base".into())))
        );
        assert_eq!(
            parse("name base", &Commands::default()),
            Some(Command::Label("base".into()))
        );
        assert_eq!(parse("label", &Commands::default()), None);
        assert_eq!(
            parse("forget", &Commands::default()),
            Some(Command::Forget(None))
        );
        assert_eq!(
            parse("forget old", &Commands::default()),
            Some(Command::Forget(Some("old".into())))
        );
        assert_eq!(parse("pull a b", &Commands::default()), None);
        assert_eq!(parse("hello", &Commands::default()), None);
        assert_eq!(parse("", &Commands::default()), None);
    }

    #[test]
    fn whitelist() {
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        assert!(whitelisted(&HashSet::new(), a));
        let wl = HashSet::from([a]);
        assert!(whitelisted(&wl, a));
        assert!(!whitelisted(&wl, b));
    }

    #[test]
    fn queue_is_fifo_and_capped() {
        let t0 = Instant::now();
        let mut q = Queue::new(2, Duration::ZERO);
        assert_eq!(q.push(job(1), t0), Ok(1));
        assert_eq!(q.push(job(1), t0), Err(Deny::AlreadyQueued));
        assert_eq!(q.push(job(2), t0), Ok(2));
        assert_eq!(q.push(job(3), t0), Err(Deny::QueueFull));
        assert_eq!(q.pop().unwrap().uuid, Uuid::from_u128(1));
        assert_eq!(q.pop().unwrap().uuid, Uuid::from_u128(2));
        assert_eq!(q.pop(), None);
        assert!(q.is_empty());
    }

    fn secs(s: f64) -> Duration {
        Duration::from_secs_f64(s)
    }

    /// The cooldown is wall-clock time: it runs on while the bot is offline
    /// (no ticks), so a player isn't held for longer than it says.
    #[test]
    fn cooldown_in_wall_clock_time() {
        let t0 = Instant::now();
        let mut q = Queue::new(8, secs(10.));
        q.push(job(1), t0).unwrap();
        q.pop();
        assert_eq!(q.push(job(1), t0 + secs(2.5)), Err(Deny::Cooldown(8)));
        assert_eq!(q.push(job(1), t0 + secs(10.)), Ok(1));
    }

    /// One reply per cooldown per player, and inside the cooldown one short
    /// "cooldown Ns" (then nothing until the cooldown is over, so it can't
    /// be used to make the bot spam).
    #[test]
    fn one_reply_per_cooldown_then_one_cooldown_notice() {
        let t0 = Instant::now();
        let mut r = Replies::new(secs(10.));
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        assert_eq!(r.reply(a, t0), Reply::Full);
        assert_eq!(r.reply(a, t0 + secs(0.05)), Reply::Cooldown(10));
        assert_eq!(r.reply(a, t0 + secs(1.)), Reply::Quiet);
        assert_eq!(r.reply(a, t0 + secs(9.9)), Reply::Quiet);
        assert_eq!(r.reply(b, t0 + secs(1.)), Reply::Full);
        assert_eq!(r.reply(a, t0 + secs(10.)), Reply::Full);
        assert_eq!(r.reply(a, t0 + secs(13.2)), Reply::Cooldown(7));
        assert_eq!(r.reply(a, t0 + secs(14.)), Reply::Quiet);
        assert_eq!(
            Reply::Cooldown(7).text("on my way", "cooldown {seconds}s"),
            Some("cooldown 7s".to_owned())
        );
        assert_eq!(
            Reply::Full.text("on my way", "cooldown {seconds}s"),
            Some("on my way".to_owned())
        );
        assert_eq!(Reply::Quiet.text("on my way", "cooldown {seconds}s"), None);
    }

    /// Per-player tables drop players whose cooldown is over, so they
    /// don't grow with every player the bot ever answered.
    #[test]
    fn cooldown_tables_are_pruned() {
        let t0 = Instant::now();
        let mut q = Queue::new(1, secs(10.));
        let mut r = Replies::new(secs(10.));
        for n in 0..PRUNE_AT as u128 {
            q.push(job(n), t0).unwrap();
            q.pop();
            r.reply(Uuid::from_u128(n), t0);
            r.reply(Uuid::from_u128(n), t0);
        }
        let later = t0 + secs(11.);
        q.push(job(9999), later).unwrap();
        r.reply(Uuid::from_u128(9999), later);
        assert_eq!(q.last_request.len(), 1);
        assert_eq!((r.last.len(), r.noticed.len()), (1, 0));
        // inside the cooldown nothing is dropped
        assert_eq!(q.push(job(9999), later), Err(Deny::AlreadyQueued));
        assert_eq!(r.reply(Uuid::from_u128(9999), later), Reply::Cooldown(10));
    }

    #[test]
    fn request_pull_checks_ownership_and_queue() {
        use crate::registry::Chamber;
        let (me, other) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let mut registry = Registry::default();
        registry.upsert(Chamber {
            pos: BlockPos::new(0, 64, 0),
            trapdoor: BlockPos::new(0, 65, 0),
            owner: me,
            pearl_uuid: Uuid::from_u128(100),
            label: None,
            seen_at: 0,
            dimension: None,
            removed_at: None,
        });
        let t0 = Instant::now();
        let mut q = Queue::new(1, Duration::from_secs(10));
        let from = BlockPos::new(0, 64, 0);
        let other_req = (other, "other".to_owned());
        let me_req = (me, "me".to_owned());
        let r = request_pull(&registry, &mut q, other_req.clone(), None, from, t0, None);
        assert_eq!(r, Err(Refusal::NoChamber));
        assert_eq!(r.unwrap_err().status(), 404);
        assert_eq!(
            request_pull(&registry, &mut q, me_req.clone(), None, from, t0, None),
            Ok(1)
        );
        assert!(q.contains(me) && q.len() == 1);
        let again = request_pull(&registry, &mut q, me_req.clone(), None, from, t0, None);
        assert_eq!(again.unwrap_err().status(), 409);
        q.pop();
        let cooling = request_pull(&registry, &mut q, me_req, None, from, t0 + secs(1.), None);
        assert_eq!(cooling.unwrap_err().status(), 429);
        assert_eq!(Refusal::Denied(Deny::QueueFull).status(), 503);
        assert_eq!(Refusal::NotOnline.status(), 409);
        // a label from someone with no chambers: none here; from an owner
        // whose chambers have other labels (and someone else's has it): by name
        let none = request_pull(&registry, &mut q, other_req, Some("base"), from, t0, None);
        assert_eq!(none, Err(Refusal::NoChamber));
        registry.upsert(Chamber {
            pos: BlockPos::new(9, 64, 0),
            trapdoor: BlockPos::new(9, 65, 0),
            owner: other,
            pearl_uuid: Uuid::from_u128(200),
            label: Some("base".into()),
            seen_at: 0,
            dimension: None,
            removed_at: None,
        });
        let me_req = (me, "me".to_owned());
        let later = t0 + secs(60.);
        let named = request_pull(&registry, &mut q, me_req, Some("base"), from, later, None);
        assert_eq!(named, Err(Refusal::UnknownChamber));
        assert_eq!(named.unwrap_err().status(), 404);
    }
}
