//! `ProxyPlugin`: per bot app, on the bot thread.
//! One exclusive system in [`ProxySystems`], after every system that applies
//! packet effects (it runs in `PostUpdate`, before the disconnect cleanup
//! takes the hook components off), body in `catch_unwind`. Every run it keeps
//! the spawn info and the shadow store up to date and drains the hooks' tap
//! and written report (even with no client); with a client it replays, passes
//! through, hands over, mirrors and detaches.

use std::{
    collections::VecDeque,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
    time::{Duration, Instant},
};

use azalea::{
    ClientInformation,
    account::Account,
    app::{App, Plugin, PostUpdate},
    attach_hooks::{
        AutoReplies, GameplayGate, InboundFrameTap, KeepLight, KeepOwnState, KeepSignBlockEntities,
        KeepTabSessions, ReplayEntityState, ReplayStorage, ReplayTabExtras, TappedFrame,
        WrittenGamePackets,
    },
    connection::RawConnection,
    core::{entity_id::MinecraftEntityId, position::ChunkPos},
    disconnect::{DisconnectEvent, remove_components_from_disconnected_players},
    ecs::{change_detection::Tick, prelude::*, system::SystemState},
    entity::{
        LastSentPosition, LoadedBy, LocalEntity, LookDirection, Physics, Position,
        inventory::Inventory,
    },
    local_player::{TabList, WorldHolder},
    packet::{
        config::ReceiveConfigPacketEvent,
        game::{Origin, ReceiveGamePacketEvent, SendGamePacketEvent},
    },
    physics::client_movement::ClientMovementState,
    protocol::{
        common::movements::{PositionMoveRotation, RelativeMovements},
        packets::{
            ConnectionProtocol, Packet, ProtocolPacket,
            config::{
                ClientboundConfigPacket, ClientboundFinishConfiguration, ServerboundConfigPacket,
            },
            game::{
                ClientboundContainerSetContent, ClientboundDeleteChat, ClientboundGameEvent,
                ClientboundGamePacket, ClientboundPlayerPosition, ClientboundSetChunkCacheCenter,
                ClientboundSetHeldSlot, ClientboundSetPassengers, ClientboundStartConfiguration,
                ClientboundSystemChat, ServerboundAcceptTeleportation,
                ServerboundChunkBatchReceived, ServerboundClientInformation,
                ServerboundContainerClose, ServerboundGamePacket, ServerboundMovePlayerPosRot,
                ServerboundPlayerAction, ServerboundPlayerCommand, ServerboundPlayerInput,
                ServerboundPong, c_game_event::EventType, c_player_chat::PackedMessageSignature,
                s_player_action, s_player_command,
            },
        },
        write::serialize_packet,
    },
    secure_chat::SignatureCache,
};
use tracing::{info, warn};

use crate::{
    codec,
    config::AttachConfig,
    encode,
    ids::{config_cb, frame_id, game_cb},
    ledger::{ClientReply, Kind, Ledger, Owner},
    link::Link,
    port::{AttachPhase, AttachPort, DetachReason, Intervention, InterventionKind, now_ms},
    refresh,
    shadow::{ByteQueue, One, Shadow},
    spawn::SpawnInfo,
};

mod client_input;
mod handover;
mod limiter;
mod refreshing;
mod replay;
mod spectate;

use refreshing::RefreshRun;
pub use refreshing::ViewRefresh;
use spectate::Watcher;

/// Who owns the bot's actuators (the human has priority).
#[derive(Clone, Component, Copy, Debug, Default, Eq, PartialEq)]
pub enum Controller {
    #[default]
    Bot,
    Replay,
    Handover,
    Human,
}

/// Fault injection: with this on the bot entity, the next
/// proxy run panics inside its `catch_unwind` (test builds only).
#[cfg(feature = "fault-injection")]
#[derive(Clone, Component, Copy, Debug, Default)]
pub struct PanicInProxy;

/// Fault injection: with this on the bot entity, the next detach panics
/// after it took the attach and before the bot owns again (step 2), so the
/// panic fallback has to give the bot its hooks back (test builds only).
#[cfg(feature = "fault-injection")]
#[derive(Clone, Component, Copy, Debug, Default)]
pub struct PanicInDetach;

/// Fault injection: with this on the bot entity, the next attach start
/// panics after the link was taken and before the attach exists (test
/// builds only).
#[cfg(feature = "fault-injection")]
#[derive(Clone, Component, Copy, Debug, Default)]
pub struct PanicAtR0;

/// Fault injection: on the bot's entity, the next proxy run drops the
/// shadow's login set, as if it never saw a configuration phase (the
/// incomplete login set refusal; test builds only).
#[cfg(feature = "fault-injection")]
#[derive(Clone, Component, Copy, Debug, Default)]
pub struct ForgetLoginSet;

/// Fault injection: on the bot's entity, the refresh's caps for this bot
/// app (the restore cap, the restore check's resend and alert, the `busy`
/// wait, the hold, the handover wait, the keep-alive), so a test needn't sleep
/// through them (test builds only).
#[cfg(feature = "fault-injection")]
#[derive(Clone, Component, Copy, Debug)]
pub struct RefreshTimes(pub refresh::Times);

/// Fault injection: on the bot's entity, the next replay's chunk stage
/// sends nothing for this long from its first run, so a world change can
/// land inside it (the vanilla client's replay is otherwise
/// about 50 ms long, shorter than a walk into a portal; test builds only).
#[cfg(feature = "fault-injection")]
#[derive(Clone, Component, Copy, Debug)]
pub struct HoldReplay {
    pub hold: Duration,
    until: Option<Instant>,
}

#[cfg(feature = "fault-injection")]
impl HoldReplay {
    pub fn new(hold: Duration) -> Self {
        Self { hold, until: None }
    }
}

/// Fault injection for the chat path's mutations, on the bot's entity (test
/// builds only): `no_expand` forwards player chat and chat deletions with
/// their packed signature references as the server sent them (the client
/// has no cache entry for messages from before its attach); `bot_origin`
/// sends the human's chat with `Origin::Bot`, so the gameplay gate
/// drops it.
#[cfg(feature = "fault-injection")]
#[derive(Clone, Component, Copy, Debug, Default)]
pub struct ChatFault {
    pub no_expand: bool,
    pub bot_origin: bool,
}

/// The proxy's systems run in this set.
#[derive(Clone, Debug, Eq, Hash, PartialEq, SystemSet)]
pub struct ProxySystems;

/// Alerts the proxy raises (logged and handed to the alert sink).
pub type Alert = Arc<dyn Fn(&str, String) + Send + Sync>;

#[derive(Clone)]
pub struct ProxyPlugin {
    pub port: Arc<AttachPort>,
    pub cfg: AttachConfig,
    pub alert: Option<Alert>,
    /// The bot's username; `None`: the first bot.
    pub account: Option<String>,
}

impl ProxyPlugin {
    pub fn new(port: Arc<AttachPort>, cfg: AttachConfig) -> Self {
        Self {
            port,
            cfg,
            alert: None,
            account: None,
        }
    }

    #[must_use]
    pub fn account(mut self, name: impl Into<String>) -> Self {
        self.account = Some(name.into());
        self
    }
}

/// Whether a bot with this account is the one `wanted` names (`None`: any).
pub(crate) fn account_matches(wanted: Option<&str>, bot: Option<&Account>) -> bool {
    wanted.is_none_or(|name| bot.is_some_and(|a| a.username() == name))
}

/// Panics unless a plugin for `new` can join those for `existing`: a plugin
/// without an account serves the first bot and so can't share the app.
pub(crate) fn check_accounts<'a>(
    existing: impl IntoIterator<Item = Option<&'a str>>,
    new: Option<&str>,
) {
    for old in existing {
        assert!(
            old.is_some() && new.is_some(),
            "a second attach plugin needs an account on both (AttachPlugin::for_account)"
        );
        assert!(old != new, "attach plugin for account {new:?} added twice");
    }
}

impl Plugin for ProxyPlugin {
    fn is_unique(&self) -> bool {
        false
    }

    fn build(&self, app: &mut App) {
        if let Some(mut config) = app.world_mut().get_resource_mut::<ProxyConfig>() {
            check_accounts(
                config.plugins.iter().map(|p| p.account.as_deref()),
                self.account.as_deref(),
            );
            config.plugins.push(self.clone());
            return;
        }
        app.insert_resource(ProxyConfig {
            plugins: vec![self.clone()],
        })
        .add_systems(
            PostUpdate,
            proxy_system
                .in_set(ProxySystems)
                .before(remove_components_from_disconnected_players),
        );
    }
}

// --- bounds ---

/// Unsent bytes toward the client under which chunks are encoded.
pub const CHUNK_LOW_MARK: usize = 2 << 20;
/// Encode time per run for chunks. The bot is frozen while the replay runs, so
/// a longer slice costs it nothing and the handover takes fewer runs.
pub const CHUNK_SLICE: Duration = Duration::from_millis(6);
/// Unsent plus queued bytes over this abort the attach / detach the client.
pub const QUEUE_CAP: usize = 16 << 20;
/// No replay progress (or no write progress) for this long: abort.
pub const STALL_CAP: Duration = Duration::from_secs(10);
/// The live queue must be under this for the handover.
pub const HANDOVER_QUEUE: usize = 256 << 10;
/// No handover confirm within this: abort.
pub const CONFIRM_CAP: Duration = Duration::from_secs(2);
/// The handover wait (a client reading steadily but slower
/// than the server streams keeps the queue toward it over
/// [`HANDOVER_QUEUE`] with no stall cap firing). It starts at the first run
/// in `Rest` (the last chunk queued, not yet sent), `Replaced` or `Done`
/// with the replay in control. A sliding window: once the wait is this old, the
/// attach ends unless the queue toward the client (unsent plus live) is at
/// least [`HANDOVER_PROGRESS`] under what it was this long ago (under the
/// no-stall rule's 30 s, bursty or smooth); a burst the pilot can't absorb
/// within the window ends it too.
pub const HANDOVER_CAP: Duration = Duration::from_secs(20);
/// The whole wait at most, converging or not (a client catching up slowly
/// keeps the bot's world and its queue for at most this). A server
/// reconfiguration (`Replaced`) doesn't restart it: a reconfiguration loop
/// must not extend the wait.
pub const HANDOVER_TOTAL: Duration = Duration::from_secs(120);
/// How far under its size one window earlier the queue toward the client
/// must be for the handover wait to count it as converging.
pub const HANDOVER_PROGRESS: usize = 64 << 10;
/// The hold while the bot is not in play.
pub const HOLD_CAP: Duration = Duration::from_secs(60);
pub const HOLD_KEEPALIVE: Duration = Duration::from_secs(10);
/// The proxy's keep-alive toward the client, and the client's silence cap.
pub const KEEPALIVE_EVERY: Duration = Duration::from_secs(15);
pub const CLIENT_SILENCE: Duration = Duration::from_secs(30);
/// The allow list is checked again this often.
pub const ALLOW_RECHECK: Duration = Duration::from_secs(5);
/// Client flood caps.
pub const CLIENT_PACKETS_PER_S: u32 = 600;
/// Wire or inflated bytes, whichever is more; equal to
/// `codec::INFLATED_FRAME_CAP` (see there why).
pub const CLIENT_BYTES_PER_S: usize = 2 << 20;
/// Chat from the client: one per 500 ms, burst 5.
pub const CHAT_EVERY: Duration = Duration::from_millis(500);
pub const CHAT_BURST: u32 = 5;
/// The refusal of an incomplete login set.
pub const LOGIN_INCOMPLETE_TEXT: &str =
    "the bot's login data is incomplete; attach again after its next reconnect";
