//! Parsing and authorising pull requests, and the job queue.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt,
    time::{Duration, Instant},
};

use azalea::BlockPos;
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
}

impl fmt::Display for Deny {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Deny::Cooldown(s) => write!(f, "wait {s}s before pulling again"),
            Deny::AlreadyQueued => write!(f, "you're already in the queue"),
            Deny::QueueFull => write!(f, "the queue is full, try again later"),
            Deny::TooManyArmed => write!(f, "too many armed pulls waiting, try again later"),
        }
    }
}

/// Why a pull request (whisper or API) wasn't queued.
#[derive(Debug, PartialEq)]
pub enum Refusal {
    NotOnline,
    NoChamber,
    Denied(Deny),
    /// A person is attached to the bot: no pulls until they detach.
    Busy,
}

impl Refusal {
    /// The HTTP status the API answers with.
    pub fn status(&self) -> u16 {
        match self {
            Refusal::NotOnline | Refusal::Denied(Deny::AlreadyQueued) => 409,
            Refusal::NoChamber => 404,
            Refusal::Denied(Deny::Cooldown(_)) => 429,
            Refusal::Denied(Deny::QueueFull | Deny::TooManyArmed) | Refusal::Busy => 503,
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Refusal::NotOnline => write!(f, "you have to be online"),
            Refusal::NoChamber => write!(f, "I don't know a chamber of yours with that name"),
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
    armed_until: Option<Instant>,
) -> Result<usize, Refusal> {
    let c = registry
        .choose(player, label, from)
        .ok_or(Refusal::NoChamber)?;
    let job = Job {
        player: name,
        uuid: player,
        trapdoor: c.trapdoor,
        pearl_uuid: c.pearl_uuid,
        label: c.label.clone(),
        armed_until,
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
    /// An armed pull: it may start with the owner offline and waits at the
    /// chamber for them until then.
    pub armed_until: Option<Instant>,
}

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

    /// Armed pulls waiting.
    pub fn armed(&self) -> usize {
        self.jobs.iter().filter(|j| j.armed_until.is_some()).count()
    }

    pub fn contains(&self, player: Uuid) -> bool {
        self.jobs.iter().any(|j| j.uuid == player)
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
/// "failed: attached" would be lost. Held up to [`OUTBOX_CAP`] (later ones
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
            armed_until: None,
        }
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
    }
}
