//! The public face of the crate: [`AttachPlugin`] (settings, the listener,
//! the systems), [`AttachHandle`] (detach, who is attached, the allow list)
//! and [`AttachEvent`] (attached, detached, alerts).

use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use azalea::{
    ClientInformation,
    account::Account,
    app::{App, Plugin, PostUpdate},
    connection::RawConnection,
    ecs::prelude::*,
    entity::LocalEntity,
    player::GameProfileComponent,
    protocol::packets::ConnectionProtocol,
};
use parking_lot::Mutex;
use tracing::{info, warn};
use uuid::Uuid;

use crate::{
    acceptor::{Acceptor, Listener, ListenerGuard},
    allow::AllowList,
    config::{
        AttachConfig, AttachConfigError, ClientAuth, DEFAULT_COMPRESSION_THRESHOLD,
        DEFAULT_MAX_ATTACHED, DEFAULT_REFRESH_MAX_PER_10MIN, DEFAULT_REFRESH_MIN_INTERVAL_S,
        DEFAULT_REFRESH_VIEW_DISTANCE, DEFAULT_SHARED_STORE_BYTES, DEFAULT_SHARED_STORE_ENTRIES,
        RefreshMode,
    },
    plugin::{ProxyPlugin, ProxySystems, account_matches, check_accounts},
    port::{
        AttachInfo, AttachPhase, AttachPort, BotStatus, ClientLink, DetachReason, Intervention,
        InterventionKind, Joinable, Registry, now_ms,
    },
};

/// Mojang's `hasJoined` endpoint (online client auth).
pub const MOJANG_HAS_JOINED: &str = "https://sessionserver.mojang.com/session/minecraft/hasJoined";

/// A client that sits in the listener waiting for the bot to take it is
/// refused after this long.
pub const WAITING_TTL: Duration = crate::port::WAITING_TTL;

/// The view distance refresh on attach.
///
/// With it on, the proxy lowers the bot's view distance for a moment and
/// restores it, so the server resends the bot's surroundings and the client
/// gets complete chunk data. The server sees this as two client settings
/// changes. With it off nothing is sent to the server for the attach, and
/// the replay works from what the bot kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefreshSettings {
    pub mode: RefreshMode,
    /// The low view distance (at least 2, under the bot's own).
    pub view_distance: u8,
    /// The minimum time between two refreshes of one bot.
    pub min_interval: Duration,
    /// Refreshes of one bot per 10 minutes at most.
    pub max_per_10min: u32,
}

impl Default for RefreshSettings {
    fn default() -> Self {
        Self {
            mode: RefreshMode::On,
            view_distance: DEFAULT_REFRESH_VIEW_DISTANCE,
            min_interval: Duration::from_secs(DEFAULT_REFRESH_MIN_INTERVAL_S),
            max_per_10min: DEFAULT_REFRESH_MAX_PER_10MIN,
        }
    }
}

impl RefreshSettings {
    /// No refresh: no settings traffic toward the server on attach.
    pub fn off() -> Self {
        Self {
            mode: RefreshMode::Off,
            ..Self::default()
        }
    }
}

/// Resource bounds. The ones marked process-wide are shared by every
/// [`AttachPlugin`] in the process: each is the tightest (smallest) value
/// any plugin built so far asked for, so a plugin built later with looser
/// limits (the defaults, say) never loosens what an earlier one set. The
/// others belong to the plugin they are set on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttachLimits {
    /// Clients attached at once in the process (process-wide).
    pub max_attached: usize,
    /// Compression threshold toward this plugin's client; `None`: off.
    /// Per plugin, not process-wide.
    pub compression_threshold: Option<u32>,
    /// Sign-type block entity bytes the engine keeps for replays
    /// (process-wide).
    pub sign_store_bytes: usize,
    /// Bounds of the login-data store shared by the bots of the process
    /// (process-wide).
    pub shared_store_bytes: usize,
    pub shared_store_entries: usize,
}

impl Default for AttachLimits {
    fn default() -> Self {
        Self {
            max_attached: DEFAULT_MAX_ATTACHED,
            compression_threshold: Some(DEFAULT_COMPRESSION_THRESHOLD),
            sign_store_bytes: azalea::world::chunk::block_entities::SIGN_STORE_BYTES,
            shared_store_bytes: DEFAULT_SHARED_STORE_BYTES,
            shared_store_entries: DEFAULT_SHARED_STORE_ENTRIES,
        }
    }
}

