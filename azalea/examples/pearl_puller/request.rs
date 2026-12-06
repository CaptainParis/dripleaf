//! Parsing and authorising pull requests, and the job queue.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt,
};

use azalea::BlockPos;
use uuid::Uuid;

use crate::registry::Registry;

#[derive(Debug, PartialEq)]
pub enum Command {
    /// `pull [label]`
    Pull(Option<String>),
    /// `label <name>`: name your newest chamber.
    Label(String),
    /// `forget [label]`: drop one of your chambers (e.g. a stale one).
    Forget(Option<String>),
}

pub fn parse(content: &str) -> Option<Command> {
    let mut words = content.split_whitespace();
    let cmd = words.next()?.to_ascii_lowercase();
    let arg = words.next().map(str::to_owned);
    if words.next().is_some() {
        return None;
    }
    match cmd.as_str() {
        "pull" => Some(Command::Pull(arg)),
        "label" => arg.map(Command::Label),
        "forget" => Some(Command::Forget(arg)),
        _ => None,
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
}

impl fmt::Display for Deny {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Deny::Cooldown(s) => write!(f, "wait {s}s before pulling again"),
            Deny::AlreadyQueued => write!(f, "you're already in the queue"),
            Deny::QueueFull => write!(f, "the queue is full, try again later"),
        }
    }
}

/// Why a pull request (whisper or API) wasn't queued.
#[derive(Debug, PartialEq)]
pub enum Refusal {
    NotOnline,
    NoChamber,
    Denied(Deny),
}

impl Refusal {
    /// The HTTP status the API answers with.
    pub fn status(&self) -> u16 {
        match self {
            Refusal::NotOnline | Refusal::Denied(Deny::AlreadyQueued) => 409,
            Refusal::NoChamber => 404,
            Refusal::Denied(Deny::Cooldown(_)) => 429,
            Refusal::Denied(Deny::QueueFull) => 503,
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Refusal::NotOnline => write!(f, "you have to be online"),
            Refusal::NoChamber => write!(f, "I don't know a chamber of yours with that name"),
            Refusal::Denied(deny) => deny.fmt(f),
        }
    }
}

/// Queue a pull of `player`'s chamber (the one `pull [label]` picks). The
/// one path for whispers and the API. Returns the queue position.
pub fn request_pull(
    registry: &Registry,
    queue: &mut Queue,
    (player, name): (Uuid, String),
    label: Option<&str>,
    from: BlockPos,
    tick: u64,
) -> Result<usize, Refusal> {
    let c = registry
        .choose(player, label, from)
        .ok_or(Refusal::NoChamber)?;
    let job = Job {
        player: name,
        uuid: player,
        trapdoor: c.trapdoor,
        pearl_uuid: c.pearl_uuid,
    };
    queue.push(job, tick).map_err(Refusal::Denied)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    pub player: String,
    pub uuid: Uuid,
    pub trapdoor: BlockPos,
    pub pearl_uuid: Uuid,
}

/// FIFO queue with a cap and a per-player cooldown, counted in game ticks.
#[derive(Default)]
pub struct Queue {
    jobs: VecDeque<Job>,
    last_request: HashMap<Uuid, u64>,
    cap: usize,
    cooldown_ticks: u64,
}

impl Queue {
    pub fn new(cap: usize, cooldown_ticks: u64) -> Self {
        Self {
            jobs: VecDeque::new(),
            last_request: HashMap::new(),
            cap,
            cooldown_ticks,
        }
    }

    /// Queue a job. Returns its 1-based position.
    pub fn push(&mut self, job: Job, tick: u64) -> Result<usize, Deny> {
        if self.jobs.iter().any(|j| j.uuid == job.uuid) {
            return Err(Deny::AlreadyQueued);
        }
        if let Some(&last) = self.last_request.get(&job.uuid) {
            let ready_at = last + self.cooldown_ticks;
            if tick < ready_at {
                return Err(Deny::Cooldown((ready_at - tick).div_ceil(20)));
            }
        }
        if self.jobs.len() >= self.cap {
            return Err(Deny::QueueFull);
        }
        self.last_request.insert(job.uuid, tick);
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

    pub fn contains(&self, player: Uuid) -> bool {
        self.jobs.iter().any(|j| j.uuid == player)
    }
}

/// At most one command reply per player per cooldown, so nobody can make
/// the bot spam (and get it kicked for spam).
#[derive(Default)]
pub struct Replies {
    last: HashMap<Uuid, u64>,
    cooldown_ticks: u64,
}

impl Replies {
    pub fn new(cooldown_ticks: u64) -> Self {
        Self {
            last: HashMap::new(),
            cooldown_ticks,
        }
    }

