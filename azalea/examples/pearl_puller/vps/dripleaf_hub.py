#!/usr/bin/env python3
"""Dripleaf hub: one API for players across many pearl pullers.

Players log in with their Minecraft account (Mojang session check, the
same check a server does), then list their pearls on every bot, pull, arm
a pull, and read the state. The hub talks to each bot's `peer` listener
over Tailscale. Players never get coordinates: bots send labels only and
the hub passes on only known fields.

Run: dripleaf_hub.py /etc/dripleaf/hub.json
Config:
  {"bind": "127.0.0.1:8098",
   "peers": [{"name": "puller1", "url": "http://100.64.1.2:8097",
              "password": "..."}]}
`bind` must be loopback or a Tailscale address. Give players HTTPS with
`tailscale funnel 8098` (or `tailscale serve` for the tailnet only).
Standard library only.
"""

import base64
import hashlib
import ipaddress
import json
import re
import secrets
import socket
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

SESSION_SERVER = "https://sessionserver.mojang.com/session/minecraft/hasJoined"
CHALLENGE_TTL = 60
TOKEN_TTL = 3600
MAX_BODY = 1024
MAX_CHALLENGES = 4096
MAX_TOKENS = 16384
MAX_CONNECTIONS = 32
PEER_TIMEOUT = 3
READ_TIMEOUT = 5
# a whole request, slow senders included, then the socket is closed
REQUEST_DEADLINE = 20
NAME = re.compile(r"[A-Za-z0-9_]{1,16}")
LABEL = re.compile(r"[A-Za-z0-9_-]{1,32}")
PEER_NAME = re.compile(r"[A-Za-z0-9_.-]{1,32}")
STATES = {"queued", "walking", "ready", "pulling", "pulled", "failed", "expired"}
# requests per window per key: (count, seconds)
LIMITS = {"auth": (10, 60), "auth_all": (600, 60), "act": (6, 60), "read": (120, 60)}


def tailnet_or_loopback(host):
    try:
        ip = ipaddress.ip_address(host.strip("[]"))
    except ValueError:
        return False
    return ip.is_loopback or ip in ipaddress.ip_network("100.64.0.0/10") or \
        ip in ipaddress.ip_network("fd7a:115c:a1e0::/48")


def check_config(cfg):
    host, _, port = cfg.get("bind", "").rpartition(":")
    if not port.isdigit() or not tailnet_or_loopback(host):
        raise ValueError("bind: loopback or Tailscale address:port")
    peers = cfg.get("peers")
    if not isinstance(peers, list) or not peers:
        raise ValueError("peers: at least one")
    names = set()
    for p in peers:
        name, url, pw = p.get("name", ""), p.get("url", ""), p.get("password", "")
        if not PEER_NAME.fullmatch(name) or name in names:
            raise ValueError(f"peer name {name!r}: 1-32 of A-Z a-z 0-9 _ . -, unique")
        names.add(name)
        u = urllib.parse.urlsplit(url)
        if u.scheme != "http" or not u.hostname or not tailnet_or_loopback(u.hostname):
            raise ValueError(f"peer {name}: url must be http:// to a Tailscale or loopback address")
        if len(pw) < 16:
            raise ValueError(f"peer {name}: password under 16 characters")


class Limiter:
    """Fixed-window counters, bounded."""

    def __init__(self, cap=65536):
        self.lock = threading.Lock()
        self.hits = {}
        self.cap = cap
        self.pruned = 0

    def allow(self, kind, key, now):
        count, window = LIMITS[kind]
        k = (kind, key)
        with self.lock:
            if len(self.hits) > self.cap // 2 and now - self.pruned >= 10:
                self.pruned = now
                self.hits = {x: v for x, v in self.hits.items() if now - v[0] < LIMITS[x[0]][1]}
            start, n = self.hits.get(k, (now, 0))
            if now - start >= window:
                start, n = now, 0
            if n >= count:
                return False
            if k not in self.hits and len(self.hits) >= self.cap:
                self.hits = {x: v for x, v in self.hits.items() if now - v[0] < LIMITS[x[0]][1]}
                if len(self.hits) >= self.cap:
                    return False
            self.hits[k] = (start, n + 1)
            return True


