//! The public face of the crate: [`AttachPlugin`] (settings, the listener,
//! the systems), [`AttachHandle`] (detach, who is attached, the allow list)
//! and [`AttachEvent`] (attached, detached, alerts).

use std::{
    collections::{BTreeMap, HashMap},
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
    acceptor::{Acceptor, Listener, ProxyEvent},
    allow::AllowList,
    config::{
        AttachConfig, ClientAuth, DEFAULT_COMPRESSION_THRESHOLD, DEFAULT_MAX_ATTACHED,
        DEFAULT_REFRESH_MAX_PER_10MIN, DEFAULT_REFRESH_MIN_INTERVAL_S,
        DEFAULT_REFRESH_VIEW_DISTANCE, DEFAULT_SHARED_STORE_BYTES, DEFAULT_SHARED_STORE_ENTRIES,
        RefreshMode,
    },
    plugin::{ProxyPlugin, ProxySystems, check_accounts},
    port::{
        AttachInfo, AttachPhase, AttachPort, BotStatus, Intervention, InterventionKind, Joinable,
        Registry, now_ms,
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
/// limits (the defaults, say) never loosens what an earlier one set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttachLimits {
    /// Clients attached at once in the process (process-wide).
    pub max_attached: usize,
    /// Compression threshold toward the client; `None`: off.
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

/// The process-wide limits in force, the per-field minimum over every
/// plugin built (`None` before the first build).
static PROCESS_LIMITS: Mutex<Option<AttachLimits>> = Mutex::new(None);

/// Fold `limits` into the process-wide ones (per field, the smaller wins)
/// and return the result. `compression_threshold` is per plugin and is
/// carried through from the first build unchanged.
fn tighten_process_limits(limits: &AttachLimits) -> AttachLimits {
    let mut p = PROCESS_LIMITS.lock();
    let next = match *p {
        None => *limits,
        Some(prev) => AttachLimits {
            max_attached: prev.max_attached.min(limits.max_attached),
            compression_threshold: prev.compression_threshold,
            sign_store_bytes: prev.sign_store_bytes.min(limits.sign_store_bytes),
            shared_store_bytes: prev.shared_store_bytes.min(limits.shared_store_bytes),
            shared_store_entries: prev.shared_store_entries.min(limits.shared_store_entries),
        },
    };
    *p = Some(next);
    next
}

/// The process-wide limits in force (see [`AttachLimits`]); `None` before
/// any [`AttachPlugin`] was built. Its `compression_threshold` means
/// nothing: that one is per plugin.
#[doc(hidden)]
pub fn process_limits() -> Option<AttachLimits> {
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
    /// A client was let go (or never got control): it was disconnected and
    /// the bot owns its actuators again.
    Detached {
        account: String,
        uuid: Uuid,
        name: String,
        reason: String,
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
            handle: AttachHandle(Arc::new(HandleInner {
                port,
                allow: AllowList::default(),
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
    pub fn check(&self) -> Result<(), String> {
        self.config().check()?;
        check_has_joined_url(&self.has_joined_url)
    }

    fn config(&self) -> AttachConfig {
        AttachConfig {
            bind: self.bind,
            client_auth: self.client_auth,
            allow: self.handle.0.allow.clone(),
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
fn check_has_joined_url(url: &str) -> Result<(), String> {
    let u = reqwest::Url::parse(url).map_err(|e| format!("hasJoined URL {url:?}: {e}"))?;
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
        "http" => Err(format!(
            "hasJoined URL {url:?} must be https (plain http only to a loopback host)"
        )),
        s => Err(format!("hasJoined URL {url:?}: scheme {s} is not https")),
    }
}

impl Plugin for AttachPlugin {
    fn build(&self, app: &mut App) {
        let cfg = self.config();
        if let Err(e) = cfg.check() {
            panic!("AttachPlugin refuses to start: {e}");
        }
        if let Some(bots) = app.world().get_resource::<AttachBots>() {
            check_accounts(
                bots.bots.iter().map(|b| b.account.as_deref()),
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
        let acceptor = match Acceptor::start(vec![listener]) {
            Ok(a) => {
                let bound = a.addr(&port.account);
                if bound.is_none() {
                    let why = a
                        .observed
                        .events
                        .lock()
                        .iter()
                        .find_map(|e| match e {
                            ProxyEvent::BindFailed { error, .. } => Some(error.clone()),
                            _ => None,
                        })
                        .unwrap_or_default();
                    port.alert(format!("attach listener can't bind {}: {why}", cfg.bind));
                }
                *self.handle.0.bound.lock() = bound;
                Some(a)
            }
            Err(e) => {
                port.alert(format!("attach listener thread didn't start: {e}"));
                None
            }
        };
        if let Some(a) = self.handle.local_addr() {
            info!("attach listener on {a}");
        }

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
            _listener: acceptor,
            bound: None,
            found: false,
            joinable: None,
            checked_view_distance: None,
        };
        if let Some(mut bots) = app.world_mut().get_resource_mut::<AttachBots>() {
            bots.add(bot);
            app.world_mut().remove_resource::<AttachHandle>();
        } else {
            app.insert_resource(self.handle.clone())
                .insert_resource(AttachBots::new(bot))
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
    _listener: Option<Acceptor>,
    bound: Option<Entity>,
    found: bool,
    joinable: Option<Joinable>,
    checked_view_distance: Option<u8>,
}

#[derive(Resource)]
struct AttachBots {
    bots: Vec<AttachBot>,
    by_account: HashMap<String, usize>,
}

impl AttachBots {
    fn new(bot: AttachBot) -> Self {
        let mut bots = Self {
            bots: Vec::new(),
            by_account: HashMap::new(),
        };
        bots.add(bot);
        bots
    }

    fn add(&mut self, bot: AttachBot) {
        if let Some(account) = &bot.account {
            self.by_account.insert(account.clone(), self.bots.len());
        }
        self.bots.push(bot);
    }

    /// The plugin for a bot with this account (the only plugin, with no
    /// account, takes any bot).
    fn of(&mut self, account: Option<&Account>) -> Option<&mut AttachBot> {
        let i = account
            .and_then(|a| self.by_account.get(a.username()).copied())
            .or_else(|| self.bots[0].account.is_none().then_some(0))?;
        self.bots.get_mut(i)
    }
}

/// The attach of the bot it is on.
#[derive(Clone, Component, Debug)]
pub struct BotAttach(pub AttachHandle);

struct HandleInner {
    port: Arc<AttachPort>,
    allow: AllowList,
    bound: Mutex<Option<SocketAddr>>,
}

/// A handle to one bot's attach, usable from any thread. A resource in the
/// app with one plugin; every bot entity carries it as [`BotAttach`].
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
    for bot in &mut bots.bots {
        bot.found = false;
    }
    for (entity, account, conn, profile) in &conns {
        let Some(bot) = bots.of(account) else {
            continue;
        };
        if bot.found {
            continue;
        }
        bot.found = true;
        if bot.bound != Some(entity) {
            bot.bound = Some(entity);
            commands
                .entity(entity)
                .try_insert(BotAttach(bot.handle.clone()));
        }
        let name = profile.map(|p| p.0.name.as_str());
        match conn.state {
            ConnectionProtocol::Game => bot.set_status(Joinable::Session, "Play", name),
            ConnectionProtocol::Configuration | ConnectionProtocol::Login => {
                bot.set_status(Joinable::Configuration, "Configuration", name);
            }
            _ => bot.set_status(Joinable::No, "Offline", name),
        }
    }
    for bot in bots.bots.iter_mut().filter(|b| !b.found) {
        bot.bound = None;
        bot.set_status(Joinable::No, "Offline", None);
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
    infos: Query<(Entity, Option<&Account>, &ClientInformation), With<LocalEntity>>,
) {
    for (entity, account, info) in &infos {
        let Some(bot) = bots.of(account) else {
            continue;
        };
        if bot.bound != Some(entity) || bot.checked_view_distance == Some(info.view_distance) {
            continue;
        }
        bot.checked_view_distance = Some(info.view_distance);
        if let Err(e) = bot.cfg.check_refresh(info.view_distance) {
            warn!("{e}");
            bot.handle.0.port.alert(e);
        }
    }
}

/// Attach and detach facts and alerts become [`AttachEvent`]s; a client that
/// waited [`WAITING_TTL`] without the bot taking it is refused, and is
/// reported detached like any other client let go.
fn bookkeeping(bots: Res<AttachBots>, mut events: MessageWriter<AttachEvent>) {
    for bot in &bots.bots {
        let port = &bot.handle.0.port;
        let ttl = bot.waiting_ttl;
        if port.link_waiting()
            && let Some(link) = port.expire_waiting(ttl)
        {
            let reason = format!("bot still not in play after {} s", ttl.as_secs());
            info!("[attach] {} never taken: {reason}", link.name);
            port.intervention(Intervention {
                account: port.account.clone(),
                kind: InterventionKind::Detach,
                uuid: link.uuid,
                name: link.name.clone(),
                reason: reason.clone(),
                phase: AttachPhase::Config,
                at: now_ms(),
            });
            crate::link::refuse(link, &reason);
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
                InterventionKind::Detach => AttachEvent::Detached {
                    account,
                    uuid: i.uuid,
                    name: i.name,
                    reason: i.reason,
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