/// The limits shared by every plugin in the process (the process-wide
/// fields of [`AttachLimits`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessLimits {
    /// See [`AttachLimits::max_attached`].
    pub max_attached: usize,
    /// See [`AttachLimits::sign_store_bytes`].
    pub sign_store_bytes: usize,
    /// See [`AttachLimits::shared_store_bytes`].
    pub shared_store_bytes: usize,
    /// See [`AttachLimits::shared_store_entries`].
    pub shared_store_entries: usize,
}

impl ProcessLimits {
    fn of(l: &AttachLimits) -> Self {
        Self {
            max_attached: l.max_attached,
            sign_store_bytes: l.sign_store_bytes,
            shared_store_bytes: l.shared_store_bytes,
            shared_store_entries: l.shared_store_entries,
        }
    }

    /// The tighter of the two, per field.
    fn tightest(self, other: Self) -> Self {
        Self {
            max_attached: self.max_attached.min(other.max_attached),
            sign_store_bytes: self.sign_store_bytes.min(other.sign_store_bytes),
            shared_store_bytes: self.shared_store_bytes.min(other.shared_store_bytes),
            shared_store_entries: self.shared_store_entries.min(other.shared_store_entries),
        }
    }
}

/// The process-wide limits in force, the per-field minimum over every
/// plugin built (`None` before the first build). Per-plugin settings, such as
/// the compression threshold, are not part of it.
static PROCESS_LIMITS: Mutex<Option<ProcessLimits>> = Mutex::new(None);

/// Fold `limits`' process-wide fields into the ones in force (per field,
/// the smaller wins) and return the result.
fn tighten_process_limits(limits: &AttachLimits) -> ProcessLimits {
    let mut p = PROCESS_LIMITS.lock();
    let next = match *p {
        None => ProcessLimits::of(limits),
        Some(prev) => prev.tightest(ProcessLimits::of(limits)),
    };
    *p = Some(next);
    next
}

/// The process-wide limits in force (see [`AttachLimits`]); `None` before
/// any [`AttachPlugin`] was built.
#[doc(hidden)]
pub fn process_limits() -> Option<ProcessLimits> {
    *PROCESS_LIMITS.lock()
}

/// What happened to the attach, as a Bevy message in the bot's app (read
/// it with `MessageReader<AttachEvent>`).
#[derive(Clone, Debug, Message, PartialEq)]
pub enum AttachEvent {
    /// A client has control of the bot (the handover is done).
    Attached {
        account: String,
        uuid: Uuid,
        name: String,
    },
    /// A client watches the bot as a spectator: it joined as one, or gave
    /// control back with [`AttachHandle::spectate`] (the bot has control
    /// again). [`AttachEvent::Attached`] follows if it takes control again.
    Spectating {
        account: String,
        uuid: Uuid,
        name: String,
    },
    /// A client was let go (or never got control): it was disconnected and
    /// the bot owns its actuators again (a spectator too, when it leaves or
    /// is disconnected).
    Detached {
        account: String,
        uuid: Uuid,
        name: String,
        reason: DetachReason,
    },
    /// Something the operator should know: a proxy panic, a listener that
    /// couldn't bind, a full store, a refresh the server ignored.
    Alert { account: String, text: String },
}

/// Attach a vanilla 1.21.4 client to this bot's live session.
///
/// One per bot. A swarm adds one per bot with [`AttachPlugin::for_account`].
/// Build fails (the plugin panics) when the settings are unsafe; see
/// [`AttachPlugin::check`].
///
/// ```no_run
/// # use azalea_attach::{AttachPlugin, ClientAuth};
/// let attach = AttachPlugin::new("127.0.0.1:25566".parse().unwrap())
///     .client_auth(ClientAuth::Online)
///     .allow([uuid::Uuid::nil()]);
/// let handle = attach.handle();
/// // azalea::ClientBuilder::new().add_plugins(attach) ...
/// # drop(handle);
/// ```
pub struct AttachPlugin {
    account: Option<String>,
    bind: SocketAddr,
    client_auth: ClientAuth,
    allow_public_bind: bool,
    refresh: RefreshSettings,
    limits: AttachLimits,
    has_joined_url: String,
    waiting_ttl: Duration,
    max_spectators: usize,
    handle: AttachHandle,
}