/// Replay restarts per attach.
pub const RESTARTS_CAP: u32 = 2;
/// A mirrored move farther than this per packet detaches the client.
pub const MAX_MOVE: f64 = 100.;

/// One frame waiting for the client: the bytes to send (original or
/// rewritten), the state it belongs to, and the ledger request it is.
#[derive(Clone, Debug)]
struct Live {
    state: ConnectionProtocol,
    raw: Arc<[u8]>,
    request: Option<(Kind, u64)>,
    /// The server's `StartConfiguration`, committed when it is delivered.
    start_configuration: bool,
    /// A play `Login`: the replay replaced by the server's full join.
    login: bool,
    /// A `Login` or a `Respawn`: the client makes a new level and player,
    /// and says `PlayerLoaded` once it has loaded them.
    new_level: bool,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum LinkState {
    Config,
    Play,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Stage {
    /// The view distance refresh, while the client waits in the hold.
    Refresh,
    /// Waiting for the bot to be in play with a complete login set.
    Hold,
    /// Configuration frames replayed, waiting for the client's finish ack.
    Config,
    /// Waiting for the client's `ConfigurationAcknowledged` of the proxy's
    /// own `StartConfiguration` (a replay restart).
    RestartAck,
    /// Play replay: chunks.
    Chunks,
    /// The rest is queued; then the live queue drains.
    Rest,
    /// The server reconfigured during the replay: the client follows live,
    /// the server's full join replaces the replay.
    Replaced,
    /// Replay done or replaced; the handover may happen.
    Done,
}

struct Replay {
    stage: Stage,
    epoch: u64,
    chunks: VecDeque<ChunkPos>,
    /// Entities, maps, own player, HUD, encoded at T0, sent after the chunks.
    tail: Vec<Arc<[u8]>>,
    last_progress: Instant,
    /// Replayed configuration frames were sent (a reconfiguration then
    /// aborts).
    config_sent: bool,
    restarts: u32,
    /// The server's new `Login` reached the client (the replaced case).
    login_delivered: bool,
    /// When this replay first waited for the handover (`Rest`, `Replaced`
    /// or `Done`; cleared at T0, kept through `Replaced`), and the queue
    /// toward the client sampled every twentieth of the window over the
    /// last window (at most 22 samples; cleared at T0 and whenever the
    /// replay leaves the wait).
    handover_wait: Option<Instant>,
    handover_samples: VecDeque<(Instant, usize)>,
}

/// Per-attach state: one struct, dropped on detach.
struct Attach {
    /// Keeps the app's frames at 60 a second while a client is attached: the
    /// proxy reads its socket and slices the replay per `Update`.
    full_rate: Option<azalea::FullRate>,
    link: Link,
    uuid: uuid::Uuid,
    name: String,
    since: Instant,
    link_state: LinkState,
    controller: Controller,
    phase: AttachPhase,
    ledger: Ledger,
    replay: Replay,
    live: ByteQueue<Live>,
    /// When the handover position was queued (H).
    handover_at: Option<Instant>,
    /// Teleport slots delivered to the client and consumed by its accepts
    /// in the current epoch, and the handover position's slot number.
    teleports_delivered: u64,
    teleports_consumed: u64,
    handover_slot: Option<u64>,
    /// Block sequence offset K, and the highest sent.
    seq_k: u32,
    seq_max: u32,
    /// A configuration `FinishConfiguration` went toward the client and its
    /// own has not come back: the client reads what follows as play
    /// (the guard for terminal frames, with the ledger's unacked
    /// `StartConfiguration` the other way).
    finish_pending: bool,
    /// The server reconfigured: the client has no world until the live
    /// `Login` reaches it, so the app's packets wait.
    awaiting_login: bool,
    /// The proxy's keep-alive toward the client.
    ka_next: Instant,
    ka_sent: Option<u64>,
    last_client: Instant,
    allow_checked: Instant,
    hold_ka: Instant,
    /// Flood accounting (per second window).
    window: Instant,
    window_packets: u32,
    window_bytes: usize,
    chat_tokens: u32,
    chat_refill: Instant,
    /// The client's accept of a teleport the server didn't ask it for (the
    /// proxy's own, or one the bot answered) was swallowed. A vanilla client
    /// sends a `MovePlayerPosRot` with `onGround=false` right behind every
    /// accept; the server expects none for this one, so the next frame is
    /// swallowed too if it is that move.
    swallow_teleport_move: bool,
    /// A `Login` or `Respawn` reached the client that the bot answers (the
    /// replay's own, or the server's while the bot was in control): the
    /// client's `PlayerLoaded` for it is swallowed, whoever is in control
    /// when it comes (a vanilla client sends it once its level has loaded,
    /// which is often after the handover).
    expect_player_loaded_swallow: bool,
    /// The block the client is breaking (a `StartDestroyBlock` with no stop
    /// or abort after it) and its state then: aborted at the detach.
    mining: Option<(azalea::BlockPos, azalea::block::BlockState)>,
    /// The tick end count at the client's latest `UseItem` with no release
    /// after it: the server's own flag for it comes a tick later.
    use_item_at: Option<u64>,
    /// The tick end count when the server last set the body's velocity
    /// (knockback): the detach keeps it if the client hasn't moved since.
    knockback_at: Option<u64>,
    /// The last two mirrored moves (position, tick end count).
    moves: VecDeque<(azalea::Vec3, u64)>,
    tick_ends: u64,
    /// The client sent its position since its last tick end (vanilla's
    /// `positionReminder` starts again then).
    position_this_tick: bool,
    /// Set by a trigger; applied by the proxy system.
    end: Option<DetachReason>,
    /// The refresh on attach.
    refresh: RefreshRun,
    /// The replay synthesized near-zone data: chunks without their
    /// block entity data, entities from the model.
    degraded_core: bool,
    /// The client may only spectate: its attach ends at T0, as a spectator.
    spectator_only: bool,
    /// The pilot's policy, the port's generation it was read at, and
    /// whether it limits anything.
    limits: Arc<crate::action_limits::Limits>,
    limits_gen: u64,
    limited: bool,
    /// Where the bot stood when the client got control (x, z).
    home: Option<(f64, f64)>,
    /// Where the bot stands while movement is not allowed, and the
    /// teleports delivered when that was taken.
    anchor: Option<(azalea::Vec3, u64)>,
    /// A position correction toward the client is open until this many
    /// teleports are consumed.
    correction_slot: Option<u64>,
    limit_notice_at: Option<Instant>,
    /// Frames the link dropped for obfuscation, already counted.
    obf_counted: u64,
    /// The chat history's length at T0: what the client sees live from then
    /// on is not replayed from it.
    chat_cutoff: u64,
}

/// Counter names.
mod ctr {
    pub const PANICS: &str = "proxy_panics_total";
    pub const UNDECODABLE: &str = "proxy_undecodable_dropped_total";
    pub const PASSTHROUGH_DROPPED: &str = "proxy_passthrough_dropped_total";
    pub const STATE_WINDOW: &str = "proxy_state_window_dropped_total";
    pub const REWRITTEN: &str = "proxy_rewritten_total";
    pub const LEDGER_STALE: &str = "proxy_ledger_stale_total";
    pub const LEDGER_ABANDONED: &str = "proxy_ledger_abandoned_total";
    pub const DETACH_ANSWERED: &str = "proxy_detach_answered_total";
    pub const GATE_DROPPED: &str = "proxy_gate_dropped_total";
    pub const MUTED: &str = "proxy_muted_total";
    pub const RESTARTS: &str = "proxy_replay_restarts_total";
    pub const REPLAYS_STOPPED: &str = "proxy_replays_replaced_total";
    pub const CHAT_DROPPED: &str = "proxy_chat_dropped_total";
    /// Pilot packets refused by the action limiter.
    pub const LIMIT_REFUSED: &str = "proxy_limit_refused_total";
    /// Frames dropped because coordinate obfuscation couldn't rewrite them.
    pub const OBF_DROPPED: &str = "proxy_obf_dropped_total";
    pub const TAP_OVERFLOW: &str = "proxy_tap_overflowed_total";
    pub const SWALLOWED: &str = "proxy_swallowed_total";
    /// Pilot commands taken by the bot app (never sent to the server).
    pub const APP_COMMANDS: &str = "proxy_app_commands_total";
    pub const DETACHES: &str = "proxy_detaches_total";
    pub const ATTACHES: &str = "proxy_attaches_total";
    pub const STORE_FULL: &str = "proxy_shared_store_full_total";
    pub const REFRESH: &str = "proxy_refresh_total";
    pub const REFRESH_SKIPPED: &str = "proxy_refresh_skipped_total";
    /// The refresh's duration per phase as a sum of milliseconds (the
    /// port's counters are integers).
    pub const REFRESH_MS: &str = "proxy_refresh_ms_total";
    pub const REFRESH_RESENT: &str = "proxy_refresh_r_resent_total";
    pub const DEGRADED_CHUNKS: &str = "proxy_degraded_chunks_total";
    pub const DEGRADED_ENTITIES: &str = "proxy_degraded_entities_total";
    pub const LOGIN_INCOMPLETE: &str = "proxy_login_set_incomplete_total";
    /// Spectators taken, controllers that became spectators, spectators
    /// that took control.
    pub const SPECTATORS: &str = "proxy_spectators_total";
    pub const SPECTATES: &str = "proxy_spectates_total";
    pub const CONTROLS: &str = "proxy_controls_total";
    /// Server frames dropped or rewritten toward the spectators (by name).
    pub const SPECTATOR_DROPPED: &str = "proxy_spectator_dropped_total";
    pub const SPECTATOR_REWRITTEN: &str = "proxy_spectator_rewritten_total";
    /// What a spectator sent that went nowhere.
    pub const SPECTATOR_CLIENT_DROPPED: &str = "proxy_spectator_client_dropped_total";
}

/// The world epoch (`Login`, `Respawn`, `StartConfiguration`) and the
/// last teleport id the server sent the bot, from the packets the bot
/// decoded (not from the tap, which is on only during an attach).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StreamMarks {
    pub epoch: u64,
    pub last_teleport: u32,
}

impl StreamMarks {
    /// One decoded game packet; `true` for a `StartConfiguration` (the next
    /// configuration frames start a new phase).
    pub fn on_packet(&mut self, p: &ClientboundGamePacket) -> bool {
        match p {
            ClientboundGamePacket::Login(_) | ClientboundGamePacket::Respawn(_) => {
                self.epoch += 1;
                false
            }
            ClientboundGamePacket::StartConfiguration(_) => {
                self.epoch += 1;
                true
            }
            ClientboundGamePacket::PlayerPosition(t) => {
                self.last_teleport = t.id;
                false
            }
            _ => false,
        }
    }
}

/// The plugins added so far.
#[derive(Resource)]
struct ProxyConfig {
    plugins: Vec<ProxyPlugin>,
}

/// What the shared readers took for one proxy's bot.
#[derive(Default)]
struct Inbox {
    games: VecDeque<ReceiveGamePacketEvent>,
    configs: VecDeque<ReceiveConfigPacketEvent>,
    ended: Option<Option<String>>,
}

struct BotProxy {
    proxy: Proxy,
    bot: Option<Entity>,
    inbox: Inbox,
}

#[derive(Default)]
pub struct ProxyState {
    proxies: Vec<BotProxy>,
    readers: Option<SystemState<Readers<'static, 'static>>>,
    proxy_of_bot: azalea::ecs::entity::EntityHashMap<usize>,
}

/// The vehicle the bot rides.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Riding {
    vehicle: MinecraftEntityId,
    /// As the server's latest `SetPassengers` for it listed them, the bot
    /// among them (at most [`azalea::attach_hooks::PASSENGERS_CAP`]).
    passengers: Vec<MinecraftEntityId>,
}

