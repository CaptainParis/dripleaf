#!/usr/bin/env python3
"""The server bench's scenario for bots that run in other processes (the
ZenithProxy rows), measured from outside through /proc. Used by run.sh.

  external.py scenario --pids P1,P2 --names bench00,bench01 --rcon PORT
              --out FILE [--build B --rep R --reconnects K --gclogs F1,F2 ...]
      the same phases, timings and RCON commands as src/main.rs: join, settle
      15 s, idle 60 s, 24 teleports 5 s apart, 30 s after, then K kicks; the
      JSON has the same phase fields as the bench binary's (no live heap: the
      processes aren't ours), plus the JVM heap from the GC logs if given
  external.py zenith-config DIR CHANNEL VERSION USERNAME SERVER_PORT BIND_PORT
      write config.json and launch_config.json for one ZenithProxy instance
      from the templates in bench/zenith/
  external.py netcheck
      try outbound connections; print what happened, exit 0 only if every
      one failed (the bench's network namespace has nothing but loopback)
  external.py offline-uuid NAME
      the offline-mode UUID of a player name
"""

import hashlib
import json
import os
import re
import socket
import sys
import time
import uuid
from datetime import datetime

sys.dont_write_bytecode = True
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mc import Rcon  # noqa: E402

HERE = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
HZ = os.sysconf("SC_CLK_TCK")


def offline_uuid(name):
    h = bytearray(hashlib.md5(("OfflinePlayer:" + name).encode()).digest())
    h[6] = (h[6] & 0x0F) | 0x30
    h[8] = (h[8] & 0x3F) | 0x80
    return str(uuid.UUID(bytes=bytes(h)))


def zenith_config(d, channel, version, username, server_port, bind_port):
    os.makedirs(d, exist_ok=True)
    subs = {
        "@USERNAME@": username,
        "@UUID@": offline_uuid(username),
        "@SERVER_PORT@": str(server_port),
        "@BIND_PORT@": str(bind_port),
        "@CHANNEL@": channel,
        "@VERSION@": version,
    }
    for name in ("config.json", "launch_config.json"):
        with open(os.path.join(HERE, "zenith", name + ".in")) as f:
            text = f.read()
        for k, v in subs.items():
            text = text.replace(k, v)
        json.loads(text)  # must stay valid JSON
        with open(os.path.join(d, name), "w") as f:
            f.write(text)


def netcheck():
    tries = [("1.1.1.1", 443), ("8.8.8.8", 53), ("140.82.112.3", 443), ("github.com", 443)]
    blocked = True
    for host, port in tries:
        try:
            s = socket.create_connection((host, port), timeout=3)
            s.close()
            print(f"outbound {host}:{port}: CONNECTED")
            blocked = False
        except OSError as e:
            print(f"outbound {host}:{port}: failed ({e.__class__.__name__}: {e})")
    try:
        s = socket.create_connection(("127.0.0.1", 9), timeout=1)
        s.close()
    except OSError as e:
        print(f"loopback 127.0.0.1:9: {e.__class__.__name__} (loopback is up: refused, not unreachable)")
    return 0 if blocked else 1


# ---- /proc ----

def rss(pid):
    try:
        with open(f"/proc/{pid}/status") as f:
            for line in f:
                if line.startswith("VmRSS:"):
                    return int(line.split()[1]) * 1024
    except OSError:
        pass
    return 0


def cpu(pid):
    try:
        with open(f"/proc/{pid}/stat") as f:
            s = f.read()
        rest = s[s.rfind(")") + 2:].split()
        return (int(rest[11]) + int(rest[12])) / HZ
    except (OSError, IndexError, ValueError):
        return 0.0


def threads(pid):
    try:
        with open(f"/proc/{pid}/status") as f:
            for line in f:
                if line.startswith("Threads:"):
                    return int(line.split()[1])
    except OSError:
        pass
    return 0


# ---- JVM heap from unified GC logs (-Xlog:gc:file=...:time) ----

GC_RE = re.compile(r"^\[([^\]]+)\].*?(\d+)M->(\d+)M\((\d+)M\)")


def gc_events(path):
    """(unix time, heap before MiB, heap after MiB, committed MiB) per GC."""
    out = []
    try:
        with open(path, errors="replace") as f:
            for line in f:
                m = GC_RE.match(line)
                if not m:
                    continue
                try:
                    t = datetime.strptime(m.group(1), "%Y-%m-%dT%H:%M:%S.%f%z").timestamp()
                except ValueError:
                    continue
                out.append((t, int(m.group(2)), int(m.group(3)), int(m.group(4))))
    except OSError:
        pass
    return out