impl AttachPlugin {
    /// Listen on `bind`, online auth, nobody allowed yet, refresh on.
    pub fn new(bind: SocketAddr) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let label = format!("bot-{}", N.fetch_add(1, Ordering::Relaxed));
        Self::with_port(None, Registry::global().port(&label), bind)
    }

    /// Bind to the swarm bot with this account name.
    pub fn for_account(account: &str, bind: SocketAddr) -> Self {
        Self::with_port(
            Some(account.to_owned()),
            Registry::global().port(account),
            bind,
        )
    }

    fn with_port(account: Option<String>, port: Arc<AttachPort>, bind: SocketAddr) -> Self {
        Self {
            account,
            bind,
            client_auth: ClientAuth::Online,
            allow_public_bind: false,
            refresh: RefreshSettings::default(),
            limits: AttachLimits::default(),
            has_joined_url: MOJANG_HAS_JOINED.into(),
            waiting_ttl: WAITING_TTL,
            max_spectators: crate::config::DEFAULT_MAX_SPECTATORS,
            handle: AttachHandle(Arc::new(HandleInner {
                port,
                allow: AllowList::default(),
                spectator_allow: AllowList::default(),
                bound: Mutex::new(None),
            })),
        }
    }

    /// How the client logs in. [`ClientAuth::Offline`] is accepted only on
    /// a loopback bind.
    #[must_use]
    pub fn client_auth(mut self, auth: ClientAuth) -> Self {
        self.client_auth = auth;
        self
    }

    /// Who may attach (replaces the list). Everyone on it gets full control
    /// of the bot's account while attached. Empty: nobody.
    #[must_use]
    pub fn allow(self, uuids: impl IntoIterator<Item = Uuid>) -> Self {
        self.handle.0.allow.set(uuids);
        self
    }

    /// Who may only spectate (replaces the list). A client on it watches
    /// the bot with its own view and nothing it sends reaches the server;
    /// clients on [`AttachPlugin::allow`] may spectate too while someone
    /// else controls. Empty: nobody.
    #[must_use]
    pub fn spectator_allow(self, uuids: impl IntoIterator<Item = Uuid>) -> Self {
        self.handle.0.spectator_allow.set(uuids);
        self
    }

    /// Spectators at once (default 4).
    #[must_use]
    pub fn max_spectators(mut self, n: usize) -> Self {
        self.max_spectators = n;
        self
    }

    /// Bind outside loopback and private ranges.
    #[must_use]
    pub fn allow_public_bind(mut self, yes: bool) -> Self {
        self.allow_public_bind = yes;
        self
    }

    #[must_use]
    pub fn refresh(mut self, refresh: RefreshSettings) -> Self {
        self.refresh = refresh;
        self
    }

    #[must_use]
    pub fn limits(mut self, limits: AttachLimits) -> Self {
        self.limits = limits;
        self
    }

    /// The session server's `hasJoined` URL for online auth (default:
    /// Mojang's).
    #[must_use]
    pub fn has_joined_url(mut self, url: impl Into<String>) -> Self {
        self.has_joined_url = url.into();
        self
    }

    /// How long a client may wait for the bot to take it (tests).
    #[doc(hidden)]
    #[must_use]
    pub fn waiting_ttl(mut self, ttl: Duration) -> Self {
        self.waiting_ttl = ttl;
        self
    }

    /// The handle to this bot's attach (also a resource in the bot's app).
    pub fn handle(&self) -> AttachHandle {
        self.handle.clone()
    }

    /// The settings checks [`Plugin::build`] runs: the bind is loopback or
    /// private unless public binds are allowed, offline auth binds loopback
    /// only, the refresh's view distance is at least 2, and the `hasJoined`
    /// URL is https (plain http only to a loopback host, for a local fake).
    pub fn check(&self) -> Result<(), AttachConfigError> {
        self.config().check()?;
        check_has_joined_url(&self.has_joined_url)
    }

    fn config(&self) -> AttachConfig {
        AttachConfig {
            bind: self.bind,
            client_auth: self.client_auth,
            allow: self.handle.0.allow.clone(),
            spectator_allow: self.handle.0.spectator_allow.clone(),
            max_spectators: self.max_spectators,
            spectator_queue_cap: crate::config::DEFAULT_SPECTATOR_QUEUE,
            compression_threshold: self.limits.compression_threshold,
            allow_public_bind: self.allow_public_bind,
            refresh: self.refresh.mode,
            refresh_view_distance: self.refresh.view_distance,
            refresh_min_interval: self.refresh.min_interval.as_secs(),
            refresh_max_per_10min: self.refresh.max_per_10min,
        }
    }
}

