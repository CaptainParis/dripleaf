//! The account side of the proxy: one `AttachPort` per account, owned
//! outside the bot apps so it outlives them. It holds the attach slot (at
//! most one client per bot), the authenticated client link while it waits
//! for the bot app to take it, and the attach fact for the owner. The
//! acceptor admits clients through it.

use std::{
    collections::{HashMap, VecDeque},
    net::{SocketAddr, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use azalea_auth::game_profile::GameProfile;
use parking_lot::Mutex;
use uuid::Uuid;

use crate::codec::FrameCodec;

/// When an armed detach is carried out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArmedPhase {
    /// At the attach's next proxy run, whatever its phase.
    Now,
    /// When the attach is in this phase.
    At(AttachPhase),
}

impl ArmedPhase {
    /// Whether a detach armed so is due while the attach is in `phase`.
    pub fn due_in(self, phase: AttachPhase) -> bool {
        match self {
            Self::Now => true,
            Self::At(p) => p == phase,
        }
    }
}

/// Where the attach is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AttachPhase {
    /// The view distance refresh before the replay.
    Refresh,
    /// Waiting for the bot or replaying its configuration.
    Config,
    Chunks,
    Rest,
    /// Tick H-1.
    PreHandover,
    /// From H until the client's confirm.
    Handover,
    Human,
    /// Connected and watching: never in control.
    Spectator,
}

impl AttachPhase {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "Refresh" => Self::Refresh,
            "Config" => Self::Config,
            "Chunks" => Self::Chunks,
            "Rest" => Self::Rest,
            "PreHandover" => Self::PreHandover,
            "Handover" => Self::Handover,
            "Human" => Self::Human,
            "Spectator" => Self::Spectator,
            _ => return None,
        })
    }
}

/// Why a client was let go. `Display` is the text the client and the
/// operator's logs show.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DetachReason {
    /// The owner asked ([`crate::AttachHandle::detach`]); the phase it
    /// landed in.
    Requested(AttachPhase),
    /// The client's account was taken off the allow list.
    AllowListRemoved,
    /// The bot's session ended.
    SessionEnded,
    /// The bot's entity was replaced under the attach.
    EntityChanged,
    /// The client waited this many seconds for a bot that never got to play.
    NeverTaken { secs: u64 },
    /// The proxy panicked and fell back.
    ProxyPanic,
    /// A fault of the client, the server or the bot's world during the
    /// attach, with its description.
    Other(String),
}

impl std::fmt::Display for DetachReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Requested(phase) => write!(f, "detach requested at {phase:?}"),
            Self::AllowListRemoved => f.write_str("removed from the allow list"),
            Self::SessionEnded => f.write_str("session ended"),
            Self::EntityChanged => f.write_str("the bot's entity changed"),
            Self::NeverTaken { secs } => write!(f, "bot still not in play after {secs} s"),
            Self::ProxyPanic => f.write_str("proxy panic"),
            Self::Other(text) => f.write_str(text),
        }
    }
}

impl From<String> for DetachReason {
    fn from(text: String) -> Self {
        Self::Other(text)
    }
}

impl From<&str> for DetachReason {
    fn from(text: &str) -> Self {
        Self::Other(text.to_owned())
    }
}

/// The attach fact.
#[derive(Clone, Debug, PartialEq)]
pub struct AttachInfo {
    pub uuid: Uuid,
    pub name: String,
    /// Unix milliseconds.
    pub since: u64,
    pub phase: AttachPhase,
    /// How the refresh ended (`Done`, `Incomplete`, `Skipped(reason)`),
    /// once it did.
    pub refresh: Option<String>,
    /// The client may only spectate: it holds the slot while the bot's
    /// state is gathered for it, then moves to the spectators.
    pub spectator_only: bool,
}

/// A client watching the bot as a spectator.
#[derive(Clone, Debug, PartialEq)]
pub struct SpectatorInfo {
    pub uuid: Uuid,
    pub name: String,
    /// Unix milliseconds.
    pub since: u64,
}

/// A command for the bot app, with who sent it.
#[derive(Clone, Debug, PartialEq)]
pub struct AppCommand {
    /// Without the slash (`pp status`; chat after its prefix).
    pub text: String,
    pub uuid: Uuid,
    pub name: String,
    /// Sent by a spectator.
    pub spectator: bool,
}

/// What the bot side says about the account, for status pings and
/// admission. Written by the owner on every change of the bot's state.
#[derive(Clone, Debug, PartialEq)]
pub struct BotStatus {
    pub name: String,
    /// The bot's connection state, as shown in the server list.
    pub state: String,
    pub joinable: Joinable,
    /// Seconds to the next connection attempt, if one is scheduled.
    pub next_attempt_s: Option<u64>,
    /// The bot's own profile (from its tab list entry): the client logs in
    /// as the bot's player.
    pub profile: Option<GameProfile>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Joinable {
    /// A bot app in `Play` or `Queue`.
    Session,
    /// A bot app in login or configuration: the client waits.
    Configuration,
    /// No session.
    No,
}

impl BotStatus {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            state: "Offline".into(),
            joinable: Joinable::No,
            next_attempt_s: None,
            profile: None,
        }
    }
}

/// An authenticated client, handed from the acceptor to the bot thread:
/// the socket (non-blocking, off the acceptor's reactor) and the
/// whole codec state, unread bytes and both ciphers included.
pub struct ClientLink {
    pub stream: TcpStream,
    pub codec: FrameCodec,
    pub peer: SocketAddr,
    pub uuid: Uuid,
    pub name: String,
}

#[derive(Default)]
struct Slot {
    attached: Option<AttachInfo>,
    /// The link, until the bot app takes it, and when it was delivered.
    waiting: Option<(ClientLink, std::time::Instant)>,
    /// An armed detach: the phase, when it was armed, and the attach it is
    /// for. It goes with that attach: freed with the slot, and never
    /// applied to another.
    armed: Option<Armed>,
    /// Admissions so far: which attach holds the slot.
    seq: u64,
}

/// The spectators of one port: admitted, waiting for the bot app, and
/// watching, with what the owner asked for them.
#[derive(Default)]
struct Watchers {
    /// Admitted; the link is not delivered yet.
    reserved: Vec<Uuid>,
    /// The spectator cap of the latest admission.
    max: usize,
    waiting: VecDeque<(ClientLink, std::time::Instant)>,
    active: Vec<SpectatorInfo>,
    kicks: Vec<Uuid>,
    control: Option<Uuid>,
    /// The controller spectates (the attach it is for: [`Slot::seq`]).
    spectate: Option<u64>,
}

impl Watchers {
    fn unreserve(&mut self, uuid: Uuid) {
        if let Some(i) = self.reserved.iter().position(|u| *u == uuid) {
            self.reserved.remove(i);
        }
    }

    fn holds(&self, uuid: Uuid) -> bool {
        self.reserved.contains(&uuid)
            || self.waiting.iter().any(|(l, _)| l.uuid == uuid)
            || self.active.iter().any(|a| a.uuid == uuid)
    }

    fn total(&self) -> usize {
        self.reserved.len() + self.waiting.len() + self.active.len()
    }
}

/// What the owner asked for the spectators, taken by the bot app.
#[derive(Debug, Default, PartialEq)]
pub struct SpectatorRequests {
    /// The controller gives control back and stays as a spectator.
    pub spectate: bool,
    /// A spectator takes control.
    pub control: Option<Uuid>,
    /// Spectators to disconnect.
    pub kicks: Vec<Uuid>,
}

#[derive(Clone, Copy)]
struct Armed {
    phase: ArmedPhase,
    at: std::time::Instant,
    /// The [`Slot::seq`] of the attach it is for.
    seq: u64,
}

impl Slot {
    /// The armed detach's phase, if it is for the attach in the slot and
    /// hasn't expired (else it is dropped).
    fn armed(&mut self) -> Option<ArmedPhase> {
        let a = self.armed?;
        let ours = self.attached.is_some() && self.seq == a.seq;
        if !ours || a.at.elapsed() >= ARM_TTL {
            self.armed = None;
            return None;
        }
        Some(a.phase)
    }
}

/// An armed detach expires after this long.
pub const ARM_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// A link that waits this long without a bot app taking it is closed (the
/// hold in configuration is capped at 60 s; a bot app that takes it applies the
/// rest).
pub const WAITING_TTL: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InterventionKind {
    Attach,
    Detach,
    /// A client started spectating (it joined as a spectator, or gave
    /// control back).
    Spectate,
}

/// Every human touch on a bot, with its reason.
#[derive(Clone, Debug, PartialEq)]
pub struct Intervention {
    pub account: String,
    pub kind: InterventionKind,
    pub uuid: Uuid,
    pub name: String,
    pub reason: String,
    /// For a detach, the reason as a value (`reason` is its text).
    pub detach: Option<DetachReason>,
    /// The attach phase when it happened (for a detach: where it landed).
    pub phase: AttachPhase,
    /// Unix milliseconds.
    pub at: u64,
}

