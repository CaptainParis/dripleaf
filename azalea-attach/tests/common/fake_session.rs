//! A fake session server on loopback for the online login tests: `join`
//! (what a client posts before it answers the encryption request) and
//! `hasJoined` (what the listener asks), with faults on demand. Plain
//! HTTP/1.1, one thread per connection, `Connection: close`.

use std::{
    collections::{HashMap, VecDeque},
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    time::Duration,
};

use uuid::Uuid;

pub const JOIN: &str = "/session/minecraft/join";
pub const HAS_JOINED: &str = "/session/minecraft/hasJoined";

#[derive(Clone, Debug)]
pub struct FakeProfile {
    pub name: String,
    /// Dashed form.
    pub uuid: String,
    /// Undashed form (what `selectedProfile` carries).
    pub id: String,
    pub access_token: String,
}

#[derive(Clone, Debug)]
pub enum Fault {
    Status(u16),
    /// Hold the request this long, then answer 503.
    Hang(Duration),
}

impl Fault {
    pub fn unavailable() -> Self {
        Self::Status(503)
    }
}

#[derive(Default)]
struct State {
    /// Name to the server hash it joined with.
    joined: HashMap<String, String>,
    faults: HashMap<String, VecDeque<Fault>>,
    counts: HashMap<String, usize>,
}

pub struct FakeSession {
    addr: std::net::SocketAddr,
    profiles: Vec<FakeProfile>,
    state: Arc<Mutex<State>>,
}

impl FakeSession {
    pub fn start(names: &[&str]) -> std::io::Result<Self> {
        let l = TcpListener::bind("127.0.0.1:0")?;
        let addr = l.local_addr()?;
        let profiles: Vec<FakeProfile> = names
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let u = Uuid::from_u128(0x5e55_0000_0000_4000_8000_0000_0000_0000 + i as u128);
                FakeProfile {
                    name: (*n).into(),
                    uuid: u.hyphenated().to_string(),
                    id: u.simple().to_string(),
                    access_token: format!("token-{i}"),
                }
            })
            .collect();
        let state = Arc::new(Mutex::new(State::default()));
        let (st, ps) = (state.clone(), profiles.clone());
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(s) = s else { continue };
                let (st, ps) = (st.clone(), ps.clone());
                std::thread::spawn(move || {
                    let _ = serve(s, &st, &ps);
                });
            }
        });
        Ok(Self {
            addr,
            profiles,
            state,
        })
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn profile(&self, name: &str) -> &FakeProfile {
        self.profiles
            .iter()
            .find(|p| p.name == name)
            .expect("no such profile")
    }

    pub fn push_fault(&self, path: &str, fault: Fault) {
        self.state
            .lock()
            .unwrap()
            .faults
            .entry(path.into())
            .or_default()
            .push_back(fault);
    }

    pub fn clear_faults(&self) {
        self.state.lock().unwrap().faults.clear();
    }

    /// Requests to `path` so far.
    pub fn count(&self, path: &str) -> usize {
        self.state
            .lock()
            .unwrap()
            .counts
            .get(path)
            .copied()
            .unwrap_or(0)
    }
}

fn respond(s: &mut TcpStream, status: u16, body: &str) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Error",
    };
    write!(
        s,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    s.flush()
}

fn serve(mut s: TcpStream, state: &Mutex<State>, profiles: &[FakeProfile]) -> std::io::Result<()> {
    let mut r = BufReader::new(s.try_clone()?);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let target = line.split_whitespace().nth(1).unwrap_or("").to_owned();
    let mut len = 0usize;
    loop {
        let mut h = String::new();
        r.read_line(&mut h)?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            len = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let fault = {
        let mut st = state.lock().unwrap();
        *st.counts.entry(path.into()).or_default() += 1;
        st.faults.get_mut(path).and_then(VecDeque::pop_front)
    };
    match fault {
        Some(Fault::Status(code)) => return respond(&mut s, code, ""),
        Some(Fault::Hang(d)) => {
            std::thread::sleep(d);
            return respond(&mut s, 503, "");
        }
        None => {}
    }
    match path {
        JOIN => {
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
            let token = v["accessToken"].as_str().unwrap_or("");
            let selected = v["selectedProfile"].as_str().unwrap_or("").replace('-', "");
            let Some(p) = profiles
                .iter()
                .find(|p| p.access_token == token && p.id == selected)
            else {
                return respond(&mut s, 403, "{}");
            };
            let hash = v["serverId"].as_str().unwrap_or("").to_owned();
            state.lock().unwrap().joined.insert(p.name.clone(), hash);
            respond(&mut s, 204, "")
        }
        HAS_JOINED => {
            let mut name = "";
            let mut hash = "";
            for kv in query.split('&') {
                match kv.split_once('=') {
                    Some(("username", v)) => name = v,
                    Some(("serverId", v)) => hash = v,
                    _ => {}
                }
            }
            let ok = state
                .lock()
                .unwrap()
                .joined
                .get(name)
                .is_some_and(|h| h == hash);
            match profiles.iter().find(|p| p.name == name) {
                Some(p) if ok => {
                    let body = serde_json::json!({"id": p.id, "name": p.name, "properties": []});
                    respond(&mut s, 200, &body.to_string())
                }
                _ => respond(&mut s, 204, ""),
            }
        }
        _ => respond(&mut s, 404, ""),
    }
}