/// The session server answers who a client is, so it must be reached over
/// TLS; plain http is accepted only to a loopback host.
fn check_has_joined_url(url: &str) -> Result<(), AttachConfigError> {
    let u = reqwest::Url::parse(url).map_err(|e| AttachConfigError::HasJoinedUrlInvalid {
        url: url.to_owned(),
        error: e.to_string(),
    })?;
    let host = u.host_str().unwrap_or_default();
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    match u.scheme() {
        "https" if !host.is_empty() => Ok(()),
        "http" if loopback => Ok(()),
        "http" => Err(AttachConfigError::HasJoinedUrlInsecure {
            url: url.to_owned(),
        }),
        s => Err(AttachConfigError::HasJoinedUrlScheme {
            url: url.to_owned(),
            scheme: s.to_owned(),
        }),
    }
}

impl Plugin for AttachPlugin {
    fn build(&self, app: &mut App) {
        // `self.check()`, not only the config's: it also holds the
        // `hasJoined` URL to https, which the config doesn't know about
        if let Err(e) = self.check() {
            panic!("AttachPlugin refuses to start: {e}");
        }
        let cfg = self.config();
        if let Some(bots) = app.world().get_resource::<AttachBots>() {
            check_accounts(
                bots.0.iter().map(|b| b.account.as_deref()),
                self.account.as_deref(),
            );
        }
        let limits = tighten_process_limits(&self.limits);
        let registry = Registry::global();
        registry.set_max_attached(limits.max_attached);
        registry
            .store()
            .set_caps(limits.shared_store_bytes, limits.shared_store_entries);
        crate::config::apply_engine_caps(limits.sign_store_bytes);

        let port = self.handle.0.port.clone();
        let listener = Listener::new(
            port.clone(),
            cfg.clone(),
            cfg.bind,
            self.has_joined_url.clone(),
        );
        let guard = match Acceptor::global().and_then(|a| a.add(listener)) {
            Ok(g) => {
                *self.handle.0.bound.lock() = Some(g.addr);
                info!("attach listener on {}", g.addr);
                Some(g)
            }
            Err(e) => {
                port.alert(format!("attach listener can't start on {}: {e}", cfg.bind));
                None
            }
        };

        let alerts = port.clone();
        let mut proxy = ProxyPlugin::new(port, cfg.clone());
        if let Some(account) = &self.account {
            proxy = proxy.account(account);
        }
        proxy.alert = Some(Arc::new(move |what: &str, text: String| {
            alerts.alert(format!("{what}: {text}"));
        }));
        let bot = AttachBot {
            handle: self.handle.clone(),
            account: self.account.clone(),
            cfg,
            waiting_ttl: self.waiting_ttl,
            _listener: guard,
            registered: self.account.is_none(),
            bound: None,
            joinable: None,
            checked_view_distance: None,
        };
        if let Some(mut bots) = app.world_mut().get_resource_mut::<AttachBots>() {
            bots.0.push(bot);
            app.world_mut().remove_resource::<AttachHandle>();
        } else {
            app.insert_resource(self.handle.clone())
                .insert_resource(AttachBots(vec![bot]))
                .add_message::<AttachEvent>()
                .add_systems(
                    PostUpdate,
                    (
                        (publish_status, check_refresh_view_distance)
                            .chain()
                            .before(ProxySystems),
                        bookkeeping.after(ProxySystems),
                    ),
                );
        }
        app.add_plugins(proxy);
    }

    fn is_unique(&self) -> bool {
        false
    }
}

/// One plugin's state in the app, with its listener (it stops when the app
/// goes).
struct AttachBot {
    handle: AttachHandle,
    account: Option<String>,
    cfg: AttachConfig,
    waiting_ttl: Duration,
    _listener: Option<ListenerGuard>,
    /// The port was made for this plugin alone (under a generated label no
    /// one looks up): its registry entry goes with the bot. A named
    /// account's port outlives its apps, for the owner's next one.
    registered: bool,
    bound: Option<Entity>,
    joinable: Option<Joinable>,
    checked_view_distance: Option<u8>,
}

impl Drop for AttachBot {
    fn drop(&mut self) {
        // the listener guard (a field) stops listening after this; the
        // registry must not keep a port for every plugin ever built
        if self.registered {
            Registry::global().remove(&self.handle.0.port);
        }
    }
}

#[derive(Resource)]
struct AttachBots(Vec<AttachBot>);

/// The attach of the bot it is on.
#[derive(Clone, Component, Debug)]
pub struct BotAttach(pub AttachHandle);

struct HandleInner {
    port: Arc<AttachPort>,
    allow: AllowList,
    spectator_allow: AllowList,
    bound: Mutex<Option<SocketAddr>>,
}

/// A handle to one bot's attach, usable from any thread. A resource in the
/// app with one plugin; the bound bot entity carries it as [`BotAttach`].
#[derive(Clone, Resource)]
pub struct AttachHandle(Arc<HandleInner>);

