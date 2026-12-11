//! The acceptor in-process, without a Paper server: status, protocol and
//! transfer refusals, the allow list, admission texts and the IP ban.
//! Online login runs against a fake session server: encryption,
//! `hasJoined`, the claimed-UUID pre-check, a verified profile off the list,
//! the probing alert, 204 and 503. Then the link handoff with compression,
//! cipher and pipelined bytes.

mod fake_session;

use std::{
    io::Read,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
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
use dripleaf_proxy::{
    acceptor::{self, Acceptor, Listener, ProxyEvent},
    codec::{FRAME_CAP, FrameCodec, decode},
    config::{AttachConfig, ClientAuth},
    port::{AttachPort, BotStatus, Joinable, Registry},
};
use fake_session::{FakeMojang, Fault};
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
    _dir: tempfile::TempDir,
    allow: PathBuf,
    registry: Arc<Registry>,
    margin: Arc<AtomicBool>,
}

fn setup(max_attached: usize) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let allow = dir.path().join("allow");
    std::fs::write(&allow, "").unwrap();
    let margin = Arc::new(AtomicBool::new(true));
    let m = margin.clone();
    Setup {
        allow,
        registry: Arc::new(Registry::new(max_attached, move || {
            m.load(Ordering::SeqCst)
        })),
        margin,
        _dir: dir,
    }
}

fn allow(s: &Setup, uuids: &[Uuid]) {
    let text: String = uuids.iter().map(|u| format!("{u}\n")).collect();
    std::fs::write(&s.allow, text).unwrap();
}