pub struct AttachPort {
    pub account: String,
    status: Mutex<BotStatus>,
    slot: Mutex<Slot>,
    registry: Arc<Counts>,
    interventions: Mutex<Vec<Intervention>>,
    /// System messages for the attached client (notices from the owner).
    notices: Mutex<Vec<String>>,
    /// Extra packets for the attached client from the owner (markers drawn
    /// only for the pilot).
    client_packets: Mutex<Vec<azalea::protocol::packets::game::ClientboundGamePacket>>,
    /// The spectators.
    watchers: Mutex<Watchers>,
    /// A spectator waits in the port for the bot app (no lock to read).
    watchers_waiting: AtomicBool,
    /// Spectators follow the bot's view (camera locked to it).
    follow: AtomicBool,
    /// The pilot's commands that start with `/<prefix>` go to the bot app
    /// instead of the server.
    command_prefix: Mutex<Option<String>>,
    /// More command names (lowercase) that go to the bot app: `/status`.
    app_commands: Mutex<std::collections::HashSet<String>>,
    /// A chat message that starts with this goes to the bot app too.
    chat_prefix: Mutex<Option<String>>,
    /// Those commands (without the slash), oldest first.
    commands: Mutex<Vec<AppCommand>>,
    /// Proxy counters by name, exported by the bot app.
    counters: Mutex<std::collections::BTreeMap<String, u64>>,
    /// Proxy alerts for the owner, the latest [`ALERTS_KEPT`].
    alerts: Mutex<std::collections::VecDeque<String>>,
    /// The process's login-data store, shared by every port.
    store: Arc<crate::store::SharedStore>,
    /// The bot app's frame waker, set by the proxy system: a delivered link
    /// runs a frame at once.
    waker: Mutex<Option<azalea::FrameWake>>,
    /// A delivered link waits in the slot: the bot app's run reads this
    /// instead of locking the slot every `Update`.
    link_waiting: AtomicBool,
    /// An intervention or an alert is waiting to be taken.
    events_pending: AtomicBool,
    /// The account's refreshes, for the rate limits (it outlives the apps).
    refresh_history: Mutex<crate::refresh::History>,
    /// The bot app holds a signature mirror (lazy: from R0 to storage off);
    /// for tests.
    mirror_live: AtomicBool,
    /// Bumped (under the slot lock) when the owner abandons the port's attach
    /// with a stuck bot app ([`AttachPort::abandon`]). An app and a
    /// reservation act on the slot only under the generation they were made
    /// in, so an abandoned app that runs again can't touch the next attach.
    generation: AtomicU64,
    /// The server list text the bot app set, in place of the default.
    motd: Mutex<Option<String>>,
    /// The server list icon the bot app set: a `data:image/png;base64,`
    /// URL of a 64x64 PNG.
    favicon: Mutex<Option<String>>,
    /// What the pilot may do, per client.
    limits: Mutex<crate::action_limits::LimitTable>,
    /// Bumped when the limits change (the proxy reloads its copy).
    limits_gen: AtomicU64,
    /// The chat the bot saw lately, for clients that attach later.
    chat_history: Mutex<crate::chat_history::ChatHistory>,
    /// Coordinate obfuscation per client, and the default.
    obf: Mutex<ObfTable>,
}

#[derive(Default)]
struct ObfTable {
    default: crate::obf::CoordObf,
    per_client: std::collections::HashMap<Uuid, crate::obf::CoordObf>,
}

/// Alerts a port keeps until the owner takes them (older ones go first).
pub const ALERTS_KEPT: usize = 64;

/// System notices a port keeps for the attached client (older ones go
/// first).
pub const NOTICES_KEPT: usize = 64;

/// Extra client packets a port keeps until they go out (older ones go
/// first).
pub const CLIENT_PACKETS_KEPT: usize = 4096;

/// App commands a port keeps until the owner takes them (older ones go
/// first).
pub const COMMANDS_KEPT: usize = 256;

/// Interventions a port keeps until the owner takes them (older ones go
/// first).
pub const INTERVENTIONS_KEPT: usize = 256;

/// Process-wide counts and limits.
pub struct Counts {
    attached: AtomicUsize,
    /// Attach slots taken (admissions) and freed, by any path: every free
    /// goes through [`AttachPort::free_attach`], so `taken - freed` is the
    /// slots held now.
    taken: AtomicU64,
    freed: AtomicU64,
    /// Frees (and deliveries, and owner give-ups) refused because they came
    /// with a generation the port has left: an abandoned app, or a
    /// reservation from before an abandon. A no-op each time; counted.
    stale: AtomicU64,
    max_attached: AtomicUsize,
    /// `true` while the process allocator total plus the 18 MiB margin is
    /// below the soft cap (the runtime supplies it).
    margin_ok: Box<dyn Fn() -> bool + Send + Sync>,
    /// One refresh at a time per process, and the servers that ignored them.
    refresh: Arc<crate::refresh::ProcessRefresh>,
}

/// Every account's port.
pub struct Registry {
    counts: Arc<Counts>,
    ports: Mutex<HashMap<String, Arc<AttachPort>>>,
    /// The per-process login-data store: the owner makes it with the
    /// registry, every port (and so every `ProxyPlugin`) holds it.
    store: Arc<crate::store::SharedStore>,
}

impl Registry {
    pub fn new(max_attached: usize, margin_ok: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self {
            counts: Arc::new(Counts {
                attached: AtomicUsize::new(0),
                taken: AtomicU64::new(0),
                freed: AtomicU64::new(0),
                stale: AtomicU64::new(0),
                max_attached: AtomicUsize::new(max_attached),
                margin_ok: Box::new(margin_ok),
                refresh: Arc::default(),
            }),
            ports: Mutex::new(HashMap::new()),
            store: Arc::default(),
        }
    }

    /// The process's login-data store.
    pub fn store(&self) -> &Arc<crate::store::SharedStore> {
        &self.store
    }

    /// Change the cap on clients attached at once (admissions already in
    /// keep their slots).
    pub fn set_max_attached(&self, n: usize) {
        self.counts.max_attached.store(n, Ordering::SeqCst);
    }

    /// The process's registry, made on first use with the default cap.
    pub fn global() -> &'static Arc<Registry> {
        static GLOBAL: std::sync::OnceLock<Arc<Registry>> = std::sync::OnceLock::new();
        GLOBAL.get_or_init(|| Arc::new(Registry::new(crate::config::DEFAULT_MAX_ATTACHED, || true)))
    }

    /// The port of `account`, made on first use.
    pub fn port(&self, account: &str) -> Arc<AttachPort> {
        self.ports
            .lock()
            .entry(account.into())
            .or_insert_with(|| {
                Arc::new(AttachPort {
                    account: account.into(),
                    status: Mutex::new(BotStatus::new(account)),
                    slot: Mutex::new(Slot::default()),
                    registry: self.counts.clone(),
                    interventions: Mutex::new(Vec::new()),
                    notices: Mutex::new(Vec::new()),
                    client_packets: Mutex::new(Vec::new()),
                    command_prefix: Mutex::new(None),
                    app_commands: Mutex::new(Default::default()),
                    chat_prefix: Mutex::new(None),
                    commands: Mutex::new(Vec::new()),
                    counters: Mutex::new(Default::default()),
                    alerts: Mutex::new(Default::default()),
                    store: self.store.clone(),
                    watchers: Mutex::new(Watchers::default()),
                    watchers_waiting: AtomicBool::new(false),
                    follow: AtomicBool::new(true),
                    link_waiting: AtomicBool::new(false),
                    events_pending: AtomicBool::new(false),
                    waker: Mutex::new(None),
                    refresh_history: Mutex::default(),
                    mirror_live: AtomicBool::new(false),
                    generation: AtomicU64::new(0),
                    motd: Mutex::new(None),
                    favicon: Mutex::new(None),
                    limits: Mutex::default(),
                    limits_gen: AtomicU64::new(0),
                    chat_history: Mutex::default(),
                    obf: Mutex::default(),
                })
            })
            .clone()
    }

    /// Forget `port`, if it is still the one registered under its account
    /// (a handle keeps working; only the lookup goes).
    pub fn remove(&self, port: &Arc<AttachPort>) {
        let mut ports = self.ports.lock();
        if ports
            .get(&port.account)
            .is_some_and(|p| Arc::ptr_eq(p, port))
        {
            ports.remove(&port.account);
        }
    }

    /// The port of `account`, if one was made.
    pub fn get(&self, account: &str) -> Option<Arc<AttachPort>> {
        self.ports.lock().get(account).cloned()
    }

    /// Clients attached (or being attached) in this process.
    pub fn attached(&self) -> usize {
        self.counts.attached.load(Ordering::SeqCst)
    }

    /// Attach slots taken and freed since the start, and stale frees
    /// refused (see [`Counts`]).
    pub fn totals(&self) -> AttachTotals {
        let c = &self.counts;
        AttachTotals {
            taken: c.taken.load(Ordering::SeqCst),
            freed: c.freed.load(Ordering::SeqCst),
            stale: c.stale.load(Ordering::SeqCst),
        }
    }

    /// The process gauges of the login-data store
    /// (`proxy_shared_store_bytes`, `proxy_shared_store_entries`), read from
    /// the store itself (the ports' counters only add).
    pub fn gauges(&self) -> [(&'static str, u64); 2] {
        let to = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        let (entries, bytes) = self.store.counts();
        [
            ("proxy_shared_store_bytes", to(bytes)),
            ("proxy_shared_store_entries", to(entries)),
        ]
    }
}

/// [`Registry::totals`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttachTotals {
    pub taken: u64,
    pub freed: u64,
    pub stale: u64,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn hhmm_utc(ms: u64) -> String {
    let s = ms / 1000;
    format!("{:02}:{:02}", (s / 3600) % 24, (s / 60) % 60)
}

/// A held attach slot. Dropped without [`Reservation::deliver`], it frees
/// the slot again.
pub struct Reservation {
    port: Arc<AttachPort>,
    delivered: bool,
    /// The port's generation at admission: an abandon since voids it.
    generation: u64,
    /// A spectator's place, not the slot.
    watcher: bool,
    uuid: Uuid,
}

impl Reservation {
    /// Hand the link over: it waits in the port for the bot app. A
    /// reservation voided by an abandon drops the link (the client is
    /// disconnected) and leaves the slot alone.
    pub fn deliver(mut self, link: ClientLink) {
        self.delivered = true;
        let mut slot = self.port.slot.lock();
        if self.port.generation.load(Ordering::Acquire) != self.generation {
            self.port.stale();
            return;
        }
        if self.watcher {
            let mut w = self.port.watchers.lock();
            w.unreserve(self.uuid);
            w.waiting.push_back((link, std::time::Instant::now()));
            self.port.watchers_waiting.store(true, Ordering::Release);
            drop(w);
            drop(slot);
            if let Some(w) = &*self.port.waker.lock() {
                w.wake();
            }
            return;
        }
        slot.waiting = Some((link, std::time::Instant::now()));
        self.port.link_waiting.store(true, Ordering::Release);
        drop(slot);
        // the bot app runs a frame at once, not at its next tick
        if let Some(w) = &*self.port.waker.lock() {
            w.wake();
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.delivered {
            if self.watcher {
                self.port.release_reserved(self.generation, self.uuid);
            } else {
                self.port.release_for(self.generation);
            }
        }
    }
}

impl AttachPort {
    pub fn status(&self) -> BotStatus {
        self.status.lock().clone()
    }

    /// The latest bot app's frame waker.
    pub fn set_waker(&self, w: azalea::FrameWake) {
        *self.waker.lock() = Some(w);
    }

    pub fn set_status(&self, s: BotStatus) {
        *self.status.lock() = s;
    }

    /// Replace the status from the previous one, under one lock (the owner
    /// and the bot thread both write it).
    pub fn update_status(&self, f: impl FnOnce(&BotStatus) -> BotStatus) {
        let mut s = self.status.lock();
        *s = f(&s);
    }

