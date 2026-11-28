//! Dripleaf's passthrough proxy (`dripleaf-proxy`) on the bench's bots, built
//! only with the `proxy` feature (`builds/dripleaf-proxy`).
//!
//! Every bot gets its own attach listener on `127.0.0.1:(attach_port + i)`
//! that takes offline-mode clients whose UUID is in the allow file. The
//! proxy keeps one plugin per app, so each bot runs in an app of its own
//! (see the adapter). A small thread does what a host process does for the
//! proxy: it collects the proxy's interventions and alerts and turns away
//! links that waited too long for their bot.

use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    thread,
    time::Duration,
};

use dripleaf_proxy::{
    acceptor::{Acceptor, Listener},
    config::{AttachConfig, ClientAuth, ProcessAttachConfig},
    plugin::ProxyPlugin,
    port::{BotStatus, Joinable, Registry},
};
use serde_json::{json, Value};

struct State {
    registry: Arc<Registry>,
    names: Vec<String>,
    bound: Vec<(String, SocketAddr)>,
    events: Mutex<Vec<Value>>,
    _acceptor: Acceptor,
}

static STATE: OnceLock<State> = OnceLock::new();

/// Start the listeners and return one plugin per bot, in `names` order.
pub fn setup(names: &[String]) -> Vec<ProxyPlugin> {
    let o = crate::OPTS.get().expect("options");
    let allow = PathBuf::from(o.attach_allow.clone().expect("--attach-allow is needed with the proxy build"));
    let process = ProcessAttachConfig::default();
    process.apply_engine_caps();
    let registry = Arc::new(Registry::new(process.max_attached, || true));
    registry
        .store()
        .set_caps(process.shared_store_bytes, process.shared_store_entries);
    let mut plugins = Vec::new();
    let mut listeners = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let addr: SocketAddr = format!("127.0.0.1:{}", o.attach_port + i as u16).parse().unwrap();
        let cfg = AttachConfig {
            bind: Some(addr),
            client_auth: ClientAuth::Offline,
            allow: Some(allow.clone()),
            ..AttachConfig::default()
        };
        plugins.push(ProxyPlugin::new(registry.port(name), cfg.clone()));
        // offline clients only, so the session server is never asked
        listeners.push(Listener::new(registry.port(name), cfg, addr, String::new()));
    }
    let acceptor = Acceptor::start(listeners).expect("attach listeners");
    for (name, addr) in &acceptor.bound {
        eprintln!("[bench] attach listener for {name} on {addr}");
    }
    let state = State {
        registry,
        names: names.to_vec(),
        bound: acceptor.bound.clone(),
        events: Mutex::new(Vec::new()),
        _acceptor: acceptor,
    };
    if STATE.set(state).is_err() {
        panic!("proxy set up twice");
    }
    thread::Builder::new()
        .name("attach-host".into())
        .spawn(host_loop)
        .unwrap();
    plugins
}

fn host_loop() {
    let s = STATE.get().unwrap();
    let t0 = std::time::Instant::now();
    loop {
        for name in &s.names {
            let Some(port) = s.registry.get(name) else { continue };
            for iv in port.take_interventions() {
                let e = json!({"t": t0.elapsed().as_secs_f64(), "account": name, "what": format!("{iv:?}")});
                eprintln!("[bench] attach {e}");
                s.events.lock().unwrap().push(e);
            }
            for a in port.take_alerts() {
                let e = json!({"t": t0.elapsed().as_secs_f64(), "account": name, "alert": a});
                eprintln!("[bench] attach {e}");
                s.events.lock().unwrap().push(e);
            }
            if let Some(link) = port.expire_waiting() {
                dripleaf_proxy::link::refuse(link, "bot still not in play after 60 s");
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// What a host tells the proxy about a bot's session: in play (a client may
/// attach) or not. The bot's app publishes its own profile.
pub fn session(name: &str, in_play: bool) {
    let Some(s) = STATE.get() else { return };
    let Some(port) = s.registry.get(name) else { return };
    port.update_status(|prev| BotStatus {
        name: name.to_owned(),
        state: if in_play { "Play" } else { "Offline" }.into(),
        joinable: if in_play { Joinable::Session } else { Joinable::No },
        next_attempt_s: None,
        profile: if in_play { prev.profile.clone() } else { None },
    });
}

/// The proxy's counters per account, the bound listeners, and what the
/// host loop saw.
pub fn report() -> Value {
    let Some(s) = STATE.get() else { return Value::Null };
    let counters: serde_json::Map<String, Value> = s
        .names
        .iter()
        .filter_map(|n| s.registry.get(n).map(|p| (n.clone(), json!(p.counters()))))
        .collect();
    json!({
        "listeners": s.bound.iter().map(|(n, a)| json!({"account": n, "addr": a.to_string()})).collect::<Vec<_>>(),
        "counters": counters,
        "events": *s.events.lock().unwrap(),
    })
}
