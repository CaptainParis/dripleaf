//! Server benchmark: connects N offline-mode bots to a local server and
//! measures the bot process (resident memory, live heap bytes, CPU time)
//! while the bots sit idle, while the server teleports them through new
//! terrain, and over a loop of kicks and reconnects.
//!
//! The library-facing code is in `adapter_*.rs`, one per API generation. The
//! rest is the same for every build.

mod alloc;
mod procstat;
#[cfg(feature = "proxy")]
mod proxy;
mod rcon;

#[cfg(feature = "api-0-11")]
#[path = "adapter_0_11.rs"]
mod adapter;
#[cfg(feature = "api-0-16")]
#[path = "adapter_0_16.rs"]
mod adapter;

use std::{
    collections::{BTreeMap, HashSet},
    net::SocketAddr,
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        LazyLock, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{json, Value};

#[global_allocator]
static GLOBAL: alloc::Counting = alloc::Counting;

/// What the bots report back, filled in by the adapter's event handler.
pub struct Shared {
    pub online: Mutex<HashSet<String>>,
    pub logins: AtomicU64,
    pub disconnects: AtomicU64,
    pub chunk_packets: AtomicU64,
    pub notes: Mutex<Vec<String>>,
}

pub static SHARED: LazyLock<Shared> = LazyLock::new(|| Shared {
    online: Mutex::new(HashSet::new()),
    logins: AtomicU64::new(0),
    disconnects: AtomicU64::new(0),
    chunk_packets: AtomicU64::new(0),
    notes: Mutex::new(Vec::new()),
});

impl Shared {
    pub fn on_login(&self, name: &str) {
        self.logins.fetch_add(1, Relaxed);
        self.online.lock().unwrap().insert(name.to_owned());
    }
    pub fn on_disconnect(&self, name: &str) {
        self.disconnects.fetch_add(1, Relaxed);
        self.online.lock().unwrap().remove(name);
    }
    pub fn on_chunk(&self) {
        self.chunk_packets.fetch_add(1, Relaxed);
    }
    fn online(&self) -> usize {
        self.online.lock().unwrap().len()
    }
}

#[derive(Clone, Debug)]
pub struct Opts {
    pub build: String,
    pub mc: String,
    pub n: usize,
    pub rep: u32,
    pub server: SocketAddr,
    pub rcon: SocketAddr,
    pub rcon_password: String,
    pub out: String,
    pub settle: u64,
    pub idle: u64,
    pub move_steps: u64,
    pub move_every: u64,
    pub after_move: u64,
    pub reconnects: u64,
    pub spots: u64,
    pub spot_spacing: i64,
    pub spot_x0: i64,
    pub tp_y: i64,
    pub join_delay_ms: u64,
    pub reconnect_delay_ms: u64,
    pub join_timeout: u64,
    /// After the scenario, keep the bots running this long (seconds),
    /// sampling once a second; used while an outside client attaches.
    pub hold: u64,
    /// With the `proxy` feature: the allow file of the attach listeners
    /// (one UUID per line) and the first listener's port (bot i gets +i).
    pub attach_allow: Option<String>,
    pub attach_port: u16,
}

fn parse_args() -> Opts {
    let mut m: BTreeMap<String, String> = BTreeMap::new();
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let Some(k) = k.strip_prefix("--") else {
            panic!("unexpected argument {k}");
        };
        let v = it.next().unwrap_or_else(|| panic!("--{k} needs a value"));
        m.insert(k.to_owned(), v);
    }
    let s = |k: &str, d: &str| m.get(k).cloned().unwrap_or_else(|| d.to_owned());
    let u = |k: &str, d: u64| m.get(k).map(|v| v.parse().unwrap()).unwrap_or(d);
    Opts {
        build: s("build", "unknown"),
        mc: s("mc", "unknown"),
        n: u("n", 20) as usize,
        rep: u("rep", 1) as u32,
        server: s("server", "127.0.0.1:25565").parse().expect("--server"),
        rcon: s("rcon", "127.0.0.1:25575").parse().expect("--rcon"),
        rcon_password: s("rcon-password", "bench"),
        out: s("out", "result.json"),
        settle: u("settle", 15),
        idle: u("idle", 60),
        move_steps: u("move-steps", 24),
        move_every: u("move-every", 5),
        after_move: u("after-move", 30),
        reconnects: u("reconnects", 100),
        spots: u("spots", 40),
        spot_spacing: u("spot-spacing", 512) as i64,
        spot_x0: u("spot-x0", 2048) as i64,
        tp_y: u("tp-y", 180) as i64,
        join_delay_ms: u("join-delay-ms", 200),
        reconnect_delay_ms: u("reconnect-delay-ms", 1000),
        join_timeout: u("join-timeout", 180),
        hold: u("hold", 0),
        attach_allow: m.get("attach-allow").cloned(),
        attach_port: u("attach-port", 25600) as u16,
    }
}

