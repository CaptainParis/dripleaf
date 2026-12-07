//! A small HTTP/1.1 API, another way to ask for a pull (inspired by
//! ShaysBot's api_server). One request per connection, HTTP Basic auth,
//! JSON answers. Plaintext: keep it on localhost, or on a Tailscale address
//! (WireGuard encrypts it) for the `peer` login a hub uses.
//!
//! Players and peers never get coordinates: chambers are labels only.

use std::{
    collections::{HashMap, HashSet},
    net::IpAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use base64::Engine;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpListener,
    sync::{Semaphore, oneshot},
    time::timeout,
};
use uuid::Uuid;

use crate::{pull::Outcome, request::Refusal};

const MAX_HEAD: usize = 8 * 1024;
const MAX_BODY: usize = 1024;
const MAX_CONNECTIONS: usize = 16;

/// What the API needs from the bot.
pub trait Backend: Send + Sync {
    /// A name from the tab list, for logging in by name.
    fn uuid_of(&self, name: &str) -> Option<Uuid>;
    fn status(&self, player: Uuid) -> Value;
    /// The player's own chambers: labels, no coordinates.
    fn chambers(&self, player: Uuid) -> Value;
    /// The bot's name, server and state, for a hub.
    fn info(&self) -> Value;
    /// The whole bot, for the `admin` login.
    fn admin_status(&self) -> Value;
    /// Every chamber, for the `admin` login.
    fn all_chambers(&self) -> Value;
    /// Queue a pull exactly like a whisper would. Returns how many jobs run
    /// before (and including) this one, and where its outcome arrives.
    /// `arm`: the player may be offline (`name` is theirs then); the bot
    /// waits at the chamber and pulls on the first tick they're back.
    fn pull(
        &self,
        player: Uuid,
        name: Option<String>,
        label: Option<String>,
        arm: bool,
    ) -> Result<(usize, oneshot::Receiver<Outcome>), Refusal>;
    /// Detach the client attached to the bot. `None` if attach is off,
    /// else whether a client was attached.
    fn detach(&self) -> Option<bool>;
    /// Chat lines the bot saw after line number `after` (admin console).
    fn chat_log(&self, after: u64) -> Value;
    /// Say something in chat as the bot (a `/command` too). Err: why not.
    fn send_chat(&self, text: &str) -> Result<(), &'static str>;
}

/// The admin console's text: 1 to 256 characters, no control characters.
fn chat_text(body: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(body).ok()?.trim();
    (!text.is_empty() && text.chars().count() <= 256 && !text.chars().any(char::is_control))
        .then_some(text)
}

pub struct Auth {
    /// Player UUID -> API password.
    pub users: HashMap<Uuid, String>,
    /// Password of the `admin` login; empty turns it off.
    pub admin_password: String,
    /// Password of the `peer` login (a hub acting for players); empty
    /// turns it off.
    pub peer_password: String,
    pub whitelist: HashSet<Uuid>,
    pub lockout: Mutex<Lockout>,
}

const MAX_FAILURES: u32 = 5;
const LOCKOUT: Duration = Duration::from_secs(30);
const MAX_TRACKED_IPS: usize = 1024;

/// Failed logins per remote IP: after [`MAX_FAILURES`] in a row the IP gets
/// 429 for [`LOCKOUT`] without its credentials being looked at.
#[derive(Default)]
pub struct Lockout {
    ips: HashMap<IpAddr, Failures>,
}

struct Failures {
    count: u32,
    locked_until: Option<Instant>,
    last: Instant,
}

impl Lockout {
    pub fn locked(&self, ip: IpAddr, now: Instant) -> bool {
        self.ips
            .get(&ip)
            .and_then(|f| f.locked_until)
            .is_some_and(|until| now < until)
    }

    /// A success doesn't clear the count (one valid login would otherwise
    /// let an IP guess another account's password forever); failures more
    /// than [`LOCKOUT`] apart start a new count.
    pub fn record(&mut self, ip: IpAddr, ok: bool, now: Instant) {
        if ok {
            return;
        }
        if !self.ips.contains_key(&ip) && self.ips.len() >= MAX_TRACKED_IPS {
            let oldest = self
                .ips
                .iter()
                .min_by_key(|(_, f)| f.last)
                .map(|(ip, _)| *ip);
            oldest.map(|ip| self.ips.remove(&ip));
        }
        let f = self.ips.entry(ip).or_insert(Failures {
            count: 0,
            locked_until: None,
            last: now,
        });
        let stale = f.count > 0 && now.duration_since(f.last) >= LOCKOUT;
        if stale || f.locked_until.is_some_and(|until| now >= until) {
            // the lockout is over, or the last failure is old: count again
            f.count = 0;
            f.locked_until = None;
        }
        f.count += 1;
        f.last = now;
        if f.count >= MAX_FAILURES {
            f.locked_until = Some(now + LOCKOUT);
        }
    }
}