/// What a `SetPassengers` means for the bot's own ride: the vehicle it now
/// rides, or `None` if it was this vehicle it got off.
fn riding_after(
    riding: Option<Riding>,
    me: Option<MinecraftEntityId>,
    p: &ClientboundSetPassengers,
) -> Option<Riding> {
    let cap = azalea::attach_hooks::PASSENGERS_CAP;
    match me {
        Some(me) if p.passengers.contains(&me) => {
            // the bot stays in a list cut at the cap
            let mut passengers: Vec<_> = p.passengers.iter().copied().take(cap).collect();
            if !passengers.contains(&me) {
                passengers.pop();
                passengers.push(me);
            }
            Some(Riding {
                vehicle: p.vehicle,
                passengers,
            })
        }
        _ => riding.filter(|r| r.vehicle != p.vehicle),
    }
}

/// See `Proxy::warm`.
struct Warm {
    until: Instant,
    world_changes: u64,
}

pub struct Proxy {
    plugin: ProxyPlugin,
    bot: Option<Entity>,
    spawn: Option<SpawnInfo>,
    shadow: Shadow,
    /// World epoch and last teleport id, from the decoded events.
    marks: StreamMarks,
    /// The bot connection's state as of the last frame read.
    bot_state: ConnectionProtocol,
    /// Mirror of vanilla's signature cache, fed in stream order.
    /// Lazy: seeded at R0 from the engine's cache, dropped at
    /// storage off; `None` while nobody is attached (32.9 KB each).
    signatures: Option<SignatureCache>,
    /// A command tree came after the bot's latest `Login`: the engine's
    /// `CommandTree` outlives a `Login` (a transfer), so only then is it
    /// this backend's.
    commands_since_login: bool,
    /// The change ticks of the bot's profile and tab list when the profile
    /// was last published (it is published again only when they move).
    profile_ticks: Option<(Tick, Option<Tick>)>,
    /// The slot of a link taken at R0 until its attach exists: the panic
    /// fallback frees it if the attach never came.
    r0_slot: Option<(uuid::Uuid, u64)>,
    /// The server's tick rate, from `SetTime` (the refresh's ignore window).
    tps: refresh::TpsClock,
    /// The refresh's restore guard: it outlives the attach.
    guard: refresh::Guard,
    /// `Login`s, `Respawn`s and `StartConfiguration`s the bot decoded (a
    /// refresh's `fresh_join`).
    world_changes: u64,
    /// The refresh's caps (the constants; tests shorten them).
    times: refresh::Times,
    /// The vehicle the bot rides and everyone on it, from `SetPassengers`
    /// (the replay mounts the client again; the client notice: the kept own
    /// state is the bot's entity, not its vehicle's).
    riding: Option<Riding>,
    attach: Option<Attach>,
    /// The spectators, in the order they came.
    watchers: Vec<Watcher>,
    /// The controller asked to spectate, and a spectator to take control;
    /// carried out when they can be.
    spectate_wanted: bool,
    control_wanted: Option<uuid::Uuid>,
    /// The bot's UUID (its own tab entry in a spectator's view).
    bot_uuid: uuid::Uuid,
    /// Hook counters already exported (they go with the components on a
    /// disconnect).
    exported_gate: u64,
    exported_muted: u64,
    exported_overflow: u64,
    exported_unshared: u64,
    /// The bot's session ended (its app is going).
    ended: bool,
    /// Replay storage is kept on after a detach whose refresh was
    /// complete, until `until` (a world change ends it): a quick attach
    /// again needs no refresh.
    warm: Option<Warm>,
    /// The port has this app's frame waker.
    waker_set: bool,
    /// The port's generation when this app was made: if the owner abandons
    /// the app, the port moves on and this app's slot calls are void.
    generation: u64,
}

impl Proxy {
    fn new(plugin: ProxyPlugin) -> Self {
        let store = plugin.port.store().clone();
        let generation = plugin.port.generation();
        plugin.port.set_spectator_cap(plugin.cfg.max_spectators);
        Self {
            generation,
            plugin,
            bot: None,
            spawn: None,
            shadow: Shadow::with_store(store),
            marks: StreamMarks::default(),
            bot_state: ConnectionProtocol::Login,
            signatures: None,
            commands_since_login: false,
            profile_ticks: None,
            r0_slot: None,
            tps: refresh::TpsClock::default(),
            guard: refresh::Guard::default(),
            world_changes: 0,
            times: refresh::Times::default(),
            riding: None,
            attach: None,
            watchers: Vec::new(),
            spectate_wanted: false,
            control_wanted: None,
            bot_uuid: uuid::Uuid::nil(),
            exported_gate: 0,
            exported_muted: 0,
            exported_overflow: 0,
            exported_unshared: 0,
            ended: false,
            warm: None,
            waker_set: false,
        }
    }

    /// A connection after the session ended: the proxy serves it as it did
    /// the first (the host reconnects the bot in the same app).
    fn new_session(&mut self) {
        self.ended = false;
        self.bot_state = ConnectionProtocol::Login;
        self.profile_ticks = None;
        self.riding = None;
        self.commands_since_login = false;
    }

    fn port(&self) -> &AttachPort {
        &self.plugin.port
    }

    fn alert(&self, what: &str, text: String) {
        warn!(account = %self.plugin.port.account, "proxy alert {what}: {text}");
        if let Some(a) = &self.plugin.alert {
            a(what, text);
        }
    }

    /// The shadow store's kept entries (tests).
    pub fn shadow_entries(&self) -> usize {
        self.shadow.entries()
    }

    pub fn attached(&self) -> bool {
        self.attach.is_some()
    }

    /// The per-attach state outside `Attach` goes with storage off: the
    /// signature mirror.
    fn lazy_off(&mut self) {
        self.signatures = None;
        self.plugin.port.set_mirror_live(false);
    }

    /// Storage off on the bot with the hook counters exported first (the
    /// counters go with the components), and the lazy state the proxy holds.
    fn storage_off_with(&mut self, world: &mut World, bot: Entity, keep_replay: bool) {
        // the restore guard first (only once R has been sent)
        self.write_r(world, bot, Instant::now());
        self.export_hook_counters(world, bot);
        if let Ok(mut e) = world.get_entity_mut(bot) {
            hooks_off(&mut e);
            storage_off(&mut e, keep_replay);
            e.remove::<ViewRefresh>();
            e.insert(Controller::Bot);
        }
        self.lazy_off();
    }

    fn storage_off_now(&mut self, world: &mut World, bot: Entity) {
        self.warm = None;
        self.storage_off_with(world, bot, false);
    }

    /// Whether replay storage was kept on since the last attach (and the
    /// bot's world is the same), taking the warm state: this attach decides
    /// on it, or storage goes off with it.
    fn take_warm(&mut self, now: Instant) -> bool {
        self.warm
            .take()
            .is_some_and(|w| now < w.until && w.world_changes == self.world_changes)
    }
}