/// The block position of spot `s` (also used by the world pre-generation).
pub fn spot(o: &Opts, s: u64) -> (i64, i64) {
    (o.spot_x0 + s as i64 * o.spot_spacing + 8, 8)
}

/// The options, for the adapter (set once in `main`).
pub static OPTS: std::sync::OnceLock<Opts> = std::sync::OnceLock::new();

pub fn bot_names(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("bench{i:02}")).collect()
}

#[derive(Clone, Copy)]
struct Sample {
    t: f64,
    live: i64,
    rss: u64,
    cpu: f64,
    online: usize,
    chunk_packets: u64,
}

fn sample(t0: Instant) -> Sample {
    Sample {
        t: t0.elapsed().as_secs_f64(),
        live: alloc::live(),
        rss: procstat::rss().0,
        cpu: procstat::cpu_seconds(),
        online: SHARED.online(),
        chunk_packets: SHARED.chunk_packets.load(Relaxed),
    }
}

fn sample_json(s: &Sample, phase: &str) -> Value {
    json!({"t": s.t, "phase": phase, "live": s.live, "rss": s.rss, "cpu": s.cpu,
           "online": s.online, "chunk_packets": s.chunk_packets})
}

struct Run {
    o: Opts,
    t0: Instant,
    doc: Value,
    samples: Vec<Value>,
}

impl Run {
    fn note(&mut self, msg: String) {
        eprintln!("[bench] {msg}");
        self.doc["failures"].as_array_mut().unwrap().push(json!(msg));
    }

    fn save(&mut self) {
        self.doc["samples"] = json!(self.samples);
        self.doc["library_notes"] = json!(*SHARED.notes.lock().unwrap());
        self.doc["totals"] = json!({
            "logins": SHARED.logins.load(Relaxed),
            "disconnects": SHARED.disconnects.load(Relaxed),
            "chunk_packets": SHARED.chunk_packets.load(Relaxed),
            "allocations": alloc::allocs(),
            "wall_seconds": self.t0.elapsed().as_secs_f64(),
            "rss_peak": procstat::rss().1,
        });
        let tmp = format!("{}.tmp", self.o.out);
        std::fs::write(&tmp, serde_json::to_vec_pretty(&self.doc).unwrap()).unwrap();
        std::fs::rename(&tmp, &self.o.out).unwrap();
    }

    /// Sample once a second for `secs`, calling `each` before every sample.
    fn sample_for(&mut self, phase: &str, secs: u64) -> Vec<Sample> {
        let mut out = Vec::new();
        let start = Instant::now();
        for i in 1..=secs {
            let next = start + Duration::from_secs(i);
            thread::sleep(next.saturating_duration_since(Instant::now()));
            let s = sample(self.t0);
            self.samples.push(sample_json(&s, phase));
            out.push(s);
        }
        out
    }
}

/// Players the server lists as online (`list` over RCON), the bench's
/// signal that a bot is in the game; library events differ between builds.
fn players_online(rcon: &mut rcon::Rcon) -> Option<usize> {
    let r = rcon.cmd("list").ok()?;
    r.split_whitespace()
        .skip_while(|w| *w != "are")
        .nth(1)
        .and_then(|w| w.parse().ok())
}

