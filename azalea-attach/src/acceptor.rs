//! The acceptor: one thread `attach-acceptor` for the
//! process, a `current_thread` runtime, one listener per bot. It answers
//! status pings, checks the protocol, rate limits, logs the client in
//! (online or offline), admits it through the account's `AttachPort` and
//! hands the link over. Nothing here touches a bot app.

use std::{
    collections::{BTreeMap, HashMap},
    net::{IpAddr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use azalea::FormattedText;
use azalea_protocol::packets::{
    ClientIntention, PROTOCOL_VERSION, ProtocolPacket,
    handshake::ServerboundHandshakePacket,
    login::{
        ClientboundHello, ClientboundLoginCompression, ClientboundLoginDisconnect,
        ClientboundLoginFinished, ClientboundLoginPacket, ServerboundLoginPacket,
    },
    status::{
        ClientboundPongResponse, ClientboundStatusPacket, ClientboundStatusResponse,
        ServerboundStatusPacket,
        c_status_response::{Players, Version},
    },
};
use parking_lot::Mutex;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tracing::{info, warn};
use uuid::Uuid;

use crate::{
    allow,
    auth::{self, Joined, ServerKey},
    codec::{FRAME_CAP, FrameCodec, INFLATED_FRAME_CAP, decode},
    config::{AttachConfig, ClientAuth},
    limits::{HasJoinedLimits, LOGIN_DEADLINE, ListenerLimits, Verdict},
    port::{AttachPort, ClientLink},
};

pub const NOT_ALLOWED: &str = "Not allowed.";
pub const NOT_AUTHENTICATED: &str = "Not authenticated with Mojang.";
pub const UNREACHABLE: &str = "Mojang session servers unreachable, try again later.";
pub const TRY_LATER: &str = "Too many logins right now, try again later.";
pub const TRANSFERS: &str = "Transfers are not accepted.";

pub fn protocol_text(sent: i32) -> String {
    format!(
        "This proxy speaks Minecraft 1.21.4 (protocol {PROTOCOL_VERSION}); your client sent \
         protocol {sent}. Use 1.21.4."
    )
}

/// What the acceptor tells its owner.
#[derive(Clone, Debug, PartialEq)]
pub enum ProxyEvent {
    /// A refused attempt (never an intervention).
    Refused {
        account: String,
        ip: IpAddr,
        claimed_name: Option<String>,
        claimed_uuid: Option<Uuid>,
        verified_uuid: Option<Uuid>,
        reason: &'static str,
    },
    /// Three verified accounts not on the list within an hour.
    ProbingAlert { account: String },
    /// An IP was banned for 15 minutes.
    Banned { account: String, ip: IpAddr },
    /// A client was admitted and its link handed to the port.
    Admitted {
        account: String,
        uuid: Uuid,
        name: String,
    },
}

/// Counters and events, shared with the owner.
#[derive(Default)]
pub struct Observed {
    pub refused: Mutex<BTreeMap<&'static str, u64>>,
    /// Connections closed silently because their IP is banned.
    pub banned_closes: Mutex<u64>,
    /// The latest events, at most [`EVENTS_KEPT`] (the older half goes when
    /// it's full; counted in `dropped_events`).
    pub events: Mutex<Vec<ProxyEvent>>,
    pub dropped_events: Mutex<u64>,
    /// Fault injection (test builds only): a memory leak, for leak tests.
    /// With `.0 > 0`, every admission keeps a block of `.0` bytes for good,
    /// on the acceptor's thread (off the bot thread).
    #[cfg(feature = "fault-injection")]
    pub leak_per_admit: Mutex<(usize, Vec<Vec<u8>>)>,
}

/// Events [`Observed`] keeps: refused attempts come from anyone who finds
/// the port, so the log can't grow for the life of the process.
pub const EVENTS_KEPT: usize = 1024;

impl Observed {
    fn event(&self, e: ProxyEvent) {
        if let ProxyEvent::Refused { reason, .. } = &e {
            *self.refused.lock().entry(reason).or_default() += 1;
        }
        let mut ev = self.events.lock();
        if ev.len() >= EVENTS_KEPT {
            ev.drain(..EVENTS_KEPT / 2);
            *self.dropped_events.lock() += (EVENTS_KEPT / 2) as u64;
        }
        ev.push(e);
    }
}

/// One bot's listener.
pub struct Listener {
    pub port: Arc<AttachPort>,
    pub cfg: AttachConfig,
    pub addr: SocketAddr,
    /// `AuthEndpoints::session_has_joined`.
    pub has_joined_url: String,
    limits: Mutex<ListenerLimits>,
}

impl Listener {
    pub fn new(
        port: Arc<AttachPort>,
        cfg: AttachConfig,
        addr: SocketAddr,
        has_joined_url: String,
    ) -> Self {
        Self {
            port,
            cfg,
            addr,
            has_joined_url,
            limits: Mutex::new(ListenerLimits::default()),
        }
    }
}

struct Shared {
    has_joined: Mutex<HasJoinedLimits>,
    observed: Arc<Observed>,
}

/// The acceptor thread: serves the listeners added to it until it and every
/// guard are dropped.
pub struct Acceptor {
    pub observed: Arc<Observed>,
    commands: tokio::sync::mpsc::UnboundedSender<Command>,
    next_id: AtomicU64,
}

enum Command {
    Add(u64, std::net::TcpListener, Arc<Listener>),
    Remove(u64),
}

/// A listener on the acceptor: it stops listening when this is dropped.
pub struct ListenerGuard {
    /// The address actually bound (port 0 resolved).
    pub addr: SocketAddr,
    id: u64,
    commands: tokio::sync::mpsc::UnboundedSender<Command>,
}

impl Drop for ListenerGuard {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Remove(self.id));
    }
}