thread_local! {
    static IN_PROXY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `true` while the proxy system's body runs on this thread: the process
/// panic hook charges a panic here to the proxy, not to the bot.
/// Doesn't allocate and doesn't panic (`false` while the thread's locals are
/// torn down), so an allocator may call it.
pub fn in_proxy_scope() -> bool {
    IN_PROXY.try_with(std::cell::Cell::get).unwrap_or(false)
}

#[doc(hidden)]
pub type Readers<'w, 's> = (
    MessageReader<'w, 's, ReceiveGamePacketEvent>,
    MessageReader<'w, 's, ReceiveConfigPacketEvent>,
    MessageReader<'w, 's, DisconnectEvent>,
);

/// The bot owns again: every switch unmuted, `Frozen` and the gate off, in
/// one entity access inside the proxy's exclusive run, so no system (the
/// engine's catch-up respawns among them) sees some of the hooks on and
/// some off.
fn hooks_off(e: &mut EntityWorldMut) {
    if let Some(mut r) = e.get_mut::<AutoReplies>() {
        r.set_all(false);
    }
    e.remove::<(azalea::entity::Frozen, GameplayGate)>();
}

/// R0: replay storage on, counted in the bot's world before
/// any later frame is decoded, the tap from index 0 (from the next
/// frame read), the written report and the reply switches.
fn storage_on(world: &mut World, bot: Entity) {
    world.entity_mut(bot).insert((
        ReplayStorage,
        InboundFrameTap::default(),
        WrittenGamePackets::default(),
        AutoReplies::default(),
    ));
    azalea::attach_hooks::reconcile_one(world, bot);
}

/// Storage off, after the hooks are off: the lazy
/// components go and the world's storage count follows at once (at 0 the
/// engine clears the lazy data in slices; sign-type entries and every bot's
/// own state stay).
fn storage_off(e: &mut EntityWorldMut, keep_replay: bool) {
    e.remove::<(InboundFrameTap, WrittenGamePackets, AutoReplies)>();
    if !keep_replay {
        e.remove::<ReplayStorage>();
    }
    let bot = e.id();
    e.world_scope(|world| azalea::attach_hooks::reconcile_one(world, bot));
}

type BotQuery =
    QueryState<(Entity, Option<&'static Account>), (With<LocalEntity>, With<RawConnection>)>;

/// The proxies' exclusive run (`ProxySystems`, `PostUpdate`); public for tests
#[doc(hidden)]
pub fn proxy_system(world: &mut World, bots: &mut BotQuery, mut state: Local<ProxyState>) {
    // the state lives in the system, not as a resource: taking a resource (an
    // entity in bevy 0.20) out and back every Update wrote a removal message
    // the panic hook charges a panic in this scope to the proxy, not the bot
    IN_PROXY.with(|c| c.set(true));
    let state = &mut *state;
    if let Some(cfg) = world.get_resource::<ProxyConfig>()
        && cfg.plugins.len() > state.proxies.len()
    {
        let new = cfg.plugins[state.proxies.len()..].to_vec();
        state.proxies.extend(new.into_iter().map(|p| BotProxy {
            proxy: Proxy::new(p),
            bot: None,
            inbox: Inbox::default(),
        }));
    }
    state.proxy_of_bot.clear();
    for (i, bp) in state.proxies.iter_mut().enumerate() {
        let wanted = bp.proxy.plugin.account.as_deref();
        let still_bound = bp.bot.is_some_and(|e| {
            bots.get(world, e)
                .is_ok_and(|(_, a)| account_matches(wanted, a))
        });
        if !still_bound {
            let found = bots
                .iter(world)
                .find(|(_, account)| account_matches(wanted, *account))
                .map(|(e, _)| e);
            if found != bp.bot {
                bp.inbox = Inbox::default();
            }
            bp.bot = found;
        }
        if let Some(bot) = bp.bot {
            state.proxy_of_bot.insert(bot, i);
        }
    }
    let readers = state.readers.get_or_insert_with(|| SystemState::new(world));
    if let Ok((mut games, mut configs, mut disconnects)) = readers.get_mut(world) {
        for e in games.read() {
            if let Some(&i) = state.proxy_of_bot.get(&e.entity) {
                state.proxies[i].inbox.games.push_back(e.clone());
            }
        }
        for e in configs.read() {
            if let Some(&i) = state.proxy_of_bot.get(&e.entity) {
                state.proxies[i].inbox.configs.push_back(e.clone());
            }
        }
        for d in disconnects.read() {
            if let Some(&i) = state.proxy_of_bot.get(&d.entity) {
                state.proxies[i]
                    .inbox
                    .ended
                    .get_or_insert_with(|| d.reason.as_ref().map(ToString::to_string));
            }
        }
        readers.apply(world);
    }
    for bp in &mut state.proxies {
        if let Some(bot) = bp.bot {
            run_one(world, &mut bp.proxy, &mut bp.inbox, bot);
        }
    }
    IN_PROXY.with(|c| c.set(false));
}

fn run_one(world: &mut World, proxy: &mut Proxy, inbox: &mut Inbox, bot: Entity) {
    if !proxy.waker_set
        && let Some(w) = world.get_resource::<azalea::FrameWake>()
    {
        // a link delivered to the port runs a frame at once
        proxy.waker_set = true;
        proxy.port().set_waker(w.clone());
    }
    let r = catch_unwind(AssertUnwindSafe(|| proxy.run(world, inbox, bot)));
    if r.is_err() {
        // the client goes, the bot session stays; the next
        // attach starts clean
        proxy.port().count(ctr::PANICS, 1);
        proxy.alert(
            "proxy_panic",
            "the proxy system panicked; client detached".into(),
        );
        // which attach this is, to free its slot and no later one (and none
        // of a later generation: an app its owner abandoned reads the next
        // app's attach here)
        let had_attach = proxy.port().attached().map(|a| (a.uuid, a.since));
        let generation = proxy.generation;
        // the spectators go first: the detach then turns storage off
        let _ = catch_unwind(AssertUnwindSafe(|| {
            proxy.end_watchers(DetachReason::ProxyPanic);
        }));
        let r = catch_unwind(AssertUnwindSafe(|| {
            proxy.detach(world, DetachReason::ProxyPanic);
        }));
        let detach_panicked = r.is_err();
        if detach_panicked {
            // the detach itself failed (it may have taken the attach
            // already): drop the attach and free the slot
            proxy.attach = None;
            if let Some((uuid, since)) = had_attach
                && proxy.port().release_if_for(generation, uuid, since)
            {
                proxy.port().disarm_for(generation);
            }
        } else if proxy.attach.is_none()
            && let Some((uuid, since)) = proxy.r0_slot
            && proxy.port().release_if_for(generation, uuid, since)
        {
            // a link taken at R0 whose attach never came: its slot
            proxy.port().disarm_for(generation);
        }
        proxy.r0_slot = None;
        if proxy.attach.is_none()
            && let Some(bot) = proxy.bot
        {
            // whatever the detach got to (or with no attach at all): the bot
            // owns, storage off (idempotent: reconcile compares end states)
            let r = catch_unwind(AssertUnwindSafe(|| proxy.storage_off_now(world, bot)));
            if r.is_err() {
                proxy.alert(
                    "proxy_panic",
                    "storage off after a proxy panic panicked".into(),
                );
            }
        }
        if detach_panicked {
            proxy.alert(
                "proxy_panic",
                "the detach after a proxy panic panicked too; bot given back its hooks".into(),
            );
        }
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        // the bot app is going (session ended, panic, abandoned): the client
        // is disconnected and the slot freed
        self.end_watchers(DetachReason::SessionEnded);
        if let Some(mut a) = self.attach.take() {
            let text = format!(
                "[attach] {} lost its session. Attach again when the server list shows it in play.",
                self.plugin.port.status_name()
            );
            disconnect_client(&mut a, &text);
            self.intervention(
                &a,
                InterventionKind::Detach,
                DetachReason::SessionEnded.to_string(),
                Some(DetachReason::SessionEnded),
            );
            self.plugin.port.release_for(self.generation);
        }
        self.lazy_off();
    }
}

/// Where the lazy chunk encoder puts its frames.
trait ChunkSink {
    /// Room for one more chunk in this slice.
    fn room(&self) -> bool;
    fn send(&mut self, frame: Arc<[u8]>);
}

/// The client link, under the low mark and within the slice time.
struct LinkSink<'a> {
    link: &'a mut Link,
    t0: Instant,
}

impl ChunkSink for LinkSink<'_> {
    fn room(&self) -> bool {
        self.link.unsent() < CHUNK_LOW_MARK && self.t0.elapsed() < CHUNK_SLICE
    }

    fn send(&mut self, frame: Arc<[u8]>) {
        self.link.send_raw(frame);
    }
}

/// One slice of the lazy chunk encoder: chunks of the T0 set, nearest
/// first, while the sink has room; a chunk forgotten since T0 is skipped.
/// With the world epoch moved on since T0 it reads nothing at all
/// (`None`): the storage is the new world's. Otherwise the number of
/// positions taken off the list.
fn chunk_slice(
    replay_epoch: u64,
    epoch: u64,
    chunks: &mut VecDeque<ChunkPos>,
    sink: &mut impl ChunkSink,
    mut encode: impl FnMut(ChunkPos) -> Option<Arc<[u8]>>,
) -> Option<usize> {
    if replay_epoch != epoch {
        return None;
    }
    let mut n = 0;
    while sink.room() {
        let Some(pos) = chunks.pop_front() else { break };
        if let Some(f) = encode(pos) {
            sink.send(f);
        }
        n += 1;
    }
    Some(n)
}

pub(crate) fn raw_of<P: ProtocolPacket + std::fmt::Debug>(p: &P) -> Arc<[u8]> {
    // network-safe: serializing into a Vec has no IO to fail
    Arc::from(serialize_packet(p).unwrap_or_default())
}

fn game(p: impl Packet<ClientboundGamePacket>) -> Arc<[u8]> {
    raw_of(&p.into_variant())
}

fn disconnect_client(a: &mut Attach, text: &str) {
    use azalea::protocol::packets::{
        config::ClientboundDisconnect as CD, game::ClientboundDisconnect as GD,
    };
    // the state the client reads after what is queued: configuration after a
    // `StartConfiguration` it hasn't acknowledged, play after a
    // `FinishConfiguration` it hasn't answered; unsettled, the queue goes out
    // first (the terminal frame may be in it; nothing the proxy makes follows
    // one)
    let config = match a.link_state {
        LinkState::Config => !a.finish_pending,
        LinkState::Play => a.ledger.e_client < a.ledger.e_sent,
    };
    let raw = if config {
        raw_of(&ClientboundConfigPacket::Disconnect(CD {
            reason: text.into(),
        }))
    } else {
        raw_of(&ClientboundGamePacket::Disconnect(Box::new(GD {
            reason: text.into(),
        })))
    };
    if settled(a) {
        a.link.drop_unsent();
    }
    a.link.send_raw(raw);
    a.link.close(crate::link::CLOSE_CAP);
}

fn ledger_kind_of_request(id: u32) -> Option<Kind> {
    match id {
        game_cb::PLAYER_POSITION => Some(Kind::Teleport),
        game_cb::PING => Some(Kind::Ping),
        game_cb::CHUNK_BATCH_FINISHED => Some(Kind::ChunkBatch),
        _ => None,
    }
}

