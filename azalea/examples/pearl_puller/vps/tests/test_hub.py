"""Hub tests against a fake bot peer and a fake Mojang session server.

Run: python3 -m unittest discover -s vps/tests
"""

import json
import os
import sys
import threading
import unittest
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
import dripleaf_hub as hub  # noqa: E402

ALICE = "00000000-0000-0000-0000-000000000001"
PW = "peerpw-0123456789"


class Fake(BaseHTTPRequestHandler):
    calls = []

    def log_message(self, *a):
        pass

    def answer(self, status, obj):
        data = json.dumps(obj).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        Fake.calls.append(("GET", self.path, self.headers.get("Authorization")))
        path, _, query = self.path.partition("?")
        if path == "/hasJoined":
            if "username=alice" in query and "serverId=" in query:
                return self.answer(200, {"id": ALICE.replace("-", ""), "name": "Alice"})
            self.send_response(204)
            self.end_headers()
            return
        if path == "/info":
            return self.answer(200, {"bot": "B", "server": "test", "connected": True, "attached": False})
        if path == "/chambers":
            # a buggy or hostile bot: extra fields must not reach the player
            return self.answer(200, [{"label": "base", "seen_at": 5, "trapdoor": [1, 2, 3], "pos": [1, 2, 3]}])
        if path == "/status":
            return self.answer(200, {"pull": {"kind": "arm", "label": "base", "state": "ready",
                                              "expires_in": 90, "x": 1, "trapdoor": [1, 2, 3]}})
        self.answer(404, {})

    def do_POST(self):
        Fake.calls.append(("POST", self.path, self.headers.get("Authorization")))
        self.answer(202, {"result": "armed" if self.path.startswith("/arm") else "queued", "place": 1})


def serve(handler, hub_obj=None):
    srv = hub.Server(("127.0.0.1", 0), hub_obj) if hub_obj else ThreadingHTTPServer(("127.0.0.1", 0), handler)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv


def call(port, method, path, body=None, token=None):
    req = urllib.request.Request(f"http://127.0.0.1:{port}{path}", method=method,
                                 data=json.dumps(body).encode() if body is not None else None)
    if token:
        req.add_header("Authorization", f"Bearer {token}")
    try:
        with urllib.request.urlopen(req, timeout=5) as r:
            return r.status, json.loads(r.read())
    except urllib.error.HTTPError as e:
        return e.code, json.loads(e.read() or b"null")


class HubTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.fake = serve(Fake)
        fp = cls.fake.server_address[1]
        cfg = {"bind": "127.0.0.1:0", "peers": [
            {"name": "puller1", "url": f"http://127.0.0.1:{fp}", "password": PW},
            {"name": "down", "url": "http://127.0.0.1:1", "password": PW}]}
        cls.hub = hub.Hub(cfg, session_server=f"http://127.0.0.1:{fp}/hasJoined")
        cls.srv = serve(None, cls.hub)
        cls.port = cls.srv.server_address[1]

    @classmethod
    def tearDownClass(cls):
        cls.srv.shutdown()
        cls.fake.shutdown()

    def setUp(self):
        self.hub.limiter = hub.Limiter()

    def login(self, name="alice"):
        s, r = call(self.port, "POST", "/auth/start", {"name": name})
        self.assertEqual(s, 200)
        return call(self.port, "POST", "/auth/finish", {"name": name, "server_id": r["server_id"]})

    def test_login_list_arm_status(self):
        s, r = self.login()
        self.assertEqual((s, r["uuid"]), (200, ALICE))
        token = r["token"]
        s, r = call(self.port, "GET", "/pearls", token=token)
        self.assertEqual(s, 200)
        self.assertEqual(r["unreachable"], 1)
        self.assertEqual(r["pearls"], [{"bot": "puller1", "server": "test", "label": "base",
                                        "seen_at": 5, "online": True}])
        s, r = call(self.port, "POST", "/arm", {"bot": "puller1", "label": "base"}, token)
        self.assertEqual((s, r), (202, {"result": "armed", "place": 1, "expires_in": 120}))
        posted = [c for c in Fake.calls if c[0] == "POST"][-1]
        self.assertTrue(posted[1].startswith("/arm?player=" + ALICE + "&name=Alice&label=base"), posted)
        self.assertTrue(posted[2].startswith("Basic "))
        s, r = call(self.port, "GET", "/status", token=token)
        self.assertEqual(r["unreachable"], 1)
        self.assertEqual(r["pulls"], [{"bot": "puller1", "kind": "arm", "label": "base", "state": "ready",
                                       "reason": None, "expires_in": 90, "updated": None}])
        self.assertNotIn("trapdoor", json.dumps(r))

    def test_bad_logins(self):
        s, _ = self.login("bob")  # Mojang says no
        self.assertEqual(s, 401)
        s, _ = call(self.port, "POST", "/auth/finish", {"name": "alice", "server_id": "0" * 40})
        self.assertEqual(s, 401)
        s, r = call(self.port, "POST", "/auth/start", {"name": "alice"})
        call(self.port, "POST", "/auth/finish", {"name": "alice", "server_id": r["server_id"]})
        # a challenge works once
        s, _ = call(self.port, "POST", "/auth/finish", {"name": "alice", "server_id": r["server_id"]})
        self.assertEqual(s, 401)
        s, _ = call(self.port, "GET", "/pearls", token="nope")
        self.assertEqual(s, 401)
        s, _ = call(self.port, "POST", "/auth/start", {"name": "bad name!"})
        self.assertEqual(s, 400)

    def test_bad_actions(self):
        token = self.login()[1]["token"]
        s, _ = call(self.port, "POST", "/pull", {"bot": "nope"}, token)
        self.assertEqual(s, 404)
        s, _ = call(self.port, "POST", "/pull", {"bot": "puller1", "label": "../x"}, token)
        self.assertEqual(s, 400)
        s, _ = call(self.port, "POST", "/arm", {"bot": "down"}, token)
        self.assertEqual(s, 502)

    def test_config_checks(self):
        ok = {"bind": "127.0.0.1:8098", "peers": [{"name": "a", "url": "http://100.64.0.2:8097", "password": PW}]}
        hub.check_config(ok)
        for bad in [{**ok, "bind": "0.0.0.0:8098"},
                    {**ok, "peers": [{"name": "a", "url": "http://8.8.8.8:8097", "password": PW}]},
                    {**ok, "peers": [{"name": "a", "url": "http://100.64.0.2:8097", "password": "short"}]},
                    {**ok, "peers": []}]:
            with self.assertRaises(ValueError):
                hub.check_config(bad)

    def test_slow_client_is_cut(self):
        import socket as so
        old = hub.REQUEST_DEADLINE
        hub.REQUEST_DEADLINE = 0.5
        try:
            c = so.create_connection(("127.0.0.1", self.port))
            c.sendall(b"POST /auth/start HTTP/1.1\r\nContent-Length: 100\r\n\r\n{")
            c.settimeout(3)
            self.assertEqual(c.recv(100), b"")  # closed by the hub, no answer
            c.close()
        finally:
            hub.REQUEST_DEADLINE = old

    def test_rate_limit(self):
        lim = hub.Limiter()
        self.assertTrue(all(lim.allow("auth", "ip", 0) for _ in range(10)))
        self.assertFalse(lim.allow("auth", "ip", 1))
        self.assertTrue(lim.allow("auth", "ip", 61))


if __name__ == "__main__":
    unittest.main()
