//! Dripleaf's attach proxy (`azalea-attach`) on the bench's bots, built only
//! with the `proxy` feature (`builds/dripleaf-attach`).
//!
//! Every bot gets its own attach listener on `127.0.0.1:(attach_port + i)`
//! that takes offline-mode clients whose UUID is in the allow file. All bots
//! share one swarm, as without the proxy.

use std::{
    sync::{Mutex, OnceLock},
    time::Instant,
};

use azalea::{
    app::{App, Update},
    ecs::prelude::MessageReader,
};
use azalea_attach::{AttachEvent, AttachHandle, AttachPlugin, ClientAuth};
use serde_json::{json, Value};
use uuid::Uuid;

struct State {
    handles: Vec<(String, AttachHandle)>,
    events: Mutex<Vec<Value>>,
    start: Instant,
}

static STATE: OnceLock<State> = OnceLock::new();

/// One plugin per bot, in `names` order.
pub fn setup(names: &[String]) -> Vec<AttachPlugin> {
    let o = crate::OPTS.get().expect("options");
    let path = o.attach_allow.as_ref().expect("--attach-allow is needed with the proxy build");
    let allow: Vec<Uuid> = std::fs::read_to_string(path)
        .expect("allow file")
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect();
    let plugins: Vec<AttachPlugin> = names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let addr = format!("127.0.0.1:{}", o.attach_port + i as u16).parse().unwrap();
            AttachPlugin::for_account(name, addr)
                .client_auth(ClientAuth::Offline)
                .allow(allow.iter().copied())
        })
        .collect();
    let state = State {
        handles: names.iter().cloned().zip(plugins.iter().map(AttachPlugin::handle)).collect(),
        events: Mutex::new(Vec::new()),
        start: Instant::now(),
    };
    if STATE.set(state).is_err() {
        panic!("proxy set up twice");
    }
    plugins
}

/// A plugin for the swarm app: it records the attach events.
pub fn record_events(app: &mut App) {
    app.add_systems(Update, collect);
}

fn collect(mut events: MessageReader<AttachEvent>) {
    let s = STATE.get().unwrap();
    for e in events.read() {
        let t = s.start.elapsed().as_secs_f64();
        let e = match e {
            AttachEvent::Alert { account, text } => json!({"t": t, "account": account, "alert": text}),
            AttachEvent::Attached { account, .. } | AttachEvent::Detached { account, .. } => {
                json!({"t": t, "account": account, "what": format!("{e:?}")})
            }
        };
        eprintln!("[bench] attach {e}");
        s.events.lock().unwrap().push(e);
    }
}

/// The proxy's counters per account, the bound listeners, and the events.
pub fn report() -> Value {
    let Some(s) = STATE.get() else { return Value::Null };
    let counters: serde_json::Map<String, Value> =
        s.handles.iter().map(|(n, h)| (n.clone(), json!(h.counters()))).collect();
    json!({
        "listeners": s.handles.iter().map(|(n, h)| json!({"account": n, "addr": h.local_addr().map(|a| a.to_string())})).collect::<Vec<_>>(),
        "counters": counters,
        "events": *s.events.lock().unwrap(),
    })
}