    /// The bot's name as the listener shows it.
    pub fn status_name(&self) -> String {
        self.status.lock().name.clone()
    }

    /// The bot's own profile (its app knows its tab entry).
    /// Whether the published profile is `p` (no clone).
    pub fn profile_is(&self, p: &GameProfile) -> bool {
        self.status.lock().profile.as_ref() == Some(p)
    }

    pub fn set_profile(&self, p: Option<GameProfile>) {
        self.status.lock().profile = p;
    }

    pub fn attached(&self) -> Option<AttachInfo> {
        self.slot.lock().attached.clone()
    }

    pub(crate) fn is_attached(&self) -> bool {
        self.slot.lock().attached.is_some()
    }

    pub fn set_motd(&self, motd: Option<String>) {
        *self.motd.lock() = motd;
    }

    pub fn set_favicon(&self, favicon: Option<String>) {
        *self.favicon.lock() = favicon;
    }

    pub fn favicon(&self) -> Option<String> {
        self.favicon.lock().clone()
    }

    /// The policy for the pilot `uuid` (`None`: the default for everyone
    /// without one of their own). Takes effect on the next packet.
    pub fn set_limits(&self, uuid: Option<Uuid>, limits: crate::action_limits::Limits) {
        self.limits.lock().set(uuid, limits);
        self.limits_gen.fetch_add(1, Ordering::Release);
    }

    pub fn clear_limits(&self, uuid: Uuid) {
        self.limits.lock().clear(uuid);
        self.limits_gen.fetch_add(1, Ordering::Release);
    }

    pub fn limits_for(&self, uuid: Uuid) -> std::sync::Arc<crate::action_limits::Limits> {
        self.limits.lock().get(uuid)
    }

    pub fn limits_gen(&self) -> u64 {
        self.limits_gen.load(Ordering::Acquire)
    }

    /// Keep the last `seconds` of chat, at most `max_count` messages
    /// (either 0: off and forgotten). `spectators`: spectators get it too.
    pub fn set_chat_history(&self, seconds: u32, max_count: usize, spectators: bool) {
        self.chat_history
            .lock()
            .configure(seconds, max_count, spectators);
    }

    pub fn chat_history_enabled(&self) -> bool {
        self.chat_history.lock().enabled()
    }

    /// Remember one chat message (its frame, as a client is sent it).
    pub fn record_chat(&self, now: std::time::Instant, frame: std::sync::Arc<[u8]>) {
        let mut h = self.chat_history.lock();
        if h.enabled() {
            h.record(now, frame);
        }
    }

    /// The kept chat, oldest first; empty when off (or for spectators when
    /// they aren't to get it).
    pub fn chat_history_frames(
        &self,
        now: std::time::Instant,
        spectator: bool,
    ) -> Vec<std::sync::Arc<[u8]>> {
        self.chat_history_frames_before(now, spectator, u64::MAX)
    }

    /// [`Self::chat_history_frames`] of the messages recorded before `seq`
    /// ([`Self::chat_seq`] at the client's T0): the rest reaches it live.
    pub fn chat_history_frames_before(
        &self,
        now: std::time::Instant,
        spectator: bool,
        seq: u64,
    ) -> Vec<std::sync::Arc<[u8]>> {
        let mut h = self.chat_history.lock();
        if !h.enabled() || (spectator && !h.for_spectators()) {
            return Vec::new();
        }
        h.frames_before(now, seq)
    }

    /// Messages recorded so far.
    pub fn chat_seq(&self) -> u64 {
        self.chat_history.lock().seq()
    }

    /// Coordinate obfuscation for `uuid` (`None`: the default). Applies to
    /// clients that connect afterwards.
    pub fn set_obf(&self, uuid: Option<Uuid>, mode: crate::obf::CoordObf) {
        let mut t = self.obf.lock();
        match uuid {
            Some(u) => {
                t.per_client.insert(u, mode);
            }
            None => t.default = mode,
        }
    }

    pub fn obf_for(&self, uuid: Uuid) -> crate::obf::CoordObf {
        let t = self.obf.lock();
        t.per_client.get(&uuid).copied().unwrap_or(t.default)
    }

    /// The status ping's description: the bot app's text, if it set one.
    pub fn description(&self) -> String {
        if let Some(motd) = self.motd.lock().as_ref() {
            return motd.clone();
        }
        let s = self.status.lock();
        let mut d = format!("{}: {}", s.name, s.state);
        drop(s);
        if self.is_attached() {
            d.push_str(" attached");
        }
        d
    }

    /// Admission of a client that may control the bot:
    /// [`AttachPort::admit_client`] with no spectating.
    pub fn admit(self: &Arc<Self>, uuid: Uuid, name: &str) -> Result<Reservation, String> {
        self.admit_client(uuid, name, true, false, 0)
    }