fn listener(s: &Setup, account: &str, auth: ClientAuth, bind: &str, has_joined: &str) -> Listener {
    let cfg = AttachConfig {
        bind: Some(bind.parse().unwrap()),
        client_auth: auth,
        allow: Some(s.allow.clone()),
        ..Default::default()
    };
    Listener::new(
        s.registry.port(account),
        cfg.clone(),
        cfg.bind.unwrap(),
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

/// The login limit is 1 per 3 s (burst 3), loopback included.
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
    let acc = Acceptor::start(vec![a, b, c]).unwrap();
    let (pa, pb, pc) = (
        s.registry.port("A"),
        s.registry.port("B"),
        s.registry.port("C"),
    );
    let (aa, ab, ac) = (
        acc.addr("A").unwrap(),
        acc.addr("B").unwrap(),
        acc.addr("C").unwrap(),
    );
    let player = azalea_crypto::offline::generate_uuid("player");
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
        assert_eq!(r.version.protocol, PROTOCOL_VERSION);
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
        let mut cl = Client::connect(aa).await;
        pace().await;
        cl.hello("player", player).await;
        assert_eq!(
            disconnect_text(cl.login_packet().await),
            acceptor::NOT_ALLOWED
        );
    });
    allow(&s, &[player]);
    rt.block_on(async {
        let mut cl = Client::connect(aa).await;
        pace().await;
        cl.hello("player", player).await;
        let t = disconnect_text(cl.login_packet().await);
        assert!(t.starts_with("A is not in a session (state Offline"), "{t}");
    });
    for p in [&pa, &pb, &pc] {
        joinable(p);
    }
    std::thread::sleep(Duration::from_secs(4));
    rt.block_on(async {
        let mut cl = Client::connect(aa).await;
        pace().await;
        cl.hello("player", player).await;
        finish(&mut cl).await;
        // the handoff: the pipelined client information decodes on the
        // bot side, compression on
        assert_eq!(take_link_and_read_pipelined(&pa), client_info());
        assert_eq!(pa.attached().map(|a| a.uuid), Some(player));

        let mut cl2 = Client::connect(aa).await;
        pace().await;
        cl2.hello("player", player).await;
        let t = disconnect_text(cl2.login_packet().await);
        assert!(t.starts_with("TestBot already has a player (since "), "{t}");

        s.margin.store(false, Ordering::SeqCst);
        let mut cl3 = Client::connect(ab).await;
        pace().await;
        cl3.hello("player", player).await;
        assert_eq!(
            disconnect_text(cl3.login_packet().await),
            "Proxy memory margin too small; try later."
        );
        s.margin.store(true, Ordering::SeqCst);
        let mut cl3 = Client::connect(ab).await;
        pace().await;
        cl3.hello("player", player).await;
        finish(&mut cl3).await;
        assert_eq!(take_link_and_read_pipelined(&pb), client_info());
        // max_attached (2) + 1
        let mut cl4 = Client::connect(ac).await;
        pace().await;
        cl4.hello("player", player).await;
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
    let acc = Acceptor::start(vec![a]).unwrap();
    rt().block_on(async {
        let mut cl = Client::connect(acc.addr("A").unwrap()).await;
        // a 4097-byte length prefix
        cl.s.write_all(&[0x81, 0x20]).await.unwrap();
        assert!(cl.frame().await.is_none(), "closed, no reply");
    });
}

/// A private (RFC 1918) IPv4 address of this host that is not loopback, if
/// it has one.
fn private_ip() -> Option<IpAddr> {
    let out = std::process::Command::new("ip")
        .args(["-4", "-o", "addr", "show"])
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let mut words = text.split_whitespace();
    while let Some(w) = words.next() {
        if w != "inet" {
            continue;
        }
        let Some(Ok(ip)) = words
            .next()
            .and_then(|a| a.split('/').next())
            .map(str::parse::<std::net::Ipv4Addr>)
        else {
            continue;
        };
        if ip.is_private() {
            return Some(IpAddr::V4(ip));
        }
    }
    None
}

#[test]
fn non_loopback_is_banned_after_five_refusals_loopback_never() {
    // The ban applies only to addresses that are not loopback, so the test
    // needs a second local address to connect from.
    let Some(bridge) = private_ip() else {
        eprintln!("skipped: the host has no private non-loopback IPv4 address");
        return;
    };
    let s = setup(2);
    let fake = FakeMojang::start(&["Player"]).unwrap();
    let url = format!("{}/session/minecraft/hasJoined", fake.url());
    let remote = listener(&s, "R", ClientAuth::Online, &format!("{bridge}:0"), &url);
    let local = listener(&s, "L", ClientAuth::Offline, "127.0.0.1:0", &url);
    let acc = Acceptor::start(vec![remote, local]).unwrap();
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
    let first = count(acc.addr("R").unwrap());
    assert!(first <= 3);
    // two refills later: the 4th and 5th refusals, the 5th bans
    std::thread::sleep(Duration::from_secs(7));
    assert!(count(acc.addr("R").unwrap()) <= 2);
    assert!(
        acc.observed
            .events
            .lock()
            .iter()
            // the kernel picks the source address: not loopback is what counts
            .any(|e| matches!(e, ProxyEvent::Banned { ip, .. } if !ip.is_loopback()))
    );
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(count(acc.addr("R").unwrap()), 0, "banned: closed silently");
    assert!(*acc.observed.banned_closes.lock() > 0);
    // loopback: rate limited, never banned
    assert!(count(acc.addr("L").unwrap()) <= 3);
    std::thread::sleep(Duration::from_secs(7));
    assert!(
        count(acc.addr("L").unwrap()) >= 1,
        "loopback is never banned"
    );
    assert_eq!(fake.count("/session/minecraft/hasJoined"), 0);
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
    let fake = FakeMojang::start(&["Player", "Stranger"]).unwrap();
    let url = format!("{}/session/minecraft/hasJoined", fake.url());
    let player = Uuid::parse_str(&fake.profile("Player").uuid).unwrap();
    let stranger = Uuid::parse_str(&fake.profile("Stranger").uuid).unwrap();
    allow(&s, &[player]);
    let a = listener(&s, "A", ClientAuth::Online, "127.0.0.1:0", &url);
    let acc = Acceptor::start(vec![a]).unwrap();
    let addr = acc.addr("A").unwrap();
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
    // claims the player, joins as the stranger: hasJoined says Stranger
    for i in 0..3 {
        std::thread::sleep(Duration::from_secs(3));
        rt.block_on(async {
            let mut cl = online_login(addr, &fake, ("Stranger", player), "Stranger", true).await;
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
        let mut cl = online_login(addr, &fake, ("Player", player), "Player", false).await;
        assert_eq!(
            disconnect_text(cl.login_packet().await),
            acceptor::NOT_AUTHENTICATED
        );
    });
    // the sessionserver down
    std::thread::sleep(Duration::from_secs(3));
    fake.push_fault("/session/minecraft/hasJoined", Fault::unavailable());
    rt.block_on(async {
        let mut cl = online_login(addr, &fake, ("Player", player), "Player", true).await;
        assert_eq!(
            disconnect_text(cl.login_packet().await),
            acceptor::UNREACHABLE
        );
    });
    fake.clear_faults();
    // the player: encrypted, admitted, the link handed over with its cipher
    std::thread::sleep(Duration::from_secs(3));
    rt.block_on(async {
        let mut cl = online_login(addr, &fake, ("Player", player), "Player", true).await;
        finish(&mut cl).await;
        assert_eq!(take_link_and_read_pipelined(&pa), client_info());
    });
    assert_eq!(pa.attached().map(|a| a.uuid), Some(player));
    assert_eq!(has_joined(), 6, "one hasJoined per encrypted attempt");
}

/// The login deadline (15 s) can fire while the proxy waits on `hasJoined`.
/// A broken version dropped the login there without ending its in-flight
/// count, so two such logins (the in-flight limit) refused every later
/// online login until a restart. Two clients send their key late (7 s and
/// 11 s in) against a session server that hangs, so the deadline fires
/// mid-call for both. The player must still get in afterwards.
#[test]
fn a_deadline_during_has_joined_frees_its_in_flight_slot() {
    let s = setup(2);
    let fake = FakeMojang::start(&["Player", "Stranger"]).unwrap();
    let url = format!("{}/session/minecraft/hasJoined", fake.url());
    let player = Uuid::parse_str(&fake.profile("Player").uuid).unwrap();
    allow(&s, &[player]);
    let a = listener(&s, "A", ClientAuth::Online, "127.0.0.1:0", &url);
    let acc = Acceptor::start(vec![a]).unwrap();
    let addr = acc.addr("A").unwrap();
    let pa = s.registry.port("A");
    joinable(&pa);
    for _ in 0..dripleaf_proxy::limits::HAS_JOINED_IN_FLIGHT {
        fake.push_fault(
            "/session/minecraft/hasJoined",
            Fault::Hang(Duration::from_secs(40)),
        );
    }
    let rt = rt();
    let t0 = Instant::now();
    rt.block_on(async {
        let leak = |delay: u64| {
            let fake = &fake;
            async move {
                let mut cl = online_login_after(
                    addr,
                    fake,
                    ("Player", player),
                    "Player",
                    true,
                    Duration::from_secs(delay),
                )
                .await;
                // the deadline closes the connection, with no reply
                let got = cl.login_packet().await;
                assert!(got.is_none(), "{delay} s: {got:?}");
            }
        };
        tokio::join!(leak(7), leak(11));
    });
    let took = t0.elapsed();
    assert!(
        took >= dripleaf_proxy::limits::LOGIN_DEADLINE && took < Duration::from_secs(18),
        "both closed by the login deadline, mid-call ({took:?})"
    );
    assert_eq!(
        fake.count("/session/minecraft/hasJoined"),
        dripleaf_proxy::limits::HAS_JOINED_IN_FLIGHT,
        "both reached hasJoined"
    );
    std::thread::sleep(Duration::from_secs(3));
    rt.block_on(async {
        let mut cl = online_login(addr, &fake, ("Player", player), "Player", true).await;
        finish(&mut cl).await;
        assert_eq!(take_link_and_read_pipelined(&pa), client_info());
    });
    assert_eq!(pa.attached().map(|a| a.uuid), Some(player));
    let refused = acc.observed.refused.lock().clone();
    assert_eq!(refused.get("has_joined_rate"), None, "{refused:?}");
}
