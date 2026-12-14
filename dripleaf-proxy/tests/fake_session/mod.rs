//! A small fake of Mojang's session server for the acceptor tests.
//!
//! Plain HTTP/1.1 on `127.0.0.1` on a random port, one thread per connection,
//! `Connection: close`. It serves the two endpoints an online login needs:
//!
//! - `POST /session/minecraft/join`: the client side. A known access token for
//!   the selected profile records `(name, serverId)` and answers 204.
//! - `GET /session/minecraft/hasJoined`: the server side. 200 with the profile
//!   when that `(username, serverId)` was joined, else 204.
//!
//! Faults are queued per path and answer the next request instead of the
//! normal route. Every request is logged by path, so tests can count calls.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use serde_json::{Value, json};

const IO_CAP: Duration = Duration::from_secs(5);
const MAX_BODY: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct FakeProfile {
    pub name: String,
    /// Hyphenated.
    pub uuid: String,
    /// Without hyphens (`selectedProfile`).
    pub id: String,
    pub access_token: String,
}

/// A queued answer for one path instead of the normal one.
#[derive(Debug, Clone)]
pub enum Fault {
    /// Answer with this status and JSON body.
    Status { status: u16, body: Value },
    /// Accept the request, answer nothing for this long, then close.
    Hang(Duration),
}

impl Fault {
    pub fn unavailable() -> Self {
        Fault::Status {
            status: 503,
            body: json!({"error": "service_unavailable"}),
        }
    }
}

struct State {
    profiles: Vec<FakeProfile>,
    faults: Mutex<HashMap<String, VecDeque<Fault>>>,
    joined: Mutex<HashSet<(String, String)>>,
    log: Mutex<Vec<String>>,
}

pub struct FakeMojang {
    addr: SocketAddr,
    state: Arc<State>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl FakeMojang {
    /// Starts the fake with one profile per name (random UUID and access
    /// token).
    pub fn start(names: &[&str]) -> std::io::Result<Self> {
        let profiles = names
            .iter()
            .map(|n| {
                let mut b: [u8; 16] = rand::random();
                b[6] = (b[6] & 0x0f) | 0x40;
                b[8] = (b[8] & 0x3f) | 0x80;
                let id: String = b.iter().map(|x| format!("{x:02x}")).collect();
                let uuid = format!(
                    "{}-{}-{}-{}-{}",
                    &id[0..8],
                    &id[8..12],
                    &id[12..16],
                    &id[16..20],
                    &id[20..32]
                );
                FakeProfile {
                    name: n.to_string(),
                    uuid,
                    id,
                    access_token: format!("fake-token-{:032x}", rand::random::<u128>()),
                }
            })
            .collect();
        let state = Arc::new(State {
            profiles,
            faults: Mutex::default(),
            joined: Mutex::default(),
            log: Mutex::default(),
        });
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let (s, st) = (state.clone(), stop.clone());
        let thread = thread::Builder::new()
            .name("fake-session".into())
            .spawn(move || {
                while !st.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((conn, _)) => {
                            let s = s.clone();
                            thread::spawn(move || {
                                let _ = serve(conn, &s);
                            });
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(20));
                        }
                        Err(_) => thread::sleep(Duration::from_millis(100)),
                    }
                }
            })?;
        Ok(Self {
            addr,
            state,
            stop,
            thread: Some(thread),
        })
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn profile(&self, name: &str) -> &FakeProfile {
        self.state
            .profiles
            .iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("no fake profile {name}"))
    }

    /// Queue a fault for the next request to `path` (FIFO per path).
    pub fn push_fault(&self, path: &str, fault: Fault) {
        lock(&self.state.faults)
            .entry(path.to_owned())
            .or_default()
            .push_back(fault);
    }

    pub fn clear_faults(&self) {
        lock(&self.state.faults).clear();
    }

    /// Requests to `path` so far.
    pub fn count(&self, path: &str) -> usize {
        lock(&self.state.log).iter().filter(|p| *p == path).count()
    }
}

impl Drop for FakeMojang {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Request {
    method: String,
    path: String,
    query: String,
    body: Vec<u8>,
}

impl Request {
    fn query_param(&self, name: &str) -> Option<String> {
        self.query.split('&').find_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            (k == name).then(|| percent_decode(v))
        })
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => match u8::from_str_radix(&s[i + 1..i + 3], 16) {
                Ok(v) => {
                    out.push(v);
                    i += 3;
                    continue;
                }
                Err(_) => out.push(b'%'),
            },
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn read_request(conn: &TcpStream) -> std::io::Result<Request> {
    let mut r = BufReader::new(conn);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_owned();
    let target = parts.next().unwrap_or("").to_owned();
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_owned(), q.to_owned()),
        None => (target, String::new()),
    };
    let mut len = 0;
    for _ in 0..100 {
        let mut h = String::new();
        if r.read_line(&mut h)? == 0 || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            len = v.trim().parse::<usize>().unwrap_or(0).min(MAX_BODY);
        }
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    Ok(Request {
        method,
        path,
        query,
        body,
    })
}

fn serve(mut conn: TcpStream, s: &State) -> std::io::Result<()> {
    conn.set_nonblocking(false)?;
    conn.set_read_timeout(Some(IO_CAP))?;
    conn.set_write_timeout(Some(IO_CAP))?;
    let req = read_request(&conn)?;
    lock(&s.log).push(req.path.clone());
    let fault = lock(&s.faults)
        .get_mut(&req.path)
        .and_then(|q| q.pop_front());
    let (status, body) = match fault {
        Some(Fault::Hang(d)) => {
            thread::sleep(d);
            return Ok(());
        }
        Some(Fault::Status { status, body }) => (status, Some(body)),
        None => route(&req, s),
    };
    let body = body.map(|v| v.to_string()).unwrap_or_default();
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    conn.write_all(head.as_bytes())?;
    conn.write_all(body.as_bytes())?;
    conn.flush()
}

fn route(req: &Request, s: &State) -> (u16, Option<Value>) {
    let profile_json = |p: &FakeProfile| json!({"id": p.id, "name": p.name, "properties": []});
    match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/session/minecraft/join") => {
            let Ok(v) = serde_json::from_slice::<Value>(&req.body) else {
                return (400, None);
            };
            let token = v["accessToken"].as_str().unwrap_or("");
            let selected = v["selectedProfile"].as_str().unwrap_or("");
            let server_id = v["serverId"].as_str().unwrap_or("");
            match s.profiles.iter().find(|p| p.access_token == token) {
                Some(p) if p.id == selected.replace('-', "") => {
                    lock(&s.joined).insert((p.name.clone(), server_id.to_owned()));
                    (204, None)
                }
                _ => (403, Some(json!({"error": "ForbiddenOperationException"}))),
            }
        }
        ("GET", "/session/minecraft/hasJoined") => {
            let name = req.query_param("username").unwrap_or_default();
            let server_id = req.query_param("serverId").unwrap_or_default();
            let joined = lock(&s.joined).contains(&(name.clone(), server_id));
            match s
                .profiles
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(&name))
            {
                Some(p) if joined => (200, Some(profile_json(p))),
                _ => (204, None),
            }
        }
        _ => (404, None),
    }
}