/// Runtime restarts after a panic, at most this many in [`PANIC_WINDOW`].
pub const PANIC_RESTARTS: usize = 3;
pub const PANIC_WINDOW: Duration = Duration::from_secs(600);

impl Acceptor {
    /// The `attach-acceptor` thread, serving nothing yet.
    pub fn start() -> std::io::Result<Self> {
        let observed = Arc::new(Observed::default());
        let shared = Arc::new(Shared {
            has_joined: Mutex::new(HasJoinedLimits::new(Instant::now())),
            observed: observed.clone(),
        });
        let (commands, inbox) = tokio::sync::mpsc::unbounded_channel();
        std::thread::Builder::new()
            .name("attach-acceptor".into())
            .spawn(move || run(inbox, shared))?;
        Ok(Self {
            observed,
            commands,
            next_id: AtomicU64::new(0),
        })
    }

    /// The process's acceptor, started by the first call.
    pub fn global() -> std::io::Result<Arc<Self>> {
        static GLOBAL: Mutex<Option<Arc<Acceptor>>> = Mutex::new(None);
        let mut global = GLOBAL.lock();
        if let Some(a) = &*global {
            return Ok(a.clone());
        }
        let a = Arc::new(Self::start()?);
        *global = Some(a.clone());
        Ok(a)
    }

    /// Bind the listener here and serve it on the acceptor thread.
    pub fn add(&self, l: Listener) -> std::io::Result<ListenerGuard> {
        let socket = std::net::TcpListener::bind(l.addr)?;
        socket.set_nonblocking(true)?;
        let addr = socket.local_addr()?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.commands
            .send(Command::Add(id, socket, Arc::new(l)))
            .map_err(|_| std::io::Error::other("the attach acceptor stopped"))?;
        Ok(ListenerGuard {
            addr,
            id,
            commands: self.commands.clone(),
        })
    }
}

fn run(mut inbox: tokio::sync::mpsc::UnboundedReceiver<Command>, shared: Arc<Shared>) {
    let mut panics: Vec<Instant> = Vec::new();
    let mut listeners: Vec<(u64, std::net::TcpListener, Arc<Listener>)> = Vec::new();
    // each runtime incarnation serves clones of the bound listeners
    loop {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("proxy runtime");
            rt.block_on(async {
                let mut tasks = HashMap::new();
                let serve = |id, s: &std::net::TcpListener, l: &Arc<Listener>| {
                    let tl = TcpListener::from_std(s.try_clone().ok()?).ok()?;
                    Some((id, tokio::spawn(accept_loop(tl, l.clone(), shared.clone()))))
                };
                for (id, s, l) in &listeners {
                    tasks.extend(serve(*id, s, l));
                }
                while let Some(cmd) = inbox.recv().await {
                    match cmd {
                        Command::Add(id, s, l) => {
                            tasks.extend(serve(id, &s, &l));
                            listeners.push((id, s, l));
                        }
                        Command::Remove(id) => {
                            listeners.retain(|(i, ..)| *i != id);
                            if let Some(t) = tasks.remove(&id) {
                                t.abort();
                            }
                        }
                    }
                }
            });
        }));
        if res.is_ok() {
            return;
        }
        let now = Instant::now();
        panics.retain(|t| now.saturating_duration_since(*t) < PANIC_WINDOW);
        panics.push(now);
        if panics.len() > PANIC_RESTARTS {
            warn!(
                "the attach acceptor panicked {} times in 10 min: listeners stay down",
                panics.len()
            );
            return;
        }
        warn!("the attach acceptor panicked: restarting its runtime");
    }
}