impl std::fmt::Debug for AttachHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AttachHandle")
            .field("local_addr", &self.local_addr())
            .field("attached", &self.attached())
            .finish()
    }
}

impl AttachHandle {
    /// Detach the client now, whatever the phase (waiting for the bot,
    /// replay, handover, human): it is disconnected and the bot gets its
    /// actuators back at its next update. `true` when a client held the
    /// attach slot (see [`AttachHandle::attached`]): the detach is armed for
    /// that client and carried out at the proxy's next run, unless the
    /// attach ends first for its own reason. `false` if no client was
    /// attached; nothing is left armed then, so a later client is never
    /// detached by it.
    pub fn detach(&self) -> bool {
        self.0.port.arm_detach(None)
    }

    /// Give control back to the bot and keep the client connected as a
    /// spectator (ZenithProxy's spectator mode): the client is moved into a
    /// view of its own (game mode spectator, its own entity id, the bot
    /// shown as another player it can follow), nothing it sends reaches the
    /// server except commands and chat for the bot app, and the bot goes
    /// back to its own logic: [`AttachHandle::attached`] is `None` and
    /// [`crate::Controller`] is `Bot` once it is done. `true` when a client
    /// held the attach slot; carried out once it has control, and
    /// [`AttachEvent::Spectating`] follows.
    /// [`AttachHandle::take_control`] gives it control again.
    pub fn spectate(&self) -> bool {
        self.0.port.request_spectate()
    }

    /// A spectator takes control: a fresh replay and handover as an
    /// attach. Only a client on [`AttachPlugin::allow`] can, and only while
    /// nobody controls the bot (otherwise it keeps spectating).
    /// `true` when `uuid` is a spectator.
    pub fn take_control(&self, uuid: Uuid) -> bool {
        self.0.port.request_control(uuid)
    }

    /// The spectators now.
    pub fn spectators(&self) -> Vec<crate::port::SpectatorInfo> {
        self.0.port.spectators()
    }

    /// Disconnect a spectator. `true` if `uuid` is one.
    pub fn detach_spectator(&self, uuid: Uuid) -> bool {
        self.0.port.request_kick(uuid)
    }

    /// Replace the spectator allow list. A spectator taken off it (and not
    /// on the control list) is disconnected within a few seconds.
    pub fn set_spectator_allow(&self, uuids: impl IntoIterator<Item = Uuid>) {
        self.0.spectator_allow.set(uuids);
    }

    /// The spectator allow list (shared: changes through it apply at once).
    pub fn spectator_allow_list(&self) -> &AllowList {
        &self.0.spectator_allow
    }

    /// Spectators follow the bot's view: their camera is locked to the
    /// bot's player (the default); `false` lets them fly free. Applies to
    /// the spectators now and later.
    pub fn set_spectator_follow(&self, follow: bool) {
        self.0.port.set_follow(follow);
    }

    pub fn spectator_follow(&self) -> bool {
        self.0.port.follow()
    }

    /// The client attached, if any: `Some` from the moment the client is
    /// admitted (logged in and let through, waiting for the bot to take it)
    /// through the replay, the handover and the time a person drives,
    /// until the detach has disconnected it and freed the slot. The phase
    /// in [`AttachInfo`] says how far it got.
    pub fn attached(&self) -> Option<AttachInfo> {
        self.0.port.attached()
    }

    /// Set the text the server list shows for the listener (legacy `§`
    /// colour codes work; a newline starts the second line). `None` goes
    /// back to the default (`name: state`, and ` attached`).
    pub fn set_motd(&self, motd: Option<String>) {
        self.0.port.set_motd(motd);
    }

    /// Set the server list icon: a `data:image/png;base64,...` URL of a
    /// 64x64 PNG, or `None` for no icon.
    pub fn set_favicon(&self, favicon: Option<String>) {
        self.0.port.set_favicon(favicon);
    }

    /// Replace the allow list. A pilot taken off it is detached within a
    /// few seconds.
    pub fn set_allow(&self, uuids: impl IntoIterator<Item = Uuid>) {
        self.0.allow.set(uuids);
    }

    /// The allow list (shared: changes through it apply at once).
    pub fn allow_list(&self) -> &AllowList {
        &self.0.allow
    }

    /// The address the listener is bound to (`None` before the plugin is
    /// built, or when it couldn't bind).
    pub fn local_addr(&self) -> Option<SocketAddr> {
        *self.0.bound.lock()
    }

    /// The proxy's counters (refusals, drops, rewrites, refreshes, ...).
    pub fn counters(&self) -> BTreeMap<String, u64> {
        self.0.port.counters()
    }