def heap_summary(logs, t_from, t_to):
    """Summed over the processes: the last heap after GC up to t_to, the
    largest committed heap in the window, and GCs in the window."""
    if not logs:
        return None
    after_last, committed_max, count = 0, 0, 0
    for path in logs:
        ev = gc_events(path)
        before = [e for e in ev if e[0] <= t_to]
        inside = [e for e in before if e[0] >= t_from]
        if before:
            after_last += before[-1][2]
        committed_max += max((e[3] for e in inside), default=before[-1][3] if before else 0)
        count += len(inside)
    return {"after_gc_mib": after_last, "committed_max_mib": committed_max, "gcs": count}


# ---- the scenario (mirrors src/main.rs) ----

class Run:
    def __init__(self, a):
        self.a = a
        self.pids = [int(p) for p in a["pids"].split(",") if p]
        self.t0 = time.monotonic()
        self.wall0 = time.time()
        self.samples = []
        self.doc = {
            "build": a.get("build", "external"), "mc": a.get("mc", "1.21.4"),
            "n": len(self.pids) if a.get("n") is None else int(a["n"]),
            "rep": int(a.get("rep", 1)), "api": "external process", "processes": len(self.pids),
            "started_unix": int(self.wall0), "phases": {}, "failures": [], "complete": False,
        }
        self.gclogs = [g for g in a.get("gclogs", "").split(",") if g]

    def sample(self, phase):
        s = {
            "t": time.monotonic() - self.t0, "wall": time.time(), "phase": phase,
            "rss": sum(rss(p) for p in self.pids), "cpu": sum(cpu(p) for p in self.pids),
            "alive": sum(1 for p in self.pids if os.path.exists(f"/proc/{p}")),
        }
        self.samples.append(s)
        return s

    def sample_for(self, phase, secs):
        out = []
        start = time.monotonic()
        for i in range(1, secs + 1):
            nxt = start + i
            time.sleep(max(0.0, nxt - time.monotonic()))
            out.append(self.sample(phase))
        return out

    def save(self):
        self.doc["samples"] = self.samples
        self.doc["totals"] = {"wall_seconds": time.monotonic() - self.t0}
        tmp = self.a["out"] + ".tmp"
        with open(tmp, "w") as f:
            json.dump(self.doc, f, indent=1)
        os.replace(tmp, self.a["out"])

    def note(self, msg):
        print(f"[external] {msg}", file=sys.stderr)
        self.doc["failures"].append(msg)

    def summarize(self, name, first, s):
        n = self.doc["n"]
        last = s[-1] if s else first
        wall = last["t"] - first["t"]
        c = last["cpu"] - first["cpu"]
        mean = (lambda k: sum(x[k] for x in s) / len(s)) if s else (lambda k: 0)
        out = {
            "phase": name, "seconds": wall,
            "live_end": None, "live_mean": None, "live_max": None,
            "rss_end": last["rss"], "rss_mean": mean("rss"), "rss_max": max((x["rss"] for x in s), default=0),
            "cpu_seconds": c, "cpu_cores": c / wall if wall > 0 else 0,
            "cpu_ms_per_bot_per_s": c / wall / n * 1000 if wall > 0 else 0,
            "threads": sum(threads(p) for p in self.pids),
            "processes_alive_min": min((x["alive"] for x in s), default=0),
        }
        h = heap_summary(self.gclogs, first["wall"], last["wall"])
        if h:
            out["jvm_heap"] = h
        return out


def players(r):
    try:
        t = r.cmd("list")
    except OSError:
        return None
    m = re.search(r"There are (\d+)", t)
    return int(m.group(1)) if m else None


def wait_players(r, want, cap):
    end = time.monotonic() + cap
    last = 0
    while time.monotonic() < end:
        n = players(r)
        if n is not None:
            last = n
            if n == want:
                return True, n
        time.sleep(0.1)
    return False, last


def slope(xs, ys):
    n = len(xs)
    if n < 2:
        return 0.0
    mx, my = sum(xs) / n, sum(ys) / n
    den = sum((x - mx) ** 2 for x in xs)
    return 0.0 if den == 0 else sum((x - mx) * (y - my) for x, y in zip(xs, ys)) / den