    pub fn may_reply(&mut self, player: Uuid, tick: u64) -> bool {
        match self.last.get(&player) {
            Some(&last) if tick < last + self.cooldown_ticks => false,
            _ => {
                self.last.insert(player, tick);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(n: u128) -> Job {
        Job {
            player: format!("p{n}"),
            uuid: Uuid::from_u128(n),
            trapdoor: BlockPos::new(0, 0, 0),
            pearl_uuid: Uuid::from_u128(n + 100),
        }
    }

    #[test]
    fn parses_commands() {
        assert_eq!(parse("pull"), Some(Command::Pull(None)));
        assert_eq!(
            parse("  PULL base "),
            Some(Command::Pull(Some("base".into())))
        );
        assert_eq!(parse("label home"), Some(Command::Label("home".into())));
        assert_eq!(parse("label"), None);
        assert_eq!(parse("forget"), Some(Command::Forget(None)));
        assert_eq!(
            parse("forget old"),
            Some(Command::Forget(Some("old".into())))
        );
        assert_eq!(parse("pull a b"), None);
        assert_eq!(parse("hello"), None);
        assert_eq!(parse(""), None);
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
        let mut q = Queue::new(2, 0);
        assert_eq!(q.push(job(1), 0), Ok(1));
        assert_eq!(q.push(job(1), 0), Err(Deny::AlreadyQueued));
        assert_eq!(q.push(job(2), 0), Ok(2));
        assert_eq!(q.push(job(3), 0), Err(Deny::QueueFull));
        assert_eq!(q.pop().unwrap().uuid, Uuid::from_u128(1));
        assert_eq!(q.pop().unwrap().uuid, Uuid::from_u128(2));
        assert_eq!(q.pop(), None);
        assert!(q.is_empty());
    }

    #[test]
    fn cooldown_in_ticks() {
        let mut q = Queue::new(8, 200);
        q.push(job(1), 1000).unwrap();
        q.pop();
        assert_eq!(q.push(job(1), 1050), Err(Deny::Cooldown(8)));
        assert_eq!(q.push(job(1), 1200), Ok(1));
    }

    #[test]
    fn one_reply_per_cooldown() {
        let mut r = Replies::new(200);
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        assert!(r.may_reply(a, 1000));
        assert!(!r.may_reply(a, 1001));
        assert!(!r.may_reply(a, 1199));
        assert!(r.may_reply(b, 1001));
        assert!(r.may_reply(a, 1200));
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
        let mut q = Queue::new(1, 200);
        let from = BlockPos::new(0, 64, 0);
        let other_req = (other, "other".to_owned());
        let me_req = (me, "me".to_owned());
        let r = request_pull(&registry, &mut q, other_req.clone(), None, from, 0);
        assert_eq!(r, Err(Refusal::NoChamber));
        assert_eq!(r.unwrap_err().status(), 404);
        assert_eq!(
            request_pull(&registry, &mut q, me_req.clone(), None, from, 0),
            Ok(1)
        );
        assert!(q.contains(me) && q.len() == 1);
        let again = request_pull(&registry, &mut q, me_req.clone(), None, from, 1);
        assert_eq!(again.unwrap_err().status(), 409);
        q.pop();
        let cooling = request_pull(&registry, &mut q, me_req, None, from, 2);
        assert_eq!(cooling.unwrap_err().status(), 429);
        assert_eq!(Refusal::Denied(Deny::QueueFull).status(), 503);
        assert_eq!(Refusal::NotOnline.status(), 409);
    }
}