    /// Packets for the attached client and the spectators only (the server
    /// never sees them), e.g. client-side entities for an overlay. Dropped
    /// if nobody is attached; sent in order once the client controls the
    /// bot (a spectator gets them once its view is in place). The client
    /// forgets them at the detach, and a controller that spectates, at the
    /// view change. Entity ids must not collide with the server's.
    pub fn send_to_client(
        &self,
        packets: impl IntoIterator<Item = azalea::protocol::packets::game::ClientboundGamePacket>,
    ) {
        self.port().send_to_client(packets);
    }

    /// Take the attached player's commands that start with `/<prefix>`
    /// (`/<prefix>` alone or `/<prefix> ...`): they never reach the server
    /// and wait in [`AttachHandle::take_commands`]. `None` (the default)
    /// sends every command to the server.
    pub fn set_command_prefix(&self, prefix: Option<String>) {
        self.port().set_command_prefix(prefix);
    }

    /// More command names for the bot app, besides the prefix: the
    /// pilot's `/<name> ...` (first word, case ignored) goes to
    /// [`AttachHandle::take_commands`] instead of the server, and so does
    /// its tab completion. Replaces the earlier set. Names a server has
    /// too are the app's for the pilot, so list only names that are safe.
    pub fn set_app_commands(&self, names: impl IntoIterator<Item = String>) {
        self.port().set_app_commands(names);
    }

    /// A chat message that starts with `prefix` (`!`) goes to the bot app
    /// instead of the server: [`AttachHandle::take_commands`] gets the text
    /// after the prefix. `None` (the default) sends all chat on.
    pub fn set_chat_prefix(&self, prefix: Option<String>) {
        self.port().set_chat_prefix(prefix);
    }

    /// The commands for the bot app since the last call (the pilot's and
    /// the spectators'), without the slash (`pp status`, `status`; chat after
    /// its prefix), oldest first.
    pub fn take_commands(&self) -> Vec<String> {
        self.port().take_commands()
    }

    /// As [`AttachHandle::take_commands`], with who sent each (a
    /// spectator's command is the app's to allow or refuse).
    pub fn take_app_commands(&self) -> Vec<crate::port::AppCommand> {
        self.port().take_app_commands()
    }

    /// A system message for the attached player and the spectators (`§`
    /// colour codes work). Dropped if nobody is attached; sent once the
    /// client is in play.
    pub fn notice(&self, text: impl Into<String>) {
        self.port().notice(text.into());
    }

    /// What the controlling client may do (the action limiter). `uuid`:
    /// that client's policy; `None`: the default for every client without
    /// one of its own. The app decides who is an owner and who is a friend.
    /// Takes effect on the pilot's next packet. Refused packets never reach
    /// the server; the client is put back in step and told, at most once a
    /// second. App commands and the app chat prefix are never limited.
    /// Everything is allowed until set.
    pub fn set_limits(&self, uuid: Option<Uuid>, limits: crate::Limits) {
        self.0.port.set_limits(uuid, limits);
    }

    /// Drop a client's own policy: it falls back to the default.
    pub fn clear_limits(&self, uuid: Uuid) {
        self.0.port.clear_limits(uuid);
    }

    /// The policy in force for `uuid`.
    pub fn limits(&self, uuid: Uuid) -> crate::Limits {
        (*self.0.port.limits_for(uuid)).clone()
    }

    /// Keep the last `seconds` of chat the bot sees, at most `max_count`
    /// messages (caps: 3600 s, 1000, 1 MiB), and send it to a client after
    /// it attaches (before the control notice) and, with `spectators`, to
    /// spectators when they are placed. Messages are replayed as plain
    /// system chat, so signed chat can't upset the client's signature
    /// state. `seconds` or `max_count` of 0 turns it off and forgets what
    /// was kept. Off by default.
    pub fn set_chat_history(&self, seconds: u32, max_count: usize, spectators: bool) {
        self.0.port.set_chat_history(seconds, max_count, spectators);
    }

    /// Experimental coordinate obfuscation: what the client sees is shifted
    /// by a constant x/z offset (a multiple of 16, see
    /// [`CoordObf::constant`](crate::CoordObf::constant)) and what the pilot
    /// sends is shifted back. `uuid`: that client; `None`: the default.
    /// Applies to clients that connect afterwards. Covers the packets listed
    /// in the README and leaves the others as they are; read the list
    /// before relying on it.
    pub fn set_coord_obfuscation_experimental(&self, uuid: Option<Uuid>, mode: crate::CoordObf) {
        self.0.port.set_obf(uuid, mode);
    }