pub struct Timeouts {
    /// For reading the request.
    pub read: Duration,
    /// How long one job may take; a pull waits this per job in line.
    pub per_job: Duration,
}

/// Compare without stopping at the first difference.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Who is asking: a player, the admin (the management TUI), or a peer (a
/// hub that checked the player itself and names them in the query).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Login {
    Player(Uuid),
    Admin,
    Peer,
}

/// Which logins a listener takes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Listener {
    /// Players and the admin (localhost).
    Local,
    /// The peer login only (the Tailscale address).
    Peer,
}

/// The authenticated player or admin, or 401 (no, malformed or wrong
/// credentials) or 403 (right password, not on the whitelist). With an
/// admin password set, the user name `admin` is always the admin (a player
/// called admin logs in with their UUID).
pub fn authenticate(
    header: Option<&str>,
    auth: &Auth,
    uuid_of: impl Fn(&str) -> Option<Uuid>,
) -> Result<Login, u16> {
    let encoded = header
        .and_then(|h| h.strip_prefix("Basic "))
        .ok_or(401u16)?;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .map_err(|_| 401u16)?;
    let decoded = String::from_utf8(decoded).map_err(|_| 401u16)?;
    let (user, password) = decoded.split_once(':').ok_or(401u16)?;
    if user == "admin" && !auth.admin_password.is_empty() {
        return if same(auth.admin_password.as_bytes(), password.as_bytes()) {
            Ok(Login::Admin)
        } else {
            Err(401)
        };
    }
    if user == "peer" && !auth.peer_password.is_empty() {
        return if same(auth.peer_password.as_bytes(), password.as_bytes()) {
            Ok(Login::Peer)
        } else {
            Err(401)
        };
    }
    let player = user.parse().ok().or_else(|| uuid_of(user)).ok_or(401u16)?;
    let expected = auth.users.get(&player).ok_or(401u16)?;
    if !same(expected.as_bytes(), password.as_bytes()) {
        return Err(401);
    }
    if !crate::request::whitelisted(&auth.whitelist, player) {
        return Err(403);
    }
    Ok(Login::Player(player))
}

#[derive(Debug, PartialEq)]
pub struct Request {
    pub method: String,
    pub target: String,
    pub authorization: Option<String>,
    pub body: Vec<u8>,
}

/// Read one request, head capped at [`MAX_HEAD`] and body at [`MAX_BODY`]
/// Errors are HTTP status codes.
pub async fn read_request<R: AsyncBufRead + Unpin>(r: &mut R) -> Result<Request, u16> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") && !head.ends_with(b"\n\n") {
        let room = (MAX_HEAD + 1 - head.len()) as u64;
        let n = (&mut *r).take(room).read_until(b'\n', &mut head).await;
        match n {
            Ok(0) | Err(_) => return Err(400),
            Ok(_) if head.len() > MAX_HEAD => return Err(431),
            Ok(_) => {}
        }
    }
    let head = std::str::from_utf8(&head).map_err(|_| 400u16)?;
    let mut lines = head.lines();
    let mut start = lines.next().unwrap_or_default().split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (start.next(), start.next(), start.next(), start.next())
    else {
        return Err(400);
    };
    if !version.starts_with("HTTP/1.") {
        return Err(400);
    }
    let (mut authorization, mut length) = (None, 0usize);
    for line in lines.take_while(|l| !l.is_empty()) {
        let (name, value) = line.split_once(':').ok_or(400u16)?;
        match name.trim().to_ascii_lowercase().as_str() {
            "authorization" => authorization = Some(value.trim().to_owned()),
            "content-length" => length = value.trim().parse().map_err(|_| 400u16)?,
            "transfer-encoding" => return Err(501),
            _ => {}
        }
    }
    if length > MAX_BODY {
        return Err(413);
    }
    let mut body = vec![0; length];
    r.read_exact(&mut body).await.map_err(|_| 400u16)?;
    Ok(Request {
        method: method.to_owned(),
        target: target.to_owned(),
        authorization,
        body,
    })
}

/// Answer an authenticated or unauthenticated request: status and JSON body.
/// The value of `key` in a query string.
fn param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query
        .split('&')
        .find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
}