async fn accept_loop(tl: TcpListener, l: Arc<Listener>, shared: Arc<Shared>) {
    loop {
        let (stream, peer) = match tl.accept().await {
            Ok(x) => x,
            Err(e) => {
                warn!(account = l.port.account, "attach accept: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let ip = peer.ip();
        match l.limits.lock().accept(ip, Instant::now()) {
            Verdict::Go => {}
            Verdict::Close => continue,
            Verdict::Banned => {
                *shared.observed.banned_closes.lock() += 1;
                continue;
            }
        }
        let l = l.clone();
        let shared = shared.clone();
        tokio::spawn(async move {
            // gives the pre-auth slot back even if `serve` panics
            let _slot = PreAuth(&l, ip);
            let _ = tokio::time::timeout(LOGIN_DEADLINE, serve(stream, peer, &l, &shared)).await;
        });
    }
}

/// A pre-auth slot of `ip`, given back on drop.
struct PreAuth<'a>(&'a Listener, IpAddr);

impl Drop for PreAuth<'_> {
    fn drop(&mut self) {
        self.0.limits.lock().leave(self.1);
    }
}

/// Read one frame, at most the codec's cap.
async fn read_frame(s: &mut TcpStream, c: &mut FrameCodec) -> Option<Box<[u8]>> {
    let mut buf = [0u8; 4096];
    loop {
        match c.next_frame() {
            Ok(Some(f)) => return Some(f),
            Ok(None) => {}
            Err(_) => return None,
        }
        let n = s.read(&mut buf).await.ok()?;
        if n == 0 {
            return None;
        }
        c.feed(&buf[..n]);
    }
}

async fn write<P: ProtocolPacket + std::fmt::Debug>(
    s: &mut TcpStream,
    c: &mut FrameCodec,
    p: P,
) -> Option<()> {
    let bytes = c.encode_packet(&p);
    s.write_all(&bytes).await.ok()?;
    s.flush().await.ok()
}

async fn disconnect(s: &mut TcpStream, c: &mut FrameCodec, text: &str) {
    let _ = write(
        s,
        c,
        ClientboundLoginPacket::LoginDisconnect(ClientboundLoginDisconnect {
            reason: FormattedText::from(text.to_owned()),
        }),
    )
    .await;
}

async fn serve(mut s: TcpStream, peer: SocketAddr, l: &Listener, shared: &Shared) -> Option<()> {
    let ip = peer.ip();
    let account = l.port.account.clone();
    let ctx = Ctx { l, shared, ip };
    let mut c = FrameCodec::default();
    let ServerboundHandshakePacket::Intention(intent) =
        decode(&read_frame(&mut s, &mut c).await?).ok()?;
    match intent.intention {
        ClientIntention::Status => {
            if l.limits.lock().status(ip, Instant::now()) != Verdict::Go {
                return None;
            }
            return status(&mut s, &mut c, l).await;
        }
        ClientIntention::Transfer => {
            disconnect(&mut s, &mut c, TRANSFERS).await;
            return None;
        }
        ClientIntention::Login => {}
    }
    match l.limits.lock().login(ip, Instant::now()) {
        Verdict::Go => {}
        Verdict::Close => return None,
        Verdict::Banned => {
            *shared.observed.banned_closes.lock() += 1;
            return None;
        }
    }
    if intent.protocol_version != PROTOCOL_VERSION {
        refuse(
            &mut s,
            &mut c,
            &ctx,
            "protocol",
            protocol_text(intent.protocol_version),
            None,
            None,
        )
        .await;
        return None;
    }
    let ServerboundLoginPacket::Hello(hello) = decode(&read_frame(&mut s, &mut c).await?).ok()?
    else {
        return None;
    };
    let claimed = Some((hello.name.clone(), hello.profile_id));
    let allow_path = &l.cfg.allow;
    let (uuid, name) = match l.cfg.client_auth {
        ClientAuth::Offline => {
            let u = azalea_crypto::offline::generate_uuid(&hello.name);
            if !allow::allowed(allow_path, u) {
                refuse(
                    &mut s,
                    &mut c,
                    &ctx,
                    "not_allowed",
                    NOT_ALLOWED.into(),
                    claimed,
                    Some(u),
                )
                .await;
                return None;
            }
            (u, hello.name.clone())
        }
        ClientAuth::Online => {
            // the claim is only a pre-check: strangers never cost a Mojang call
            if !allow::allowed(allow_path, hello.profile_id) {
                refuse(
                    &mut s,
                    &mut c,
                    &ctx,
                    "not_allowed",
                    NOT_ALLOWED.into(),
                    claimed,
                    None,
                )
                .await;
                return None;
            }
            let key = ServerKey::get().ok()?;
            let token: [u8; 4] = rand::random();
            write(
                &mut s,
                &mut c,
                ClientboundLoginPacket::Hello(ClientboundHello {
                    server_id: String::new(),
                    public_key: key.public_der.clone(),
                    challenge: token.to_vec(),
                    should_authenticate: true,
                }),
            )
            .await?;
            let ServerboundLoginPacket::Key(k) = decode(&read_frame(&mut s, &mut c).await?).ok()?
            else {
                return None;
            };
            let secret = key
                .open(&k.key_bytes, &k.encrypted_challenge, &token)
                .ok()?;
            c.enable_encryption(&secret);
            let hash = auth::server_hash(&secret, &key.public_der);
            // the slot is given back when this guard drops: after the call,
            // or when the login deadline drops this future mid-call
            let Some(_in_flight) = InFlight::start(&shared.has_joined) else {
                refuse(
                    &mut s,
                    &mut c,
                    &ctx,
                    "has_joined_rate",
                    TRY_LATER.into(),
                    claimed,
                    None,
                )
                .await;
                return None;
            };
            let joined = auth::has_joined(&l.has_joined_url, &hello.name, &hash).await;
            drop(_in_flight);
            match joined {
                Joined::Yes(profile) => {
                    if !allow::allowed(allow_path, profile.uuid) {
                        if l.limits.lock().probe(Instant::now()) {
                            warn!(
                                account,
                                "three verified accounts not on the allow list within an hour"
                            );
                            shared.observed.event(ProxyEvent::ProbingAlert {
                                account: account.clone(),
                            });
                        }
                        refuse(
                            &mut s,
                            &mut c,
                            &ctx,
                            "not_allowed_verified",
                            NOT_ALLOWED.into(),
                            claimed,
                            Some(profile.uuid),
                        )
                        .await;
                        return None;
                    }
                    // the verified name, not the one the client sent
                    (profile.uuid, profile.name)
                }
                Joined::No => {
                    refuse(
                        &mut s,
                        &mut c,
                        &ctx,
                        "not_authenticated",
                        NOT_AUTHENTICATED.into(),
                        claimed,
                        None,
                    )
                    .await;
                    return None;
                }
                Joined::Unreachable(e) => {
                    warn!(account, "hasJoined: {e}");
                    refuse(
                        &mut s,
                        &mut c,
                        &ctx,
                        "mojang_unreachable",
                        UNREACHABLE.into(),
                        claimed,
                        None,
                    )
                    .await;
                    return None;
                }
            }
        }
    };
    let reservation = match l.port.admit(uuid, &name) {
        Ok(r) => r,
        Err(text) => {
            refuse(&mut s, &mut c, &ctx, "admission", text, claimed, Some(uuid)).await;
            return None;
        }
    };
    let Some(profile) = l.port.status().profile else {
        disconnect(
            &mut s,
            &mut c,
            "The bot is not in a session, try again later.",
        )
        .await;
        return None;
    };
    let threshold = l.cfg.compression_threshold;
    write(
        &mut s,
        &mut c,
        ClientboundLoginPacket::LoginCompression(ClientboundLoginCompression {
            compression_threshold: threshold.map_or(-1, |t| i32::try_from(t).unwrap_or(i32::MAX)),
        }),
    )
    .await?;
    c.threshold = threshold;
    write(
        &mut s,
        &mut c,
        ClientboundLoginPacket::LoginFinished(ClientboundLoginFinished {
            game_profile: profile,
        }),
    )
    .await?;
    let ServerboundLoginPacket::LoginAcknowledged(_) =
        decode(&read_frame(&mut s, &mut c).await?).ok()?
    else {
        return None;
    };
    let stream = s.into_std().ok()?;
    stream.set_nonblocking(true).ok()?;
    c.max_frame = FRAME_CAP;
    c.max_inflated = INFLATED_FRAME_CAP;
    #[cfg(feature = "fault-injection")]
    {
        let mut leak = shared.observed.leak_per_admit.lock();
        if leak.0 > 0 {
            let block = vec![1u8; leak.0];
            leak.1.push(block);
        }
    }
    shared.observed.event(ProxyEvent::Admitted {
        account: account.clone(),
        uuid,
        name: name.clone(),
    });
    reservation.deliver(ClientLink {
        stream,
        codec: c,
        peer,
        uuid,
        name,
    });
    Some(())
}

async fn status(s: &mut TcpStream, c: &mut FrameCodec, l: &Listener) -> Option<()> {
    let ServerboundStatusPacket::StatusRequest(_) = decode(&read_frame(s, c).await?).ok()? else {
        return None;
    };
    write(
        s,
        c,
        ClientboundStatusPacket::StatusResponse(ClientboundStatusResponse {
            description: FormattedText::from(l.port.description()),
            favicon: l.port.favicon(),
            players: Players {
                max: 1,
                online: i32::from(l.port.attached().is_some()),
                sample: Vec::new(),
            },
            version: Version {
                name: "1.21.4".into(),
                protocol: PROTOCOL_VERSION,
            },
            enforces_secure_chat: None,
        }),
    )
    .await?;
    if let ServerboundStatusPacket::PingRequest(p) = decode(&read_frame(s, c).await?).ok()? {
        write(
            s,
            c,
            ClientboundStatusPacket::PongResponse(ClientboundPongResponse { time: p.time }),
        )
        .await?;
    }
    Some(())
}

/// One `hasJoined` call's in-flight slot, given back on drop.
struct InFlight<'a>(&'a Mutex<HasJoinedLimits>);

