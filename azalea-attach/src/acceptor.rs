//! The acceptor: one `attach-acceptor` thread for the process, one listener
//! per bot. It answers status pings, checks the protocol, rate limits, logs
//! the client in (online or offline), admits it through the account's
//! `AttachPort` and hands the link over. Nothing here touches a bot app.

use std::{
    collections::{BTreeMap, HashMap},
    net::{IpAddr, SocketAddr},
    sync::Arc,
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
    task::JoinSet,
};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::{
    allow,
    auth::{self, Joined, ServerKey},
    codec::{FRAME_CAP, FrameCodec, INFLATED_FRAME_CAP, decode},
    config::{AttachConfig, ClientAuth},
    limits::{
        HANDSHAKE_TIMEOUT, HELLO_TIMEOUT, HasJoinedLimits, KEY_TIMEOUT, LOGIN_DEADLINE,
        ListenerLimits, Verdict,
    },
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
    /// Handshake to `LoginFinished`; [`LOGIN_DEADLINE`] unless a test
    /// shortens it.
    pub login_deadline: Duration,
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
            login_deadline: LOGIN_DEADLINE,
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
    /// Read by tests.
    pub observed: Arc<Observed>,
    commands: tokio::sync::mpsc::UnboundedSender<Command>,
}

enum Command {
    Add {
        socket: std::net::TcpListener,
        listener: Arc<Listener>,
    },
    Remove(SocketAddr),
}

/// A listener on the acceptor: it stops listening when this is dropped.
pub struct ListenerGuard {
    /// The address actually bound (port 0 resolved).
    pub addr: SocketAddr,
    commands: tokio::sync::mpsc::UnboundedSender<Command>,
}

impl Drop for ListenerGuard {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Remove(self.addr));
    }
}

