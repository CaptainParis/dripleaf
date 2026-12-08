"""Setup tests in test mode (--root): a fake server folder, nothing on the
real system is changed and no system command is run.

Run: python3 -m unittest discover -s vps/tests
"""

import builtins
import contextlib
import io
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import types
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, ".."))
import dripleaf_setup as setup  # noqa: E402


def read(path):
    with open(path) as f:
        return f.read()


def load(path):
    return json.loads(read(path))


def run(root, *args, answers=None):
    """main() in test mode; returns (exit code, output)."""
    out = io.StringIO()
    feed = iter(answers or [])

    def fake_input(prompt=""):
        out.write(prompt)
        try:
            return next(feed)
        except StopIteration:
            raise EOFError from None

    with contextlib.redirect_stdout(out), mock.patch.object(builtins, "input", fake_input):
        code = setup.main(["--root", root, "--no-network"] + list(args))
    return code, out.getvalue()


class SetupTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="dripleaf-setup-test-")
        self.root = os.path.join(self.tmp, "vps")
        os.makedirs(self.root)
        self.program = os.path.join(self.tmp, "pearl_puller")
        with open(self.program, "w") as f:
            f.write("#!/bin/sh\nexit 0\n")
        os.chmod(self.program, 0o755)

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def opt(self, *parts):
        return os.path.join(self.root, "opt", "dripleaf", *parts)

    def add(self, name, server="play.example.com"):
        # name, server, Microsoft? no, player name, home, players, webhook,
        # right? yes, auto-update? no (asked once)
        return run(self.root, "--add", "--binary", self.program,
                   answers=[name, server, "n", "Bot_" + name[:10], "", "", "", "y", "n"])

    def test_fresh_add_runs_without_a_barrel(self):
        code, out = self.add("one")
        self.assertEqual(code, 0, out)
        cfg = load(self.opt("bots", "one", "config.json"))
        # a bot is complete without any supplies barrel
        self.assertNotIn("supplies", cfg)
        self.assertNotIn("barrel", json.dumps(cfg))
        self.assertEqual(cfg["auth"], "offline")
        self.assertTrue(cfg["api"]["bind"].startswith("127.0.0.1:"))
        self.assertFalse(cfg["chat"]["public_commands"])
        for secret in (self.opt("bots", "one", "config.json"), self.opt("state.json")):
            self.assertEqual(stat.S_IMODE(os.stat(secret).st_mode), 0o600, secret)
        self.assertEqual(stat.S_IMODE(os.stat(self.opt("bots", "one")).st_mode), 0o750)
        unit = read(os.path.join(self.root, "etc/systemd/system/dripleaf-one.service"))
        self.assertIn("User=dripleaf", unit)
        self.assertIn("ReadWritePaths=/opt/dripleaf/bots/one", unit)
        self.assertNotIn("barrel", out.lower())

    def test_second_bot_gets_its_own_ports_and_rerun_keeps_config(self):
        self.assertEqual(self.add("one")[0], 0)
        first = load(self.opt("bots", "one", "config.json"))
        self.assertEqual(self.add("two")[0], 0)
        second = load(self.opt("bots", "two", "config.json"))
        p1 = int(first["api"]["bind"].rsplit(":", 1)[1])
        p2 = int(second["api"]["bind"].rsplit(":", 1)[1])
        self.assertNotEqual(p1, p2)
        self.assertNotIn(p2, (p1 + setup.PEER_PORT_OFFSET, p1 - setup.PEER_PORT_OFFSET))
        # the same name again is refused, and the first config is untouched
        code, out = run(self.root, "--add", "--binary", self.program, answers=["one"])
        self.assertEqual(code, 1)
        self.assertIn("Name one taken.", out)
        self.assertEqual(load(self.opt("bots", "one", "config.json")), first)

    def test_dry_run_writes_nothing(self):
        code, out = run(self.root, "--add", "--dry-run", "--binary", self.program,
                        answers=["one", "play.example.com", "n", "Bot", "", "", "", "y"])
        self.assertEqual(code, 0, out)
        self.assertFalse(os.path.exists(self.opt()))

    def test_ports_leave_room_for_the_peer_listener(self):
        taken = set(setup.RESERVED_PORTS) | {setup.HUB_PORT}
        taken.add(setup.FIRST_API_PORT + setup.PEER_PORT_OFFSET)  # something else on 8195
        port = setup.next_port(None, taken)
        self.assertNotEqual(port, setup.FIRST_API_PORT)
        self.assertNotIn(port + setup.PEER_PORT_OFFSET, taken - {port, port + setup.PEER_PORT_OFFSET})
        self.assertIn(port + setup.PEER_PORT_OFFSET, taken)
        self.assertNotEqual(setup.next_port(None, taken), port)

    def test_new_bot_name_suggestion_is_free(self):
        names = {"pearls", "pearls-3", "x"}
        with mock.patch.object(setup, "ask_name", lambda ctx, default, taken: default), \
                mock.patch.object(setup, "ask_server", lambda ctx, d="": "a.example"), \
                mock.patch.object(setup, "ask_yes", lambda *a, **k: False), \
                mock.patch.object(setup, "ask", lambda ctx, q, d="": d or "Bot"), \
                mock.patch.object(setup, "ask_pos", lambda *a, **k: None), \
                mock.patch.object(setup, "ask_players", lambda *a, **k: ([], [])), \
                mock.patch.object(setup, "ask_hook", lambda *a, **k: ""):
            ctx = types.SimpleNamespace(yes=False)
            self.assertEqual(setup.plan_new(ctx, names)["name"], "pearls-2")

    def test_peer_names_fit_the_hub(self):
        self.assertEqual(setup.peer_name("vps", "one"), "vps.one")
        long = "b" * 32
        self.assertEqual(setup.peer_name("myhost", long), long)
        self.assertEqual(setup.peer_name("averylonghostname", "stash-north-of-spawn-bot"),
                         "averylo.stash-north-of-spawn-bot")

    def test_hub_with_long_bot_name(self):
        self.assertEqual(self.add("longbotname-for-the-stash-north")[0], 0)
        peers = os.path.join(self.tmp, "peers.json")
        with open(peers, "w") as f:
            json.dump([{"name": "o.b", "url": "http://100.100.9.9:8195",
                        "password": "0123456789abcdefgh"}], f)
        code, out = run(self.root, "--hub", "--yes", "--tailscale-ip", "100.64.0.9",
                        "--peers", peers)
        self.assertEqual(code, 0, out)
        hub = load(self.opt("hub.json"))
        self.assertEqual(len(hub["peers"]), 2)
        self.assertEqual(stat.S_IMODE(os.stat(self.opt("hub.json")).st_mode), 0o600)
        self.assertEqual(stat.S_IMODE(os.stat(self.opt("hub-peers.json")).st_mode), 0o600)
        cfg = load(self.opt("bots", "longbotname-for-the-stash-north", "config.json"))
        port = int(cfg["api"]["bind"].rsplit(":", 1)[1])
        self.assertEqual(cfg["api"]["peer_bind"], "100.64.0.9:%d" % (port + setup.PEER_PORT_OFFSET))
        self.assertGreaterEqual(len(cfg["api"]["peer_password"]), 16)

    def test_hub_only_vps_and_bad_peer_files(self):
        peers = os.path.join(self.tmp, "peers.json")
        with open(peers, "w") as f:
            json.dump([{"name": "o.b", "url": "http://100.100.9.9:8195",
                        "password": "0123456789abcdefgh"}], f)
        code, out = run(self.root, "--hub", "--yes", "--tailscale-ip", "100.64.0.9",
                        "--peers", peers)
        self.assertEqual(code, 0, out)
        self.assertEqual([p["name"] for p in load(self.opt("hub.json"))["peers"]],
                         ["o.b"])
        self.assertFalse(os.path.exists(self.opt("hub-peers.json")))
        unit = read(os.path.join(self.root, "etc/systemd/system/dripleaf-hub.service"))
        self.assertIn("InaccessiblePaths=-/opt/dripleaf/bots", unit)
        for bad in ([1, 2], {"x": 1}, [{"name": 5, "url": "x", "password": "y"}]):
            with open(peers, "w") as f:
                json.dump(bad, f)
            code, out = run(self.root, "--hub", "--yes", "--tailscale-ip", "100.64.0.9",
                            "--peers", peers)
            self.assertEqual(code, 1, bad)
            self.assertNotIn("unexpected", out, bad)
        # no bots and no peers: nothing to do
        code, out = run(self.root, "--hub", "--yes", "--tailscale-ip", "100.64.0.9")
        self.assertEqual(code, 1)
        self.assertIn("no bots", out)

    def test_ctrl_c_is_a_clean_stop(self):
        def interrupt(*a, **k):
            raise KeyboardInterrupt
        with mock.patch.object(setup, "add_bot", interrupt):
            code, out = run(self.root, "--add")
        self.assertEqual(code, 130)
        self.assertIn("Safe to rerun", out)

    def test_install_sh(self):
        sh = os.path.join(HERE, "..", "install.sh")
        self.assertEqual(subprocess.run(["sh", "-n", sh]).returncode, 0)


if __name__ == "__main__":
    unittest.main()