fn valid_label(l: &str) -> bool {
    (1..=32).contains(&l.len()) && l.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

fn valid_name(n: &str) -> bool {
    (1..=16).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub async fn route(
    req: &Request,
    peer: Option<IpAddr>,
    auth: &Auth,
    backend: &dyn Backend,
    t: &Timeouts,
    listener: Listener,
) -> (u16, String) {
    let now = Instant::now();
    if peer.is_some_and(|ip| auth.lockout.lock().locked(ip, now)) {
        return (429, String::new());
    }
    let result = authenticate(req.authorization.as_deref(), auth, |n| backend.uuid_of(n));
    if let Some(ip) = peer {
        // 403 means the password was right
        let ok = !matches!(result, Err(401));
        auth.lockout.lock().record(ip, ok, now);
    }
    let login = match result {
        Ok(login) => login,
        Err(status) => return (status, String::new()),
    };
    // the peer login works on the peer listener only, and nothing else does
    if (login == Login::Peer) != (listener == Listener::Peer) {
        return (403, String::new());
    }
    let (path, query) = req.target.split_once('?').unwrap_or((&req.target, ""));
    let player = match (login, req.method.as_str(), path) {
        (Login::Player(player), ..) => player,
        (Login::Peer, "GET", "/info") => return (200, backend.info().to_string()),
        (Login::Peer, ..) => {
            let Some(player) = param(query, "player").and_then(|p| p.parse::<Uuid>().ok()) else {
                return (400, failed("player=UUID"));
            };
            if !crate::request::whitelisted(&auth.whitelist, player) {
                return (403, failed("not on the whitelist"));
            }
            player
        }
        (Login::Admin, "GET", "/status") => return (200, backend.admin_status().to_string()),
        (Login::Admin, "GET", "/chambers") => return (200, backend.all_chambers().to_string()),
        // the admin has no pearls; detach is handled below
        (Login::Admin, "POST", "/pull" | "/arm") => {
            return (403, failed("the admin can't pull"));
        }
        (Login::Admin, "GET", "/chat") => {
            let after = query
                .split('&')
                .find_map(|kv| kv.strip_prefix("after="))
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            return (200, backend.chat_log(after).to_string());
        }
        (Login::Admin, "POST", "/chat") => {
            let Some(text) = chat_text(&req.body) else {
                return (400, failed("1 to 256 characters, one line"));
            };
            return match backend.send_chat(text) {
                Ok(()) => (200, json!({"result": "sent"}).to_string()),
                Err(why) => (409, failed(why)),
            };
        }
        (Login::Admin, ..) => Uuid::nil(),
    };
    // a peer's requests always return at once; the hub polls /status
    let peer_login = login == Login::Peer;
    match (req.method.as_str(), path) {
        ("GET", "/status") => (200, backend.status(player).to_string()),
        ("GET", "/chambers") => (200, backend.chambers(player).to_string()),
        ("POST", "/pull" | "/arm") => {
            let label = param(query, "label");
            if label.is_some_and(|l| !valid_label(l)) {
                return (400, failed("bad label"));
            }
            // only a peer names an offline player (a player logs in as themselves)
            let name = param(query, "name").filter(|_| peer_login);
            if name.is_some_and(|n| !valid_name(n)) {
                return (400, failed("bad name"));
            }
            let arm = path == "/arm";
            let wait = !peer_login && !arm && param(query, "wait") != Some("0");
            let label = label.map(str::to_owned);
            let name = name.map(str::to_owned);
            pull(backend, (player, name), label, arm, wait.then_some(t.per_job)).await
        }
        ("POST", "/detach") if !peer_login => match backend.detach() {
            Some(true) => (200, json!({"result": "detached"}).to_string()),
            Some(false) => (409, failed("nobody is attached")),
            None => (404, failed("attach is off")),
        },
        (_, "/status" | "/chambers" | "/pull" | "/arm" | "/detach") => (405, String::new()),
        _ => (404, String::new()),
    }
}

fn failed(reason: &str) -> String {
    json!({"result": "failed", "reason": reason}).to_string()
}

/// Queue a pull or arm. With `wait`, answer with its outcome; without,
/// answer 202 at once (the state is in `GET /status`).
async fn pull(
    backend: &dyn Backend,
    (player, name): (Uuid, Option<String>),
    label: Option<String>,
    arm: bool,
    wait: Option<Duration>,
) -> (u16, String) {
    let (jobs, outcome) = match backend.pull(player, name, label, arm) {
        Ok(queued) => queued,
        Err(refusal) => return (refusal.status(), failed(&refusal.to_string())),
    };
    let Some(per_job) = wait else {
        let result = if arm { "armed" } else { "queued" };
        return (202, json!({"result": result, "place": jobs}).to_string());
    };
    match timeout(per_job * jobs as u32, outcome).await {
        Ok(Ok(Outcome::Pulled)) => (200, json!({"result": "pulled"}).to_string()),
        Ok(Ok(outcome)) => (
            200,
            failed(outcome.message().trim_start_matches("failed: ")),
        ),
        Ok(Err(_)) => (500, failed("the job was dropped")),
        Err(_) => (504, failed("timed out waiting for the job")),
    }
}

/// Serve one connection: one request, one answer, then close.
pub async fn connection<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    peer: Option<IpAddr>,
    auth: &Auth,
    backend: &dyn Backend,
    t: &Timeouts,
    listener: Listener,
) -> std::io::Result<()> {
    let (r, mut w) = tokio::io::split(stream);
    let mut r = tokio::io::BufReader::new(r);
    let (status, body) = match timeout(t.read, read_request(&mut r)).await {
        Err(_) => (408, String::new()),
        Ok(Err(status)) => (status, String::new()),
        Ok(Ok(req)) => route(&req, peer, auth, backend, t, listener).await,
    };
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        _ => "",
    };
    let challenge = if status == 401 {
        "WWW-Authenticate: Basic realm=\"pearl_puller\"\r\n"
    } else {
        ""
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n{challenge}\r\n",
        body.len()
    );
    w.write_all(head.as_bytes()).await?;
    w.write_all(body.as_bytes()).await?;
    w.shutdown().await
}

