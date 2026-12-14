//! The scripted player of the attach bench. It joins a passthrough proxy
//! (or the server directly, as a reference) like a plain 1.21.4 client,
//! takes over the account, and measures what it gets:
//!
//! - time from the TCP connect to login, configuration done, the game's login
//!   packet, the first chunk, and the last chunk of the view;
//! - bytes received (wire bytes, compressed as sent);
//! - whether the world matches: chunks received against the square of the
//!   view around the player, the position against the server's (RCON), and
//!   two inventory slots that RCON filled before the first attach;
//! - the proxy process's resident memory and CPU time before, during and
//!   after the attach (from /proc of the given pids);
//! - after the client leaves, whether the account stays on the server.
//!
//! It repeats this `--cycles` times and writes one JSON file.
//!
//! What it answers is what a vanilla client answers by itself: keep-alives,
//! pings, teleports (accept plus a position), chunk batches (asking for 64
//! chunks per tick, the most a vanilla client asks for), the "player loaded"
//! packet once the chunk under it arrived, and a position once a second.

#[path = "rcon.rs"]
mod rcon;

use std::{
    collections::{BTreeMap, HashSet},
    io::{self, Cursor, ErrorKind, Read, Write},
    net::{Shutdown, SocketAddr, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use azalea_buf::AzBufVar;
use azalea_core::position::Vec3;
use azalea_entity::LookDirection;
use azalea_inventory::ItemStack;
use azalea_protocol::{
    common::{client_information::ClientInformation, movements::MoveFlags},
    packets::{
        config::{
            s_select_known_packs::ServerboundSelectKnownPacks, ClientboundConfigPacket,
            ServerboundClientInformation, ServerboundConfigPacket, ServerboundFinishConfiguration,
        },
        game::{
            ClientboundGamePacket, ServerboundAcceptTeleportation, ServerboundChunkBatchReceived,
            ServerboundGamePacket, ServerboundMovePlayerPosRot, ServerboundPlayerLoaded,
        },
        handshake::{ServerboundHandshakePacket, ServerboundIntention},
        login::{ClientboundLoginPacket, ServerboundHello, ServerboundLoginAcknowledged, ServerboundLoginPacket},
        ClientIntention, ProtocolPacket, PROTOCOL_VERSION,
    },
    read::{compression_decoder, deserialize_packet},
    write::{compression_encoder, serialize_packet},
};
use md5::{Digest, Md5};
use serde_json::{json, Value};

#[derive(Clone, Debug)]
struct Opts {
    target: SocketAddr,
    rcon: SocketAddr,
    rcon_password: String,
    /// The proxied account (its player on the server); `None`: the client
    /// joins the server as itself (the reference row).
    account: Option<String>,
    name: String,
    label: String,
    rep: u32,
    cycles: u32,
    pids: Vec<u32>,
    /// Seconds without a new chunk after which the view counts as loaded.
    quiet: f64,
    /// Seconds to stay attached after the view is loaded.
    hold: u64,
    /// Seconds to watch the account and the proxy after the client left.
    after: u64,
    /// The server's view distance (for the expected square of chunks).
    view: i32,
    /// The view distance the client asks for (a vanilla client's default).
    client_view: u8,
    out: String,
}

fn parse_args() -> Opts {
    let mut m: BTreeMap<String, String> = BTreeMap::new();
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let k = k.strip_prefix("--").unwrap_or_else(|| panic!("unexpected argument {k}")).to_owned();
        let v = it.next().unwrap_or_else(|| panic!("--{k} needs a value"));
        m.insert(k, v);
    }
    let s = |k: &str, d: &str| m.get(k).cloned().unwrap_or_else(|| d.to_owned());
    let u = |k: &str, d: u64| m.get(k).map(|v| v.parse().unwrap()).unwrap_or(d);
    Opts {
        target: s("target", "127.0.0.1:25600").parse().expect("--target"),
        rcon: s("rcon", "127.0.0.1:25575").parse().expect("--rcon"),
        rcon_password: s("rcon-password", "bench"),
        account: m.get("account").cloned().filter(|a| !a.is_empty()),
        name: s("name", "attach00"),
        label: s("label", "unknown"),
        rep: u("rep", 1) as u32,
        cycles: u("cycles", 10) as u32,
        pids: s("pids", "")
            .split(',')
            .filter(|p| !p.is_empty())
            .map(|p| p.parse().expect("--pids"))
            .collect(),
        quiet: s("quiet", "2").parse().unwrap(),
        hold: u("hold", 5),
        after: u("after", 10),
        view: u("view", 7) as i32,
        client_view: u("client-view", 12) as u8,
        out: s("out", "attach.json"),
    }
}

// ---- /proc of other processes ----

fn proc_rss(pid: u32) -> u64 {
    let s = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    s.lines()
        .find(|l| l.starts_with("VmRSS:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        * 1024
}

fn proc_cpu(pid: u32) -> f64 {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    let Some(i) = s.rfind(')') else { return 0.0 };
    let f: Vec<&str> = s[i + 2..].split_whitespace().collect();
    let ut: f64 = f.get(11).and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let st: f64 = f.get(12).and_then(|v| v.parse().ok()).unwrap_or(0.0);
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    (ut + st) / if hz > 0.0 { hz } else { 100.0 }
}

/// Summed over the proxy's processes: (RSS bytes, CPU seconds).
fn proc_sample(pids: &[u32]) -> (u64, f64) {
    pids.iter().fold((0, 0.0), |(r, c), p| (r + proc_rss(*p), c + proc_cpu(*p)))
}

/// Samples the processes every 100 ms while running; keeps the peak RSS.
struct Watch {
    stop: Arc<AtomicBool>,
    peak: Arc<Mutex<u64>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Watch {
    fn start(pids: Vec<u32>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let peak = Arc::new(Mutex::new(0));
        let (s, p) = (stop.clone(), peak.clone());
        let thread = thread::spawn(move || {
            while !s.load(Ordering::Relaxed) {
                let (rss, _) = proc_sample(&pids);
                let mut pk = p.lock().unwrap();
                *pk = (*pk).max(rss);
                drop(pk);
                thread::sleep(Duration::from_millis(100));
            }
        });
        Self { stop, peak, thread: Some(thread) }
    }
    fn finish(mut self) -> u64 {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let p = *self.peak.lock().unwrap();
        p
    }
}

// ---- RCON helpers ----

fn players(r: &mut rcon::Rcon) -> Vec<String> {
    let Ok(t) = r.cmd("list") else { return Vec::new() };
    t.split_once(':')
        .map(|(_, names)| {
            names
                .split(',')
                .map(|n| n.trim().to_owned())
                .filter(|n| !n.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn server_pos(r: &mut rcon::Rcon, name: &str) -> Option<[f64; 3]> {
    let t = r.cmd(&format!("data get entity {name} Pos")).ok()?;
    let inner = t.split_once('[')?.1.split_once(']')?.0;
    let v: Vec<f64> = inner
        .split(',')
        .filter_map(|x| x.trim().trim_end_matches('d').parse().ok())
        .collect();
    (v.len() == 3).then(|| [v[0], v[1], v[2]])
}

// ---- the wire ----

/// The offline-mode UUID of a name, as the server makes it.
fn offline_uuid(name: &str) -> uuid::Uuid {
    let mut h: [u8; 16] = Md5::digest(format!("OfflinePlayer:{name}").as_bytes()).into();
    h[6] = (h[6] & 0x0f) | 0x30;
    h[8] = (h[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(h)
}

struct Conn {
    s: TcpStream,
    buf: Vec<u8>,
    threshold: Option<u32>,
    bytes_in: u64,
}

impl Conn {
    fn send<P: ProtocolPacket + std::fmt::Debug>(&mut self, p: &P) {
        let raw = serialize_packet(p).expect("serialize");
        let body = match self.threshold {
            Some(t) => compression_encoder(&raw, t).expect("compress"),
            None => raw.to_vec(),
        };
        let mut frame = Vec::with_capacity(body.len() + 5);
        (body.len() as u32).azalea_write_var(&mut frame).unwrap();
        frame.extend_from_slice(&body);
        let _ = self.s.write_all(&frame);
    }

    /// The next frame's packet bytes (decompressed), within `wait`.
    fn frame(&mut self, wait: Duration) -> io::Result<Option<Box<[u8]>>> {
        let until = Instant::now() + wait;
        loop {
            // a whole frame in the buffer?
            let mut c = Cursor::new(&self.buf[..]);
            if let Ok(len) = u32::azalea_read_var(&mut c) {
                let start = c.position() as usize;
                let end = start + len as usize;
                if self.buf.len() >= end {
                    let data: Vec<u8> = self.buf[start..end].to_vec();
                    self.buf.drain(..end);
                    let out = match self.threshold {
                        Some(t) => compression_decoder(&mut Cursor::new(&data[..]), t)
                            .map_err(|e| io::Error::other(e.to_string()))?,
                        None => data.into_boxed_slice(),
                    };
                    return Ok(Some(out));
                }
            }
            if Instant::now() >= until {
                return Ok(None);
            }
            let mut tmp = [0u8; 65536];
            match self.s.read(&mut tmp) {
                Ok(0) => return Err(io::Error::new(ErrorKind::UnexpectedEof, "closed")),
                Ok(n) => {
                    self.bytes_in += n as u64;
                    self.buf.extend_from_slice(&tmp[..n]);
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) => return Err(e),
            }
        }
    }

    fn packet<P: ProtocolPacket + std::fmt::Debug>(&mut self, wait: Duration) -> Result<Option<P>, String> {
        match self.frame(wait).map_err(|e| e.to_string())? {
            None => Ok(None),
            Some(f) => deserialize_packet::<P>(&mut Cursor::new(&f[..]))
                .map(Some)
                .map_err(|e| format!("undecodable packet: {e}")),
        }
    }
}

// ---- one attach ----

#[derive(Default)]
struct Got {
    ms: BTreeMap<&'static str, f64>,
    bytes: BTreeMap<&'static str, u64>,
    chunks: Vec<(i32, i32)>,
    chunk_radius: Option<u32>,
    pos: Option<[f64; 3]>,
    teleports: u32,
    center: Option<(i32, i32)>,
    inventory: BTreeMap<u16, (String, i32)>,
    chat: Vec<String>,
    error: Option<String>,
}

fn ms(t0: Instant) -> f64 {
    t0.elapsed().as_secs_f64() * 1000.0
}

fn item(i: &ItemStack) -> Option<(String, i32)> {
    match i {
        ItemStack::Empty => None,
        ItemStack::Present(d) => Some((format!("{:?}", d.kind), d.count)),
    }
}

/// Join, load the view, stay `hold` seconds, leave. Never panics on what
/// the other side sends; a failure ends up in `error`.
fn attach(o: &Opts) -> Got {
    let mut g = Got::default();
    let t0 = Instant::now();
    if let Err(e) = attach_inner(o, t0, &mut g) {
        g.error = Some(e);
    }
    g
}

fn attach_inner(o: &Opts, t0: Instant, g: &mut Got) -> Result<(), String> {
    let s = TcpStream::connect_timeout(&o.target, Duration::from_secs(5)).map_err(|e| format!("connect: {e}"))?;
    s.set_nodelay(true).ok();
    s.set_read_timeout(Some(Duration::from_millis(20))).ok();
    g.ms.insert("connect", ms(t0));
    let mut c = Conn { s, buf: Vec::new(), threshold: None, bytes_in: 0 };
    let result = session(o, t0, g, &mut c);
    g.bytes.insert("total", c.bytes_in);
    let _ = c.s.shutdown(Shutdown::Both);
    g.ms.insert("closed", ms(t0));
    result
}

fn session(o: &Opts, t0: Instant, g: &mut Got, c: &mut Conn) -> Result<(), String> {
    c.send(&ServerboundHandshakePacket::Intention(ServerboundIntention {
        protocol_version: PROTOCOL_VERSION,
        hostname: o.target.ip().to_string(),
        port: o.target.port(),
        intention: ClientIntention::Login,
    }));
    c.send(&ServerboundLoginPacket::Hello(ServerboundHello {
        name: o.name.clone(),
        profile_id: offline_uuid(&o.name),
    }));
    // login
    let cap = Instant::now() + Duration::from_secs(30);
    loop {
        if Instant::now() > cap {
            return Err("no login finished within 30 s".into());
        }
        match c.packet::<ClientboundLoginPacket>(Duration::from_millis(100))? {
            Some(ClientboundLoginPacket::LoginCompression(p)) => {
                c.threshold = u32::try_from(p.compression_threshold).ok();
            }
            Some(ClientboundLoginPacket::LoginFinished(_)) => {
                c.send(&ServerboundLoginPacket::LoginAcknowledged(ServerboundLoginAcknowledged));
                g.ms.insert("login", ms(t0));
                break;
            }
            Some(ClientboundLoginPacket::LoginDisconnect(d)) => return Err(format!("refused at login: {}", d.reason)),
            Some(ClientboundLoginPacket::Hello(_)) => return Err("the server asked for encryption (online mode)".into()),
            Some(_) | None => {}
        }
    }
    // configuration
    let info = ClientInformation { view_distance: o.client_view, ..ClientInformation::default() };
    c.send(&ServerboundConfigPacket::ClientInformation(ServerboundClientInformation { information: info }));
    config_phase(c, cap)?;
    g.ms.insert("config", ms(t0));
    g.bytes.insert("login_config", c.bytes_in);

    // play: until the view is loaded, then `hold` seconds
    let mut last_chunk = None::<Instant>;
    let mut loaded_sent = false;
    let mut seen = HashSet::new();
    let mut hold_until = None::<Instant>;
    let mut last_pos_sent = Instant::now();
    let cap = Instant::now() + Duration::from_secs(60);
    loop {
        let now = Instant::now();
        if hold_until.is_some_and(|h| now >= h) {
            return Ok(());
        }
        if hold_until.is_none() {
            let quiet = last_chunk.is_some_and(|t| now.duration_since(t).as_secs_f64() >= o.quiet);
            if g.ms.contains_key("play") && g.pos.is_some() && quiet {
                g.bytes.insert("to_view_loaded", c.bytes_in);
                g.ms.insert("view_loaded_seen", ms(t0));
                hold_until = Some(now + Duration::from_secs(o.hold));
                continue;
            }
            if now > cap {
                return Err(format!("view not loaded within 60 s ({} chunks)", g.chunks.len()));
            }
        }
        if let Some(p) = g.pos {
            if last_pos_sent.elapsed() >= Duration::from_secs(1) {
                send_pos(c, p);
                last_pos_sent = Instant::now();
            }
        }
        let Some(p) = c.packet::<ClientboundGamePacket>(Duration::from_millis(50))? else { continue };
        match p {
            ClientboundGamePacket::Login(l) => {
                g.ms.insert("play", ms(t0));
                g.chunk_radius = Some(l.chunk_radius);
            }
            ClientboundGamePacket::KeepAlive(k) => {
                c.send(&ServerboundGamePacket::KeepAlive(azalea_protocol::packets::game::ServerboundKeepAlive { id: k.id }));
            }
            ClientboundGamePacket::Ping(p) => {
                c.send(&ServerboundGamePacket::Pong(azalea_protocol::packets::game::ServerboundPong { id: p.id }));
            }
            ClientboundGamePacket::PlayerPosition(t) => {
                c.send(&ServerboundGamePacket::AcceptTeleportation(ServerboundAcceptTeleportation { id: t.id }));
                let v = t.change.pos;
                // a relative teleport is rare here; take the numbers as absolute
                g.pos = Some([v.x, v.y, v.z]);
                g.teleports += 1;
                g.ms.entry("position").or_insert(ms(t0));
                send_pos(c, [v.x, v.y, v.z]);
                last_pos_sent = Instant::now();
            }
            ClientboundGamePacket::LevelChunkWithLight(ch) => {
                let t = ms(t0);
                g.ms.entry("first_chunk").or_insert(t);
                g.ms.insert("last_chunk", t);
                g.chunks.push((ch.x, ch.z));
                seen.insert((ch.x, ch.z));
                last_chunk = Some(Instant::now());
                if !loaded_sent {
                    if let Some(p) = g.pos {
                        let here = ((p[0].floor() as i32) >> 4, (p[2].floor() as i32) >> 4);
                        if seen.contains(&here) {
                            c.send(&ServerboundGamePacket::PlayerLoaded(ServerboundPlayerLoaded));
                            loaded_sent = true;
                            g.ms.insert("own_chunk", t);
                        }
                    }
                }
            }
            ClientboundGamePacket::ChunkBatchFinished(_) => {
                c.send(&ServerboundGamePacket::ChunkBatchReceived(ServerboundChunkBatchReceived { desired_chunks_per_tick: 64.0 }));
            }
            ClientboundGamePacket::SetChunkCacheCenter(p) => g.center = Some((p.x, p.z)),
            ClientboundGamePacket::ContainerSetContent(p) if p.container_id == 0 => {
                g.inventory.clear();
                for (i, it) in p.items.iter().enumerate() {
                    if let Some(x) = item(it) {
                        g.inventory.insert(i as u16, x);
                    }
                }
            }
            ClientboundGamePacket::ContainerSetSlot(p) if p.container_id == 0 => match item(&p.item_stack) {
                Some(x) => {
                    g.inventory.insert(p.slot, x);
                }
                None => {
                    g.inventory.remove(&p.slot);
                }
            },
            ClientboundGamePacket::SystemChat(m) => {
                if g.chat.len() < 8 {
                    // without a leading "[name] " tag that names the proxy
                    let t = m.content.to_string();
                    let t = match t.strip_prefix('[').and_then(|r| r.split_once("] ")) {
                        Some((_, rest)) => rest.to_owned(),
                        None => t,
                    };
                    g.chat.push(t);
                }
            }
            ClientboundGamePacket::Disconnect(d) => return Err(format!("disconnected: {}", d.reason)),
            ClientboundGamePacket::StartConfiguration(_) => return Err("the proxy started a reconfiguration".into()),
            _ => {}
        }
    }
}

fn config_phase(c: &mut Conn, cap: Instant) -> Result<(), String> {
    loop {
        if Instant::now() > cap {
            return Err("configuration not finished within 30 s".into());
        }
        match c.packet::<ClientboundConfigPacket>(Duration::from_millis(100))? {
            Some(ClientboundConfigPacket::SelectKnownPacks(p)) => {
                // a vanilla client has the core pack the server names
                c.send(&ServerboundConfigPacket::SelectKnownPacks(ServerboundSelectKnownPacks { known_packs: p.known_packs }));
            }
            Some(ClientboundConfigPacket::KeepAlive(k)) => {
                c.send(&ServerboundConfigPacket::KeepAlive(azalea_protocol::packets::config::ServerboundKeepAlive { id: k.id }));
            }
            Some(ClientboundConfigPacket::Ping(p)) => {
                c.send(&ServerboundConfigPacket::Pong(azalea_protocol::packets::config::ServerboundPong { id: p.id }));
            }
            Some(ClientboundConfigPacket::FinishConfiguration(_)) => {
                c.send(&ServerboundConfigPacket::FinishConfiguration(ServerboundFinishConfiguration));
                return Ok(());
            }
            Some(ClientboundConfigPacket::Disconnect(d)) => return Err(format!("refused in configuration: {}", d.reason)),
            Some(_) | None => {}
        }
    }
}

fn send_pos(c: &mut Conn, p: [f64; 3]) {
    c.send(&ServerboundGamePacket::MovePlayerPosRot(ServerboundMovePlayerPosRot {
        pos: Vec3 { x: p[0], y: p[1], z: p[2] },
        look_direction: LookDirection::new(0.0, 0.0),
        flags: MoveFlags { on_ground: true, horizontal_collision: false },
    }));
}

// ---- the cycles ----

/// Inventory slots RCON fills before the first attach: (slot command, slot
/// index in the player's container, item, count, the item's name in the
/// client's registry).
const GIVE: [(&str, u16, &str, i32, &str); 2] = [
    ("hotbar.0", 36, "minecraft:diamond", 7, "Diamond"),
    ("inventory.5", 14, "minecraft:oak_log", 13, "OakLog"),
];

fn main() {
    let o = parse_args();
    let mut rcon = rcon::Rcon::connect(o.rcon, &o.rcon_password).expect("rcon");
    let mut doc = json!({
        "label": o.label, "rep": o.rep, "account": o.account, "client": o.name,
        "target": o.target.to_string(), "pids": o.pids,
        "config": {"cycles": o.cycles, "quiet_s": o.quiet, "hold_s": o.hold, "after_s": o.after,
                   "server_view": o.view, "client_view": o.client_view},
        "started_unix": SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs(),
        "cycles": [], "complete": false,
    });
    let save = |doc: &Value| {
        let tmp = format!("{}.tmp", o.out);
        std::fs::write(&tmp, serde_json::to_vec_pretty(doc).unwrap()).unwrap();
        std::fs::rename(&tmp, &o.out).unwrap();
    };
    // the account must be on the server first
    if let Some(a) = &o.account {
        let end = Instant::now() + Duration::from_secs(180);
        while !players(&mut rcon).contains(a) {
            if Instant::now() > end {
                doc["error"] = json!(format!("{a} not on the server within 180 s"));
                save(&doc);
                std::process::exit(4);
            }
            thread::sleep(Duration::from_millis(200));
        }
        for (slot, _, item, count, _) in GIVE {
            let _ = rcon.cmd(&format!("item replace entity {a} {slot} with {item} {count}"));
        }
        // let the proxy see the inventory change and the world settle
        thread::sleep(Duration::from_secs(10));
    }
    let mut cycles = Vec::new();
    for cy in 1..=o.cycles {
        let pos_before = o.account.as_ref().and_then(|a| server_pos(&mut rcon, a));
        let (rss_before, cpu_before) = proc_sample(&o.pids);
        let watch = Watch::start(o.pids.clone());
        let g = attach(&o);
        let peak = watch.finish();
        let (rss_detach, cpu_detach) = proc_sample(&o.pids);
        // the server's position of the account (none in the reference row)
        let pos_server = pos_before;
        // after the detach: the account stays, the proxy settles
        let watch = Watch::start(o.pids.clone());
        let mut online_samples = Vec::new();
        let end = Instant::now() + Duration::from_secs(o.after);
        while Instant::now() < end {
            if let Some(a) = &o.account {
                online_samples.push(players(&mut rcon).contains(a));
            }
            thread::sleep(Duration::from_millis(1000));
        }
        let peak_after = watch.finish();
        let (rss_after, cpu_after) = proc_sample(&o.pids);
        let pos_after = o.account.as_ref().and_then(|a| server_pos(&mut rcon, a));

        // the square of the view around the player's chunk
        let r = o.view;
        let unique: HashSet<(i32, i32)> = g.chunks.iter().copied().collect();
        let (in_view, own) = match g.pos {
            Some(p) => {
                let (pcx, pcz) = ((p[0].floor() as i32) >> 4, (p[2].floor() as i32) >> 4);
                let n = unique.iter().filter(|(x, z)| (x - pcx).abs() <= r && (z - pcz).abs() <= r).count();
                (n, unique.contains(&(pcx, pcz)))
            }
            None => (0, false),
        };
        let pos_delta = match (g.pos, pos_server) {
            (Some(a), Some(b)) => Some(((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()),
            _ => None,
        };
        let inventory_ok = o.account.as_ref().map(|_| {
            GIVE.iter().all(|(_, idx, _, count, kind)| {
                g.inventory.get(idx).is_some_and(|(k, c)| k == kind && c == count)
            })
        });
        let since = |k: &str| g.ms.get(k).copied();
        let cycle = json!({
            "cycle": cy,
            "error": g.error,
            "ms": {
                "login": since("login"), "config": since("config"), "play": since("play"),
                "position": since("position"), "first_chunk": since("first_chunk"),
                "own_chunk": since("own_chunk"), "last_chunk": since("last_chunk"),
                "closed": since("closed"),
            },
            "bytes": g.bytes,
            "chunks": {"packets": g.chunks.len(), "unique": unique.len(), "in_view": in_view,
                       "view_square": (2 * r + 1) * (2 * r + 1), "own": own,
                       "chunk_radius": g.chunk_radius, "center": g.center.map(|(x, z)| [x, z])},
            "position": {"client": g.pos, "server": pos_server, "delta": pos_delta,
                         "teleports": g.teleports, "server_after": pos_after},
            "inventory": {"ok": inventory_ok, "slots": g.inventory.len(),
                          "checked": GIVE.iter().map(|(_, i, _, _, _)| json!({"slot": i, "got": g.inventory.get(i)})).collect::<Vec<_>>()},
            "chat": g.chat,
            "proxy": {
                "rss_before": rss_before, "rss_peak_attached": peak, "rss_detach": rss_detach,
                "rss_peak_after": peak_after, "rss_after": rss_after,
                "cpu_attached_s": cpu_detach - cpu_before, "cpu_after_s": cpu_after - cpu_detach,
            },
            "account_online_after": if o.account.is_some() { json!(online_samples.iter().all(|x| *x) && !online_samples.is_empty()) } else { Value::Null },
        });
        eprintln!("[attach] {} cycle {cy}: {}", o.label, serde_json::to_string(&cycle).unwrap());
        cycles.push(cycle);
        doc["cycles"] = json!(cycles);
        save(&doc);
    }
    doc["complete"] = json!(true);
    save(&doc);
}