    #[doc(hidden)]
    pub fn port(&self) -> &Arc<AttachPort> {
        &self.0.port
    }
}

type StatusData = (
    Entity,
    Option<&'static Account>,
    &'static RawConnection,
    Option<&'static GameProfileComponent>,
);

/// What the listener shows and admits, from the bot's connection: on change
/// only (no lock or allocation while it holds).
fn publish_status(
    mut bots: ResMut<AttachBots>,
    conns: Query<StatusData, With<LocalEntity>>,
    mut commands: Commands,
) {
    for bot in &mut bots.0 {
        let wanted = bot.account.as_deref();
        let found = bot
            .bound
            .and_then(|e| conns.get(e).ok())
            .filter(|(_, account, ..)| account_matches(wanted, *account))
            .or_else(|| {
                conns
                    .iter()
                    .find(|(_, account, ..)| account_matches(wanted, *account))
            });
        let entity = found.map(|(e, ..)| e);
        if bot.bound != entity {
            if let Some(old) = bot.bound {
                commands.entity(old).try_remove::<BotAttach>();
            }
            bot.bound = entity;
            if let Some(e) = entity {
                commands.entity(e).try_insert(BotAttach(bot.handle.clone()));
            }
        }
        match found {
            Some((_, _, conn, profile)) => {
                let name = profile.map(|p| p.0.name.as_str());
                match conn.state {
                    ConnectionProtocol::Game => bot.set_status(Joinable::Session, "Play", name),
                    ConnectionProtocol::Configuration | ConnectionProtocol::Login => {
                        bot.set_status(Joinable::Configuration, "Configuration", name);
                    }
                    _ => bot.set_status(Joinable::No, "Offline", name),
                }
            }
            None => bot.set_status(Joinable::No, "Offline", None),
        }
    }
}

impl AttachBot {
    fn set_status(&mut self, joinable: Joinable, state: &str, name: Option<&str>) {
        if self.joinable == Some(joinable) {
            return;
        }
        self.joinable = Some(joinable);
        self.handle.0.port.update_status(|prev| BotStatus {
            name: name.map_or_else(|| prev.name.clone(), str::to_owned),
            state: state.into(),
            joinable,
            next_attempt_s: None,
            profile: if joinable == Joinable::No {
                None
            } else {
                prev.profile.clone()
            },
        });
    }
}

/// The refresh's view distance must be under the bot's own (else every
/// refresh does nothing useful). The bot's is known only once it has its
/// client information: checked then, and again whenever it changes, with
/// one warning and alert per view distance that fails.
fn check_refresh_view_distance(
    mut bots: ResMut<AttachBots>,
    infos: Query<&ClientInformation, With<LocalEntity>>,
) {
    for bot in &mut bots.0 {
        let Some(info) = bot.bound.and_then(|e| infos.get(e).ok()) else {
            continue;
        };
        if bot.checked_view_distance == Some(info.view_distance) {
            continue;
        }
        bot.checked_view_distance = Some(info.view_distance);
        if let Err(e) = bot.cfg.check_refresh(info.view_distance) {
            warn!("{e}");
            bot.handle.0.port.alert(e.to_string());
        }
    }
}

/// Let go a client that was waiting for the bot: reported, then
/// disconnected with the reason.
fn drop_waiting(port: &AttachPort, link: ClientLink, reason: DetachReason) {
    let text = reason.to_string();
    info!("[attach] {} never taken: {text}", link.name);
    port.intervention(Intervention {
        account: port.account.clone(),
        kind: InterventionKind::Detach,
        uuid: link.uuid,
        name: link.name.clone(),
        reason: text.clone(),
        detach: Some(reason),
        phase: AttachPhase::Config,
        at: now_ms(),
    });
    crate::link::refuse(link, &text);
}