impl Acceptor {
    /// The `attach-acceptor` thread, serving nothing yet.
    pub fn start() -> std::io::Result<Self> {
        let observed = Arc::new(Observed::default());
        let shared = Arc::new(Shared {
            has_joined: Mutex::new(HasJoinedLimits::new(Instant::now())),
            observed: observed.clone(),
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (commands, inbox) = tokio::sync::mpsc::unbounded_channel();
        std::thread::Builder::new()
            .name("attach-acceptor".into())
            .spawn(move || rt.block_on(run(inbox, shared)))?;
        Ok(Self { observed, commands })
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
    pub fn add(&self, listener: Listener) -> std::io::Result<ListenerGuard> {
        let socket = std::net::TcpListener::bind(listener.addr)?;
        socket.set_nonblocking(true)?;
        let addr = socket.local_addr()?;
        self.commands
            .send(Command::Add {
                socket,
                listener: Arc::new(listener),
            })
            .map_err(|_| std::io::Error::other("the attach acceptor stopped"))?;
        Ok(ListenerGuard {
            addr,
            commands: self.commands.clone(),
        })
    }
}

async fn run(mut inbox: tokio::sync::mpsc::UnboundedReceiver<Command>, shared: Arc<Shared>) {
    let mut serving = HashMap::new();
    while let Some(cmd) = inbox.recv().await {
        match cmd {
            Command::Add { socket, listener } => {
                let Ok(addr) = socket.local_addr() else {
                    continue;
                };
                match TcpListener::from_std(socket) {
                    Ok(tl) => {
                        let task = tokio::spawn(accept_loop(tl, listener, shared.clone()));
                        serving.insert(addr, task);
                    }
                    Err(e) => listener
                        .port
                        .alert(format!("attach listener {addr} didn't start: {e}")),
                }
            }
            Command::Remove(addr) => {
                if let Some(task) = serving.remove(&addr) {
                    task.abort();
                }
            }
        }
    }
}

/// Accepts for one listener; its connections end with it (the set aborts them
/// when dropped).
async fn accept_loop(tl: TcpListener, l: Arc<Listener>, shared: Arc<Shared>) {
    let mut conns = JoinSet::new();
    loop {
        let (stream, peer) = tokio::select! {
            accepted = tl.accept() => match accepted {
                Ok(x) => x,
                Err(e) => {
                    warn!(account = l.port.account, "attach accept: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
            Some(_) = conns.join_next() => continue,
        };
        // The link carries small frames both ways (movement, keep-alives).
        // With Nagle's algorithm each waits for the peer's delayed ACK, which
        // the human sees as lag. A failure only costs that latency.
        let _ = stream.set_nodelay(true);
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
        conns.spawn(async move {
            // gives the pre-auth slot back even if `serve` panics
            let _slot = PreAuth(&l, ip);
            let _ = tokio::time::timeout(l.login_deadline, serve(stream, peer, &l, &shared)).await;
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

/// Why a frame wasn't read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReadFault {
    /// The peer closed (or the socket failed): not misbehaviour by itself.
    Closed,
    /// Nothing complete within the stage's time.
    Timeout,
    /// A frame the codec refuses (over the cap, bad length, bad inflate).
    Malformed,
}

/// Read one frame, at most the codec's cap, within `within` in all (a peer
/// that trickles bytes doesn't extend it).
async fn read_frame(
    s: &mut TcpStream,
    c: &mut FrameCodec,
    within: Duration,
) -> Result<Box<[u8]>, ReadFault> {
    tokio::time::timeout(within, async {
        let mut buf = [0u8; 4096];
        loop {
            match c.next_frame() {
                Ok(Some(f)) => return Ok(f),
                Ok(None) => {}
                Err(_) => return Err(ReadFault::Malformed),
            }
            let n = s.read(&mut buf).await.map_err(|_| ReadFault::Closed)?;
            if n == 0 {
                return Err(ReadFault::Closed);
            }
            c.feed(&buf[..n]);
        }
    })
    .await
    .unwrap_or(Err(ReadFault::Timeout))
}

/// Read and decode one pre-auth packet. A timeout or a malformed frame or
/// packet is a strike against the client's IP (see [`Ctx::strike`]).
async fn read_packet<P: ProtocolPacket>(
    s: &mut TcpStream,
    c: &mut FrameCodec,
    ctx: &Ctx<'_>,
    within: Duration,
) -> Option<P> {
    match read_frame(s, c, within).await {
        Ok(f) => match decode(&f) {
            Ok(p) => Some(p),
            Err(_) => ctx.strike("decode"),
        },
        Err(ReadFault::Closed) => None,
        Err(ReadFault::Timeout) => ctx.strike("timeout"),
        Err(ReadFault::Malformed) => ctx.strike("decode"),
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
        read_packet(&mut s, &mut c, &ctx, HANDSHAKE_TIMEOUT).await?;
    if intent.intention == ClientIntention::Status {
        if l.limits.lock().status(ip, Instant::now()) != Verdict::Go {
            return None;
        }
        return status(&mut s, &mut c, l).await;
    }
    // a transfer is a login attempt as far as the limits go
    match l.limits.lock().login(ip, Instant::now()) {
        Verdict::Go => {}
        Verdict::Close => return None,
        Verdict::Banned => {
            *shared.observed.banned_closes.lock() += 1;
            return None;
        }
    }
    if intent.intention == ClientIntention::Transfer {
        disconnect(&mut s, &mut c, TRANSFERS).await;
        return None;
    }
    if intent.protocol_version != PROTOCOL_VERSION {
        return refuse(
            &mut s,
            &mut c,
            &ctx,
            "protocol",
            protocol_text(intent.protocol_version),
            None,
            None,
        )
        .await;
    }
    let ServerboundLoginPacket::Hello(hello) =
        read_packet(&mut s, &mut c, &ctx, HELLO_TIMEOUT).await?
    else {
        return ctx.strike("decode");
    };
    let claimed = Some((hello.name.clone(), hello.profile_id));
    let allow_path = &l.cfg.allow;
    let spectate_path = &l.cfg.spectator_allow;
    let listed = |u: Uuid| allow::allowed(allow_path, u) || allow::allowed(spectate_path, u);
    let (uuid, name) = match l.cfg.client_auth {
        ClientAuth::Offline => {
            let u = azalea_crypto::offline::generate_uuid(&hello.name);
            if !listed(u) {
                return refuse(
                    &mut s,
                    &mut c,
                    &ctx,
                    "not_allowed",
                    NOT_ALLOWED.into(),
                    claimed,
                    Some(u),
                )
                .await;
            }
            (u, hello.name.clone())
        }
        ClientAuth::Online => {
            // the claim is only a pre-check: strangers never cost a Mojang call
            if !listed(hello.profile_id) {
                return refuse(
                    &mut s,
                    &mut c,
                    &ctx,
                    "not_allowed",
                    NOT_ALLOWED.into(),
                    claimed,
                    None,
                )
                .await;
            }
            let key = ServerKey::get_async().await.ok()?;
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
            let ServerboundLoginPacket::Key(k) =
                read_packet(&mut s, &mut c, &ctx, KEY_TIMEOUT).await?
            else {
                return ctx.strike("decode");
            };
            let Ok(secret) = key
                .open_async(k.key_bytes, k.encrypted_challenge, token)
                .await
            else {
                return ctx.strike("decrypt");
            };
            c.enable_encryption(&secret);
            let hash = auth::server_hash(&secret, &key.public_der);
            // the slot is given back when this guard drops: after the call,
            // or when the login deadline drops this future mid-call
            let Some(_in_flight) = InFlight::start(&shared.has_joined) else {
                return refuse(
                    &mut s,
                    &mut c,
                    &ctx,
                    "has_joined_rate",
                    TRY_LATER.into(),
                    claimed,
                    None,
                )
                .await;
            };
            let joined = auth::has_joined(&l.has_joined_url, &hello.name, &hash).await;
            drop(_in_flight);
            match joined {
                Joined::Yes(profile) => {
                    if !listed(profile.uuid) {
                        if l.limits.lock().probe(Instant::now()) {
                            warn!(
                                account,
                                "three verified accounts not on the allow list within an hour"
                            );
                            shared.observed.event(ProxyEvent::ProbingAlert {
                                account: account.clone(),
                            });
                        }
                        return refuse(
                            &mut s,
                            &mut c,
                            &ctx,
                            "not_allowed_verified",
                            NOT_ALLOWED.into(),
                            claimed,
                            Some(profile.uuid),
                        )
                        .await;
                    }
                    // the verified name, not the one the client sent
                    (profile.uuid, profile.name)
                }
                Joined::No => {
                    return refuse(
                        &mut s,
                        &mut c,
                        &ctx,
                        "not_authenticated",
                        NOT_AUTHENTICATED.into(),
                        claimed,
                        None,
                    )
                    .await;
                }
                Joined::Unreachable(e) => {
                    warn!(account, "hasJoined: {e}");
                    return refuse(
                        &mut s,
                        &mut c,
                        &ctx,
                        "mojang_unreachable",
                        UNREACHABLE.into(),
                        claimed,
                        None,
                    )
                    .await;
                }
            }
        }
    };
    let control = allow::allowed(allow_path, uuid);
    let spectate = allow::allowed(spectate_path, uuid);
    let admitted = l
        .port
        .admit_client(uuid, &name, control, spectate, l.cfg.max_spectators);
    let reservation = match admitted {
        Ok(r) => r,
        Err(text) => {
            return refuse(&mut s, &mut c, &ctx, "admission", text, claimed, Some(uuid)).await;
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
        read_packet(&mut s, &mut c, &ctx, HELLO_TIMEOUT).await?
    else {
        return ctx.strike("decode");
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

/// A status frame: no strike for a fault, status has its own rate limit.
async fn read_status_packet(
    s: &mut TcpStream,
    c: &mut FrameCodec,
) -> Option<ServerboundStatusPacket> {
    decode(&read_frame(s, c, HELLO_TIMEOUT).await.ok()?).ok()
}

async fn status(s: &mut TcpStream, c: &mut FrameCodec, l: &Listener) -> Option<()> {
    let ServerboundStatusPacket::StatusRequest(_) = read_status_packet(s, c).await? else {
        return None;
    };
    write(
        s,
        c,
        ClientboundStatusPacket::StatusResponse(ClientboundStatusResponse {
            description: FormattedText::from(l.port.description()),
            favicon: l.port.favicon(),
            players: Some(Players {
                max: 1,
                online: i32::from(l.port.is_attached()),
                sample: Vec::new(),
            }),
            version: Some(Version {
                name: "1.21.4".into(),
                protocol: PROTOCOL_VERSION,
            }),
            enforces_secure_chat: None,
        }),
    )
    .await?;
    if let ServerboundStatusPacket::PingRequest(p) = read_status_packet(s, c).await? {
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

impl Ctx<'_> {
    /// Advance the IP's refusal window for a fault of the client's own;
    /// `true` if that banned it (and says so).
    fn count_refusal(&self) -> bool {
        self.l.limits.lock().refused(self.ip, Instant::now())
    }

    fn ban_event(&self) {
        self.shared.observed.event(ProxyEvent::Banned {
            account: self.l.port.account.clone(),
            ip: self.ip,
        });
    }

    /// A pre-auth fault (a timeout, a malformed frame, a failed decryption):
    /// counted under `reason` and toward the IP's ban, then the connection
    /// closes without a reply (always `None`). Loopback is counted but never
    /// banned (an SSH tunnel makes every client 127.0.0.1).
    fn strike<T>(&self, reason: &'static str) -> Option<T> {
        *self
            .shared
            .observed
            .refused
            .lock()
            .entry(reason)
            .or_default() += 1;
        debug!(account = self.l.port.account, ip = %self.ip, reason, "attach pre-auth fault");
        if !crate::limits::rate_key(self.ip).is_loopback() && self.count_refusal() {
            self.ban_event();
        }
        None
    }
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
) -> Option<()> {
    let account = ctx.l.port.account.clone();
    // only refusals the client caused count toward the ban, not our own
    // limits, admission or Mojang being down
    let counts = matches!(
        reason,
        "not_allowed" | "not_allowed_verified" | "not_authenticated"
    );
    let banned = counts && ctx.count_refusal();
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
        ctx.ban_event();
    }
    disconnect(s, c, &text).await;
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_listener() -> (Arc<Listener>, Arc<Shared>) {
        let registry = crate::port::Registry::new(1, || true);
        let cfg = AttachConfig::default();
        let l = Listener::new(registry.port("T"), cfg.clone(), cfg.bind, String::new());
        let shared = Shared {
            has_joined: Mutex::new(HasJoinedLimits::new(Instant::now())),
            observed: Arc::default(),
        };
        (Arc::new(l), Arc::new(shared))
    }

    /// A timeout, a decode error or a failed decryption counts toward the
    /// ban of a non-loopback IP, and is counted by reason for any IP.
    #[test]
    fn pre_auth_faults_count_toward_a_ban_off_loopback_only() {
        let (l, shared) = test_listener();
        let remote: IpAddr = "172.17.0.9".parse().unwrap();
        let ctx = Ctx {
            l: &l,
            shared: &shared,
            ip: remote,
        };
        let reasons = ["timeout", "decode", "decrypt", "timeout", "decode"];
        for r in reasons {
            assert_eq!(ctx.strike::<()>(r), None);
        }
        assert_eq!(
            l.limits.lock().accept(remote, Instant::now()),
            Verdict::Banned
        );
        assert!(
            shared
                .observed
                .events
                .lock()
                .iter()
                .any(|e| matches!(e, ProxyEvent::Banned { ip, .. } if *ip == remote))
        );
        let counted = shared.observed.refused.lock().clone();
        assert_eq!(counted.get("timeout"), Some(&2));
        assert_eq!(counted.get("decrypt"), Some(&1));

        let lo: IpAddr = "127.0.0.1".parse().unwrap();
        let ctx = Ctx {
            l: &l,
            shared: &shared,
            ip: lo,
        };
        for _ in 0..10 {
            ctx.strike::<()>("timeout");
        }
        assert_eq!(l.limits.lock().accept(lo, Instant::now()), Verdict::Go);
    }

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