impl Proxy {
    fn run(&mut self, world: &mut World, inbox: &mut Inbox, bot: Entity) {
        let now = Instant::now();
        if self.bot != Some(bot) {
            if let Some(old) = self.bot {
                // a new entity is a new session; the old one, if it is still
                // there, gets its hooks back
                if world.get_entity(old).is_ok() {
                    self.end_watchers(DetachReason::EntityChanged);
                    self.detach(world, DetachReason::EntityChanged);
                    self.storage_off_now(world, old);
                }
                if !self.ended {
                    self.session_ended(Some("the bot's entity changed".into()));
                }
                self.new_session();
                self.spawn = None;
            }
            self.bot = Some(bot);
            // what the server sends once and no refresh brings back is kept
            // from connect (own state, sign-type block entities, the light of
            // the chunks near the bot, tab sessions);
            // replay storage, the tap and the reply hooks are lazy: from R0
            // to storage off
            world.entity_mut(bot).insert((
                Controller::Bot,
                KeepOwnState,
                KeepSignBlockEntities,
                KeepLight,
                KeepTabSessions,
            ));
            // counted in the bot's world before the next decode
            azalea::attach_hooks::reconcile_one(world, bot);
        }

        #[cfg(feature = "fault-injection")]
        if world.entity_mut(bot).take::<PanicInProxy>().is_some() {
            panic!("injected panic in the proxy system");
        }
        #[cfg(feature = "fault-injection")]
        if let Some(t) = world.get::<RefreshTimes>(bot) {
            self.times = t.0;
        }
        #[cfg(feature = "fault-injection")]
        if world.entity_mut(bot).take::<ForgetLoginSet>().is_some() {
            self.shadow.forget_login();
        }

        // 1. what the bot decoded: spawn info and the shadow store
        let own = self.spawn.as_ref().map(|s| s.entity_id().0);
        let mut events = false;
        // a world change or a transfer the refresh's guard must answer
        let mut world_change = false;
        // the server set the body's velocity (knockback)
        let mut knockback = false;
        let mut refresh = self.attach.as_mut().and_then(|a| a.refresh.running());
        while let Some(e) = inbox.games.pop_front() {
            events = true;
            SpawnInfo::apply(&mut self.spawn, &e.packet);
            match &*e.packet {
                ClientboundGamePacket::Login(_) => {
                    // the same entity logged in again after a disconnect
                    self.ended = false;
                    self.commands_since_login = false;
                    self.riding = None;
                    self.world_changes += 1;
                    world_change = true;
                }
                ClientboundGamePacket::Respawn(_) => {
                    self.world_changes += 1;
                    world_change = true;
                    self.riding = None;
                }
                ClientboundGamePacket::SetPassengers(p) => {
                    let me = self.spawn.as_ref().map(SpawnInfo::entity_id);
                    self.riding = riding_after(self.riding.take(), me, p);
                }
                ClientboundGamePacket::RemoveEntities(p) => {
                    if self
                        .riding
                        .as_ref()
                        .is_some_and(|r| p.entity_ids.contains(&r.vehicle))
                    {
                        self.riding = None;
                    }
                }
                // a transfer is a world change for a refresh still deciding
                // or waiting for the slot
                ClientboundGamePacket::StartConfiguration(_) => {
                    self.world_changes += 1;
                    world_change = true;
                    self.riding = None;
                    // a vanilla client's tab list goes with its play
                    // listener; the extras kept for the replay go with it
                    // (the next play phase lists its players again)
                    if let Some(mut extras) = world.get_mut::<ReplayTabExtras>(bot) {
                        extras.0.clear();
                    }
                }
                // knockback: the server set the body's velocity
                ClientboundGamePacket::SetEntityMotion(m)
                    if self.spawn.as_ref().map(SpawnInfo::entity_id) == Some(m.id) =>
                {
                    knockback = true;
                }
                ClientboundGamePacket::Explode(x) if x.player_knockback.is_some() => {
                    knockback = true;
                }
                ClientboundGamePacket::Commands(_) => self.commands_since_login = true,
                ClientboundGamePacket::SystemChat(p)
                    if !p.overlay && !crate::chat_history::private_system_chat(&p.content) =>
                {
                    remember_chat(&self.plugin.port, now, p.content.clone());
                }
                ClientboundGamePacket::PlayerChat(p)
                    if crate::chat_history::public_chat_type(&p.chat_type) =>
                {
                    remember_chat(&self.plugin.port, now, p.message())
                }
                ClientboundGamePacket::DisguisedChat(p)
                    if crate::chat_history::public_chat_type(&p.chat_type) =>
                {
                    remember_chat(&self.plugin.port, now, p.message())
                }
                ClientboundGamePacket::SetTime(t) => self.tps.set_time(now, t.game_time),
                ClientboundGamePacket::ForgetLevelChunk(_) => {
                    if let Some(r) = refresh.as_deref_mut() {
                        r.on_forget(now);
                    }
                }
                ClientboundGamePacket::LevelChunkWithLight(_) => {
                    if let Some(r) = refresh.as_deref_mut() {
                        r.on_chunk(now);
                    }
                }
                ClientboundGamePacket::AddEntity(_) => {
                    if let Some(r) = refresh.as_deref_mut() {
                        r.on_add_entity(now);
                    }
                }
                ClientboundGamePacket::SetChunkCacheRadius(c) => {
                    if let Some(r) = refresh.as_deref_mut() {
                        r.on_chunk_radius(c.radius);
                    }
                }
                _ => {}
            }
            if self.marks.on_packet(&e.packet) {
                self.shadow.start_configuration();
            }
            let own = self.spawn.as_ref().map(|s| s.entity_id().0).or(own);
            self.shadow.game_packet(&e.packet, own, now);
        }
        if knockback && let Some(a) = &mut self.attach {
            a.knockback_at = Some(a.tick_ends);
        }
        while let Some(e) = inbox.configs.pop_front() {
            events = true;
            self.shadow.config_packet(&e.packet);
        }
        let ended = inbox.ended.take();

        // warm storage ends with its time or a world change
        if self.attach.is_none()
            && self
                .warm
                .as_ref()
                .is_some_and(|w| now >= w.until || self.world_changes != w.world_changes)
        {
            self.storage_off_now(world, bot);
        }

        // the idle fast path: with
        // nobody attached, decoded events alone need nothing below; only the
        // session's end, a link waiting, a deferred detach step, the restore
        // guard (L out or its check armed: world changes matter then),
        // login frames kept unshared, or a moved profile or tab list do
        if self.attach.is_none()
            && self.watchers.is_empty()
            && !self.spectate_wanted
            && self.control_wanted.is_none()
            && !self.plugin.port.watchers_waiting()
            && ended.is_none()
            && !self.guard.armed()
            && !self.guard.l_outstanding()
            && !self.plugin.port.link_waiting()
            && self.shadow.unshared == self.exported_unshared
            && !((events || self.profile_ticks.is_none()) && self.profile_moved(world, bot))
        {
            return;
        }

        // 2. counters the hooks keep (they go with the components), and login
        // frames the full process store kept unshared
        self.export_hook_counters(world, bot);
        if self.shadow.unshared > self.exported_unshared {
            let n = self.shadow.unshared - self.exported_unshared;
            self.exported_unshared = self.shadow.unshared;
            self.plugin.port.count(ctr::STORE_FULL, n);
            self.alert(
                "proxy_shared_store_full",
                format!("{n} login frames kept unshared: the process store is full"),
            );
        }

        // 3. the tap, in stream order
        if let Some(p) = world.get::<azalea::player::GameProfileComponent>(bot) {
            self.bot_uuid = p.0.uuid;
        }
        let frames = world
            .get_mut::<InboundFrameTap>(bot)
            .map(|mut t| t.take())
            .unwrap_or_default();
        #[cfg(feature = "fault-injection")]
        let no_expand = world.get::<ChatFault>(bot).is_some_and(|c| c.no_expand);
        #[cfg(not(feature = "fault-injection"))]
        let no_expand = false;
        for f in frames {
            self.frame(f, no_expand);
        }

        if let Some(c) = world.get::<RawConnection>(bot) {
            self.bot_state = c.state;
        }
        // the client logs in as the bot's player: the bot's own profile, with
        // its properties from its own tab entry
        if self.bot_state == ConnectionProtocol::Game {
            self.publish_profile(world, bot);
        }

        // 4. the bot's written replies close Bot ledger halves
        let written = world
            .get_mut::<WrittenGamePackets>(bot)
            .map(|mut w| std::mem::take(&mut w.packets))
            .unwrap_or_default();
        if let Some(a) = &mut self.attach {
            for w in written {
                if w.origin != Origin::Bot {
                    continue;
                }
                let kind = match w.name {
                    "accept_teleportation" => Kind::Teleport,
                    "pong" => Kind::Ping,
                    "chunk_batch_received" => Kind::ChunkBatch,
                    _ => continue,
                };
                a.ledger.bot_reply_written(kind);
            }
        }

        if let Some(reason) = ended {
            self.session_ended(reason);
            return;
        }
        if self.ended {
            return;
        }
        // a world change or a transfer: a running refresh ends as
        // fresh_join; R goes out in the state the connection is in now
        if world_change {
            self.refresh_world_change(world, bot, now);
        }
        self.guard_step(world, bot, now);

        // 5. a new client
        if self.attach.is_none()
            && let Some(link) = self.plugin.port.take_link_for(self.generation)
        {
            self.r0_slot = self.plugin.port.attached().map(|a| (a.uuid, a.since));
            #[cfg(feature = "fault-injection")]
            if world.entity_mut(bot).take::<PanicAtR0>().is_some() {
                drop(link);
                panic!("injected panic at R0");
            }
            // the attach first, so a panic from here on finds it and its
            // detach turns storage off again
            // spectators keep the storage on and complete
            let watched = !self.watchers.is_empty();
            let warm = self.take_warm(now) || watched;
            let spectator_only = self
                .plugin
                .port
                .attached()
                .is_some_and(|i| i.spectator_only);
            self.start_attach(link, now);
            if let Some(a) = &mut self.attach {
                a.spectator_only = spectator_only;
                a.refresh.warm = warm;
                a.full_rate = world
                    .get_resource::<azalea::FrameWake>()
                    .map(|w| w.full_rate());
            }
            self.r0_slot = None;
            // R0: the signature mirror starts from the engine's
            // cache, which is exactly the cache before the first frame the tap
            // gives this attach (every packet read in this Update is handled)
            if !watched {
                self.signatures = Some(
                    world
                        .get::<azalea::secure_chat::SecureChatState>(bot)
                        .map(|s| s.cache.clone())
                        .unwrap_or_default(),
                );
                self.plugin.port.set_mirror_live(true);
                storage_on(world, bot);
            }
            self.set_controller(world, bot, Controller::Replay);
            // S0 and the radius before L
            self.refresh_r0(world, bot);
        }
        self.step_watchers(world, bot, now);
        if self.attach.is_none() {
            return;
        }
        self.step(world, bot, now);
    }

