//! The acceptor in-process (without a Minecraft server): status, protocol and
//! transfer refusals, allow list, admission texts, the IP ban, online login
//! against a loopback fake session server (encryption, `hasJoined`, the
//! claimed-UUID pre-check, a verified profile off the list, the probing
//! alert, 204 and 503), and the link handoff with compression, cipher and
//! pipelined bytes.

use std::{
    io::Read,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use azalea_attach::{
    AllowList,
    acceptor::{self, Acceptor, Listener, ProxyEvent},
    codec::{FRAME_CAP, FrameCodec, decode},
    config::{AttachConfig, ClientAuth},
    port::{AttachPort, BotStatus, Joinable, Registry},
};
use azalea_auth::game_profile::GameProfile;
use azalea_protocol::packets::{
    ClientIntention, PROTOCOL_VERSION,
    config::{ServerboundClientInformation, ServerboundConfigPacket},
    handshake::{ServerboundHandshakePacket, ServerboundIntention},
    login::{
        ClientboundLoginPacket, ServerboundHello, ServerboundKey, ServerboundLoginAcknowledged,
        ServerboundLoginPacket,
    },
    status::{
        ClientboundStatusPacket, ServerboundPingRequest, ServerboundStatusPacket,
        ServerboundStatusRequest,
    },
};
mod common;
use common::fake_session::{FakeSession as FakeMojang, Fault};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use uuid::Uuid;

struct Client {
    s: TcpStream,
    c: FrameCodec,
}

impl Client {
    async fn connect(addr: SocketAddr) -> Self {
        Self {
            s: TcpStream::connect(addr).await.unwrap(),
            c: FrameCodec::new(FRAME_CAP),
        }
    }
    async fn send<P: azalea_protocol::packets::ProtocolPacket + std::fmt::Debug>(&mut self, p: P) {
        let b = self.c.encode_packet(&p);
        // the server may have closed already (a rate limit, a ban)
        let _ = self.s.write_all(&b).await;
    }
    /// The next frame, or `None` when the server closed.
    async fn frame(&mut self) -> Option<Box<[u8]>> {
        let mut buf = [0u8; 4096];
        loop {
            if let Some(f) = self.c.next_frame().ok()? {
                return Some(f);
            }
            let n = tokio::time::timeout(Duration::from_secs(20), self.s.read(&mut buf))
                .await
                .ok()?
                .ok()?;
            if n == 0 {
                return None;
            }
            self.c.feed(&buf[..n]);
        }
    }
    async fn login_packet(&mut self) -> Option<ClientboundLoginPacket> {
        decode(&self.frame().await?).ok()
    }
    async fn intention(&mut self, protocol: i32, intention: ClientIntention) {
        self.send(ServerboundHandshakePacket::Intention(
            ServerboundIntention {
                protocol_version: protocol,
                hostname: "localhost".into(),
                port: 25565,
                intention,
            },
        ))
        .await;
    }
    async fn hello(&mut self, name: &str, uuid: Uuid) {
        self.intention(PROTOCOL_VERSION, ClientIntention::Login)
            .await;
        self.send(ServerboundLoginPacket::Hello(ServerboundHello {
            name: name.into(),
            profile_id: uuid,
        }))
        .await;
    }
}

fn disconnect_text(p: Option<ClientboundLoginPacket>) -> String {
    match p {
        Some(ClientboundLoginPacket::LoginDisconnect(d)) => d.reason.to_string(),
        other => panic!("want a login disconnect, got {other:?}"),
    }
}

const BOT: Uuid = Uuid::from_u128(0xb07);

fn joinable(port: &AttachPort) {
    port.set_status(BotStatus {
        state: "Play".into(),
        joinable: Joinable::Session,
        profile: Some(GameProfile::new(BOT, "TestBot".into())),
        ..BotStatus::new("TestBot")
    });
}

struct Setup {
    allow: AllowList,
    registry: Arc<Registry>,
    margin: Arc<AtomicBool>,
}

fn setup(max_attached: usize) -> Setup {
    let margin = Arc::new(AtomicBool::new(true));
    let m = margin.clone();
    Setup {
        allow: AllowList::default(),
        registry: Arc::new(Registry::new(max_attached, move || {
            m.load(Ordering::SeqCst)
        })),
        margin,
    }
}

fn allow(s: &Setup, uuids: &[Uuid]) {
    s.allow.set(uuids.iter().copied());
}

fn listener(s: &Setup, account: &str, auth: ClientAuth, bind: &str, has_joined: &str) -> Listener {
    let cfg = AttachConfig {
        bind: bind.parse().unwrap(),
        client_auth: auth,
        allow: s.allow.clone(),
        ..Default::default()
    };
    Listener::new(
        s.registry.port(account),
        cfg.clone(),
        cfg.bind,
        has_joined.into(),
    )
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// Wait for the port's link and decode the client information the client
/// pipelined right after `LoginAcknowledged` on the bot side of the link.
fn take_link_and_read_pipelined(port: &AttachPort) -> ServerboundConfigPacket {
    let t = Instant::now();
    let mut link = loop {
        if let Some(l) = port.take_link() {
            break l;
        }
        assert!(t.elapsed() < Duration::from_secs(10), "no link handed over");
        std::thread::sleep(Duration::from_millis(10));
    };
    let mut buf = [0u8; 4096];
    let t = Instant::now();
    loop {
        if let Some(f) = link.codec.next_frame().unwrap() {
            return decode(&f).unwrap();
        }
        match link.stream.read(&mut buf) {
            Ok(0) => panic!("link closed"),
            Ok(n) => link.codec.feed(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(t.elapsed() < Duration::from_secs(5));
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => panic!("{e}"),
        }
    }
}

/// The login limit is 1 per 3 s (burst 3), loopback included. Awaited
/// before connecting: a connection that says nothing for 2 s is closed.
async fn pace() {
    tokio::time::sleep(Duration::from_millis(3100)).await;
}

fn client_info() -> ServerboundConfigPacket {
    ServerboundConfigPacket::ClientInformation(ServerboundClientInformation {
        information: Default::default(),
    })
}

/// Finish a login the proxy accepted: compression, finish, then the
/// acknowledgement and (pipelined, in one write) client information.
async fn finish(cl: &mut Client) {
    match cl.login_packet().await {
        Some(ClientboundLoginPacket::LoginCompression(c)) => {
            cl.c.threshold = u32::try_from(c.compression_threshold).ok()
        }
        other => panic!("want compression, got {other:?}"),
    }
    match cl.login_packet().await {
        Some(ClientboundLoginPacket::LoginFinished(f)) => assert_eq!(f.game_profile.uuid, BOT),
        other => panic!("want login finished, got {other:?}"),
    }
    let mut bytes =
        cl.c.encode_packet(&ServerboundLoginPacket::LoginAcknowledged(
            ServerboundLoginAcknowledged,
        ));
    bytes.extend(cl.c.encode_packet(&client_info()));
    cl.s.write_all(&bytes).await.unwrap();
}

#[test]
fn offline_status_refusals_admission_and_handoff() {
    let s = setup(2);
    let a = listener(
        &s,
        "A",
        ClientAuth::Offline,
        "127.0.0.1:0",
        "http://127.0.0.1:1/",
    );
    let b = listener(
        &s,
        "B",
        ClientAuth::Offline,
        "127.0.0.1:0",
        "http://127.0.0.1:1/",
    );
    let c = listener(
        &s,
        "C",
        ClientAuth::Offline,
        "127.0.0.1:0",
        "http://127.0.0.1:1/",
    );
    let acc = Acceptor::start().unwrap();
    let (ga, gb, gc) = (
        acc.add(a).unwrap(),
        acc.add(b).unwrap(),
        acc.add(c).unwrap(),
    );
    let (pa, pb, pc) = (
        s.registry.port("A"),
        s.registry.port("B"),
        s.registry.port("C"),
    );
    let (aa, ab, ac) = (ga.addr, gb.addr, gc.addr);
    let pilot = azalea_crypto::offline::generate_uuid("pilot");
    let rt = rt();
    rt.block_on(async {
        // status: name and state
        let mut cl = Client::connect(aa).await;
        cl.intention(PROTOCOL_VERSION, ClientIntention::Status)
            .await;
        cl.send(ServerboundStatusPacket::StatusRequest(
            ServerboundStatusRequest,
        ))
        .await;
        let ClientboundStatusPacket::StatusResponse(r) =
            decode(&cl.frame().await.unwrap()).unwrap()
        else {
            panic!()
        };
        assert_eq!(r.description.to_string(), "A: Offline");
        assert_eq!(r.version.unwrap().protocol, PROTOCOL_VERSION);
        cl.send(ServerboundStatusPacket::PingRequest(
            ServerboundPingRequest { time: 77 },
        ))
        .await;
        let ClientboundStatusPacket::PongResponse(p) = decode(&cl.frame().await.unwrap()).unwrap()
        else {
            panic!()
        };
        assert_eq!(p.time, 77);

        for proto in [768, 770] {
            let mut cl = Client::connect(aa).await;
            cl.intention(proto, ClientIntention::Login).await;
            assert_eq!(
                disconnect_text(cl.login_packet().await),
                acceptor::protocol_text(proto)
            );
        }
        let mut cl = Client::connect(aa).await;
        cl.intention(PROTOCOL_VERSION, ClientIntention::Transfer)
            .await;
        assert_eq!(
            disconnect_text(cl.login_packet().await),
            acceptor::TRANSFERS
        );
    });
    // a pause: the login limit is 1 per 3 s, burst 3 (loopback too)
    std::thread::sleep(Duration::from_secs(4));
    rt.block_on(async {
        pace().await;
        let mut cl = Client::connect(aa).await;
        cl.hello("pilot", pilot).await;
        assert_eq!(
            disconnect_text(cl.login_packet().await),
            acceptor::NOT_ALLOWED
        );
    });
    allow(&s, &[pilot]);
    rt.block_on(async {
        pace().await;
        let mut cl = Client::connect(aa).await;
        cl.hello("pilot", pilot).await;
        let t = disconnect_text(cl.login_packet().await);
        assert!(t.starts_with("A is not in a session (state Offline"), "{t}");
    });
    for p in [&pa, &pb, &pc] {
        joinable(p);
    }
    std::thread::sleep(Duration::from_secs(4));
    rt.block_on(async {
        pace().await;
        let mut cl = Client::connect(aa).await;
        cl.hello("pilot", pilot).await;
        finish(&mut cl).await;
        // the handoff: the pipelined client information decodes on the
        // bot side, compression on
        assert_eq!(take_link_and_read_pipelined(&pa), client_info());
        assert_eq!(pa.attached().map(|a| a.uuid), Some(pilot));

        pace().await;
        let mut cl2 = Client::connect(aa).await;
        cl2.hello("pilot", pilot).await;
        let t = disconnect_text(cl2.login_packet().await);
        assert!(t.starts_with("TestBot already has a pilot (since "), "{t}");

        s.margin.store(false, Ordering::SeqCst);
        pace().await;
        let mut cl3 = Client::connect(ab).await;
        cl3.hello("pilot", pilot).await;
        assert_eq!(
            disconnect_text(cl3.login_packet().await),
            "Proxy memory margin too small; try later."
        );
        s.margin.store(true, Ordering::SeqCst);
        pace().await;
        let mut cl3 = Client::connect(ab).await;
        cl3.hello("pilot", pilot).await;
        finish(&mut cl3).await;
        assert_eq!(take_link_and_read_pipelined(&pb), client_info());
        // max_attached (2) + 1
        pace().await;
        let mut cl4 = Client::connect(ac).await;
        cl4.hello("pilot", pilot).await;
        assert_eq!(
            disconnect_text(cl4.login_packet().await),
            "Proxy busy (2 clients attached in this process)."
        );
    });
    let refused = acc.observed.refused.lock().clone();
    assert_eq!(refused.get("protocol"), Some(&2));
    assert_eq!(refused.get("not_allowed"), Some(&1));
    assert_eq!(refused.get("admission"), Some(&4));
}

#[test]
fn pre_auth_frames_over_4_kib_close_without_reply() {
    let s = setup(2);
    let a = listener(
        &s,
        "A",
        ClientAuth::Offline,
        "127.0.0.1:0",
        "http://127.0.0.1:1/",
    );
    let acc = Acceptor::start().unwrap();
    let guard = acc.add(a).unwrap();
    rt().block_on(async {
        let mut cl = Client::connect(guard.addr).await;
        // a 4097-byte length prefix
        cl.s.write_all(&[0x81, 0x20]).await.unwrap();
        assert!(cl.frame().await.is_none(), "closed, no reply");
    });
}

/// Loopback is rate limited but never banned (the ban itself, after five
/// refusals from one non-loopback address, is covered by the limits' unit
/// tests: these tests stay on loopback).
#[test]
fn loopback_is_rate_limited_never_banned() {
    let s = setup(2);
    let local = listener(
        &s,
        "L",
        ClientAuth::Offline,
        "127.0.0.1:0",
        "http://127.0.0.1:1/",
    );
    let acc = Acceptor::start().unwrap();
    let guard = acc.add(local).unwrap();
    let rt = rt();
    let count = |addr: SocketAddr| {
        rt.block_on(async {
            let mut answered = 0;
            for _ in 0..20 {
                let mut cl = Client::connect(addr).await;
                // not on the allow list: a refusal that counts toward the ban
                cl.hello("Stranger", Uuid::from_u128(999)).await;
                if cl.login_packet().await.is_some() {
                    answered += 1;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            answered
        })
    };
    assert!(count(guard.addr) <= 3);
    std::thread::sleep(Duration::from_secs(7));
    assert!(count(guard.addr) >= 1, "loopback is never banned");
    std::thread::sleep(Duration::from_secs(7));
    assert!(count(guard.addr) >= 1, "loopback is never banned");
    assert!(
        !acc.observed
            .events
            .lock()
            .iter()
            .any(|e| matches!(e, ProxyEvent::Banned { .. }))
    );
    assert_eq!(*acc.observed.banned_closes.lock(), 0);
}

/// Log in online as `as_profile`, claiming `claim`; `join` decides whether
/// the client joins the (fake) sessionserver first.
async fn online_login(
    addr: SocketAddr,
    fake: &FakeMojang,
    claim: (&str, Uuid),
    as_profile: &str,
    join: bool,
) -> Client {
    online_login_after(addr, fake, claim, as_profile, join, Duration::ZERO).await
}

/// [`online_login`], waiting `key_delay` before the encryption response.
async fn online_login_after(
    addr: SocketAddr,
    fake: &FakeMojang,
    claim: (&str, Uuid),
    as_profile: &str,
    join: bool,
    key_delay: Duration,
) -> Client {
    let mut cl = Client::connect(addr).await;
    cl.hello(claim.0, claim.1).await;
    let Some(ClientboundLoginPacket::Hello(h)) = cl.login_packet().await else {
        panic!("want an encryption request")
    };
    assert!(h.should_authenticate);
    let enc = azalea_crypto::encrypt(&h.public_key, &h.challenge).unwrap();
    if join {
        let p = fake.profile(as_profile);
        let hash = azalea_crypto::hex_digest(&azalea_crypto::digest_data(
            h.server_id.as_bytes(),
            &h.public_key,
            &enc.secret_key,
        ));
        let r = reqwest::Client::new()
            .post(format!("{}/session/minecraft/join", fake.url()))
            .json(&serde_json::json!({
                "accessToken": p.access_token, "selectedProfile": p.id, "serverId": hash
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 204);
    }
    tokio::time::sleep(key_delay).await;
    cl.send(ServerboundLoginPacket::Key(ServerboundKey {
        key_bytes: enc.encrypted_public_key,
        encrypted_challenge: enc.encrypted_challenge,
    }))
    .await;
    cl.c.enable_encryption(&enc.secret_key);
    cl
}

#[test]
fn online_login_against_the_fake_mojang() {
    let s = setup(2);
    let fake = FakeMojang::start(&["Pilot", "Stranger"]).unwrap();
    let url = format!("{}/session/minecraft/hasJoined", fake.url());
    let pilot = Uuid::parse_str(&fake.profile("Pilot").uuid).unwrap();
    let stranger = Uuid::parse_str(&fake.profile("Stranger").uuid).unwrap();
    allow(&s, &[pilot]);
    let a = listener(&s, "A", ClientAuth::Online, "127.0.0.1:0", &url);
    let acc = Acceptor::start().unwrap();
    let guard = acc.add(a).unwrap();
    let addr = guard.addr;
    let pa = s.registry.port("A");
    joinable(&pa);
    let rt = rt();
    let has_joined = || fake.count("/session/minecraft/hasJoined");
    // a claimed UUID off the list: refused before encryption, no Mojang call
    rt.block_on(async {
        let mut cl = Client::connect(addr).await;
        cl.hello("Stranger", stranger).await;
        assert_eq!(
            disconnect_text(cl.login_packet().await),
            acceptor::NOT_ALLOWED
        );
    });
    assert_eq!(has_joined(), 0);
    // claims the pilot, joins as the stranger: hasJoined says Stranger
    for i in 0..3 {
        std::thread::sleep(Duration::from_secs(3));
        rt.block_on(async {
            let mut cl = online_login(addr, &fake, ("Stranger", pilot), "Stranger", true).await;
            assert_eq!(
                disconnect_text(cl.login_packet().await),
                acceptor::NOT_ALLOWED
            );
        });
        let alerts = acc
            .observed
            .events
            .lock()
            .iter()
            .filter(|e| matches!(e, ProxyEvent::ProbingAlert { .. }))
            .count();
        assert_eq!(
            alerts,
            usize::from(i == 2),
            "alert on the third, not before"
        );
    }
    assert_eq!(has_joined(), 3);
    // no join at all: 204
    std::thread::sleep(Duration::from_secs(3));
    rt.block_on(async {
        let mut cl = online_login(addr, &fake, ("Pilot", pilot), "Pilot", false).await;
        assert_eq!(
            disconnect_text(cl.login_packet().await),
            acceptor::NOT_AUTHENTICATED
        );
    });
    // the sessionserver down
    std::thread::sleep(Duration::from_secs(3));
    fake.push_fault("/session/minecraft/hasJoined", Fault::unavailable());
    rt.block_on(async {
        let mut cl = online_login(addr, &fake, ("Pilot", pilot), "Pilot", true).await;
        assert_eq!(
            disconnect_text(cl.login_packet().await),
            acceptor::UNREACHABLE
        );
    });
    fake.clear_faults();
    // the pilot: encrypted, admitted, the link handed over with its cipher
    std::thread::sleep(Duration::from_secs(3));
    rt.block_on(async {
        let mut cl = online_login(addr, &fake, ("Pilot", pilot), "Pilot", true).await;
        finish(&mut cl).await;
        assert_eq!(take_link_and_read_pipelined(&pa), client_info());
    });
    assert_eq!(pa.attached().map(|a| a.uuid), Some(pilot));
    assert_eq!(has_joined(), 6, "one hasJoined per encrypted attempt");
}

/// The login deadline (15 s) firing while the proxy waits on `hasJoined`
/// once dropped the login without ending the call's
/// in-flight count, so two such logins (the in-flight limit) refused every
/// later online login until a restart. Two clients send their key late
/// (7 s and 11 s in) against a sessionserver that hangs, so the deadline
/// fires mid-call for both; then the pilot must still get in.
#[test]
fn a_deadline_during_has_joined_frees_its_in_flight_slot() {
    let s = setup(2);
    let fake = FakeMojang::start(&["Pilot", "Stranger"]).unwrap();
    let url = format!("{}/session/minecraft/hasJoined", fake.url());
    let pilot = Uuid::parse_str(&fake.profile("Pilot").uuid).unwrap();
    allow(&s, &[pilot]);
    let mut a = listener(&s, "A", ClientAuth::Online, "127.0.0.1:0", &url);
    // shorter than the stage timeouts plus the hasJoined timeout, so the
    // deadline (not a timeout) is what ends the calls
    let deadline = Duration::from_secs(6);
    a.login_deadline = deadline;
    let acc = Acceptor::start().unwrap();
    let guard = acc.add(a).unwrap();
    let addr = guard.addr;
    let pa = s.registry.port("A");
    joinable(&pa);
    for _ in 0..azalea_attach::limits::HAS_JOINED_IN_FLIGHT {
        fake.push_fault(
            "/session/minecraft/hasJoined",
            Fault::Hang(Duration::from_secs(40)),
        );
    }
    let rt = rt();
    let t0 = Instant::now();
    rt.block_on(async {
        let leak = |delay: Duration| {
            let fake = &fake;
            async move {
                let mut cl =
                    online_login_after(addr, fake, ("Pilot", pilot), "Pilot", true, delay).await;
                // the deadline closes the connection, with no reply
                let got = cl.login_packet().await;
                assert!(got.is_none(), "{delay:?}: {got:?}");
            }
        };
        // the hasJoined limit is one call per 2 s: start them 2.5 s apart,
        // each within the key stage's time
        tokio::join!(leak(Duration::ZERO), leak(Duration::from_millis(2500)));
    });
    let took = t0.elapsed();
    assert!(
        took >= deadline && took < deadline + Duration::from_secs(3),
        "both closed by the login deadline, mid-call ({took:?})"
    );
    assert_eq!(
        fake.count("/session/minecraft/hasJoined"),
        azalea_attach::limits::HAS_JOINED_IN_FLIGHT,
        "both reached hasJoined"
    );
    std::thread::sleep(Duration::from_secs(3));
    rt.block_on(async {
        let mut cl = online_login(addr, &fake, ("Pilot", pilot), "Pilot", true).await;
        finish(&mut cl).await;
        assert_eq!(take_link_and_read_pipelined(&pa), client_info());
    });
    assert_eq!(pa.attached().map(|a| a.uuid), Some(pilot));
    let refused = acc.observed.refused.lock().clone();
    assert_eq!(refused.get("has_joined_rate"), None, "{refused:?}");
}

#[test]
fn dropping_the_guard_ends_its_connections() {
    let s = setup(2);
    let a = listener(
        &s,
        "A",
        ClientAuth::Offline,
        "127.0.0.1:0",
        "http://127.0.0.1:1/",
    );
    let acc = Acceptor::start().unwrap();
    let guard = acc.add(a).unwrap();
    rt().block_on(async {
        let mut cl = Client::connect(guard.addr).await;
        cl.intention(PROTOCOL_VERSION, ClientIntention::Login).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(guard);
        let t0 = Instant::now();
        assert!(cl.frame().await.is_none(), "closed");
        assert!(t0.elapsed() < Duration::from_secs(5), "closed late");
    });
}

/// The accepted socket has `TCP_NODELAY` set, so the link the bot takes over
/// doesn't hold small frames back for the peer's delayed ACK.
#[test]
fn the_handed_over_link_has_nodelay() {
    let s = setup(2);
    let a = listener(
        &s,
        "A",
        ClientAuth::Offline,
        "127.0.0.1:0",
        "http://127.0.0.1:1/",
    );
    let acc = Acceptor::start().unwrap();
    let guard = acc.add(a).unwrap();
    let port = s.registry.port("A");
    joinable(&port);
    // an offline listener derives the uuid from the name
    let pilot = azalea_crypto::offline::generate_uuid("pilot");
    allow(&s, &[pilot]);
    rt().block_on(async {
        let mut cl = Client::connect(guard.addr).await;
        cl.hello("pilot", pilot).await;
        finish(&mut cl).await;
        let t = Instant::now();
        let link = loop {
            if let Some(l) = port.take_link() {
                break l;
            }
            assert!(t.elapsed() < Duration::from_secs(10), "no link handed over");
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert!(link.stream.nodelay().unwrap(), "TCP_NODELAY on the link");
    });
}

/// A client that says nothing is closed by the stage's own timeout (long
/// before the 15 s login deadline) and counted as a pre-auth fault.
#[test]
fn silent_pre_auth_clients_time_out_per_stage_and_are_counted() {
    let s = setup(2);
    let a = listener(
        &s,
        "A",
        ClientAuth::Offline,
        "127.0.0.1:0",
        "http://127.0.0.1:1/",
    );
    let acc = Acceptor::start().unwrap();
    let guard = acc.add(a).unwrap();
    let rt = rt();
    rt.block_on(async {
        // no handshake at all
        let t = Instant::now();
        let mut cl = Client::connect(guard.addr).await;
        assert!(cl.frame().await.is_none(), "closed, no reply");
        let took = t.elapsed();
        assert!(
            took >= azalea_attach::limits::HANDSHAKE_TIMEOUT
                && took < azalea_attach::limits::HANDSHAKE_TIMEOUT + Duration::from_secs(1),
            "{took:?}"
        );
        // a handshake, then no Hello
        let t = Instant::now();
        let mut cl = Client::connect(guard.addr).await;
        cl.intention(PROTOCOL_VERSION, ClientIntention::Login).await;
        assert!(cl.frame().await.is_none(), "closed, no reply");
        let took = t.elapsed();
        assert!(
            took >= azalea_attach::limits::HELLO_TIMEOUT
                && took < azalea_attach::limits::HELLO_TIMEOUT + Duration::from_secs(1),
            "{took:?}"
        );
    });
    assert_eq!(acc.observed.refused.lock().get("timeout"), Some(&2));
}

/// Garbage where a handshake goes is a counted decode fault, not a silent
/// close.
#[test]
fn a_malformed_pre_auth_frame_is_counted() {
    let s = setup(2);
    let a = listener(
        &s,
        "A",
        ClientAuth::Offline,
        "127.0.0.1:0",
        "http://127.0.0.1:1/",
    );
    let acc = Acceptor::start().unwrap();
    let guard = acc.add(a).unwrap();
    rt().block_on(async {
        let mut cl = Client::connect(guard.addr).await;
        // a 3-byte frame whose packet id varint never ends
        cl.s.write_all(&[3, 0xff, 0xff, 0xff]).await.unwrap();
        assert!(cl.frame().await.is_none(), "closed, no reply");
        // the 4 KiB cap: counted too
        let mut cl = Client::connect(guard.addr).await;
        cl.s.write_all(&[0x81, 0x20]).await.unwrap();
        assert!(cl.frame().await.is_none());
    });
    assert_eq!(acc.observed.refused.lock().get("decode"), Some(&2));
}

/// A transfer intention is a login attempt for the rate limit (1 per 3 s,
/// burst 3, loopback included).
#[test]
fn transfers_are_rate_limited_like_logins() {
    let s = setup(2);
    let a = listener(
        &s,
        "A",
        ClientAuth::Offline,
        "127.0.0.1:0",
        "http://127.0.0.1:1/",
    );
    let acc = Acceptor::start().unwrap();
    let guard = acc.add(a).unwrap();
    let answered = rt().block_on(async {
        let mut answered = 0;
        for _ in 0..10 {
            let mut cl = Client::connect(guard.addr).await;
            cl.intention(PROTOCOL_VERSION, ClientIntention::Transfer)
                .await;
            if cl.login_packet().await.is_some() {
                answered += 1;
            }
        }
        answered
    });
    assert_eq!(answered, 3);
}

/// An encryption response that doesn't decrypt is counted (and closes the
/// connection without a reply).
#[test]
fn an_undecryptable_key_response_is_counted() {
    let s = setup(2);
    let fake = FakeMojang::start(&["Pilot"]).unwrap();
    let url = format!("{}/session/minecraft/hasJoined", fake.url());
    let pilot = Uuid::parse_str(&fake.profile("Pilot").uuid).unwrap();
    allow(&s, &[pilot]);
    let a = listener(&s, "A", ClientAuth::Online, "127.0.0.1:0", &url);
    let acc = Acceptor::start().unwrap();
    let guard = acc.add(a).unwrap();
    rt().block_on(async {
        let mut cl = Client::connect(guard.addr).await;
        cl.hello("Pilot", pilot).await;
        let Some(ClientboundLoginPacket::Hello(_)) = cl.login_packet().await else {
            panic!("want an encryption request")
        };
        cl.send(ServerboundLoginPacket::Key(ServerboundKey {
            key_bytes: vec![7; 128],
            encrypted_challenge: vec![9; 128],
        }))
        .await;
        assert!(cl.frame().await.is_none(), "closed, no reply");
    });
    assert_eq!(acc.observed.refused.lock().get("decrypt"), Some(&1));
    assert_eq!(fake.count("/session/minecraft/hasJoined"), 0);
}

/// Two allow lists: who may control and who may only spectate. A client on
/// either list gets in; one on neither is refused. A spectator-only client
/// holds the slot while nobody watches, and is a spectator beside any
/// other client; a client that may only control meets the usual refusal.
#[test]
fn the_spectator_list_admits_spectators_beside_a_pilot() {
    let s = setup(2);
    let pilot = azalea_crypto::offline::generate_uuid("pilot");
    let spec1 = azalea_crypto::offline::generate_uuid("spec1");
    let spec2 = azalea_crypto::offline::generate_uuid("spec2");
    let spec3 = azalea_crypto::offline::generate_uuid("spec3");
    allow(&s, &[pilot]);
    let cfg = AttachConfig {
        bind: "127.0.0.1:0".parse().unwrap(),
        client_auth: ClientAuth::Offline,
        allow: s.allow.clone(),
        spectator_allow: AllowList::new([spec1, spec2, spec3]),
        max_spectators: 2,
        ..Default::default()
    };
    let port = s.registry.port("A");
    joinable(&port);
    let l = Listener::new(
        port.clone(),
        cfg.clone(),
        cfg.bind,
        "http://127.0.0.1:1/".into(),
    );
    let acc = Acceptor::start().unwrap();
    let g = acc.add(l).unwrap();
    let rt = rt();
    rt.block_on(async {
        // neither list
        pace().await;
        let mut cl = Client::connect(g.addr).await;
        cl.hello("stranger", Uuid::nil()).await;
        assert_eq!(
            disconnect_text(cl.login_packet().await),
            acceptor::NOT_ALLOWED
        );
        // spectator only, slot free: it holds the slot until its view is
        // gathered
        pace().await;
        let mut c1 = Client::connect(g.addr).await;
        c1.hello("spec1", spec1).await;
        finish(&mut c1).await;
        assert_eq!(take_link_and_read_pipelined(&port), client_info());
        let a = port.attached().unwrap();
        assert!(a.spectator_only && a.uuid == spec1);
        // the pilot finds the slot taken
        pace().await;
        let mut cp = Client::connect(g.addr).await;
        cp.hello("pilot", pilot).await;
        let t = disconnect_text(cp.login_packet().await);
        assert!(t.contains("already has a pilot"), "{t}");
        // another spectator is a spectator, up to the cap (the spectator in the
        // slot counts)
        pace().await;
        let mut c2 = Client::connect(g.addr).await;
        c2.hello("spec2", spec2).await;
        finish(&mut c2).await;
        let t = Instant::now();
        while !port.watchers_waiting() {
            assert!(t.elapsed() < Duration::from_secs(10), "not handed over");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            port.attached().unwrap().uuid,
            spec1,
            "the slot is as it was"
        );
        // the cap: two spectators
        pace().await;
        let mut c3 = Client::connect(g.addr).await;
        c3.hello("spec3", spec3).await;
        let t = disconnect_text(c3.login_packet().await);
        assert!(t.contains("2 spectators already"), "{t}");
    });
}