class Hub:
    def __init__(self, cfg, session_server=SESSION_SERVER, opener=None):
        check_config(cfg)
        self.peers = {p["name"]: p for p in cfg["peers"]}
        self.session_server = session_server
        self.open = opener or urllib.request.build_opener(NoRedirect).open
        self.lock = threading.Lock()
        self.challenges = {}  # server_id -> (name, expiry)
        self.tokens = {}  # sha256(token) -> (uuid, name, expiry)
        self.limiter = Limiter()
        # two calls per bot at once, so one slow bot doesn't hold up the rest
        self.pool = ThreadPoolExecutor(max_workers=min(64, 2 * len(self.peers) + 2))

    # --- auth ---

    def _expire(self, now):
        self.challenges = {k: v for k, v in self.challenges.items() if v[1] > now}
        self.tokens = {k: v for k, v in self.tokens.items() if v[2] > now}

    def start(self, name, now):
        if not NAME.fullmatch(name or ""):
            return 400, {"result": "failed", "reason": "bad name"}
        server_id = secrets.token_hex(20)
        with self.lock:
            if len(self.challenges) >= MAX_CHALLENGES:
                self._expire(now)
            if len(self.challenges) >= MAX_CHALLENGES:
                return 503, {"result": "failed", "reason": "busy"}
            self.challenges[server_id] = (name, now + CHALLENGE_TTL)
        return 200, {"server_id": server_id}

    def finish(self, name, server_id, now):
        if not NAME.fullmatch(name or "") or not re.fullmatch(r"[0-9a-f]{40}", server_id or ""):
            return 400, {"result": "failed", "reason": "bad request"}
        with self.lock:
            # one try per challenge
            c = self.challenges.pop(server_id, None)
        if not c or c[0] != name or c[1] <= now:
            return 401, {"result": "failed", "reason": "no such challenge"}
        query = urllib.parse.urlencode({"username": name, "serverId": server_id})
        try:
            with self.open(f"{self.session_server}?{query}", timeout=5) as r:
                body = r.read(4096) if r.status == 200 else b""
        except (urllib.error.URLError, OSError, ValueError):
            return 502, {"result": "failed", "reason": "session server unreachable"}
        try:
            profile = json.loads(body) if body else None
            uuid = profile["id"]
            if not re.fullmatch(r"[0-9a-f]{32}", uuid) or profile["name"].lower() != name.lower():
                raise ValueError
        except (ValueError, KeyError, TypeError):
            return 401, {"result": "failed", "reason": "not verified by Mojang"}
        uuid = f"{uuid[:8]}-{uuid[8:12]}-{uuid[12:16]}-{uuid[16:20]}-{uuid[20:]}"
        token = secrets.token_urlsafe(32)
        with self.lock:
            if len(self.tokens) >= MAX_TOKENS:
                self._expire(now)
            if len(self.tokens) >= MAX_TOKENS:
                return 503, {"result": "failed", "reason": "busy"}
            self.tokens[hashlib.sha256(token.encode()).digest()] = (uuid, profile["name"], now + TOKEN_TTL)
        return 200, {"token": token, "uuid": uuid, "expires_in": TOKEN_TTL}

    def player(self, header, now):
        if not header or not header.startswith("Bearer "):
            return None
        key = hashlib.sha256(header[7:].strip().encode()).digest()
        with self.lock:
            t = self.tokens.get(key)
        # dict lookup by hash: no timing on the token itself
        return t if t and t[2] > now else None

    # --- peers ---

    def peer(self, p, method, path, params):
        q = urllib.parse.urlencode(params)
        req = urllib.request.Request(f"{p['url']}{path}?{q}", method=method, data=b"" if method == "POST" else None)
        cred = base64.b64encode(f"peer:{p['password']}".encode()).decode()
        req.add_header("Authorization", f"Basic {cred}")
        try:
            with self.open(req, timeout=PEER_TIMEOUT) as r:
                return r.status, json.loads(r.read(65536) or b"null")
        except urllib.error.HTTPError as e:
            try:
                return e.code, json.loads(e.read(4096) or b"null")
            except ValueError:
                return e.code, None
        except (urllib.error.URLError, OSError, ValueError):
            return None, None

    def pearls(self, uuid):
        peers = list(self.peers.values())
        infos = [self.pool.submit(self.peer, p, "GET", "/info", {}) for p in peers]
        mines = [self.pool.submit(self.peer, p, "GET", "/chambers", {"player": uuid}) for p in peers]

        def one(p, info_f, mine_f):
            s1, info = info_f.result()
            s2, mine = mine_f.result()
            if s1 != 200 or s2 != 200 or not isinstance(mine, list) or not isinstance(info, dict):
                return None
            return [{
                "bot": p["name"],
                "server": str(info.get("server", ""))[:128],
                "label": c.get("label") if isinstance(c.get("label"), str) else None,
                "seen_at": c.get("seen_at") if isinstance(c.get("seen_at"), int) else None,
                "online": bool(info.get("connected")) and not info.get("attached"),
            } for c in mine if isinstance(c, dict)]
        out, bad = [], 0
        for r in map(one, peers, infos, mines):
            if r is None:
                bad += 1
            else:
                out += r
        return 200, {"pearls": out, "unreachable": bad}

    def status(self, uuid):
        def one(p):
            s, st = self.peer(p, "GET", "/status", {"player": uuid})
            if s != 200 or not isinstance(st, dict):
                return False
            pull = st.get("pull")
            if not isinstance(pull, dict) or pull.get("state") not in STATES:
                return None
            return {
                "bot": p["name"],
                "kind": "arm" if pull.get("kind") == "arm" else "pull",
                "label": pull.get("label") if isinstance(pull.get("label"), str) else None,
                "state": pull["state"],
                "reason": pull.get("reason") if isinstance(pull.get("reason"), str) else None,
                "expires_in": pull.get("expires_in") if isinstance(pull.get("expires_in"), int) else None,
                "updated": pull.get("updated") if isinstance(pull.get("updated"), int) else None,
            }
        rs = list(self.pool.map(one, self.peers.values()))
        return 200, {"pulls": [r for r in rs if r], "unreachable": rs.count(False)}

    def act(self, who, body, arm):
        bot, label = body.get("bot"), body.get("label")
        p = self.peers.get(bot) if isinstance(bot, str) else None
        if not p:
            return 404, {"result": "failed", "reason": "no such bot"}
        if label is not None and (not isinstance(label, str) or not LABEL.fullmatch(label)):
            return 400, {"result": "failed", "reason": "bad label"}
        params = {"player": who[0], "name": who[1]}
        if label:
            params["label"] = label
        s, r = self.peer(p, "POST", "/arm" if arm else "/pull", params)
        if s is None:
            return 502, {"result": "failed", "reason": "bot unreachable"}
        r = r if isinstance(r, dict) else {}
        out = {"result": r.get("result") if r.get("result") in ("queued", "armed", "failed") else "failed"}
        if isinstance(r.get("place"), int):
            out["place"] = r["place"]
        if isinstance(r.get("reason"), str):
            out["reason"] = r["reason"][:200]
        if s == 202 and arm:
            out["expires_in"] = 120
        return (s if 200 <= s < 500 or s == 503 else 502), out


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *a, **k):
        return None