/// Wait until the server lists exactly `want` players.
fn wait_players(rcon: &mut rcon::Rcon, want: usize, cap: Duration) -> (bool, usize) {
    let end = Instant::now() + cap;
    let mut last = 0;
    while Instant::now() < end {
        if let Some(n) = players_online(rcon) {
            last = n;
            if n == want {
                return (true, n);
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    (false, last)
}

fn summarize(name: &str, first: &Sample, s: &[Sample], n: usize) -> Value {
    let last = s.last().unwrap_or(first);
    let wall = last.t - first.t;
    let mean = |f: &dyn Fn(&Sample) -> f64| s.iter().map(f).sum::<f64>() / s.len().max(1) as f64;
    let max = |f: &dyn Fn(&Sample) -> f64| s.iter().map(f).fold(f64::MIN, f64::max);
    let cpu = last.cpu - first.cpu;
    json!({
        "phase": name,
        "seconds": wall,
        "live_end": last.live, "live_mean": mean(&|x| x.live as f64), "live_max": max(&|x| x.live as f64),
        "rss_end": last.rss, "rss_mean": mean(&|x| x.rss as f64), "rss_max": max(&|x| x.rss as f64),
        "cpu_seconds": cpu,
        "cpu_cores": if wall > 0.0 { cpu / wall } else { 0.0 },
        "cpu_ms_per_bot_per_s": if wall > 0.0 { cpu / wall / n as f64 * 1000.0 } else { 0.0 },
        "chunk_packets": last.chunk_packets - first.chunk_packets,
        "online_min": s.iter().map(|x| x.online).min().unwrap_or(0),
        "threads": procstat::threads(),
        "world_chunks": adapter::chunk_stats().map(|(alive, entries)| json!({"alive": alive, "map_entries": entries})),
    })
}

/// Least squares slope of y over x.
fn slope(xs: &[f64], ys: &[f64]) -> f64 {
    let n = xs.len() as f64;
    if n < 2.0 {
        return 0.0;
    }
    let mx = xs.iter().sum::<f64>() / n;
    let my = ys.iter().sum::<f64>() / n;
    let num: f64 = xs.iter().zip(ys).map(|(x, y)| (x - mx) * (y - my)).sum();
    let den: f64 = xs.iter().map(|x| (x - mx).powi(2)).sum();
    if den == 0.0 {
        0.0
    } else {
        num / den
    }
}

fn drive(o: Opts, t0: Instant, base: Sample) {
    let mut run = Run {
        o: o.clone(),
        t0,
        doc: json!({
            "build": o.build, "mc": o.mc, "n": o.n, "rep": o.rep,
            "api": adapter::API,
            "attach_listener": cfg!(feature = "proxy"),
            "started_unix": SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs(),
            "config": {
                "settle": o.settle, "idle": o.idle, "move_steps": o.move_steps,
                "move_every": o.move_every, "after_move": o.after_move,
                "reconnects": o.reconnects, "spots": o.spots, "spot_spacing": o.spot_spacing,
                "spot_x0": o.spot_x0, "tp_y": o.tp_y, "join_delay_ms": o.join_delay_ms,
                "reconnect_delay_ms": o.reconnect_delay_ms,
            },
            "base": {"live": base.live, "rss": base.rss},
            "phases": {},
            "failures": [],
            "complete": false,
        }),
        samples: vec![sample_json(&base, "base")],
    };
    run.save();

    let mut rcon = match rcon::Rcon::connect(o.rcon, &o.rcon_password) {
        Ok(r) => r,
        Err(e) => {
            run.note(format!("rcon connect failed: {e}"));
            run.save();
            std::process::exit(3);
        }
    };

    // join
    let (joined, n) = wait_players(&mut rcon, o.n, Duration::from_secs(o.join_timeout));
    let join_secs = t0.elapsed().as_secs_f64();
    run.doc["join_seconds"] = json!(join_secs);
    if !joined {
        run.note(format!("only {n} of {} bots joined within {} s", o.n, o.join_timeout));
        run.save();
        std::process::exit(4);
    }
    eprintln!("[bench] {} bots online after {join_secs:.1} s", o.n);
    run.sample_for("settle", o.settle);

    // (a) idle
    let first = sample(t0);
    let s = run.sample_for("idle", o.idle);
    run.doc["phases"]["idle"] = summarize("idle", &first, &s, o.n);
    run.save();
    eprintln!("[bench] idle done");

    // (b) moving: every `move_every` seconds the server teleports bot i to
    // spot (i + step) mod spots, so no two bots share a spot and no bot sees
    // a spot twice while steps <= spots - n
    let names = bot_names(o.n);
    let first = sample(t0);
    let mut all = Vec::new();
    alloc::reset_peak();
    let mut tp_errors = 0;
    for step in 0..o.move_steps {
        for (i, name) in names.iter().enumerate() {
            let (x, z) = spot(&o, (i as u64 + step) % o.spots);
            if rcon.cmd(&format!("tp {name} {x} {} {z}", o.tp_y)).is_err() {
                tp_errors += 1;
            }
        }
        all.extend(run.sample_for("move", o.move_every));
    }
    run.doc["phases"]["move"] = summarize("move", &first, &all, o.n);
    run.doc["phases"]["move"]["live_peak_exact"] = json!(alloc::peak());
    run.doc["phases"]["move"]["tp_errors"] = json!(tp_errors);
    run.save();
    eprintln!("[bench] move done");

    let first = sample(t0);
    let s = run.sample_for("after_move", o.after_move);
    run.doc["phases"]["after_move"] = summarize("after_move", &first, &s, o.n);
    run.save();

    // (c) reconnect loop: the server kicks every bot; each build rejoins the
    // way its API documents (see the adapters)
    if o.reconnects > 0 {
        let mut cycles = Vec::new();
        let mut rejoin = Vec::new();
        let first = sample(t0);
        let mut failed = None;
        let disconnects_before = SHARED.disconnects.load(Relaxed);
        let logins_before = SHARED.logins.load(Relaxed);
        for c in 1..=o.reconnects {
            // a bot is back when its new connection gets the game's login
            // packet; count those rather than waiting for disconnect events,
            // which not every build delivers for every kicked bot
            let kicked = Instant::now();
            let _ = rcon.cmd("kick @a bench reconnect");
            // the kick is done when the command returns; make sure the list
            // shows it before waiting for everyone to be back
            let _ = wait_players(&mut rcon, 0, Duration::from_secs(5));
            let (ok, back) = wait_players(&mut rcon, o.n, Duration::from_secs(120));
            if !ok {
                failed = Some(format!("cycle {c}: only {back} of {} bots back on the server within 120 s", o.n));
                break;
            }
            // from the kick command to the server listing everyone again
            rejoin.push(kicked.elapsed().as_secs_f64());
            thread::sleep(Duration::from_secs(2));
            let s = sample(t0);
            run.samples.push(sample_json(&s, "reconnect"));
            cycles.push(s);
            if c % 10 == 0 {
                eprintln!("[bench] reconnect cycle {c}");
                run.save();
            }
        }
        if let Some(f) = failed {
            run.note(f);
        }
        let xs: Vec<f64> = (1..=cycles.len()).map(|c| c as f64).collect();
        let live: Vec<f64> = cycles.iter().map(|s| s.live as f64).collect();
        let rss: Vec<f64> = cycles.iter().map(|s| s.rss as f64).collect();
        // skip the first 10 cycles for the steady-state slope (caches warm up)
        let k = 10.min(cycles.len());
        let mut r = summarize("reconnect", &first, &cycles, o.n);
        r["cycles_done"] = json!(cycles.len());
        // Event::Disconnect seen by the handler, out of cycles * n kicks
        r["disconnect_events"] = json!(SHARED.disconnects.load(Relaxed) - disconnects_before);
        r["kicks"] = json!(cycles.len() * o.n);
        // login packets the handler saw for the rejoins
        r["login_events"] = json!(SHARED.logins.load(Relaxed) - logins_before);
        r["live_slope_per_cycle"] = json!(slope(&xs, &live));
        r["live_slope_per_cycle_after_10"] = json!(slope(&xs[k..], &live[k..]));
        r["rss_slope_per_cycle"] = json!(slope(&xs, &rss));
        r["live_slope_per_bot_reconnect"] = json!(slope(&xs[k..], &live[k..]) / o.n as f64);
        r["rejoin_seconds"] = json!(rejoin);
        r["cycle_live"] = json!(live);
        r["cycle_rss"] = json!(rss);
        r["seconds_per_cycle"] = json!(if cycles.is_empty() { 0.0 } else { (cycles.last().unwrap().t - first.t) / cycles.len() as f64 });
        run.doc["phases"]["reconnect"] = r;
    }

    run.doc["complete"] = json!(true);
    run.save();
    if o.hold > 0 {
        eprintln!("[bench] holding for {} s", o.hold);
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(o.hold) {
            run.sample_for("hold", 1);
            #[cfg(feature = "proxy")]
            {
                run.doc["proxy"] = proxy::report();
            }
            if run.samples.len() % 5 == 0 {
                run.save();
            }
        }
    }
    #[cfg(feature = "proxy")]
    {
        run.doc["proxy"] = proxy::report();
    }
    run.save();
    eprintln!("[bench] done, wrote {}", o.out);
    std::process::exit(0);
}

fn main() {
    let o = parse_args();
    OPTS.set(o.clone()).unwrap();
    let t0 = Instant::now();
    let base = sample(t0);
    let names = bot_names(o.n);
    {
        let o = o.clone();
        thread::Builder::new()
            .name("bench-driver".into())
            .spawn(move || drive(o, t0, base))
            .unwrap();
    }
    adapter::run(
        names,
        o.server,
        Duration::from_millis(o.join_delay_ms),
        Duration::from_millis(o.reconnect_delay_ms),
    );
}