    /// The profile's or the tab list's change ticks moved since the last
    /// publish (or nothing was published yet).
    fn profile_moved(&self, world: &World, bot: Entity) -> bool {
        let Ok(e) = world.get_entity(bot) else {
            return false;
        };
        let Some(own) = e.get_change_ticks::<azalea::player::GameProfileComponent>() else {
            return false;
        };
        self.profile_ticks
            != Some((
                own.changed,
                e.get_change_ticks::<TabList>().map(|t| t.changed),
            ))
    }

    fn publish_profile(&mut self, world: &World, bot: Entity) {
        // only when the profile or the tab list changed since the last
        // publish (bevy's change ticks): no lookup, lock or compare otherwise
        let Ok(e) = world.get_entity(bot) else { return };
        let Some(own_ticks) = e.get_change_ticks::<azalea::player::GameProfileComponent>() else {
            return;
        };
        let ticks = (
            own_ticks.changed,
            e.get_change_ticks::<TabList>().map(|t| t.changed),
        );
        if self.profile_ticks == Some(ticks) {
            return;
        }
        self.profile_ticks = Some(ticks);
        let Some(own) = world.get::<azalea::player::GameProfileComponent>(bot) else {
            return;
        };
        let profile = world
            .get::<TabList>(bot)
            .and_then(|t| t.get(&own.0.uuid).map(|i| &i.profile))
            .unwrap_or(&own.0);
        // compared in place every run, cloned only when it changed
        if !self.plugin.port.profile_is(profile) {
            self.plugin.port.set_profile(Some(profile.clone()));
        }
    }

    fn export_hook_counters(&mut self, world: &World, bot: Entity) {
        let gate = world
            .get::<GameplayGate>(bot)
            .map_or(0, GameplayGate::dropped_total);
        if gate > self.exported_gate {
            self.plugin
                .port
                .count(ctr::GATE_DROPPED, gate - self.exported_gate);
            if let Some(g) = world.get::<GameplayGate>(bot) {
                for (name, n) in &g.dropped {
                    let key = format!("{}{{{name}}}", ctr::GATE_DROPPED);
                    let seen = self.plugin.port.counter(&key);
                    if *n > seen {
                        self.plugin.port.count(&key, n - seen);
                    }
                }
            }
        }
        self.exported_gate = gate;
        let muted = world.get::<AutoReplies>(bot).map_or(0, |r| {
            r.teleport_accept.muted_count
                + r.chunk_batch_received.muted_count
                + r.client_tick_end.muted_count
                + r.pong.muted_count
                + r.player_loaded.muted_count
                + r.client_information.muted_count
                + r.credits_respawn.muted_count
        });
        if muted > self.exported_muted {
            self.plugin
                .port
                .count(ctr::MUTED, muted - self.exported_muted);
        }
        self.exported_muted = muted;
        let overflow = world
            .get::<InboundFrameTap>(bot)
            .map_or(0, |t| t.overflowed)
            + world
                .get::<WrittenGamePackets>(bot)
                .map_or(0, |w| w.overflowed);
        if overflow > self.exported_overflow {
            self.plugin
                .port
                .count(ctr::TAP_OVERFLOW, overflow - self.exported_overflow);
            // the stream has a gap: no client can be kept consistent
            if let Some(a) = &mut self.attach {
                a.end.get_or_insert_with(|| "proxy tap overflowed".into());
            }
            for w in &mut self.watchers {
                w.end.get_or_insert_with(|| "proxy tap overflowed".into());
            }
        }
        self.exported_overflow = overflow;
    }

    /// One server frame, as the bot read it.
    /// `no_expand`: the `ChatFault` mutation (always off outside test builds).
    fn frame(&mut self, f: TappedFrame, no_expand: bool) {
        self.bot_state = f.state;
        let Some((id, _)) = frame_id(&f.raw) else {
            return;
        };
        if f.state == ConnectionProtocol::Game {
            // vanilla's handleLogin: a new chat state, in stream order with
            // the chat frames around it (the epoch and the teleport id come
            // from the decoded events, step 1)
            if id == game_cb::LOGIN
                && let Some(s) = &mut self.signatures
            {
                *s = SignatureCache::default();
            }
        }
        // the signature cache mirror, always (a client attaching later needs
        // it)
        let mut rewritten: Option<Arc<[u8]>> = None;
        let mut undecodable_rewrite = false;
        // the tap is on only with the mirror (both from R0 to storage off)
        let mirror = self.signatures.get_or_insert_default();
        if f.state == ConnectionProtocol::Game && id == game_cb::PLAYER_CHAT {
            match codec::decode::<ClientboundGamePacket>(&f.raw) {
                Ok(ClientboundGamePacket::PlayerChat(mut p)) => {
                    match mirror.unpack_all(&p.body.last_seen) {
                        Some(full) => {
                            mirror.push(&full, p.signature.as_deref());
                            p.body.last_seen.entries = full
                                .into_iter()
                                .map(|s| PackedMessageSignature::Signature(Box::new(s)))
                                .collect();
                            if !no_expand {
                                rewritten = Some(game(p));
                            }
                        }
                        None => undecodable_rewrite = true,
                    }
                }
                _ => undecodable_rewrite = true,
            }
        } else if f.state == ConnectionProtocol::Game && id == game_cb::DELETE_CHAT {
            match codec::decode::<ClientboundGamePacket>(&f.raw) {
                Ok(ClientboundGamePacket::DeleteChat(p)) => match mirror.unpack(&p.signature) {
                    Some(_) if no_expand => {}
                    Some(s) => {
                        rewritten = Some(game(ClientboundDeleteChat {
                            signature: PackedMessageSignature::Signature(Box::new(s)),
                        }));
                    }
                    None => undecodable_rewrite = true,
                },
                _ => undecodable_rewrite = true,
            }
        }
        if f.state == ConnectionProtocol::Game && !undecodable_rewrite && !self.watchers.is_empty()
        {
            let raw = rewritten.clone().unwrap_or_else(|| f.raw.clone());
            self.feed_watchers(id, raw, Instant::now());
        }
        let Some(a) = &mut self.attach else {
            return;
        };
        let port = &self.plugin.port;
        let name = |id: u32| {
            if f.state == ConnectionProtocol::Game {
                game_cb::NAMES
                    .get(id as usize)
                    .copied()
                    .unwrap_or("unknown")
            } else {
                config_cb::NAMES
                    .get(id as usize)
                    .copied()
                    .unwrap_or("unknown")
            }
        };
        if undecodable_rewrite {
            port.count_labeled(ctr::UNDECODABLE, name(id), 1);
            if a.controller == Controller::Human {
                warn!(
                    "undecodable {} dropped toward the client under Human",
                    name(id)
                );
            }
            return;
        }
        let mut live = Live {
            state: f.state,
            raw: rewritten.unwrap_or_else(|| f.raw.clone()),
            request: None,
            start_configuration: false,
            login: false,
            new_level: false,
        };
        match f.state {
            ConnectionProtocol::Game => match id {
                game_cb::KEEP_ALIVE => return,
                game_cb::RESOURCE_PACK_PUSH
                | game_cb::RESOURCE_PACK_POP
                | game_cb::COOKIE_REQUEST
                | game_cb::STORE_COOKIE
                | game_cb::DISCONNECT => {
                    port.count_labeled(ctr::PASSTHROUGH_DROPPED, name(id), 1);
                    return;
                }
                game_cb::TRANSFER => {
                    port.count_labeled(ctr::PASSTHROUGH_DROPPED, "transfer", 1);
                    warn!("the server asked the session to transfer; not forwarded");
                    return;
                }
                game_cb::PLAYER_CHAT | game_cb::DELETE_CHAT => {
                    port.count_labeled(ctr::REWRITTEN, name(id), 1);
                }
                game_cb::BLOCK_CHANGED_ACK => {
                    let Ok(ClientboundGamePacket::BlockChangedAck(p)) = codec::decode(&f.raw)
                    else {
                        port.count_labeled(ctr::UNDECODABLE, "block_changed_ack", 1);
                        return;
                    };
                    if a.controller != Controller::Human || p.seq <= a.seq_k {
                        return;
                    }
                    live.raw = game(
                        azalea::protocol::packets::game::ClientboundBlockChangedAck {
                            seq: p.seq - a.seq_k,
                        },
                    );
                    port.count_labeled(ctr::REWRITTEN, "block_changed_ack", 1);
                }
                game_cb::START_CONFIGURATION => {
                    a.ledger.server_start_configuration();
                    for ((kind, owner), n) in std::mem::take(&mut a.ledger.abandoned) {
                        port.count(
                            &format!("{}{{{kind:?},{owner:?}}}", ctr::LEDGER_ABANDONED),
                            n,
                        );
                    }
                    if a.link_state == LinkState::Config {
                        if a.replay.config_sent && a.replay.stage == Stage::Config {
                            a.end =
                                Some(DetachReason::from("server reconfigured during the attach"));
                        }
                        // the hold: nothing changes (no epoch raise)
                        return;
                    }
                    if a.controller == Controller::Handover {
                        a.end = Some(DetachReason::from("bot changed world during the handover"));
                        return;
                    }
                    if a.controller == Controller::Replay {
                        // the replay stops; only the frame goes on
                        a.link.drop_unsent();
                        a.live.clear();
                        a.replay.stage = Stage::Replaced;
                        a.replay.login_delivered = false;
                        port.count(ctr::REPLAYS_STOPPED, 1);
                        a.phase = AttachPhase::Config;
                    }
                    a.awaiting_login = true;
                    live.start_configuration = true;
                }
                game_cb::LOGIN => {
                    live.login = true;
                    live.new_level = true;
                    a.new_level_in_stream();
                }
                game_cb::RESPAWN => {
                    live.new_level = true;
                    a.new_level_in_stream();
                    if a.controller == Controller::Handover {
                        a.end = Some(DetachReason::from("bot changed world during the handover"));
                        return;
                    }
                    if a.controller == Controller::Replay
                        && matches!(a.replay.stage, Stage::Chunks | Stage::Rest)
                    {
                        // restart the replay through the proxy's own
                        // configuration (handled in step)
                        a.replay.stage = Stage::RestartAck;
                        a.replay.restarts += 1;
                        port.count(ctr::RESTARTS, 1);
                        return;
                    }
                    if a.controller == Controller::Replay
                        && matches!(a.replay.stage, Stage::Config | Stage::RestartAck)
                    {
                        // T0 is taken later anyway; counts as a restart
                        a.replay.restarts += 1;
                        port.count(ctr::RESTARTS, 1);
                        return;
                    }
                }
                _ => {}
            },
            ConnectionProtocol::Configuration => match id {
                config_cb::KEEP_ALIVE | config_cb::PING => return,
                config_cb::RESOURCE_PACK_PUSH
                | config_cb::RESOURCE_PACK_POP
                | config_cb::COOKIE_REQUEST
                | config_cb::STORE_COOKIE
                | config_cb::RESET_CHAT
                | config_cb::DISCONNECT => {
                    port.count_labeled(ctr::PASSTHROUGH_DROPPED, name(id), 1);
                    return;
                }
                config_cb::TRANSFER => {
                    port.count_labeled(ctr::PASSTHROUGH_DROPPED, "transfer", 1);
                    return;
                }
                config_cb::CUSTOM_PAYLOAD => {
                    let brand = matches!(
                        codec::decode::<ClientboundConfigPacket>(&f.raw),
                        Ok(ClientboundConfigPacket::CustomPayload(c))
                            if c.identifier == azalea::Identifier::new("minecraft:brand")
                    );
                    if !brand {
                        port.count_labeled(ctr::PASSTHROUGH_DROPPED, "custom_payload", 1);
                        return;
                    }
                }
                config_cb::SELECT_KNOWN_PACKS
                | config_cb::REGISTRY_DATA
                | config_cb::UPDATE_TAGS
                | config_cb::UPDATE_ENABLED_FEATURES
                | config_cb::SERVER_LINKS
                | config_cb::CUSTOM_REPORT_DETAILS
                | config_cb::FINISH_CONFIGURATION => {}
                _ => {
                    port.count_labeled(ctr::PASSTHROUGH_DROPPED, name(id), 1);
                    return;
                }
            },
            _ => return,
        }
        // during the refresh, the hold or the replay's configuration part,
        // the replay covers everything up to T0: nothing is queued (frames
        // from R0 to T0 are dropped; storage keeps what they carried)
        if matches!(
            a.replay.stage,
            Stage::Refresh | Stage::Hold | Stage::Config | Stage::RestartAck
        ) {
            if let (ConnectionProtocol::Game, Some(kind)) = (f.state, ledger_kind_of_request(id)) {
                // the bot answers it (Replay): a Bot half, never delivered
                let v = request_value(&f.raw);
                a.ledger.server_request(kind, Owner::Bot, v);
            }
            return;
        }
        if f.state == ConnectionProtocol::Game
            && let Some(kind) = ledger_kind_of_request(id)
        {
            let owner = match a.controller {
                Controller::Bot | Controller::Replay => Owner::Bot,
                Controller::Handover | Controller::Human => Owner::Client,
            };
            let v = request_value(&f.raw);
            let seq = a.ledger.server_request(kind, owner, v);
            live.request = Some((kind, seq));
        }
        let bytes = live.raw.len();
        a.live.push(live, bytes);
    }