class Handler(BaseHTTPRequestHandler):
    server_version = "dripleaf-hub"
    sys_version = ""
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        # path only: never query strings or headers (tokens)
        sys.stderr.write(f"{self.client()} {self.command} {self.path.split('?')[0][:64]}\n")

    def client(self):
        ip = self.client_address[0]
        fwd = self.headers.get("X-Forwarded-For") if self.headers else None
        # behind tailscale serve/funnel the connection comes from loopback
        if fwd and ipaddress.ip_address(ip).is_loopback:
            ip = fwd.split(",")[-1].strip()[:64]
        return ip

    def reply(self, status, obj):
        data = json.dumps(obj, separators=(",", ":")).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(data)
        self.close_connection = True

    def body(self):
        if self.headers.get("Transfer-Encoding"):
            return None
        try:
            n = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            return None
        if not 0 <= n <= MAX_BODY:
            return None
        try:
            v = json.loads(self.rfile.read(n) or b"{}")
        except ValueError:
            return None
        return v if isinstance(v, dict) else None

    def route(self, method):
        hub, now = self.server.hub, time.time()
        path = self.path.split("?")[0]
        ip = self.client()
        if method == "POST" and path in ("/auth/start", "/auth/finish"):
            if not hub.limiter.allow("auth", ip, now) or not hub.limiter.allow("auth_all", "*", now):
                return self.reply(429, {"result": "failed", "reason": "slow down"})
            b = self.body()
            if b is None:
                return self.reply(400, {"result": "failed", "reason": "bad body"})
            if path == "/auth/start":
                return self.reply(*hub.start(b.get("name"), now))
            return self.reply(*hub.finish(b.get("name"), b.get("server_id"), now))
        known = {("GET", "/pearls"), ("GET", "/status"), ("POST", "/pull"), ("POST", "/arm")}
        if (method, path) not in known:
            return self.reply(404, {"result": "failed", "reason": "not found"})
        if not hub.limiter.allow("read", ip, now):
            return self.reply(429, {"result": "failed", "reason": "slow down"})
        who = hub.player(self.headers.get("Authorization"), now)
        if not who:
            return self.reply(401, {"result": "failed", "reason": "log in again"})
        uuid = who[0]
        if method == "GET":
            return self.reply(*(hub.pearls(uuid) if path == "/pearls" else hub.status(uuid)))
        if not hub.limiter.allow("act", uuid, now):
            return self.reply(429, {"result": "failed", "reason": "slow down"})
        b = self.body()
        if b is None:
            return self.reply(400, {"result": "failed", "reason": "bad body"})
        return self.reply(*hub.act(who, b, path == "/arm"))

    def do_GET(self):
        self.route("GET")

    def do_POST(self):
        self.route("POST")


