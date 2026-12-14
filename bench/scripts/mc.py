#!/usr/bin/env python3
"""Small helpers for the bench servers, used by run.sh.

  mc.py freeport                      print a free localhost TCP port
  mc.py wait-done LOG TIMEOUT         wait until the server log says Done
  mc.py cmd RCONPORT PASSWORD CMD...  send commands over RCON, print replies
  mc.py setup RCONPORT PASSWORD       gamerules for the bench (mobs off etc.)
  mc.py pregen RCONPORT PASSWORD X0 SPACING SPOTS RADIUS
                                      generate the chunks around every spot
"""

import socket
import struct
import sys
import time


def freeport():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


class Rcon:
    def __init__(self, port, password):
        self.s = socket.create_connection(("127.0.0.1", int(port)), timeout=30)
        self.id = 0
        rid, _ = self._req(3, password)
        if rid == -1:
            raise SystemExit("rcon: wrong password")

    def _req(self, kind, body):
        self.id += 1
        data = struct.pack("<ii", self.id, kind) + body.encode() + b"\0\0"
        self.s.sendall(struct.pack("<i", len(data)) + data)
        n = struct.unpack("<i", self._read(4))[0]
        buf = self._read(n)
        rid, _ = struct.unpack("<ii", buf[:8])
        return rid, buf[8:-2].decode("utf-8", "replace")

    def _read(self, n):
        out = b""
        while len(out) < n:
            chunk = self.s.recv(n - len(out))
            if not chunk:
                raise ConnectionError("rcon closed")
            out += chunk
        return out

    def cmd(self, c):
        return self._req(2, c)[1]


def wait_done(log, timeout):
    end = time.time() + float(timeout)
    while time.time() < end:
        try:
            with open(log, errors="replace") as f:
                text = f.read()
            if "Done (" in text and "For help, type" in text:
                return
            if "Failed to start" in text or "Exception in server tick loop" in text:
                raise SystemExit("server failed to start, see " + log)
        except FileNotFoundError:
            pass
        time.sleep(0.5)
    raise SystemExit("server did not start within %s s" % timeout)


# old name, new name (26.x renamed game rules to snake_case)
GAMERULES = [
    ("doMobSpawning", "spawn_mobs", "false"),
    ("doPatrolSpawning", "spawn_patrols", "false"),
    ("doTraderSpawning", "spawn_wandering_traders", "false"),
    ("doWardenSpawning", "spawn_wardens", "false"),
    ("doInsomnia", "spawn_phantoms", "false"),
    ("doDaylightCycle", "advance_time", "false"),
    ("doWeatherCycle", "advance_weather", "false"),
    ("announceAdvancements", "show_advancement_messages", "false"),
    ("spawnChunkRadius", "spawn_chunk_radius", "0"),
]


def setup(r):
    out = []
    for old, new, value in GAMERULES:
        reply = r.cmd("gamerule %s %s" % (old, value))
        used = old
        if not ok(reply):
            reply = r.cmd("gamerule %s %s" % (new, value))
            used = new
        out.append("%s=%s: %s" % (used, value, reply.strip()))
    out.append("time set noon: " + r.cmd("time set noon").strip())
    out.append("weather clear: " + r.cmd("weather clear").strip())
    return out


def ok(reply):
    low = reply.lower()
    return not ("unknown" in low or "incorrect" in low or "invalid" in low or "expected" in low)


def pregen(r, x0, spacing, spots, radius):
    """Force-load the chunks around each spot until they are loaded, then let
    them go. Spot s is at block (x0 + s*spacing + 8, 8), as in the bench."""
    t0 = time.time()
    batch = 4
    for first in range(0, spots, batch):
        group = list(range(first, min(first + batch, spots)))
        for s in group:
            cx = (x0 + s * spacing + 8) >> 4
            for dz in range(-radius, radius + 1, 7):
                z1 = dz
                z2 = min(dz + 6, radius)
                r.cmd("forceload add %d %d %d %d" % ((cx - radius) * 16, z1 * 16, (cx + radius) * 16, z2 * 16))
        for s in group:
            cx = (x0 + s * spacing + 8) >> 4
            pending = [(cx + dx, dz) for dx in range(-radius, radius + 1) for dz in range(-radius, radius + 1)]
            end = time.time() + 600
            while pending and time.time() < end:
                pending = [p for p in pending if "passed" not in r.cmd("execute if loaded %d 0 %d" % (p[0] * 16, p[1] * 16)).lower()]
                if pending:
                    time.sleep(0.5)
            if pending:
                raise SystemExit("pregen: %d chunks of spot %d never loaded" % (len(pending), s))
        r.cmd("forceload remove all")
        print("pregen: spots %d-%d done, %.0f s" % (group[0], group[-1], time.time() - t0), flush=True)
    print(r.cmd("save-all flush"))


def main():
    a = sys.argv[1:]
    if not a:
        raise SystemExit(__doc__)
    if a[0] == "freeport":
        print(freeport())
    elif a[0] == "wait-done":
        wait_done(a[1], a[2])
    elif a[0] == "cmd":
        r = Rcon(a[1], a[2])
        for c in a[3:]:
            print(r.cmd(c))
    elif a[0] == "setup":
        for line in setup(Rcon(a[1], a[2])):
            print(line)
    elif a[0] == "pregen":
        pregen(Rcon(a[1], a[2]), int(a[3]), int(a[4]), int(a[5]), int(a[6]))
    else:
        raise SystemExit(__doc__)


if __name__ == "__main__":
    main()