    fn start_attach(&mut self, link: crate::port::ClientLink, now: Instant) {
        info!(account = %self.plugin.port.account, client = %link.name, "attach: client taken");
        self.plugin.port.count(ctr::ATTACHES, 1);
        let (uuid, name) = (link.uuid, link.name.clone());
        let mut link = Link::new(link);
        link.set_obf(self.plugin.port.obf_for(uuid));
        let a = self.new_attach(link, uuid, name, now);
        self.attach = Some(a);
        self.plugin
            .port
            .set_phase_for(self.generation, AttachPhase::Refresh);
    }

    /// The state of a client in the hold, before the refresh.
    fn new_attach(&self, link: Link, uuid: uuid::Uuid, name: String, now: Instant) -> Attach {
        Attach {
            full_rate: None,
            uuid,
            name,
            link,
            since: now,
            link_state: LinkState::Config,
            controller: Controller::Replay,
            phase: AttachPhase::Refresh,
            ledger: Ledger::default(),
            replay: Replay {
                stage: Stage::Refresh,
                epoch: self.marks.epoch,
                chunks: VecDeque::new(),
                tail: Vec::new(),
                last_progress: now,
                config_sent: false,
                restarts: 0,
                login_delivered: false,
                handover_wait: None,
                handover_samples: VecDeque::new(),
            },
            refresh: RefreshRun::new(self.world_changes, self.marks.epoch),
            degraded_core: false,
            spectator_only: false,
            live: ByteQueue::default(),
            handover_at: None,
            teleports_delivered: 0,
            teleports_consumed: 0,
            handover_slot: None,
            seq_k: 0,
            seq_max: 0,
            finish_pending: false,
            awaiting_login: false,
            ka_next: now + self.times.keepalive_every,
            ka_sent: None,
            last_client: now,
            allow_checked: now,
            hold_ka: now + HOLD_KEEPALIVE,
            window: now,
            window_packets: 0,
            window_bytes: 0,
            chat_tokens: CHAT_BURST,
            chat_refill: now,
            swallow_teleport_move: false,
            expect_player_loaded_swallow: false,
            mining: None,
            use_item_at: None,
            knockback_at: None,
            moves: VecDeque::new(),
            tick_ends: 0,
            position_this_tick: false,
            end: None,
            limits: Arc::default(),
            limits_gen: u64::MAX,
            limited: false,
            home: None,
            anchor: None,
            correction_slot: None,
            limit_notice_at: None,
            obf_counted: 0,
            chat_cutoff: 0,
        }
    }

    fn set_controller(&mut self, world: &mut World, bot: Entity, c: Controller) {
        if let Some(a) = &mut self.attach {
            a.controller = c;
        }
        if let Ok(mut e) = world.get_entity_mut(bot) {
            e.insert(c);
        }
    }

    fn set_phase(&mut self, p: AttachPhase) {
        if let Some(a) = &mut self.attach
            && a.phase != p
        {
            a.phase = p;
            self.plugin.port.set_phase_for(self.generation, p);
        }
    }

    /// The armed detach for the current phase, if any.
    fn armed_now(&self, phase: AttachPhase) -> bool {
        self.plugin
            .port
            .armed_for(self.generation)
            .is_some_and(|p| p.due_in(phase))
    }

    fn detach_if_ended(&mut self, world: &mut World) -> bool {
        if let Some(r) = self.attach.as_ref().and_then(|a| a.end.clone()) {
            self.detach(world, r);
            true
        } else {
            false
        }
    }

    fn step(&mut self, world: &mut World, bot: Entity, now: Instant) {
        // client input
        self.client_input(world, bot, now);

        let Some(a) = &mut self.attach else { return };
        // timers
        if a.end.is_none() {
            if now.duration_since(a.last_client) >= CLIENT_SILENCE {
                a.end = Some(DetachReason::from("client keep-alive silent 30 s"));
            } else if now >= a.ka_next && settled(a) {
                // in play, and in a configuration phase the client follows
                // live (the server's keep-alives there are the
                // bot's to answer); the hold and the refresh keep their own
                let id = now_ms();
                let sent = match a.link_state {
                    LinkState::Play => {
                        a.link.send_raw(game(
                            azalea::protocol::packets::game::ClientboundKeepAlive { id },
                        ));
                        true
                    }
                    // (a second keep-alive stream in the hold would be
                    // harmless; the hold's own is kept as it was)
                    LinkState::Config
                        if !matches!(a.replay.stage, Stage::Refresh | Stage::Hold) =>
                    {
                        a.link.send_raw(raw_of(&ClientboundConfigPacket::KeepAlive(
                            azalea::protocol::packets::config::ClientboundKeepAlive { id },
                        )));
                        true
                    }
                    LinkState::Config => false,
                };
                if sent {
                    a.ka_sent = Some(id);
                    a.ka_next = now + self.times.keepalive_every;
                }
            }
            if now.duration_since(a.allow_checked) >= ALLOW_RECHECK {
                a.allow_checked = now;
                let list = if a.spectator_only {
                    &self.plugin.cfg.spectator_allow
                } else {
                    &self.plugin.cfg.allow
                };
                if !crate::allow::allowed(list, a.uuid) {
                    a.end = Some(DetachReason::AllowListRemoved);
                }
            }
        }
        if self.detach_if_ended(world) {
            return;
        }
        // a detach requested now, or one armed for this phase
        let phase = self
            .attach
            .as_ref()
            .map_or(AttachPhase::Config, |a| a.phase);
        if phase != AttachPhase::PreHandover && self.armed_now(phase) {
            self.plugin.port.disarm_for(self.generation);
            self.detach(world, DetachReason::Requested(phase));
            return;
        }

        self.advance(world, bot, now);
        if self.detach_if_ended(world) {
            return;
        }
        self.flush_live();
        self.flush_app();
        self.write_out(now);
        // all of `Rest` is on the wire: Done and the handover in this same
        // run, not the next one
        if self.attach.as_ref().is_some_and(|a| {
            a.end.is_none() && a.replay.stage == Stage::Rest && a.link.queued_frames() == 0
        }) {
            self.advance(world, bot, now);
            self.flush_live();
            self.write_out(now);
        }
        self.detach_if_ended(world);
    }

    /// Write toward the client as far as the socket takes; the caps that
    /// end the attach.
    fn write_out(&mut self, now: Instant) {
        let Some(a) = &mut self.attach else { return };
        if a.link.obf_broken() {
            a.end
                .get_or_insert_with(|| "obfuscation dropped a frame the client needs".into());
            return;
        }
        if let Err(e) = a.link.poll_write() {
            a.end = Some(DetachReason::from(e));
        } else if a.link.unsent() + a.live.bytes() > QUEUE_CAP {
            a.end = Some(DetachReason::from(format!(
                "more than {} MiB unsent toward the client",
                QUEUE_CAP >> 20
            )));
        } else if a.link.unsent() > 0 && now.duration_since(a.link.last_progress) >= STALL_CAP {
            a.end = Some(DetachReason::from("client not reading for 10 s"));
        }
    }

    fn intervention(
        &self,
        a: &Attach,
        kind: InterventionKind,
        reason: String,
        detach: Option<DetachReason>,
    ) {
        self.intervention_for(a.uuid, &a.name, a.phase, kind, reason, detach);
    }

    fn intervention_for(
        &self,
        uuid: uuid::Uuid,
        name: &str,
        phase: AttachPhase,
        kind: InterventionKind,
        reason: String,
        detach: Option<DetachReason>,
    ) {
        let i = Intervention {
            account: self.plugin.port.account.clone(),
            kind,
            uuid,
            name: name.to_owned(),
            reason,
            detach,
            phase,
            at: now_ms(),
        };
        info!(account = %i.account, phase = ?i.phase, "intervention: {kind:?} ({})", i.reason);
        self.plugin.port.intervention(i);
    }