/// Attach and detach facts and alerts become [`AttachEvent`]s; a client that
/// waited [`WAITING_TTL`] without the bot taking it is refused, and is
/// reported detached like any other client let go.
fn bookkeeping(bots: Res<AttachBots>, mut events: MessageWriter<AttachEvent>) {
    for bot in &bots.0 {
        let port = &bot.handle.0.port;
        let ttl = bot.waiting_ttl;
        if port.link_waiting() {
            // a detach armed for a client the bot hasn't taken yet: no proxy
            // runs for it, so it is let go here
            if let Some(link) = port.take_waiting_if_armed() {
                let reason = DetachReason::Requested(AttachPhase::Config);
                drop_waiting(port, link, reason);
            } else if let Some(link) = port.expire_waiting(ttl) {
                let reason = DetachReason::NeverTaken {
                    secs: ttl.as_secs(),
                };
                drop_waiting(port, link, reason);
            }
        }
        if port.watchers_waiting() {
            for link in port.expire_watchers(ttl) {
                let reason = DetachReason::NeverTaken {
                    secs: ttl.as_secs(),
                };
                drop_waiting(port, link, reason);
            }
        }
        if !port.take_events_pending() {
            continue;
        }
        for i in port.take_interventions() {
            let account = i.account;
            events.write(match i.kind {
                InterventionKind::Attach => AttachEvent::Attached {
                    account,
                    uuid: i.uuid,
                    name: i.name,
                },
                InterventionKind::Spectate => AttachEvent::Spectating {
                    account,
                    uuid: i.uuid,
                    name: i.name,
                },
                InterventionKind::Detach => AttachEvent::Detached {
                    account,
                    uuid: i.uuid,
                    name: i.name,
                    reason: i.detach.unwrap_or(DetachReason::Other(i.reason)),
                },
            });
        }
        for text in port.take_alerts() {
            warn!("attach alert: {text}");
            events.write(AttachEvent::Alert {
                account: port.account.clone(),
                text,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bind() -> SocketAddr {
        "127.0.0.1:0".parse().unwrap()
    }

    /// The compression threshold is the plugin's own: a later plugin's
    /// setting changes neither an earlier plugin's nor the process limits.
    #[test]
    fn compression_threshold_is_per_plugin_not_process_wide() {
        let with = |t: Option<u32>| {
            AttachPlugin::new(bind())
                .limits(AttachLimits {
                    compression_threshold: t,
                    ..AttachLimits::default()
                })
                .config()
                .compression_threshold
        };
        let a = with(Some(64));
        let b = with(None);
        let c = with(Some(1024));
        assert_eq!((a, b, c), (Some(64), None, Some(1024)));
        // process limits carry no threshold at all; folding in one plugin's
        // limits can't change another's
        let before = tighten_process_limits(&AttachLimits::default());
        let after = tighten_process_limits(&AttachLimits {
            compression_threshold: Some(1),
            ..AttachLimits::default()
        });
        assert_eq!(before, after);
    }

    /// A plugin made with a generated label leaves the global registry when
    /// its bot goes; a named account's port stays for the owner's next app.
    #[test]
    fn an_anonymous_plugin_leaves_the_registry_with_its_bot() {
        let plugin = AttachPlugin::new(bind());
        let port = plugin.handle().port().clone();
        assert!(Registry::global().get(&port.account).is_some());
        let bot = |account: Option<String>, handle: AttachHandle| AttachBot {
            registered: account.is_none(),
            handle,
            account,
            cfg: AttachConfig::default(),
            waiting_ttl: WAITING_TTL,
            _listener: None,
            bound: None,
            joinable: None,
            checked_view_distance: None,
        };
        drop(bot(None, plugin.handle()));
        assert!(Registry::global().get(&port.account).is_none());
        // the handle still works
        assert!(plugin.handle().attached().is_none());

        let named = AttachPlugin::for_account("api-test-named-bot", bind());
        drop(bot(Some("api-test-named-bot".into()), named.handle()));
        assert!(Registry::global().get("api-test-named-bot").is_some());
    }

    #[test]
    fn detach_reasons_read_as_the_old_text() {
        assert_eq!(
            DetachReason::Requested(AttachPhase::Human).to_string(),
            "detach requested at Human"
        );
        assert_eq!(
            DetachReason::AllowListRemoved.to_string(),
            "removed from the allow list"
        );
        assert_eq!(
            DetachReason::NeverTaken { secs: 60 }.to_string(),
            "bot still not in play after 60 s"
        );
        assert_eq!(
            DetachReason::from("client flood").to_string(),
            "client flood"
        );
    }

    #[test]
    fn config_errors_read_as_the_old_text() {
        let public: SocketAddr = "8.8.8.8:25565".parse().unwrap();
        let e = AttachPlugin::new(public).check().unwrap_err();
        assert_eq!(e, AttachConfigError::PublicBind { bind: public });
        assert_eq!(
            e.to_string(),
            "attach bind 8.8.8.8:25565 is not loopback or private (set allow_public_bind to bind it anyway)"
        );
        let e = AttachPlugin::new(bind())
            .has_joined_url("http://example.org/x")
            .check()
            .unwrap_err();
        assert!(matches!(e, AttachConfigError::HasJoinedUrlInsecure { .. }));
        assert!(e.to_string().contains("must be https"));
    }
}