    /// Admission after auth, in a fixed order; the allow lists were
    /// checked by the caller (`control`: the client may control the bot,
    /// `spectate`: it may watch it, up to `max_spectators` at once). A
    /// client that may control and finds the slot free holds it; one that
    /// may only spectate holds it too while nobody watches (the bot's state
    /// is gathered for it); else it is admitted as a spectator. `Ok` holds
    /// the slot or a spectator place.
    pub fn admit_client(
        self: &Arc<Self>,
        uuid: Uuid,
        name: &str,
        control: bool,
        spectate: bool,
        max_spectators: usize,
    ) -> Result<Reservation, String> {
        let s = self.status();
        if !control && !spectate {
            return Err("Not on allow list.".into());
        }
        if !control && max_spectators == 0 {
            return Err(format!("{} takes no spectators.", s.name));
        }
        let mut slot = self.slot.lock();
        {
            let mut w = self.watchers.lock();
            if max_spectators > 0 {
                w.max = max_spectators;
            }
            if w.holds(uuid) {
                return Err(format!("You already are connected to {}.", s.name));
            }
        }
        if spectate {
            let watching = self.watchers.lock().total() > 0;
            if slot.attached.is_some() || (!control && watching) {
                return self.admit_watcher(&slot, &s, uuid, max_spectators);
            }
        }
        if let Some(a) = &slot.attached {
            return Err(format!(
                "{} already has a pilot (since {} UTC).",
                s.name,
                hhmm_utc(a.since)
            ));
        }
        let c = &self.registry;
        // The cap is claimed in one atomic step: ports each hold their own
        // slot lock, so a load followed by an add would let two accounts
        // both pass at `max - 1`.
        let max = c.max_attached.load(Ordering::SeqCst);
        if let Err(n) = c
            .attached
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < max).then_some(n + 1)
            })
        {
            return Err(format!(
                "Proxy busy ({n} clients attached in this process)."
            ));
        }
        let refusal = if !(c.margin_ok)() {
            Some("Proxy memory margin too small; try later.".to_owned())
        } else if s.joinable == Joinable::No || s.profile.is_none() {
            let next = s
                .next_attempt_s
                .map_or_else(|| "none".to_owned(), |n| n.to_string());
            Some(format!(
                "{} is not in a session (state {}, next attempt in {next} s).",
                s.name, s.state
            ))
        } else {
            None
        };
        if let Some(text) = refusal {
            // give the claimed slot back
            c.attached.fetch_sub(1, Ordering::SeqCst);
            return Err(text);
        }
        c.taken.fetch_add(1, Ordering::SeqCst);
        slot.seq += 1;
        slot.attached = Some(AttachInfo {
            uuid,
            name: name.into(),
            since: now_ms(),
            phase: AttachPhase::Config,
            refresh: None,
            spectator_only: !control,
        });
        let generation = self.generation.load(Ordering::Acquire);
        drop(slot);
        Ok(Reservation {
            port: self.clone(),
            delivered: false,
            generation,
            watcher: false,
            uuid,
        })
    }

    fn admit_watcher(
        self: &Arc<Self>,
        slot: &Slot,
        s: &BotStatus,
        uuid: Uuid,
        max_spectators: usize,
    ) -> Result<Reservation, String> {
        let c = &self.registry;
        if s.joinable == Joinable::No || s.profile.is_none() {
            return Err(format!(
                "{} is not in a session (state {}).",
                s.name, s.state
            ));
        }
        if !(c.margin_ok)() {
            return Err("Proxy memory margin too small; try later.".to_owned());
        }
        let mut w = self.watchers.lock();
        let same = slot.attached.as_ref().is_some_and(|a| a.uuid == uuid) || w.holds(uuid);
        if same {
            return Err(format!("You already are connected to {}.", s.name));
        }
        let occupant = usize::from(slot.attached.as_ref().is_some_and(|a| a.spectator_only));
        if w.total() + occupant >= max_spectators {
            return Err(format!(
                "{} has {max_spectators} spectators already.",
                s.name
            ));
        }
        // spectators are not counted in the process cap of attached
        // clients: they carry no replay state of their own to keep, and
        // their queues are bounded
        w.reserved.push(uuid);
        Ok(Reservation {
            port: self.clone(),
            delivered: false,
            generation: self.generation.load(Ordering::Acquire),
            watcher: true,
            uuid,
        })
    }

    /// The bot app takes the waiting link, if any. Without one it reads one
    /// flag and takes no lock (it runs every `Update`).
    ///
    /// Unchecked: no port generation. A bot app (or anything acting for
    /// one) calls the `_for(generation)` form, so an app the owner abandoned
    /// can't act on the next app's attach.
    pub fn take_link(&self) -> Option<ClientLink> {
        if !self.link_waiting.load(Ordering::Acquire) {
            return None;
        }
        let mut slot = self.slot.lock();
        self.link_waiting.store(false, Ordering::Release);
        slot.waiting.take().map(|(l, _)| l)
    }

    /// [`AttachPort::take_link`] for an app made in `generation`: nothing
    /// for an app the owner abandoned.
    pub fn take_link_for(&self, generation: u64) -> Option<ClientLink> {
        if !self.link_waiting.load(Ordering::Acquire) {
            return None;
        }
        let mut slot = self.slot.lock();
        if self.generation.load(Ordering::Acquire) != generation {
            return None;
        }
        self.link_waiting.store(false, Ordering::Release);
        slot.waiting.take().map(|(l, _)| l)
    }

    /// The port's generation: a bot app takes it when it's made.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// The owner gave up the bot app that holds this port's attach (it
    /// abandoned the app's stuck thread, so the app and its proxy never
    /// drop): free the slot and any waiting link, and void everything the
    /// old app and earlier reservations could still do. `true` if an attach
    /// was freed.
    pub fn abandon(&self) -> bool {
        let mut slot = self.slot.lock();
        self.abandon_locked(&mut slot)
    }

    /// [`AttachPort::abandon`] for an app made in `generation`, checked and
    /// done under one lock: `None` (a no-op, counted as stale) once the port
    /// has left that generation (an earlier abandon already gave that app's
    /// attach up; a second one would void the next app's), else whether an
    /// attach was freed. The owner's only way to give an app's attach up.
    pub fn abandon_for(&self, generation: u64) -> Option<bool> {
        let mut slot = self.slot.lock();
        if self.generation.load(Ordering::Acquire) != generation {
            self.stale();
            return None;
        }
        Some(self.abandon_locked(&mut slot))
    }

    fn abandon_locked(&self, slot: &mut Slot) -> bool {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.clear_watchers();
        slot.waiting = None;
        slot.armed = None;
        self.link_waiting.store(false, Ordering::Release);
        self.free_attach(slot)
    }

    /// The one place an attach slot is freed (under the slot lock): `true`
    /// if one was held. Every path (detach, a reservation dropped, a link
    /// never taken, the panic fallback, an abandon) comes through here, so a
    /// slot is freed at most once and the counts follow.
    fn free_attach(&self, slot: &mut Slot) -> bool {
        // a detach armed for this attach goes with it
        slot.armed = None;
        if slot.attached.take().is_none() {
            return false;
        }
        // what was meant for this client is not the next one's (spectators
        // still read theirs)
        if self.watchers.lock().active.is_empty() {
            self.notices.lock().clear();
            self.client_packets.lock().clear();
            self.commands.lock().clear();
        }
        self.registry.attached.fetch_sub(1, Ordering::SeqCst);
        self.registry.freed.fetch_add(1, Ordering::SeqCst);
        true
    }

    /// Every spectator goes (the waiting links are dropped).
    fn clear_watchers(&self) {
        let mut w = self.watchers.lock();
        *w = Watchers::default();
        self.watchers_waiting.store(false, Ordering::Release);
    }

    /// Every spectator of an app made in `generation` goes (the app is
    /// going, or its proxy panicked).
    pub fn clear_watchers_for(&self, generation: u64) {
        let _slot = self.slot.lock();
        if self.generation.load(Ordering::Acquire) != generation {
            self.stale();
            return;
        }
        let mut w = self.watchers.lock();
        // reservations are the acceptor's still
        let reserved = std::mem::take(&mut w.reserved);
        let max = w.max;
        *w = Watchers::default();
        w.reserved = reserved;
        w.max = max;
        self.watchers_waiting.store(false, Ordering::Release);
    }

    /// A spectator's reservation that never delivered its link.
    fn release_reserved(&self, generation: u64, uuid: Uuid) {
        let _slot = self.slot.lock();
        if self.generation.load(Ordering::Acquire) != generation {
            self.stale();
            return;
        }
        self.watchers.lock().unreserve(uuid);
    }

    /// Spectators waiting for the bot app (no lock).
    pub fn watchers_waiting(&self) -> bool {
        self.watchers_waiting.load(Ordering::Acquire)
    }

    /// The bot app takes the spectators' links (they are listed as
    /// watching from now on). Nothing for an app the owner abandoned.
    pub fn take_watcher_links_for(&self, generation: u64) -> Vec<ClientLink> {
        if !self.watchers_waiting.load(Ordering::Acquire) {
            return Vec::new();
        }
        let _slot = self.slot.lock();
        if self.generation.load(Ordering::Acquire) != generation {
            return Vec::new();
        }
        let mut w = self.watchers.lock();
        self.watchers_waiting.store(false, Ordering::Release);
        let links: Vec<ClientLink> = w.waiting.drain(..).map(|(l, _)| l).collect();
        for l in &links {
            w.active.push(SpectatorInfo {
                uuid: l.uuid,
                name: l.name.clone(),
                since: now_ms(),
            });
        }
        links
    }

    /// Close the spectator links no bot app took within `ttl`; the places
    /// are freed. Called by the owner.
    pub fn expire_watchers(&self, ttl: std::time::Duration) -> Vec<ClientLink> {
        if !self.watchers_waiting.load(Ordering::Acquire) {
            return Vec::new();
        }
        let _slot = self.slot.lock();
        let mut w = self.watchers.lock();
        let mut out = Vec::new();
        let mut keep = VecDeque::new();
        for (l, at) in w.waiting.drain(..) {
            if at.elapsed() >= ttl {
                out.push(l);
            } else {
                keep.push_back((l, at));
            }
        }
        w.waiting = keep;
        self.watchers_waiting
            .store(!w.waiting.is_empty(), Ordering::Release);
        out
    }

    /// A spectator left: its place is freed (`false` if it wasn't listed,
    /// or the app was abandoned).
    pub fn watcher_gone_for(&self, generation: u64, uuid: Uuid) -> bool {
        let slot = self.slot.lock();
        if self.generation.load(Ordering::Acquire) != generation {
            self.stale();
            return false;
        }
        let mut w = self.watchers.lock();
        let Some(i) = w.active.iter().position(|a| a.uuid == uuid) else {
            return false;
        };
        w.active.remove(i);
        if slot.attached.is_none() && w.active.is_empty() {
            self.notices.lock().clear();
            self.client_packets.lock().clear();
            self.commands.lock().clear();
        }
        true
    }

    /// The controller holding the slot (`uuid`, `since`) becomes a
    /// spectator: the slot is freed. `false` if the slot isn't held by that
    /// attach.
    pub fn convert_to_spectator_for(&self, generation: u64, uuid: Uuid, since: u64) -> bool {
        let mut slot = self.slot.lock();
        if self.generation.load(Ordering::Acquire) != generation {
            self.stale();
            return false;
        }
        {
            let w = self.watchers.lock();
            if w.total() >= w.max || w.holds(uuid) {
                return false;
            }
        }
        let Some(a) = slot
            .attached
            .take_if(|a| a.uuid == uuid && a.since == since)
        else {
            return false;
        };
        slot.armed = None;
        slot.waiting = None;
        self.link_waiting.store(false, Ordering::Release);
        self.registry.freed.fetch_add(1, Ordering::SeqCst);
        self.registry.attached.fetch_sub(1, Ordering::SeqCst);
        let mut w = self.watchers.lock();
        w.spectate = None;
        w.active.push(SpectatorInfo {
            uuid,
            name: a.name,
            since: now_ms(),
        });
        true
    }

    /// The spectator `uuid` takes the free slot: `false` if the slot is
    /// held or it isn't a spectator.
    pub fn promote_spectator_for(&self, generation: u64, uuid: Uuid) -> bool {
        let mut slot = self.slot.lock();
        if self.generation.load(Ordering::Acquire) != generation {
            self.stale();
            return false;
        }
        if slot.attached.is_some() {
            return false;
        }
        let mut w = self.watchers.lock();
        let Some(i) = w.active.iter().position(|a| a.uuid == uuid) else {
            return false;
        };
        let max = self.registry.max_attached.load(Ordering::SeqCst);
        if self
            .registry
            .attached
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < max).then_some(n + 1)
            })
            .is_err()
        {
            return false;
        }
        let info = w.active.remove(i);
        self.registry.taken.fetch_add(1, Ordering::SeqCst);
        slot.seq += 1;
        slot.attached = Some(AttachInfo {
            uuid,
            name: info.name,
            since: now_ms(),
            phase: AttachPhase::Config,
            refresh: None,
            spectator_only: false,
        });
        true
    }

    /// The most spectators at once (a controller that spectates counts too).
    pub fn set_spectator_cap(&self, n: usize) {
        self.watchers.lock().max = n;
    }

    /// The spectators now.
    pub fn spectators(&self) -> Vec<SpectatorInfo> {
        self.watchers.lock().active.clone()
    }

    /// The controller gives control back and stays as a spectator: asked
    /// for the attach holding the slot, `false` if none does.
    pub fn request_spectate(&self) -> bool {
        let slot = self.slot.lock();
        if slot.attached.is_none() {
            return false;
        }
        self.watchers.lock().spectate = Some(slot.seq);
        true
    }

    /// The spectator takes control (carried out when the slot is free).
    /// `false` if `uuid` isn't a spectator.
    pub fn request_control(&self, uuid: Uuid) -> bool {
        let mut w = self.watchers.lock();
        if !w.active.iter().any(|a| a.uuid == uuid) {
            return false;
        }
        w.control = Some(uuid);
        true
    }

    /// Disconnect the spectator `uuid`; `false` if it isn't one.
    pub fn request_kick(&self, uuid: Uuid) -> bool {
        let mut w = self.watchers.lock();
        if !w.active.iter().any(|a| a.uuid == uuid) {
            return false;
        }
        if !w.kicks.contains(&uuid) {
            w.kicks.push(uuid);
        }
        true
    }

    /// What was asked for the spectators, taken by an app made in
    /// `generation`.
    pub fn take_spectator_requests_for(&self, generation: u64) -> SpectatorRequests {
        let slot = self.slot.lock();
        if self.generation.load(Ordering::Acquire) != generation {
            return SpectatorRequests::default();
        }
        let mut w = self.watchers.lock();
        let spectate = w
            .spectate
            .take()
            .is_some_and(|seq| slot.attached.is_some() && seq == slot.seq);
        SpectatorRequests {
            spectate,
            control: w.control.take(),
            kicks: std::mem::take(&mut w.kicks),
        }
    }

    /// Spectators follow the bot's view (the camera is locked to the bot's
    /// player) or fly free.
    pub fn set_follow(&self, follow: bool) {
        self.follow.store(follow, Ordering::Relaxed);
    }

    pub fn follow(&self) -> bool {
        self.follow.load(Ordering::Relaxed)
    }

    /// A slot call refused for a stale generation (counted).
    fn stale(&self) {
        self.registry.stale.fetch_add(1, Ordering::SeqCst);
    }

    /// Whether a delivered link waits for the bot app (no lock).
    pub fn link_waiting(&self) -> bool {
        self.link_waiting.load(Ordering::Acquire)
    }

    /// Whether the bot app holds a signature mirror (tests: the lazy
    /// mirror).
    #[doc(hidden)]
    pub fn mirror_live(&self) -> bool {
        self.mirror_live.load(Ordering::Relaxed)
    }

    pub(crate) fn set_mirror_live(&self, live: bool) {
        self.mirror_live.store(live, Ordering::Relaxed);
    }

    /// Close a link no bot app took within `ttl` (normally [`WAITING_TTL`]:
    /// the bot never got to a session): the slot is freed. Called by the
    /// owner.
    pub fn expire_waiting(&self, ttl: std::time::Duration) -> Option<ClientLink> {
        let mut slot = self.slot.lock();
        if slot
            .waiting
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() >= ttl)
        {
            let link = slot.waiting.take().map(|(l, _)| l);
            self.link_waiting.store(false, Ordering::Release);
            self.free_attach(&mut slot);
            return link;
        }
        None
    }

    /// Take the link of a client that waits for the bot app while a detach
    /// is armed for it (now, or at [`AttachPhase::Config`], where a waiting
    /// client is): the slot is freed. Called by the owner, since no proxy
    /// runs for a link nobody took.
    pub fn take_waiting_if_armed(&self) -> Option<ClientLink> {
        let mut slot = self.slot.lock();
        slot.waiting.as_ref()?;
        if !slot.armed().is_some_and(|a| a.due_in(AttachPhase::Config)) {
            return None;
        }
        let link = slot.waiting.take().map(|(l, _)| l);
        self.link_waiting.store(false, Ordering::Release);
        self.free_attach(&mut slot);
        link
    }

    /// Arm a detach for `phase` (a detach request at a phase), or
    /// detach now (`None`: applied at the next proxy run).
    ///
    /// It is armed for the attach holding the slot now, checked and set
    /// under one lock: `false` (nothing armed) if no attach holds it. An
    /// armed detach is carried out at the attach's next proxy run (or at
    /// `phase`), whatever its phase, and goes with that attach: if the
    /// attach ends first it is dropped, never applied to the next one.
    pub fn arm_detach(&self, phase: Option<AttachPhase>) -> bool {
        let mut slot = self.slot.lock();
        if slot.attached.is_none() {
            return false;
        }
        slot.armed = Some(Armed {
            phase: phase.map_or(ArmedPhase::Now, ArmedPhase::At),
            at: std::time::Instant::now(),
            seq: slot.seq,
        });
        true
    }

    /// The armed detach, if it is for the attach in the slot and hasn't
    /// expired (else it is dropped).
    pub fn armed(&self) -> Option<ArmedPhase> {
        self.slot.lock().armed()
    }

    /// Drop an armed detach.
    ///
    /// Unchecked: no port generation. A bot app (or anything acting for
    /// one) calls the `_for(generation)` form, so an app the owner abandoned
    /// can't act on the next app's attach.
    pub fn disarm(&self) {
        self.slot.lock().armed = None;
    }

    pub fn intervention(&self, i: Intervention) {
        let mut v = self.interventions.lock();
        if v.len() >= INTERVENTIONS_KEPT {
            v.remove(0);
        }
        v.push(i);
        self.events_pending.store(true, Ordering::Release);
    }

    /// Whether something was pushed since the last call.
    pub fn take_events_pending(&self) -> bool {
        self.events_pending.swap(false, Ordering::Acquire)
    }

    /// Interventions since the last call (the owner logs and forwards them).
    pub fn take_interventions(&self) -> Vec<Intervention> {
        std::mem::take(&mut *self.interventions.lock())
    }

    /// An alert for the owner; the latest [`ALERTS_KEPT`] wait.
    pub fn alert(&self, text: String) {
        let mut a = self.alerts.lock();
        if a.len() >= ALERTS_KEPT {
            a.pop_front();
        }
        a.push_back(text);
        self.events_pending.store(true, Ordering::Release);
    }

    pub fn take_alerts(&self) -> Vec<String> {
        self.alerts.lock().drain(..).collect()
    }

    /// A system message for the attached client, if one is attached.
    pub fn notice(&self, text: String) {
        let slot = self.slot.lock();
        if slot.attached.is_some() || !self.watchers.lock().active.is_empty() {
            let mut n = self.notices.lock();
            if n.len() >= NOTICES_KEPT {
                n.remove(0);
            }
            n.push(text);
        }
    }

    pub fn take_notices(&self) -> Vec<String> {
        std::mem::take(&mut *self.notices.lock())
    }

    /// Packets for the attached client only (the server never sees them),
    /// sent in order once the client is settled in play. Dropped if nobody
    /// is attached. One call is one batch: if it doesn't fit behind what is
    /// waiting, what is waiting goes, so a batch is never cut (a batch that
    /// alone is over the cap is dropped).
    pub fn send_to_client(
        &self,
        packets: impl IntoIterator<Item = azalea::protocol::packets::game::ClientboundGamePacket>,
    ) {
        let slot = self.slot.lock();
        if slot.attached.is_none() && self.watchers.lock().active.is_empty() {
            return;
        }
        let batch: Vec<_> = packets.into_iter().collect();
        if batch.len() > CLIENT_PACKETS_KEPT {
            return;
        }
        let mut q = self.client_packets.lock();
        if q.len() + batch.len() > CLIENT_PACKETS_KEPT {
            q.clear();
        }
        q.extend(batch);
    }

    pub fn take_client_packets(
        &self,
    ) -> Vec<azalea::protocol::packets::game::ClientboundGamePacket> {
        std::mem::take(&mut *self.client_packets.lock())
    }

    pub fn set_command_prefix(&self, prefix: Option<String>) {
        *self.command_prefix.lock() = prefix;
    }

    /// Command names (first word, case ignored) that belong to the bot app
    /// besides the prefix.
    pub fn set_app_commands(&self, names: impl IntoIterator<Item = String>) {
        *self.app_commands.lock() = names
            .into_iter()
            .filter(|n| !n.is_empty())
            .map(|n| n.to_ascii_lowercase())
            .collect();
    }

    pub fn set_chat_prefix(&self, prefix: Option<String>) {
        *self.chat_prefix.lock() = prefix.filter(|p| !p.is_empty());
    }

    /// The command (without its slash) belongs to the bot app: it is
    /// `prefix` or starts with `prefix `, or its first word is one of the
    /// app's command names.
    pub fn is_app_command(&self, command: &str) -> bool {
        let head = command.split(' ').next().unwrap_or("");
        if head.is_empty() {
            return false;
        }
        let prefixed = self
            .command_prefix
            .lock()
            .as_deref()
            .is_some_and(|p| !p.is_empty() && head.eq_ignore_ascii_case(p));
        prefixed || {
            let names = self.app_commands.lock();
            !names.is_empty() && names.contains(&head.to_ascii_lowercase())
        }
    }

    /// The chat message starts with the app's chat prefix: the text after
    /// it (leading spaces cut), else `None`.
    pub fn app_chat<'a>(&self, message: &'a str) -> Option<&'a str> {
        let prefix = self.chat_prefix.lock();
        let rest = message.strip_prefix(prefix.as_deref()?)?;
        Some(rest.trim_start())
    }

    /// A command for the bot app, from nobody in particular.
    pub fn push_command(&self, command: String) {
        self.push_command_from(Uuid::nil(), "", false, command);
    }

    /// A command for the bot app, from the pilot or a spectator.
    pub fn push_command_from(&self, uuid: Uuid, name: &str, spectator: bool, text: String) {
        let mut c = self.commands.lock();
        if c.len() >= COMMANDS_KEPT {
            c.remove(0);
        }
        c.push(AppCommand {
            text,
            uuid,
            name: name.to_owned(),
            spectator,
        });
    }

    /// The commands without who sent them (see
    /// [`AttachPort::take_app_commands`]).
    pub fn take_commands(&self) -> Vec<String> {
        self.take_app_commands()
            .into_iter()
            .map(|c| c.text)
            .collect()
    }

    pub fn take_app_commands(&self) -> Vec<AppCommand> {
        std::mem::take(&mut *self.commands.lock())
    }

    /// The process's login-data store.
    pub fn store(&self) -> &Arc<crate::store::SharedStore> {
        &self.store
    }

    pub fn count(&self, name: &str, n: u64) {
        if n > 0 {
            let mut c = self.counters.lock();
            // the key is allocated only for a first count
            if let Some(v) = c.get_mut(name) {
                *v += n;
            } else {
                c.insert(name.into(), n);
            }
        }
    }

    /// `count` for `prefix{label}`, with the key built in a reused buffer
    /// (a per-frame call allocates nothing once the counter exists).
    pub fn count_labeled(&self, prefix: &str, label: &str, n: u64) {
        thread_local! {
            static KEY: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
        }
        KEY.with(|k| {
            let mut k = k.borrow_mut();
            k.clear();
            k.push_str(prefix);
            k.push('{');
            k.push_str(label);
            k.push('}');
            self.count(&k, n);
        });
    }

    pub fn counters(&self) -> std::collections::BTreeMap<String, u64> {
        self.counters.lock().clone()
    }

    pub fn counter(&self, name: &str) -> u64 {
        self.counters.lock().get(name).copied().unwrap_or(0)
    }

    /// The process's refresh slot and ignore memory.
    pub fn process_refresh(&self) -> &Arc<crate::refresh::ProcessRefresh> {
        &self.registry.refresh
    }

    /// The account's refresh history (rate limits).
    pub fn refresh_history(&self) -> parking_lot::MutexGuard<'_, crate::refresh::History> {
        self.refresh_history.lock()
    }

    /// The attach's refresh result, for the owner.
    pub fn set_refresh(&self, outcome: &str) {
        if let Some(a) = &mut self.slot.lock().attached {
            a.refresh = Some(outcome.to_owned());
        }
    }

    /// [`AttachPort::set_phase`], [`AttachPort::set_refresh`],
    /// [`AttachPort::armed`] and [`AttachPort::disarm`] by an app made in
    /// `generation`: nothing (`None`) once the owner abandoned it, so a woken
    /// abandoned app can't write the next attach's phase or refresh record,
    /// or take a detach armed for it.
    pub fn set_phase_for(&self, generation: u64, phase: AttachPhase) {
        let mut slot = self.slot.lock();
        if self.generation.load(Ordering::Acquire) == generation
            && let Some(a) = &mut slot.attached
        {
            a.phase = phase;
        }
    }

    pub fn set_refresh_for(&self, generation: u64, outcome: &str) {
        let mut slot = self.slot.lock();
        if self.generation.load(Ordering::Acquire) == generation
            && let Some(a) = &mut slot.attached
        {
            a.refresh = Some(outcome.to_owned());
        }
    }

    pub fn armed_for(&self, generation: u64) -> Option<ArmedPhase> {
        let mut slot = self.slot.lock();
        if self.generation.load(Ordering::Acquire) != generation {
            return None;
        }
        slot.armed()
    }

    pub fn disarm_for(&self, generation: u64) {
        let mut slot = self.slot.lock();
        if self.generation.load(Ordering::Acquire) == generation {
            slot.armed = None;
        }
    }

    pub fn set_phase(&self, phase: AttachPhase) {
        if let Some(a) = &mut self.slot.lock().attached {
            a.phase = phase;
        }
    }

    /// Free the slot only if it still holds the attach `(uuid, since)`
    /// (the panic fallback: the detach may have freed it already, and the
    /// acceptor given it to the next client since). True if freed.
    ///
    /// Unchecked: no port generation. A bot app (or anything acting for
    /// one) calls the `_for(generation)` form, so an app the owner abandoned
    /// can't act on the next app's attach.
    pub fn release_if(&self, uuid: Uuid, since: u64) -> bool {
        let mut slot = self.slot.lock();
        self.release_if_locked(&mut slot, uuid, since)
    }

    /// [`AttachPort::release_if`] by an app made in `generation`: nothing
    /// (counted as stale) once the owner abandoned it. The panic fallback of
    /// a woken abandoned app read the port's attach, which is the next
    /// app's by then; without the check it freed that attach.
    pub fn release_if_for(&self, generation: u64, uuid: Uuid, since: u64) -> bool {
        let mut slot = self.slot.lock();
        if self.generation.load(Ordering::Acquire) != generation {
            self.stale();
            return false;
        }
        self.release_if_locked(&mut slot, uuid, since)
    }

    fn release_if_locked(&self, slot: &mut Slot, uuid: Uuid, since: u64) -> bool {
        if !slot
            .attached
            .as_ref()
            .is_some_and(|a| a.uuid == uuid && a.since == since)
        {
            return false;
        }
        slot.waiting = None;
        self.link_waiting.store(false, Ordering::Release);
        self.free_attach(slot)
    }

    /// [`AttachPort::release`] by an app or reservation made in
    /// `generation`: nothing once the owner abandoned it.
    pub fn release_for(&self, generation: u64) {
        let mut slot = self.slot.lock();
        if self.generation.load(Ordering::Acquire) != generation {
            self.stale();
            return;
        }
        slot.waiting = None;
        self.link_waiting.store(false, Ordering::Release);
        self.free_attach(&mut slot);
    }

    /// Free the slot (detach, abort, or a link never taken).
    ///
    /// Unchecked: no port generation. A bot app (or anything acting for
    /// one) calls the `_for(generation)` form, so an app the owner abandoned
    /// can't act on the next app's attach.
    pub fn release(&self) {
        let mut slot = self.slot.lock();
        slot.waiting = None;
        self.link_waiting.store(false, Ordering::Release);
        self.free_attach(&mut slot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A detach is armed for the attach that holds the slot, or not at all.
    /// One armed just as an attach ended (the handle saw the attach, then
    /// the proxy freed the slot and disarmed, then the arm landed) used to
    /// stay armed and drop the next client at its first proxy run; that
    /// client's own detach request then found nobody attached.
    #[test]
    fn an_armed_detach_belongs_to_its_attach() {
        let r = Registry::new(2, || true);
        let p = r.port("A");
        joinable(&p);
        assert!(!p.arm_detach(None), "nothing attached: nothing armed");
        assert_eq!(p.armed(), None);

        let (l1, _k1) = link(1);
        p.admit(Uuid::from_u128(1), "a").unwrap().deliver(l1);
        let app = p.generation();
        assert!(p.arm_detach(None));
        assert_eq!(p.armed_for(app), Some(ArmedPhase::Now));
        // the attach ends for its own reason, before the proxy took the arm
        p.release_for(app);
        assert_eq!(p.armed_for(app), None, "freed with its attach");
        let (l2, _k2) = link(2);
        p.admit(Uuid::from_u128(2), "b").unwrap().deliver(l2);
        assert_eq!(p.armed_for(app), None, "the next attach is not armed");

        // a late arm (raced the end of the first attach) can't be told apart
        // by time alone: it is keyed to the attach it saw
        assert!(p.arm_detach(None));
        p.release_for(app);
        let (l3, _k3) = link(3);
        p.admit(Uuid::from_u128(3), "c").unwrap().deliver(l3);
        assert_eq!(p.armed_for(app), None);
    }

    /// The cap on attached clients is claimed atomically: accounts have a
    /// slot lock each, so a check-then-add let several pass at `max - 1`.
    #[test]
    fn concurrent_admissions_never_pass_the_cap() {
        const PORTS: usize = 16;
        for _ in 0..20 {
            let r = Registry::new(1, || true);
            let ports: Vec<_> = (0..PORTS).map(|i| r.port(&format!("A{i}"))).collect();
            for p in &ports {
                joinable(p);
            }
            let barrier = std::sync::Barrier::new(PORTS);
            let won = std::thread::scope(|sc| {
                let hs: Vec<_> = ports
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        let barrier = &barrier;
                        sc.spawn(move || {
                            barrier.wait();
                            p.admit(Uuid::from_u128(i as u128), "p").ok()
                        })
                    })
                    .collect();
                hs.into_iter()
                    .filter_map(|h| h.join().unwrap())
                    .collect::<Vec<_>>()
            });
            assert_eq!(won.len(), 1);
            assert_eq!(r.attached(), 1);
            drop(won);
            assert_eq!(r.attached(), 0, "the reservation frees its slot");
        }
    }

    /// A refused admission (not in a session) gives its claimed count back.
    #[test]
    fn a_refused_admission_leaves_the_count_alone() {
        let r = Registry::new(1, || true);
        let p = r.port("A");
        assert!(p.admit(Uuid::from_u128(1), "p").is_err());
        assert_eq!(r.attached(), 0);
        joinable(&p);
        assert!(p.admit(Uuid::from_u128(1), "p").is_ok());
    }

    /// A client waiting for the bot app is let go once a detach is armed:
    /// no proxy runs for it, so the owner takes the link.
    #[test]
    fn an_armed_detach_takes_a_waiting_link() {
        let r = Registry::new(1, || true);
        let p = r.port("A");
        joinable(&p);
        let (l, _k) = link(1);
        p.admit(Uuid::from_u128(1), "p").unwrap().deliver(l);
        assert!(p.take_waiting_if_armed().is_none(), "nothing armed");
        // armed for a later phase: not due while waiting
        assert!(p.arm_detach(Some(AttachPhase::Human)));
        assert!(p.take_waiting_if_armed().is_none());
        assert!(p.arm_detach(None));
        assert!(p.take_waiting_if_armed().is_some());
        assert!(!p.link_waiting());
        assert!(p.attached().is_none(), "slot freed");
        assert_eq!(r.attached(), 0);
        assert_eq!(p.armed(), None);
    }

    #[test]
    fn notices_are_bounded() {
        let r = Registry::new(1, || true);
        let p = r.port("A");
        joinable(&p);
        p.notice("dropped: nobody attached".into());
        assert!(p.take_notices().is_empty());
        let (l, _k) = link(1);
        p.admit(Uuid::from_u128(1), "p").unwrap().deliver(l);
        for i in 0..NOTICES_KEPT + 5 {
            p.notice(format!("n{i}"));
        }
        let got = p.take_notices();
        assert_eq!(got.len(), NOTICES_KEPT);
        assert_eq!(got[0], "n5");
    }

    #[test]
    fn client_packets_need_an_attach_and_are_bounded() {
        use azalea::protocol::packets::game::{ClientboundGamePacket, ClientboundRemoveEntities};
        let remove = |i: i32| {
            ClientboundGamePacket::RemoveEntities(ClientboundRemoveEntities {
                entity_ids: vec![azalea::core::entity_id::MinecraftEntityId(i)],
            })
        };
        let r = Registry::new(1, || true);
        let p = r.port("A");
        joinable(&p);
        p.send_to_client([remove(0)]);
        assert!(p.take_client_packets().is_empty(), "nobody attached");
        let (l, _k) = link(1);
        p.admit(Uuid::from_u128(1), "p").unwrap().deliver(l);
        p.send_to_client((0..CLIENT_PACKETS_KEPT as i32 + 5).map(remove));
        assert!(
            p.take_client_packets().is_empty(),
            "a batch over the cap goes"
        );
        p.send_to_client((0..10).map(remove));
        p.send_to_client((10..CLIENT_PACKETS_KEPT as i32 + 5).map(remove));
        let got = p.take_client_packets();
        assert_eq!(got.len(), CLIENT_PACKETS_KEPT - 5, "the new batch, whole");
        assert_eq!(got[0], remove(10));
        p.send_to_client([remove(1)]);
        p.notice("hi".into());
        p.push_command("pp".into());
        p.release();
        assert!(p.take_client_packets().is_empty(), "gone with the attach");
        assert!(p.take_notices().is_empty());
        assert!(p.take_commands().is_empty());
    }

    #[test]
    fn app_commands_match_the_prefix_and_are_bounded() {
        let r = Registry::new(1, || true);
        let p = r.port("A");
        assert!(
            !p.is_app_command("pp status"),
            "no prefix: all to the server"
        );
        p.set_command_prefix(Some("pp".into()));
        assert!(p.is_app_command("pp"));
        assert!(p.is_app_command("pp status"));
        assert!(!p.is_app_command("ppx status"));
        assert!(!p.is_app_command("msg pp hi"));
        assert!(p.is_app_command("PP Status"), "case doesn't matter");
        for i in 0..COMMANDS_KEPT + 3 {
            p.push_command(format!("pp {i}"));
        }
        let got = p.take_commands();
        assert_eq!(got.len(), COMMANDS_KEPT);
        assert_eq!(got[0], "pp 3");
        assert!(p.take_commands().is_empty());
    }

    #[test]
    fn app_command_names_and_the_chat_prefix() {
        let r = Registry::new(1, || true);
        let p = r.port("A");
        assert!(!p.is_app_command("status"));
        assert_eq!(
            p.app_chat("!status"),
            None,
            "no chat prefix: all to the server"
        );
        p.set_app_commands(["Status".to_owned(), "set".to_owned(), String::new()]);
        assert!(p.is_app_command("status"));
        assert!(p.is_app_command("STATUS on"));
        assert!(p.is_app_command("set a b"));
        assert!(!p.is_app_command("statusx"));
        assert!(
            !p.is_app_command("home"),
            "names not listed stay the server's"
        );
        assert!(!p.is_app_command(""));
        assert!(!p.is_app_command(" status"));
        p.set_command_prefix(Some("pp".into()));
        assert!(p.is_app_command("pp home"), "the prefix still works");
        p.set_app_commands([]);
        assert!(!p.is_app_command("status"));
        p.set_chat_prefix(Some("!".into()));
        assert_eq!(p.app_chat("!status on"), Some("status on"));
        assert_eq!(p.app_chat("!  status"), Some("status"));
        assert_eq!(p.app_chat("!"), Some(""));
        assert_eq!(p.app_chat("hi !status"), None);
        assert_eq!(p.app_chat("status"), None);
        p.set_chat_prefix(Some(String::new()));
        assert_eq!(p.app_chat("!status"), None, "empty is off");
    }

    #[test]
    fn alerts_wait_for_the_host_bounded() {
        let r = Registry::new(1, || true);
        let p = r.port("A");
        for i in 0..ALERTS_KEPT + 5 {
            p.alert(format!("a{i}"));
        }
        let got = p.take_alerts();
        assert_eq!(got.len(), ALERTS_KEPT);
        assert_eq!(
            got.last().map(String::as_str),
            Some(format!("a{}", ALERTS_KEPT + 4).as_str())
        );
        assert!(p.take_alerts().is_empty());
    }

    fn link(uuid: u128) -> (ClientLink, std::net::TcpListener) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let s = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let peer = l.local_addr().unwrap();
        (
            ClientLink {
                stream: s,
                codec: crate::codec::FrameCodec::default(),
                peer,
                uuid: Uuid::from_u128(uuid),
                name: "p".into(),
            },
            l,
        )
    }

    /// An owner that gives up a stuck bot thread leaves its app behind, so
    /// the app's proxy never drops and never frees the slot: every later
    /// pilot was refused ("already has a pilot") until the process restarted.
    /// The owner abandons the port's attach; anything the old app does later
    /// (if its thread ever runs again) can't touch the next attach.
    #[test]
    fn an_abandoned_attach_frees_the_slot_and_the_old_app_cannot_touch_the_next() {
        let r = Registry::new(1, || true);
        let p = r.port("Bot");
        joinable(&p);
        let old_app = p.generation();
        let (l1, _k1) = link(9);
        p.admit(Uuid::from_u128(9), "p").unwrap().deliver(l1);
        assert!(p.take_link_for(old_app).is_some(), "the old app took it");
        // the old app's thread is abandoned holding the attach
        assert!(p.admit(Uuid::from_u128(10), "q").is_err());
        assert!(p.abandon(), "the attach was freed");
        assert_eq!(r.attached(), 0);
        // the next app's pilot gets in
        let new_app = p.generation();
        assert_ne!(new_app, old_app);
        let (l2, _k2) = link(10);
        p.admit(Uuid::from_u128(10), "q").unwrap().deliver(l2);
        // the old app wakes: it can neither take the link nor free the slot,
        // write the new attach's phase or refresh record, or take (or drop) a
        // detach armed for it
        assert!(p.take_link_for(old_app).is_none());
        p.release_for(old_app);
        assert_eq!(p.attached().map(|a| a.uuid), Some(Uuid::from_u128(10)));
        p.set_phase_for(new_app, AttachPhase::Chunks);
        p.set_phase_for(old_app, AttachPhase::Human);
        p.set_refresh_for(old_app, "old");
        let a = p.attached().unwrap();
        assert_eq!((a.phase, a.refresh), (AttachPhase::Chunks, None));
        p.arm_detach(Some(AttachPhase::Human));
        assert_eq!(p.armed_for(old_app), None);
        p.disarm_for(old_app);
        assert_eq!(
            p.armed_for(new_app),
            Some(ArmedPhase::At(AttachPhase::Human))
        );
        assert_eq!(r.attached(), 1);
        assert!(p.take_link_for(new_app).is_some());
        p.release_for(new_app);
        assert!(p.attached().is_none());
        assert_eq!(r.attached(), 0);
        // nothing attached: nothing to free
        assert!(!p.abandon());
    }

    /// A reservation made before the abandon neither delivers into nor frees
    /// the next app's slot.
    #[test]
    fn a_reservation_from_before_an_abandon_is_void() {
        let r = Registry::new(2, || true);
        let p = r.port("Bot");
        joinable(&p);
        let early = p.admit(Uuid::from_u128(9), "p").unwrap();
        assert!(p.abandon());
        let (l2, _k2) = link(10);
        p.admit(Uuid::from_u128(10), "q").unwrap().deliver(l2);
        let (l1, _k1) = link(9);
        early.deliver(l1);
        assert_eq!(p.attached().map(|a| a.uuid), Some(Uuid::from_u128(10)));
        assert_eq!(r.attached(), 1);
        // the next app gets the second pilot's link, not the early one
        assert_eq!(
            p.take_link_for(p.generation()).map(|l| l.uuid),
            Some(Uuid::from_u128(10))
        );
        let early = p.admit(Uuid::from_u128(11), "r");
        assert!(early.is_err(), "still held by the second pilot");
    }

    /// The owner's give-up is checked and done
    /// under one lock; a second give-up of the same app (a stall after a
    /// connect anyway, or two stalls) is a counted no-op and leaves the next
    /// app's attach alone.
    #[test]
    fn a_stale_abandon_is_a_counted_no_op() {
        let r = Registry::new(2, || true);
        let p = r.port("Bot");
        joinable(&p);
        let old_app = p.generation();
        p.admit(Uuid::from_u128(9), "p").unwrap().deliver(link(9).0);
        assert!(p.take_link_for(old_app).is_some());
        assert_eq!(p.abandon_for(old_app), Some(true));
        let new_app = p.generation();
        p.admit(Uuid::from_u128(10), "q")
            .unwrap()
            .deliver(link(10).0);
        assert!(p.take_link_for(new_app).is_some());
        assert_eq!(p.abandon_for(old_app), None, "the port moved on");
        assert_eq!(p.attached().map(|a| a.uuid), Some(Uuid::from_u128(10)));
        // the old app wakes and frees: no-op, counted
        p.release_for(old_app);
        assert_eq!(p.attached().map(|a| a.uuid), Some(Uuid::from_u128(10)));
        assert_eq!(
            r.totals(),
            AttachTotals {
                taken: 2,
                freed: 1,
                stale: 2
            }
        );
        assert_eq!(p.abandon_for(new_app), Some(true));
        assert_eq!(
            p.abandon_for(p.generation()),
            Some(false),
            "in its generation, nothing held"
        );
        assert_eq!(
            r.totals(),
            AttachTotals {
                taken: 2,
                freed: 2,
                stale: 2
            }
        );
        assert_eq!(r.attached(), 0);
    }

    /// The panic fallback of an app the owner abandoned reads the port's
    /// attach, the next app's by then; freeing it with `release_if` dropped the
    /// next pilot (and the next app's later release freed a third pilot's
    /// slot). `release_if_for` refuses it.
    #[test]
    fn the_panic_fallback_of_an_abandoned_app_leaves_the_next_attach() {
        let r = Registry::new(2, || true);
        let p = r.port("Bot");
        joinable(&p);
        let old_app = p.generation();
        p.admit(Uuid::from_u128(9), "p").unwrap().deliver(link(9).0);
        assert!(p.take_link_for(old_app).is_some());
        assert!(p.abandon());
        let new_app = p.generation();
        p.admit(Uuid::from_u128(10), "q")
            .unwrap()
            .deliver(link(10).0);
        assert!(p.take_link_for(new_app).is_some());
        // the old app's proxy panics: what it reads is the next app's attach
        let a = p.attached().unwrap();
        assert!(!p.release_if_for(old_app, a.uuid, a.since));
        assert_eq!(p.attached().map(|a| a.uuid), Some(Uuid::from_u128(10)));
        assert_eq!(r.attached(), 1);
        // the next app's own fallback frees it
        assert!(p.release_if_for(new_app, a.uuid, a.since));
        assert_eq!(r.attached(), 0);
        let t = r.totals();
        assert_eq!((t.taken, t.freed, t.stale), (2, 2, 1));
    }

    /// The panic fallback's `release` could free a
    /// slot the acceptor had meanwhile given to the next client (and drop
    /// its delivered link). `release_if` frees only the attach it names.
    #[test]
    fn release_if_leaves_a_later_attach_alone() {
        let r = Registry::new(2, || true);
        let p = r.port("Bot");
        joinable(&p);
        let mut ra = p.admit(Uuid::from_u128(9), "p").unwrap();
        // as if delivered and taken by the bot app
        ra.delivered = true;
        drop(ra);
        let first = p.attached().unwrap();
        p.release();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let rb = p.admit(Uuid::from_u128(10), "q").unwrap();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let s = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        rb.deliver(ClientLink {
            stream: s,
            codec: crate::codec::FrameCodec::default(),
            peer: l.local_addr().unwrap(),
            uuid: Uuid::from_u128(10),
            name: "q".into(),
        });
        assert!(
            !p.release_if(first.uuid, first.since),
            "not the first attach any more"
        );
        assert_eq!(p.attached().map(|a| a.uuid), Some(Uuid::from_u128(10)));
        assert!(p.take_link().is_some(), "the later delivery kept");
        let second = p.attached().unwrap();
        assert!(p.release_if(second.uuid, second.since));
        assert!(p.attached().is_none());
        assert_eq!(r.attached(), 0);
    }

    /// The bot app's run reads one flag for a
    /// waiting link; the flag follows the slot.
    #[test]
    fn the_link_waiting_flag_follows_the_slot() {
        let r = Registry::new(2, || true);
        let p = r.port("Bot");
        joinable(&p);
        assert!(!p.link_waiting());
        assert!(p.take_link().is_none());
        let link = || {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let s = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
            ClientLink {
                stream: s,
                codec: crate::codec::FrameCodec::default(),
                peer: l.local_addr().unwrap(),
                uuid: Uuid::from_u128(9),
                name: "p".into(),
            }
        };
        p.admit(Uuid::from_u128(9), "p").unwrap().deliver(link());
        assert!(p.link_waiting());
        assert!(p.take_link().is_some());
        assert!(!p.link_waiting());
        assert!(p.take_link().is_none());
        p.release();
        p.admit(Uuid::from_u128(9), "p").unwrap().deliver(link());
        assert!(p.link_waiting());
        p.release();
        assert!(!p.link_waiting(), "a release drops the waiting link");
        p.admit(Uuid::from_u128(9), "p").unwrap().deliver(link());
        let a = p.attached().unwrap();
        assert!(p.release_if(a.uuid, a.since));
        assert!(!p.link_waiting());
    }

    /// The store's gauges come from the store.
    #[test]
    fn store_gauges_follow_the_store() {
        let r = Registry::new(2, || true);
        assert_eq!(
            r.gauges(),
            [
                ("proxy_shared_store_bytes", 0),
                ("proxy_shared_store_entries", 0)
            ]
        );
        let raw: Arc<[u8]> = Arc::from(&[7u8, 1, 2, 3][..]);
        let s = r.store().insert(
            azalea_protocol::packets::ConnectionProtocol::Configuration,
            raw,
        );
        assert_eq!(
            r.gauges(),
            [
                ("proxy_shared_store_bytes", 4),
                ("proxy_shared_store_entries", 1)
            ]
        );
        drop(s);
        assert_eq!(
            r.gauges(),
            [
                ("proxy_shared_store_bytes", 0),
                ("proxy_shared_store_entries", 0)
            ]
        );
    }

    fn joinable(port: &AttachPort) {
        port.set_status(BotStatus {
            state: "Play".into(),
            joinable: Joinable::Session,
            profile: Some(GameProfile::new(Uuid::from_u128(1), "Bot".into())),
            ..BotStatus::new("Bot")
        });
    }

    #[test]
    fn the_bot_app_sets_the_server_list_text_and_icon() {
        let r = Registry::new(1, || true);
        let p = r.port("A");
        joinable(&p);
        assert_eq!(p.description(), "Bot: Play");
        assert_eq!(p.favicon(), None);
        p.set_motd(Some("§bBot§7 - in game\nonline 1h".into()));
        p.set_favicon(Some("data:image/png;base64,AA==".into()));
        assert_eq!(p.description(), "§bBot§7 - in game\nonline 1h");
        assert_eq!(p.favicon().as_deref(), Some("data:image/png;base64,AA=="));
        p.set_motd(None);
        assert_eq!(p.description(), "Bot: Play");
    }

    /// What was meant for a spectator is not the next client's.
    #[test]
    fn the_last_spectator_leaving_takes_the_notices_with_it() {
        let r = Registry::new(2, || true);
        let p = r.port("A");
        joinable(&p);
        let gen_ = p.generation();
        let u = Uuid::from_u128(2);
        let w = p.admit_client(u, "w", false, true, 2).unwrap();
        let (l, _k) = link(2);
        w.deliver(l);
        let since = p.attached().unwrap().since;
        assert!(p.convert_to_spectator_for(gen_, u, since));
        p.notice("for the spectator".into());
        assert!(p.watcher_gone_for(gen_, u));
        let (l, _k) = link(1);
        p.admit(Uuid::from_u128(1), "p").unwrap().deliver(l);
        assert!(p.take_notices().is_empty());
    }

    /// A revoked client gets nothing; spectators count against the cap on
    /// every path; one account holds one place.
    #[test]
    fn admission_holds_the_caps_and_one_place_per_account() {
        let r = Registry::new(4, || true);
        let p = r.port("A");
        joinable(&p);
        let gen_ = p.generation();
        let (u1, u2, u3) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        // on neither list
        assert!(p.admit_client(u1, "x", false, false, 2).is_err());
        assert!(p.attached().is_none());
        // no spectators at all: a spectator-only client doesn't take the slot
        assert!(p.admit_client(u1, "x", false, true, 0).is_err());
        assert!(p.attached().is_none());
        // a spectator-only client in the slot counts toward the cap of 1
        let s1 = p.admit_client(u1, "s1", false, true, 1).unwrap();
        assert!(p.attached().is_some_and(|a| a.spectator_only));
        assert!(p.admit_client(u2, "s2", false, true, 1).is_err());
        let (l, _k) = link(1);
        s1.deliver(l);
        let since = p.attached().unwrap().since;
        assert!(p.convert_to_spectator_for(gen_, u1, since));
        assert!(p.admit_client(u2, "s2", false, true, 1).is_err());
        assert!(p.watcher_gone_for(gen_, u1));
        // two reservations of one account
        let a = p.admit_client(u2, "s2", false, true, 3).unwrap();
        assert!(p.admit_client(u2, "s2", false, true, 3).is_err());
        assert!(p.admit_client(u2, "s2", true, true, 3).is_err());
        drop(a);
        // a pilot that spectates cannot also take the slot again
        let c = p.admit_client(u3, "c", true, true, 1).unwrap();
        let (l, _k) = link(3);
        c.deliver(l);
        let since = p.attached().unwrap().since;
        assert!(p.convert_to_spectator_for(gen_, u3, since));
        assert!(p.admit_client(u3, "c", true, true, 1).is_err());
        // the cap is full: another pilot cannot convert past it
        let c2 = p.admit_client(u2, "c2", true, false, 1).unwrap();
        let (l, _k) = link(2);
        c2.deliver(l);
        let since = p.attached().unwrap().since;
        assert!(!p.convert_to_spectator_for(gen_, u2, since));
        assert_eq!(p.spectators().len(), 1);
    }

    /// Spectators: beside a pilot, or beside nobody once one watches;
    /// capped; the slot of a spectator-only client is as any; a controller
    /// that spectates frees the slot, a spectator that controls takes it;
    /// an abandon takes them all.
    #[test]
    fn spectators_are_admitted_beside_the_slot_and_move_between_the_two() {
        let r = Registry::new(2, || true);
        let p = r.port("A");
        joinable(&p);
        let gen_ = p.generation();
        let (u1, u2, u3) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        // the slot is free: a controller holds it, a spectator-only client too
        let c = p.admit_client(u1, "c", true, true, 2).unwrap();
        assert!(p.attached().is_some_and(|a| !a.spectator_only));
        // a spectator is taken beside it, a controller that may not spectate
        // is refused as ever
        assert!(p.admit_client(u3, "x", true, false, 2).is_err());
        let w1 = p.admit_client(u2, "w1", false, true, 2).unwrap();
        let (l1, _k1) = link(1);
        c.deliver(l1);
        let (l2, _k2) = link(2);
        w1.deliver(l2);
        assert!(
            p.admit_client(u2, "w1", false, true, 2)
                .err()
                .is_some_and(|e| e.contains("already")),
            "once"
        );
        assert!(p.watchers_waiting());
        assert!(p.spectators().is_empty(), "not taken yet");
        let links = p.take_watcher_links_for(gen_);
        assert_eq!(links.len(), 1);
        assert_eq!(p.spectators()[0].uuid, u2);
        assert!(!p.watchers_waiting());
        // the cap
        let w2 = p.admit_client(u3, "w2", false, true, 2).unwrap();
        assert!(
            p.admit_client(Uuid::from_u128(4), "w3", false, true, 2)
                .err()
                .is_some_and(|e| e.contains("2 spectators"))
        );
        drop(w2);
        assert!(
            p.admit_client(Uuid::from_u128(4), "w3", false, true, 2)
                .is_ok()
        );

        // the controller spectates: the slot is free, it is listed, and the
        // process count follows
        let since = p.attached().unwrap().since;
        assert!(p.request_spectate());
        assert_eq!(
            p.take_spectator_requests_for(gen_),
            SpectatorRequests {
                spectate: true,
                ..Default::default()
            }
        );
        assert_eq!(r.attached(), 1);
        assert!(p.convert_to_spectator_for(gen_, u1, since));
        assert!(p.attached().is_none());
        assert_eq!(r.attached(), 0);
        assert_eq!(p.spectators().len(), 2);
        assert!(!p.request_spectate(), "nobody controls");
        // a spectator takes the free slot, once
        assert!(p.request_control(u1));
        assert!(!p.request_control(Uuid::from_u128(9)));
        assert_eq!(p.take_spectator_requests_for(gen_).control, Some(u1));
        assert!(p.promote_spectator_for(gen_, u1));
        assert_eq!(p.attached().unwrap().uuid, u1);
        assert_eq!(r.attached(), 1);
        assert!(!p.promote_spectator_for(gen_, u2), "the slot is held");
        // kicks are asked for spectators only
        assert!(p.request_kick(u2));
        assert!(!p.request_kick(u1));
        assert_eq!(p.take_spectator_requests_for(gen_).kicks, [u2]);
        assert!(p.watcher_gone_for(gen_, u2));
        assert!(p.spectators().is_empty());

        // an abandon takes them all and voids the old app's calls
        let w = p.admit_client(u2, "w1", false, true, 2).unwrap();
        let (l3, _k3) = link(2);
        w.deliver(l3);
        assert!(p.abandon());
        assert!(!p.watchers_waiting());
        assert!(p.take_watcher_links_for(gen_).is_empty());
        assert!(p.spectators().is_empty());
        assert_eq!(r.attached(), 0);
    }

    #[test]
    fn admission_order_and_slot_lifecycle() {
        let margin = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let m = margin.clone();
        let r = Registry::new(2, move || m.load(Ordering::SeqCst));
        let a = r.port("A");
        let b = r.port("B");
        let c = r.port("C");
        assert!(
            a.admit(Uuid::from_u128(9), "p")
                .err()
                .unwrap()
                .starts_with("A is not in a session (state Offline")
        );
        for p in [&a, &b, &c] {
            joinable(p);
        }
        let ra = a.admit(Uuid::from_u128(9), "p").unwrap();
        assert_eq!(r.attached(), 1);
        assert!(a.description().ends_with(" attached"));
        let e = a.admit(Uuid::from_u128(9), "p").err().unwrap();
        assert!(e.starts_with("Bot already has a pilot (since "), "{e}");
        margin.store(false, Ordering::SeqCst);
        assert_eq!(
            b.admit(Uuid::from_u128(9), "p").err().unwrap(),
            "Proxy memory margin too small; try later."
        );
        margin.store(true, Ordering::SeqCst);
        let _rb = b.admit(Uuid::from_u128(9), "p").unwrap();
        assert_eq!(
            c.admit(Uuid::from_u128(9), "p").err().unwrap(),
            "Proxy busy (2 clients attached in this process)."
        );
        // a reservation dropped before delivery frees its slot
        drop(ra);
        assert_eq!(r.attached(), 1);
        assert!(a.attached().is_none());
        let _rc = c.admit(Uuid::from_u128(9), "p").unwrap();
        // release frees the slot and the count
        c.release();
        assert_eq!(r.attached(), 1);
        assert!(c.attached().is_none());
    }
}