def scenario(a):
    run = Run(a)
    names = a["names"].split(",")
    n = len(names)
    run.doc["n"] = n
    cfg = {k: int(a.get(k.replace("_", "-"), d)) for k, d in [
        ("settle", 15), ("idle", 60), ("move_steps", 24), ("move_every", 5), ("after_move", 30),
        ("reconnects", 100), ("spots", 40), ("spot_spacing", 512), ("spot_x0", 2048), ("tp_y", 180),
        ("join_timeout", 180)]}
    run.doc["config"] = cfg
    base = run.sample("base")
    run.doc["base"] = {"live": None, "rss": base["rss"]}
    run.save()
    r = Rcon(a["rcon"], a.get("rcon-password", "bench"))

    ok, got = wait_players(r, n, cfg["join_timeout"])
    run.doc["join_seconds"] = time.monotonic() - run.t0
    if not ok:
        run.note(f"only {got} of {n} bots joined within {cfg['join_timeout']} s")
        run.save()
        sys.exit(4)
    print(f"[external] {n} bots online after {run.doc['join_seconds']:.1f} s", file=sys.stderr)
    run.sample_for("settle", cfg["settle"])

    first = run.sample("idle_start")
    s = run.sample_for("idle", cfg["idle"])
    run.doc["phases"]["idle"] = run.summarize("idle", first, s)
    run.save()

    first = run.sample("move_start")
    allm = []
    tp_errors = 0
    for step in range(cfg["move_steps"]):
        for i, name in enumerate(names):
            x = cfg["spot_x0"] + ((i + step) % cfg["spots"]) * cfg["spot_spacing"] + 8
            try:
                r.cmd(f"tp {name} {x} {cfg['tp_y']} 8")
            except OSError:
                tp_errors += 1
        allm += run.sample_for("move", cfg["move_every"])
    run.doc["phases"]["move"] = run.summarize("move", first, allm)
    run.doc["phases"]["move"]["tp_errors"] = tp_errors
    run.save()

    first = run.sample("after_move_start")
    s = run.sample_for("after_move", cfg["after_move"])
    run.doc["phases"]["after_move"] = run.summarize("after_move", first, s)
    run.save()

    if cfg["reconnects"] > 0:
        first = run.sample("reconnect_start")
        cycles, rejoin, failed = [], [], None
        for c in range(1, cfg["reconnects"] + 1):
            kicked = time.monotonic()
            try:
                r.cmd("kick @a bench reconnect")
            except OSError:
                pass
            wait_players(r, 0, 5)
            ok, back = wait_players(r, n, 120)
            if not ok:
                failed = f"cycle {c}: only {back} of {n} bots back on the server within 120 s"
                break
            rejoin.append(time.monotonic() - kicked)
            time.sleep(2)
            cycles.append(run.sample("reconnect"))
            if c % 10 == 0:
                print(f"[external] reconnect cycle {c}", file=sys.stderr)
                run.save()
        if failed:
            run.note(failed)
        xs = list(range(1, len(cycles) + 1))
        rs = [x["rss"] for x in cycles]
        rr = run.summarize("reconnect", first, cycles)
        rr.update({
            "cycles_done": len(cycles), "kicks": len(cycles) * n,
            "rss_slope_per_cycle": slope(xs, rs), "cycle_rss": rs, "rejoin_seconds": rejoin,
            "seconds_per_cycle": (cycles[-1]["t"] - first["t"]) / len(cycles) if cycles else 0,
        })
        run.doc["phases"]["reconnect"] = rr
    run.doc["complete"] = True
    run.save()
    print(f"[external] done, wrote {a['out']}", file=sys.stderr)


def main():
    a = sys.argv[1:]
    if not a:
        raise SystemExit(__doc__)
    cmd, rest = a[0], a[1:]
    if cmd == "scenario":
        opts = {}
        it = iter(rest)
        for k in it:
            opts[k.lstrip("-")] = next(it)
        scenario(opts)
    elif cmd == "zenith-config":
        zenith_config(*rest)
    elif cmd == "netcheck":
        sys.exit(netcheck())
    elif cmd == "offline-uuid":
        print(offline_uuid(rest[0]))
    else:
        raise SystemExit(__doc__)


if __name__ == "__main__":
    main()