class Server(ThreadingHTTPServer):
    daemon_threads = True
    request_queue_size = 64

    def __init__(self, addr, hub):
        self.hub = hub
        self.slots = threading.BoundedSemaphore(MAX_CONNECTIONS)
        super().__init__(addr, Handler)

    def process_request(self, request, client_address):
        if not self.slots.acquire(blocking=False):
            self.shutdown_request(request)
            return
        request.settimeout(READ_TIMEOUT)
        super().process_request(request, client_address)

    def process_request_thread(self, request, client_address):
        # a client sending a byte every few seconds would keep a slot forever
        watchdog = threading.Timer(REQUEST_DEADLINE, self._cut, (request,))
        watchdog.daemon = True
        watchdog.start()
        try:
            super().process_request_thread(request, client_address)
        finally:
            watchdog.cancel()
            self.slots.release()

    @staticmethod
    def _cut(request):
        try:
            request.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass


def main():
    if len(sys.argv) != 2:
        sys.exit("usage: dripleaf_hub.py /etc/dripleaf/hub.json")
    with open(sys.argv[1]) as f:
        cfg = json.load(f)
    try:
        hub = Hub(cfg)
    except ValueError as e:
        sys.exit(f"hub.json: {e}")
    host, _, port = cfg["bind"].rpartition(":")
    srv = Server((host.strip("[]"), int(port)), hub)
    print(f"hub on {cfg['bind']}, {len(hub.peers)} bots", flush=True)
    srv.serve_forever()


if __name__ == "__main__":
    main()