impl<'a> InFlight<'a> {
    fn start(limits: &'a Mutex<HasJoinedLimits>) -> Option<Self> {
        limits.lock().start(Instant::now()).then_some(Self(limits))
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.lock().done();
    }
}

struct Ctx<'a> {
    l: &'a Listener,
    shared: &'a Shared,
    ip: IpAddr,
}

/// Refuse a login: counted, logged, the IP's refusal window advanced for
/// the client's own faults (a ban after 5), and a login `Disconnect` with
/// the text.
async fn refuse(
    s: &mut TcpStream,
    c: &mut FrameCodec,
    ctx: &Ctx<'_>,
    reason: &'static str,
    text: String,
    claimed: Option<(String, Uuid)>,
    verified: Option<Uuid>,
) {
    let account = ctx.l.port.account.clone();
    // only refusals the client caused count toward the ban, not our own
    // limits, admission or Mojang being down
    let counts = matches!(
        reason,
        "not_allowed" | "not_allowed_verified" | "not_authenticated"
    );
    let banned = counts && ctx.l.limits.lock().refused(ctx.ip, Instant::now());
    info!(account, ip = %ctx.ip, ?claimed, ?verified, reason, "attach refused");
    ctx.shared.observed.event(ProxyEvent::Refused {
        account: account.clone(),
        ip: ctx.ip,
        claimed_name: claimed.as_ref().map(|c| c.0.clone()),
        claimed_uuid: claimed.as_ref().map(|c| c.1),
        verified_uuid: verified,
        reason,
    });
    if banned {
        ctx.shared.observed.event(ProxyEvent::Banned {
            account,
            ip: ctx.ip,
        });
    }
    disconnect(s, c, &text).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The event log was a Vec nothing drained: every refused attempt (from
    /// anyone who finds the port) and every admission stayed for the life of
    /// the process. It keeps the latest `EVENTS_KEPT` now; the counters keep
    /// counting.
    #[test]
    fn the_event_log_is_bounded_and_counters_keep_counting() {
        let o = Observed::default();
        let n = 3 * EVENTS_KEPT + 7;
        for i in 0..n {
            o.event(ProxyEvent::Refused {
                account: "Bot".into(),
                ip: IpAddr::from([127, 0, 0, 1]),
                claimed_name: Some(format!("probe{i}")),
                claimed_uuid: None,
                verified_uuid: None,
                reason: "not_allowed",
            });
        }
        let ev = o.events.lock();
        assert!(ev.len() <= EVENTS_KEPT, "{} events kept", ev.len());
        assert!(ev.len() >= EVENTS_KEPT / 2);
        // the latest are the ones kept
        assert!(
            matches!(ev.last(), Some(ProxyEvent::Refused { claimed_name: Some(c), .. }) if *c == format!("probe{}", n - 1))
        );
        assert_eq!(*o.dropped_events.lock() + ev.len() as u64, n as u64);
        assert_eq!(o.refused.lock().get("not_allowed"), Some(&(n as u64)));
    }
}