    /// Live frames to the client, in order, while their state matches the
    /// client link's and the replay is past its parts.
    /// The app's notices and packets, after the live packets: a client
    /// packet must land in the world the client is in. They wait in the
    /// port while the client is not settled in play (a notice raised during
    /// a configuration phase the pilot outlives would be lost otherwise).
    fn flush_app(&mut self) {
        let Some(a) = &mut self.attach else { return };
        if a.link_state != LinkState::Play || !settled(a) || a.end.is_some() {
            return;
        }
        let notices = self.plugin.port.take_notices();
        for text in &notices {
            a.link.send_raw(game(ClientboundSystemChat {
                content: text.as_str().into(),
                overlay: false,
            }));
        }
        // a chat line needs no world; entities do
        let mut packets = Vec::new();
        if a.handover_at.is_none()
            && a.controller == Controller::Human
            && !a.awaiting_login
            && a.live.front().is_none()
        {
            packets = self.plugin.port.take_client_packets();
            for p in &packets {
                a.link.send_raw(raw_of(p));
            }
        }
        // the spectators see them too
        spectate::give_app(&mut self.watchers, &notices, &packets);
    }

    fn flush_live(&mut self) {
        let Some(a) = &mut self.attach else { return };
        if !matches!(a.replay.stage, Stage::Done | Stage::Replaced | Stage::Rest)
            || (a.replay.stage == Stage::Rest && a.link.queued_frames() > 0)
        {
            return;
        }
        loop {
            let ready = match a.live.front().map(|l| l.state) {
                Some(s) => {
                    (s == ConnectionProtocol::Game && a.link_state == LinkState::Play)
                        || (s == ConnectionProtocol::Configuration
                            && a.link_state == LinkState::Config)
                }
                None => false,
            };
            if !ready {
                return;
            }
            let Some(l) = a.live.pop() else { return };
            if let Some((kind, seq)) = l.request {
                a.ledger.delivered(kind, Some(seq));
                if kind == Kind::Teleport {
                    a.teleports_delivered += 1;
                }
            }
            if l.login {
                a.awaiting_login = false;
                a.replay.login_delivered = true;
                a.moves.clear();
            }
            if l.new_level {
                // the client says `PlayerLoaded` once for its newest level:
                // the server's answer to this one is the bot's own unless
                // the client is in control
                a.expect_player_loaded_swallow =
                    !matches!(a.controller, Controller::Handover | Controller::Human);
            }
            if l.state == ConnectionProtocol::Configuration
                && frame_id(&l.raw).is_some_and(|(id, _)| id == config_cb::FINISH_CONFIGURATION)
            {
                a.finish_pending = true;
            }
            a.link.send_raw(l.raw);
            if l.start_configuration {
                a.ledger.commit_start_configuration();
                a.teleports_consumed = a.teleports_delivered;
                // nothing after it is play for the client until it acks
                return;
            }
        }
    }

    // --- client to server ---
}

impl Attach {
    /// The server's stream reached a `Login` or a `Respawn`: a vanilla
    /// client makes a new level there, and its block sequence starts again
    /// at 0 (1.21.4 `ClientLevel` owns the `BlockStatePredictionHandler`),
    /// as the bot's own does. The offset of the old level's numbers is void,
    /// and so is what the client was doing in it.
    fn new_level_in_stream(&mut self) {
        self.seq_k = 0;
        self.seq_max = 0;
        self.mining = None;
        self.use_item_at = None;
        self.knockback_at = None;
    }
}

/// No terminal frame toward the client waits for its ack:
/// after a delivered `StartConfiguration` the client reads configuration
/// until it acknowledges it, after a `FinishConfiguration` play until it
/// sends its own; a frame the proxy makes itself goes out only in between,
/// in the client's settled state.
/// Keep a chat line for clients that attach later, as plain system chat (a
/// signed line can't be replayed as it came: the client's signature state
/// would not match).
fn remember_chat(port: &AttachPort, now: Instant, content: azalea::FormattedText) {
    if port.chat_history_enabled() {
        port.record_chat(
            now,
            game(ClientboundSystemChat {
                content,
                overlay: false,
            }),
        );
    }
}

fn settled(a: &Attach) -> bool {
    a.ledger.e_client >= a.ledger.e_sent && !a.finish_pending
}

/// The id of a ledger request frame (teleport or ping id; 0 for a batch).
fn request_value(raw: &[u8]) -> i64 {
    match codec::decode::<ClientboundGamePacket>(raw) {
        Ok(ClientboundGamePacket::PlayerPosition(p)) => i64::from(p.id),
        Ok(ClientboundGamePacket::Ping(p)) => i64::from(p.id),
        _ => 0,
    }
}

/// The most entries in one replayed `PlayerInfoUpdate`. A whole tab list in
/// one packet grows with the server (each entry carries a skin's signed
/// properties and a chat session key, about 2 KiB); in parts, no frame of the
/// replay comes near the client's limits whatever the list's size.
pub const TAB_LIST_PART: usize = 128;

/// The tab list as the bot has it, own entry first, with the replay's extras.
fn tab_entries(
    world: &World,
    bot: Entity,
) -> Vec<azalea::protocol::packets::game::c_player_info_update::PlayerInfoEntry> {
    use azalea::protocol::packets::game::c_player_info_update::PlayerInfoEntry;
    let own = world
        .get::<azalea::player::GameProfileComponent>(bot)
        .map(|p| p.0.uuid);
    let extras = world.get::<ReplayTabExtras>(bot);
    let Some(tab) = world.get::<TabList>(bot) else {
        return Vec::new();
    };
    let mut out: Vec<PlayerInfoEntry> = tab
        .iter()
        .map(|(uuid, info)| {
            let x = extras
                .and_then(|e| e.0.get(uuid))
                .cloned()
                .unwrap_or_default();
            PlayerInfoEntry {
                profile: info.profile.clone(),
                chat_session: x.chat_session.as_deref().cloned(),
                game_mode: info.gamemode,
                listed: x.listed,
                latency: info.latency,
                display_name: info.display_name.clone(),
                list_order: x.list_order,
                update_hat: x.show_hat,
            }
        })
        .collect();
    out.sort_by_key(|e| Some(e.profile.uuid) != own);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Room for `left` more chunks.
    struct Counted {
        left: usize,
        sent: Vec<Arc<[u8]>>,
    }

    impl ChunkSink for Counted {
        fn room(&self) -> bool {
            self.left > 0
        }

        fn send(&mut self, frame: Arc<[u8]>) {
            self.left -= 1;
            self.sent.push(frame);
        }
    }

    /// The epoch changes between two slices; the second slice reads no
    /// chunk (of the new world's storage) and sends nothing.
    #[test]
    fn the_world_epoch_stops_the_chunk_encoder() {
        let mut chunks: VecDeque<ChunkPos> = (0..4).map(|x| ChunkPos::new(x, 0)).collect();
        let mut sink = Counted {
            left: 2,
            sent: Vec::new(),
        };
        let mut read = Vec::new();
        let old: Arc<[u8]> = Arc::from(&b"old"[..]);
        let n = chunk_slice(3, 3, &mut chunks, &mut sink, |p| {
            read.push(p);
            Some(old.clone())
        });
        assert_eq!(n, Some(2));
        assert_eq!(sink.sent.len(), 2);
        // the bot changed world: epoch 4, the storage is the new world's
        sink.left = 10;
        let n = chunk_slice(3, 4, &mut chunks, &mut sink, |p| {
            read.push(p);
            Some(Arc::from(&b"new"[..]))
        });
        assert_eq!(n, None);
        assert_eq!(
            read,
            [ChunkPos::new(0, 0), ChunkPos::new(1, 0)],
            "nothing read after the change"
        );
        assert!(
            sink.sent.iter().all(|f| &**f == b"old"),
            "no chunk of the new world sent"
        );
        assert_eq!(chunks.len(), 2, "the old replay's list is left alone");
    }

    /// The bot's ride from `SetPassengers`: mounted with everyone on the
    /// vehicle, kept through other vehicles' packets, off when its own
    /// vehicle's list no longer has it. The list is cut at the cap with the
    /// bot still on it.
    #[test]
    fn the_ride_follows_set_passengers() {
        let id = MinecraftEntityId;
        let passengers = |vehicle: i32, on: &[i32]| ClientboundSetPassengers {
            vehicle: id(vehicle),
            passengers: on.iter().copied().map(id).collect(),
        };
        let me = Some(id(1));
        let boat = riding_after(None, me, &passengers(50, &[9, 1])).expect("mounted");
        assert_eq!(
            (boat.vehicle, &boat.passengers[..]),
            (id(50), &[id(9), id(1)][..])
        );
        // another vehicle's passengers change nothing
        let same = riding_after(Some(boat.clone()), me, &passengers(60, &[9]));
        assert_eq!(same, Some(boat.clone()));
        // the other passenger gets off: still riding, with the new list
        let alone = riding_after(Some(boat.clone()), me, &passengers(50, &[1])).expect("riding");
        assert_eq!(alone.passengers, [id(1)]);
        // the bot gets off
        assert_eq!(
            riding_after(Some(boat.clone()), me, &passengers(50, &[9])),
            None
        );
        assert_eq!(
            riding_after(Some(boat.clone()), me, &passengers(50, &[])),
            None
        );
        // from one vehicle straight onto another
        let cart = riding_after(Some(boat), me, &passengers(70, &[1])).expect("riding");
        assert_eq!(cart.vehicle, id(70));
        // before the bot's own id is known, nothing mounts it
        assert_eq!(riding_after(None, None, &passengers(50, &[1])), None);
        // a list over the cap keeps the bot
        let many: Vec<i32> = (100..300).chain([1]).collect();
        let crowd = riding_after(None, me, &passengers(50, &many)).expect("mounted");
        assert_eq!(crowd.passengers.len(), azalea::attach_hooks::PASSENGERS_CAP);
        assert!(crowd.passengers.contains(&id(1)));
    }

    /// A chunk forgotten since T0 is skipped, the rest go.
    #[test]
    fn a_forgotten_chunk_is_skipped() {
        let mut chunks: VecDeque<ChunkPos> = (0..3).map(|x| ChunkPos::new(x, 0)).collect();
        let mut sink = Counted {
            left: 10,
            sent: Vec::new(),
        };
        let n = chunk_slice(1, 1, &mut chunks, &mut sink, |p| {
            (p.x != 1).then(|| Arc::from(&b"c"[..]))
        });
        assert_eq!(n, Some(3));
        assert_eq!(sink.sent.len(), 2);
        assert!(chunks.is_empty());
    }
}