/// Accept connections forever, at most [`MAX_CONNECTIONS`] at a time
/// (extra ones are closed straight away).
pub async fn serve(
    bind: &str,
    auth: Arc<Auth>,
    backend: Arc<dyn Backend>,
    t: Arc<Timeouts>,
    kind: Listener,
) -> std::io::Result<()> {
    let listener = TcpListener::bind(bind).await?;
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let (stream, peer) = listener.accept().await?;
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let (auth, backend, t) = (auth.clone(), backend.clone(), t.clone());
        tokio::spawn(async move {
            let _slot = slot;
            let _ = connection(stream, Some(peer.ip()), &auth, &*backend, &t, kind).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;
    use crate::{pull::Reason, request::Deny};

    const ALICE: Uuid = Uuid::from_u128(1);
    const BOB: Uuid = Uuid::from_u128(2);

    /// Answers pulls with `next` (or leaves them pending) and records labels.
    #[derive(Default)]
    struct Fake {
        /// `None`: attach off; else whether a client is attached.
        attached: Mutex<Option<bool>>,
        next: Mutex<Option<Result<Outcome, Refusal>>>,
        labels: Mutex<Vec<Option<String>>>,
        /// (player, name, arm) of each pull.
        asked: Mutex<Vec<(Uuid, Option<String>, bool)>>,
        pending: Mutex<Vec<oneshot::Sender<Outcome>>>,
        said: Mutex<Vec<String>>,
    }

    impl Backend for Fake {
        fn uuid_of(&self, name: &str) -> Option<Uuid> {
            (name == "alice").then_some(ALICE)
        }
        fn status(&self, player: Uuid) -> Value {
            json!({"player": player})
        }
        fn chambers(&self, player: Uuid) -> Value {
            json!([{"owner": player}])
        }
        fn admin_status(&self) -> Value {
            json!({"admin": true})
        }
        fn all_chambers(&self) -> Value {
            json!([{"owner": "everyone"}])
        }
        fn info(&self) -> Value {
            json!({"bot": "puller"})
        }
        fn pull(
            &self,
            player: Uuid,
            name: Option<String>,
            label: Option<String>,
            arm: bool,
        ) -> Result<(usize, oneshot::Receiver<Outcome>), Refusal> {
            self.labels.lock().push(label);
            self.asked.lock().push((player, name, arm));
            let (tx, rx) = oneshot::channel();
            match self.next.lock().take() {
                Some(Err(refusal)) => return Err(refusal),
                Some(Ok(outcome)) => tx.send(outcome).unwrap(),
                None => self.pending.lock().push(tx),
            }
            Ok((1, rx))
        }
        fn detach(&self) -> Option<bool> {
            let mut a = self.attached.lock();
            let was = *a;
            if was.is_some() {
                *a = Some(false);
            }
            was
        }
        fn chat_log(&self, after: u64) -> Value {
            json!({"after": after})
        }
        fn send_chat(&self, text: &str) -> Result<(), &'static str> {
            self.said.lock().push(text.to_owned());
            Ok(())
        }
    }

    fn auth() -> Auth {
        Auth {
            users: HashMap::from([(ALICE, "pw".to_owned()), (BOB, "bobpw".to_owned())]),
            admin_password: "adminpw".to_owned(),
            peer_password: "peerpw-0123456789".to_owned(),
            whitelist: HashSet::from([ALICE]),
            lockout: Mutex::default(),
        }
    }

    fn b64(s: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(s)
    }

    fn basic(user: &str, password: &str) -> String {
        format!("Basic {}", b64(&format!("{user}:{password}")))
    }

    /// Send raw bytes over an in-memory stream (no sockets); returns the
    /// status and body.
    async fn exchange(raw: &[u8], backend: &Fake) -> (u16, String) {
        exchange_from(raw, None, &auth(), backend).await
    }

    async fn exchange_from(
        raw: &[u8],
        peer: Option<IpAddr>,
        auth: &Auth,
        backend: &Fake,
    ) -> (u16, String) {
        exchange_on(raw, peer, auth, backend, Listener::Local).await
    }

    async fn exchange_on(
        raw: &[u8],
        peer: Option<IpAddr>,
        auth: &Auth,
        backend: &Fake,
        listener: Listener,
    ) -> (u16, String) {
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let t = Timeouts {
            read: Duration::from_millis(100),
            per_job: Duration::from_millis(100),
        };
        let talk = async {
            client.write_all(raw).await.unwrap();
            let mut response = String::new();
            client.read_to_string(&mut response).await.unwrap();
            response
        };
        let (served, response) = tokio::join!(connection(server, peer, auth, backend, &t, listener), talk);
        served.unwrap();
        let status = response[9..12].parse().unwrap();
        let body = response.split_once("\r\n\r\n").unwrap().1.to_owned();
        (status, body)
    }

    async fn call(method: &str, target: &str, auth: Option<String>, b: &Fake) -> (u16, String) {
        let auth = auth
            .map(|a| format!("Authorization: {a}\r\n"))
            .unwrap_or_default();
        let raw = format!("{method} {target} HTTP/1.1\r\nHost: x\r\n{auth}\r\n");
        exchange(raw.as_bytes(), b).await
    }

    fn ip(n: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, n))
    }

    #[test]
    fn lockout_after_five_failures() {
        let mut l = Lockout::default();
        let t0 = Instant::now();
        for i in 0..4 {
            l.record(ip(1), false, t0);
            assert!(!l.locked(ip(1), t0), "locked after {} failures", i + 1);
        }
        l.record(ip(1), false, t0);
        assert!(l.locked(ip(1), t0));
        assert!(l.locked(ip(1), t0 + Duration::from_secs(29)));
        assert!(!l.locked(ip(2), t0), "other IPs are unaffected");
        assert!(!l.locked(ip(1), t0 + LOCKOUT));
        // once the lock is over a single failure doesn't lock again
        l.record(ip(1), false, t0 + LOCKOUT);
        assert!(!l.locked(ip(1), t0 + LOCKOUT));
    }

    #[test]
    fn a_success_doesnt_reset_but_time_does() {
        let mut l = Lockout::default();
        let t0 = Instant::now();
        for _ in 0..4 {
            l.record(ip(1), false, t0);
        }
        // a valid login (another account) between guesses changes nothing
        l.record(ip(1), true, t0);
        assert!(!l.locked(ip(1), t0));
        l.record(ip(1), false, t0);
        assert!(l.locked(ip(1), t0));
        // failures far apart start over
        let mut l = Lockout::default();
        for i in 0..10 {
            l.record(ip(1), false, t0 + LOCKOUT * (i + 1));
        }
        assert!(!l.locked(ip(1), t0 + LOCKOUT * 10));
    }

    #[test]
    fn lockout_evicts_oldest_when_full() {
        let mut l = Lockout::default();
        let t0 = Instant::now();
        let addr = |i: usize| IpAddr::V4(Ipv4Addr::from(i as u32 + 1));
        // the first IP is locked and the oldest entry
        for _ in 0..MAX_FAILURES {
            l.record(addr(0), false, t0);
        }
        for i in 1..MAX_TRACKED_IPS {
            l.record(addr(i), false, t0 + Duration::from_millis(i as u64));
        }
        assert_eq!(l.ips.len(), MAX_TRACKED_IPS);
        assert!(l.locked(addr(0), t0));
        let later = t0 + Duration::from_secs(1);
        l.record(addr(MAX_TRACKED_IPS), false, later);
        assert_eq!(l.ips.len(), MAX_TRACKED_IPS);
        assert!(!l.locked(addr(0), later), "oldest entry evicted");
        assert!(l.ips.contains_key(&addr(1)));
        assert!(l.ips.contains_key(&addr(MAX_TRACKED_IPS)));
    }

    #[tokio::test]
    async fn locked_ip_gets_429_even_with_the_right_password() {
        let (a, b) = (auth(), Fake::default());
        let send = |user: &str, password: &str, peer: IpAddr| {
            let raw = format!(
                "GET /status HTTP/1.1\r\nAuthorization: {}\r\n\r\n",
                basic(user, password)
            );
            let (a, b) = (&a, &b);
            async move { exchange_from(raw.as_bytes(), Some(peer), a, b).await.0 }
        };
        for _ in 0..MAX_FAILURES {
            assert_eq!(send("alice", "wrong", ip(1)).await, 401);
        }
        assert_eq!(send("alice", "pw", ip(1)).await, 429);
        // locked before credentials are parsed
        let garbage = b"GET /status HTTP/1.1\r\nAuthorization: Basic !!\r\n\r\n";
        assert_eq!(exchange_from(garbage, Some(ip(1)), &a, &b).await.0, 429);
        assert_eq!(send("alice", "pw", ip(2)).await, 200);
        // a success doesn't reset the count
        for _ in 0..4 {
            assert_eq!(send("alice", "wrong", ip(3)).await, 401);
        }
        assert_eq!(send("alice", "pw", ip(3)).await, 200);
        assert_eq!(send("admin", "wrong", ip(3)).await, 401);
        assert_eq!(send("alice", "pw", ip(3)).await, 429);
    }

    #[test]
    fn authentication() {
        let a = auth();
        let by_name = |n: &str| (n == "alice").then_some(ALICE);
        let check = |h: &str| authenticate(Some(h), &a, by_name);
        assert_eq!(authenticate(None, &a, by_name), Err(401));
        assert_eq!(check("Bearer abc"), Err(401));
        assert_eq!(check("Basic !!notbase64"), Err(401));
        assert_eq!(check(&format!("Basic {}", b64("nocolon"))), Err(401));
        assert_eq!(check(&basic("alice", "wrong")), Err(401));
        assert_eq!(check(&basic("alice", "pw!")), Err(401));
        assert_eq!(check(&basic("carol", "pw")), Err(401));
        assert_eq!(check(&basic("alice", "pw")), Ok(Login::Player(ALICE)));
        assert_eq!(
            check(&basic(&ALICE.to_string(), "pw")),
            Ok(Login::Player(ALICE))
        );
        // right password, not whitelisted
        assert_eq!(check(&basic(&BOB.to_string(), "bobpw")), Err(403));
        // the admin login, and no admin without a password
        assert_eq!(check(&basic("admin", "adminpw")), Ok(Login::Admin));
        assert_eq!(check(&basic("admin", "pw")), Err(401));
        let off = Auth {
            admin_password: String::new(),
            ..auth()
        };
        assert_eq!(
            authenticate(Some(&basic("admin", "")), &off, by_name),
            Err(401)
        );
        assert!(same(b"abc", b"abc") && !same(b"abc", b"abd") && !same(b"abc", b"ab"));
    }

    #[tokio::test]
    async fn parses_a_request() {
        let raw = b"POST /pull?label=x HTTP/1.1\r\nauthorization: Basic Zm9v\r\nContent-Length: 2\r\n\r\nhi";
        let req = read_request(&mut &raw[..]).await.unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.target, "/pull?label=x");
        assert_eq!(req.authorization.as_deref(), Some("Basic Zm9v"));
    }

    #[tokio::test]
    async fn limits_and_malformed_requests() {
        let big_head = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(MAX_HEAD));
        assert_eq!(read_request(&mut big_head.as_bytes()).await, Err(431));
        let big_body = format!(
            "POST /pull HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY + 1
        );
        assert_eq!(read_request(&mut big_body.as_bytes()).await, Err(413));
        let chunked = "POST /pull HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n";
        assert_eq!(read_request(&mut chunked.as_bytes()).await, Err(501));
        for bad in [
            "GARBAGE\r\n\r\n",
            "GET / SPDY/3\r\n\r\n",
            "GET / HTTP/1.1\r\nno colon\r\n\r\n",
            "GET / HTTP/1.1\r\n",
        ] {
            assert_eq!(read_request(&mut bad.as_bytes()).await, Err(400), "{bad:?}");
        }
    }

    #[tokio::test]
    async fn slow_clients_time_out() {
        // the request never ends: 408 after the read timeout, not a hang
        let (status, _) = exchange(b"GET /status HTTP/1.1\r\n", &Fake::default()).await;
        assert_eq!(status, 408);
    }

    #[tokio::test]
    async fn routes_need_auth_first() {
        let b = Fake::default();
        assert_eq!(call("GET", "/status", None, &b).await, (401, String::new()));
        assert_eq!(call("GET", "/nope", None, &b).await.0, 401);
        let bob = Some(basic(&BOB.to_string(), "bobpw"));
        assert_eq!(call("GET", "/status", bob, &b).await, (403, String::new()));
        let alice = || Some(basic("alice", "pw"));
        assert_eq!(call("GET", "/nope", alice(), &b).await.0, 404);
        assert_eq!(call("GET", "/pull", alice(), &b).await.0, 405);
        let status = call("GET", "/status", alice(), &b).await;
        assert_eq!(status, (200, json!({"player": ALICE}).to_string()));
        let chambers = call("GET", "/chambers", alice(), &b).await;
        assert_eq!(chambers, (200, json!([{"owner": ALICE}]).to_string()));
    }

    #[tokio::test]
    async fn admin_sees_everything_but_never_pulls() {
        let b = Fake::default();
        let admin = || Some(basic("admin", "adminpw"));
        let status = call("GET", "/status", admin(), &b).await;
        assert_eq!(status, (200, json!({"admin": true}).to_string()));
        let chambers = call("GET", "/chambers", admin(), &b).await;
        assert_eq!(chambers, (200, json!([{"owner": "everyone"}]).to_string()));
        assert_eq!(call("POST", "/pull", admin(), &b).await.0, 403);
        assert!(b.labels.lock().is_empty());
        assert_eq!(call("POST", "/detach", admin(), &b).await.0, 404);
        assert_eq!(call("GET", "/nope", admin(), &b).await.0, 404);
    }

    #[tokio::test]
    async fn pull_results() {
        let b = Fake::default();
        let alice = || Some(basic("alice", "pw"));
        *b.next.lock() = Some(Ok(Outcome::Pulled));
        let pulled = call("POST", "/pull?label=base", alice(), &b).await;
        assert_eq!(pulled, (200, r#"{"result":"pulled"}"#.to_owned()));
        assert_eq!(b.labels.lock().last(), Some(&Some("base".to_owned())));

        *b.next.lock() = Some(Ok(Outcome::Failed(Reason::OwnerLeft)));
        let left = call("POST", "/pull", alice(), &b).await;
        assert_eq!(left, (200, failed("you left the server")));
        assert_eq!(b.labels.lock().last(), Some(&None));

        *b.next.lock() = Some(Err(Refusal::Denied(Deny::Cooldown(12))));
        let cooling = call("POST", "/pull", alice(), &b).await;
        assert_eq!(cooling, (429, failed("wait 12s before pulling again")));
        *b.next.lock() = Some(Err(Refusal::Denied(Deny::QueueFull)));
        assert_eq!(call("POST", "/pull", alice(), &b).await.0, 503);

        // a job that never reports back: 504 after the job deadline
        assert_eq!(call("POST", "/pull", alice(), &b).await.0, 504);
        // a bad label never reaches the queue
        let before = b.labels.lock().len();
        assert_eq!(call("POST", "/pull?label=a%20b", alice(), &b).await.0, 400);
        assert_eq!(b.labels.lock().len(), before);

        // attached: pulls are refused as busy
        *b.next.lock() = Some(Err(Refusal::Busy));
        assert_eq!(
            call("POST", "/pull", alice(), &b).await,
            (503, failed("busy"))
        );
        // a job cut short by an attach
        *b.next.lock() = Some(Ok(Outcome::Failed(Reason::Attached)));
        assert_eq!(
            call("POST", "/pull", alice(), &b).await,
            (200, failed("attached"))
        );
    }

    #[tokio::test]
    async fn detach_needs_auth_and_reports() {
        let b = Fake::default();
        let alice = || Some(basic("alice", "pw"));
        assert_eq!(call("POST", "/detach", None, &b).await.0, 401);
        let bob = Some(basic(&BOB.to_string(), "bobpw"));
        assert_eq!(
            call("POST", "/detach", bob, &b).await.0,
            403,
            "not on the whitelist"
        );
        assert_eq!(
            call("POST", "/detach", alice(), &b).await,
            (404, failed("attach is off"))
        );
        *b.attached.lock() = Some(true);
        assert_eq!(call("GET", "/detach", alice(), &b).await.0, 405);
        assert_eq!(
            call("POST", "/detach", alice(), &b).await,
            (200, r#"{"result":"detached"}"#.to_owned())
        );
        assert_eq!(
            call("POST", "/detach", alice(), &b).await,
            (409, failed("nobody is attached"))
        );
    }

    #[tokio::test]
    async fn admin_console_reads_and_says() {
        let b = Fake::default();
        let admin = basic("admin", "adminpw");
        assert_eq!(
            call("GET", "/chat?after=7", Some(admin.clone()), &b).await,
            (200, r#"{"after":7}"#.to_owned())
        );
        let post = |body: &str| {
            format!(
                "POST /chat HTTP/1.1\r\nAuthorization: {admin}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
        };
        assert_eq!(
            exchange(post("/msg Alice hi").as_bytes(), &b).await,
            (200, r#"{"result":"sent"}"#.to_owned())
        );
        assert_eq!(exchange(post("  ").as_bytes(), &b).await.0, 400);
        assert_eq!(exchange(post("a\nb").as_bytes(), &b).await.0, 400);
        assert_eq!(*b.said.lock(), ["/msg Alice hi"]);
        // players have no console
        assert_eq!(
            call("GET", "/chat", Some(basic("alice", "pw")), &b).await.0,
            404
        );
    }

    async fn call_peer(method: &str, target: &str, auth: Option<String>, b: &Fake) -> (u16, String) {
        let auth = auth
            .map(|a| format!("Authorization: {a}\r\n"))
            .unwrap_or_default();
        let raw = format!("{method} {target} HTTP/1.1\r\nHost: x\r\n{auth}\r\n");
        exchange_on(raw.as_bytes(), None, &super::tests::auth(), b, Listener::Peer).await
    }

    #[tokio::test]
    async fn the_peer_login_works_on_the_peer_listener_only() {
        let b = Fake::default();
        let peer = Some(basic("peer", "peerpw-0123456789"));
        // not on the local listener
        let (status, _) = call("GET", "/info", peer.clone(), &b).await;
        assert_eq!(status, 403);
        // and players and the admin not on the peer listener
        let (status, _) = call_peer("GET", "/status", Some(basic("alice", "pw")), &b).await;
        assert_eq!(status, 403);
        let (status, _) = call_peer("GET", "/status", Some(basic("admin", "adminpw")), &b).await;
        assert_eq!(status, 403);
        let (status, _) = call_peer("GET", "/info", Some(basic("peer", "nope")), &b).await;
        assert_eq!(status, 401);
        let (status, body) = call_peer("GET", "/info", peer, &b).await;
        assert_eq!((status, body.as_str()), (200, r#"{"bot":"puller"}"#));
    }

    #[tokio::test]
    async fn a_peer_acts_for_a_whitelisted_player_and_never_waits() {
        let b = Fake::default();
        let peer = || Some(basic("peer", "peerpw-0123456789"));
        let (status, _) = call_peer("GET", "/status", peer(), &b).await;
        assert_eq!(status, 400, "no player");
        let target = format!("/status?player={BOB}");
        let (status, _) = call_peer("GET", &target, peer(), &b).await;
        assert_eq!(status, 403, "bob isn't whitelisted");
        let target = format!("/status?player={ALICE}");
        let (status, body) = call_peer("GET", &target, peer(), &b).await;
        assert_eq!(status, 200);
        assert!(body.contains(&ALICE.to_string()));
        // an arm for an offline player, by name; pending forever, answered at once
        let target = format!("/arm?player={ALICE}&name=alice_1&label=base");
        let (status, body) = call_peer("POST", &target, peer(), &b).await;
        assert_eq!((status, body.as_str()), (202, r#"{"place":1,"result":"armed"}"#));
        let target = format!("/pull?player={ALICE}");
        let (status, body) = call_peer("POST", &target, peer(), &b).await;
        assert_eq!((status, body.as_str()), (202, r#"{"place":1,"result":"queued"}"#));
        assert_eq!(
            *b.asked.lock(),
            [(ALICE, Some("alice_1".to_owned()), true), (ALICE, None, false)]
        );
        let target = format!("/arm?player={ALICE}&name=bad%20name");
        let (status, _) = call_peer("POST", &target, peer(), &b).await;
        assert_eq!(status, 400);
        let target = format!("/detach?player={ALICE}");
        let (status, _) = call_peer("POST", &target, peer(), &b).await;
        assert_eq!(status, 405);
    }

    #[tokio::test]
    async fn a_player_arms_and_pulls_without_waiting() {
        let b = Fake::default();
        // a player can't name someone else
        let (status, body) = call("POST", "/arm?name=bob", Some(basic("alice", "pw")), &b).await;
        assert_eq!((status, body.as_str()), (202, r#"{"place":1,"result":"armed"}"#));
        let (status, _) = call("POST", "/pull?wait=0", Some(basic("alice", "pw")), &b).await;
        assert_eq!(status, 202);
        assert_eq!(*b.asked.lock(), [(ALICE, None, true), (ALICE, None, false)]);
        let (status, _) = call("POST", "/arm", Some(basic("admin", "adminpw")), &b).await;
        assert_eq!(status, 403);
    }
}
