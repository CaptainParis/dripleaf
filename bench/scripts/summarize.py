#!/usr/bin/env python3
"""Turn results/raw/*.json into results/RESULTS.md.

usage: summarize.py RESULTS_DIR [TREES_DIR]
"""

import filecmp
import glob
import json
import os
import statistics
import sys

BUILDS = ["upstream-1.21.4", "upstream-26.2", "dripleaf"]
TITLES = {
    "upstream-1.21.4": "upstream 0.11 (1.21.4)",
    "upstream-26.2": "upstream fork point (26.2)",
    "dripleaf": "Dripleaf (1.21.4)",
}
MIB = 1024 * 1024

res_dir = sys.argv[1]
trees = sys.argv[2] if len(sys.argv) > 2 else os.path.join(res_dir, "..", "trees")
servers = sys.argv[3] if len(sys.argv) > 3 else os.path.join(res_dir, "..", "servers")
raw = os.path.join(res_dir, "raw")


def server_log(path):
    """Joins and disconnect reasons from a server's console log."""
    if not os.path.exists(path):
        return None
    joins = 0
    reasons = {}
    for line in open(path, errors="replace"):
        if line.rstrip().endswith(" joined the game"):
            joins += 1
        elif " lost connection: " in line:
            why = line.split(" lost connection: ", 1)[1].strip()
            if "Internal Exception" in why:
                why = "bad packet from the bot: " + why.split("IOException: ")[-1][:140]
            reasons[why] = reasons.get(why, 0) + 1
    bad = sum(v for k, v in reasons.items() if k.startswith("bad packet"))
    return {"joins": joins, "disconnects": reasons, "bad_packet_kicks": bad}


def load_runs():
    runs = {}
    for f in sorted(glob.glob(os.path.join(raw, "server-*.json"))):
        d = json.load(open(f))
        exit_file = f[:-5] + ".exit"
        d["_exit"] = open(exit_file).read().strip() if os.path.exists(exit_file) else "?"
        name = os.path.basename(f)[len("server-"):-len(".json")]
        copy = os.path.join(raw, "server-%s.console.log" % name)
        d["server"] = server_log(copy if os.path.exists(copy) else os.path.join(servers, name, "console.log"))
        r = d.get("phases", {}).get("reconnect")
        if r and d["server"] and r.get("cycles_done"):
            # joins after the first login of every bot; 0.11 is kicked and rejoins more than once per cycle
            rejoins = d["server"]["joins"] - d["n"]
            r["rejoins"] = rejoins
            if rejoins > 0:
                r["live_per_rejoin_per_bot"] = r["live_slope_per_cycle_after_10"] * r["cycles_done"] / rejoins
        if r and r.get("kicks"):
            r["disconnect_ratio"] = 100.0 * r["disconnect_events"] / r["kicks"]
        runs.setdefault((d["build"], d["n"]), []).append(d)
    for v in runs.values():
        v.sort(key=lambda d: d["rep"])
    return runs


def get(d, path):
    for p in path.split("."):
        if d is None:
            return None
        d = d.get(p) if isinstance(d, dict) else None
    return d


def fmt(v, kind):
    if v is None:
        return "-"
    if kind == "mib":
        return "%.1f" % (v / MIB)
    if kind == "kib":
        return "%.1f" % (v / 1024)
    if kind == "int":
        return "%d" % v
    if kind == "s":
        return "%.1f" % v
    if kind == "ms":
        return "%.2f" % v
    if kind == "cores":
        return "%.3f" % v
    return str(v)


def cell(runs, key, path, kind, scale=1.0):
    vals = [get(d, path) for d in runs.get(key, [])]
    if not vals:
        return "not run"
    out = []
    for v in vals:
        out.append(fmt(v * scale if isinstance(v, (int, float)) else v, kind))
    return " / ".join(out)


def table(header, rows):
    lines = ["| " + " | ".join(header) + " |", "|" + "---|" * len(header)]
    for r in rows:
        lines.append("| " + " | ".join(r) + " |")
    return "\n".join(lines)


def server_table(runs, n, measures):
    rows = []
    for label, path, kind, scale in measures:
        rows.append([label] + [cell(runs, (b, n), path, kind, scale) for b in BUILDS])
    return table(["measure"] + [TITLES[b] for b in BUILDS], rows)


def per_bot(runs, n_big, path, kind, scale=1.0):
    """(big - one) / (n_big - 1) per repeat, and the 1-bot intercept."""
    rows_slope, rows_icpt = [], []
    for b in BUILDS:
        big = runs.get((b, n_big), [])
        one = runs.get((b, 1), [])
        s, i = [], []
        for d1, d2 in zip(one, big):
            v1, v2 = get(d1, path), get(d2, path)
            if v1 is None or v2 is None:
                s.append("-")
                i.append("-")
                continue
            slope = (v2 - v1) / (n_big - 1)
            s.append(fmt(slope * scale, kind))
            i.append(fmt((v1 - slope) * scale, kind))
        rows_slope.append(" / ".join(s) or "not run")
        rows_icpt.append(" / ".join(i) or "not run")
    return rows_slope, rows_icpt


def status_rows(runs, n):
    rows = []
    r = ["finished all phases"]
    for b in BUILDS:
        ds = runs.get((b, n), [])
        r.append(" / ".join("yes" if d.get("complete") else "NO (exit %s)" % d["_exit"] for d in ds) or "not run")
    rows.append(r)
    return rows


def fmt_ns(ns):
    if ns is None:
        return "-"
    if ns >= 1e9:
        return "%.2f s" % (ns / 1e9)
    if ns >= 1e6:
        return "%.2f ms" % (ns / 1e6)
    if ns >= 1e3:
        return "%.2f µs" % (ns / 1e3)
    return "%.1f ns" % ns


def shared_section():
    data = {}
    for b in BUILDS:
        f = os.path.join(raw, "shared-%s.json" % b)
        if os.path.exists(f):
            data[b] = json.load(open(f))
    if not data:
        return "No shared bench results.\n"
    names = sorted(set().union(*[set(d["benches"]) for d in data.values()]))
    rows = []
    for name in names:
        r = [name.replace("shared/", "")]
        for b in BUILDS:
            e = data.get(b, {}).get("benches", {}).get(name)
            r.append("%s (%s to %s)" % (fmt_ns(e["mean_ns"]), fmt_ns(e["mean_lo_ns"]), fmt_ns(e["mean_hi_ns"])) if e else "n/a")
        rows.append(r)
    return (
        "`benches/shared.rs` in this crate: the same code in every build, with the same Cargo profile. "
        "Mean time per iteration with its 95 % interval.\n\n"
        "- `physics (200 ticks)`: azalea's own simulation app (`SimulationSet`) with one player standing on a stone "
        "floor, ticked 200 times (each tick runs the app's Update and GameTick schedules). The player doesn't move, "
        "so this is mostly the cost of a client tick in the ECS, not movement math.\n"
        "- `section_read/*`: decode one chunk section from the same bytes in the 1.21.4 format. Not run on 26.2, "
        "which reads sections differently.\n\n"
        + table(["bench"] + [TITLES[b] for b in BUILDS], rows) + "\n"
    )


def micro_section(trees_dir):
    data = {}
    for b in BUILDS:
        f = os.path.join(raw, "micro-%s.json" % b)
        if os.path.exists(f):
            data[b] = json.load(open(f))
    if not data:
        return "No micro bench results.\n"
    names = sorted(set().union(*[set(d["benches"]) for d in data.values()]))
    files = {
        "azalea/benches/physics.rs": "physics",
        "azalea/benches/pathfinder.rs": "pathfinder",
        "azalea-world/benches/chunks.rs": "chunks",
        "azalea-crypto/benches/my_benchmark.rs": "crypto",
        "azalea-protocol/benches/read.rs": "protocol read",
        "azalea-block/benches/block.rs": "block",
        "azalea/benches/checks.rs": "checks",
    }
    same = []
    for path, label in files.items():
        present = [b for b in BUILDS if os.path.exists(os.path.join(trees_dir, b, path))]
        if len(present) < 2:
            same.append("- %s (`%s`): only in %s" % (label, path, ", ".join(present) or "none"))
            continue
        groups = []
        for b in present:
            for g in groups:
                if filecmp.cmp(os.path.join(trees_dir, g[0], path), os.path.join(trees_dir, b, path), shallow=False):
                    g.append(b)
                    break
            else:
                groups.append([b])
        missing = [b for b in BUILDS if b not in present]
        text = "same source in all present trees" if len(groups) == 1 else "source differs: " + " | ".join("{" + ", ".join(g) + "}" for g in groups)
        if missing:
            text += "; missing in " + ", ".join(missing)
        same.append("- %s (`%s`): %s" % (label, path, text))

    def t(ns):
        if ns is None:
            return "-"
        if ns >= 1e9:
            return "%.2f s" % (ns / 1e9)
        if ns >= 1e6:
            return "%.2f ms" % (ns / 1e6)
        if ns >= 1e3:
            return "%.2f µs" % (ns / 1e3)
        return "%.1f ns" % ns

    rows = []
    for name in names:
        r = [name.replace("|", "/")]
        for b in BUILDS:
            e = data.get(b, {}).get("benches", {}).get(name)
            r.append(t(e["mean_ns"]) if e else "-")
        rows.append(r)
    tcs = ", ".join("%s: `%s`" % (b, data[b]["toolchain"]) for b in BUILDS if b in data)
    return (
        "Mean time per iteration (Criterion). Each column is that tree's own copy of the bench, built with that tree's own "
        "Cargo profile and toolchain (%s). Lower is better. A dash means the bench is not in that tree.\n\n" % tcs
        + table(["bench"] + [TITLES[b] for b in BUILDS], rows)
        + "\n\nBench sources compared between trees:\n\n" + "\n".join(same) + "\n"
    )


# ---- the ZenithProxy comparison (run.sh step zenith) ----

ZROWS = ["plain", "proxy", "zenith-java", "zenith-native"]
ZTITLES = {
    "plain": "Dripleaf bot",
    "proxy": "Dripleaf bot + passthrough proxy",
    "zenith-java": "ZenithProxy (JVM)",
    "zenith-native": "ZenithProxy (native)",
    "direct": "no proxy (client joins the server)",
}
AROWS = ["direct", "proxy", "zenith-java", "zenith-native"]


def load_zenith():
    runs = {}
    for f in sorted(glob.glob(os.path.join(raw, "steady-*-n*-r*.json"))):
        base = os.path.basename(f)[len("steady-"):-len(".json")]
        row, n, rep = base.rsplit("-", 2)
        d = json.load(open(f))
        ef = f[:-5] + ".exit"
        d["_exit"] = open(ef).read().strip() if os.path.exists(ef) else "?"
        runs.setdefault((row, int(n[1:])), []).append(d)
    for v in runs.values():
        v.sort(key=lambda d: d["rep"])
    return runs


def load_attach():
    runs = {}
    for f in sorted(glob.glob(os.path.join(raw, "attach-*-r*.json"))):
        if f.endswith(".bot.json"):
            continue
        base = os.path.basename(f)[len("attach-"):-len(".json")]
        row, rep = base.rsplit("-", 1)
        d = json.load(open(f))
        runs.setdefault(row, []).append(d)
    for v in runs.values():
        v.sort(key=lambda d: d["rep"])
    return runs


def zcell(runs, key, fn, kind):
    ds = runs.get(key, [])
    if not ds:
        return "not run"
    out = []
    for d in ds:
        try:
            v = fn(d)
        except (KeyError, TypeError, ZeroDivisionError, statistics.StatisticsError):
            v = None
        out.append(fmt(v, kind))
    return " / ".join(out)


def ph(name, field, per_account=False):
    def f(d):
        v = d["phases"][name][field]
        return v / d["n"] if per_account else v
    return f


def median_rejoin(d):
    return statistics.median(d["phases"]["reconnect"]["rejoin_seconds"])


def heap(name):
    def f(d):
        h = d["phases"][name].get("jvm_heap")
        return h["after_gc_mib"] * MIB if h else None
    return f


def zenith_steady(runs, n):
    m = [
        ("RSS at the end of idle, MiB", ph("idle", "rss_end"), "mib"),
        ("RSS, highest while moving, MiB", ph("move", "rss_max"), "mib"),
        ("RSS 30 s after moving, MiB", ph("after_move", "rss_end"), "mib"),
        ("RSS after the reconnect loop, MiB", ph("reconnect", "rss_end"), "mib"),
    ]
    if n > 1:
        m.append(("RSS 30 s after moving, per account, MiB", ph("after_move", "rss_end", True), "mib"))
    m += [
        ("JVM heap after the last GC, after moving, MiB", heap("after_move"), "mib"),
        ("CPU idle, ms per account per s", ph("idle", "cpu_ms_per_bot_per_s"), "ms"),
        ("CPU moving, ms per account per s", ph("move", "cpu_ms_per_bot_per_s"), "ms"),
        ("CPU after moving, ms per account per s", ph("after_move", "cpu_ms_per_bot_per_s"), "ms"),
        ("CPU in the reconnect loop, ms per account per s", ph("reconnect", "cpu_ms_per_bot_per_s"), "ms"),
        ("reconnect cycles done", ph("reconnect", "cycles_done"), "int"),
        ("rejoin time, median, s (kick to all listed again)", median_rejoin, "s"),
        ("threads (all processes)", ph("after_move", "threads"), "int"),
        ("processes", lambda d: d.get("processes", 1), "int"),
        ("finished all phases", lambda d: "yes" if d.get("complete") else "NO (exit %s)" % d["_exit"], "str"),
    ]
    rows = [[label] + [zcell(runs, (r, n), fn, kind) for r in ZROWS] for label, fn, kind in m]
    return table(["measure"] + [ZTITLES[r] for r in ZROWS], rows)


def zenith_more(runs, n_big):
    """(N - 1 account) / (N - 1) per repeat for a few measures."""
    m = [
        ("RSS 30 s after moving, MiB", ph("after_move", "rss_end"), "mib"),
        ("RSS, highest while moving, MiB", ph("move", "rss_max"), "mib"),
        ("CPU moving, ms per s", lambda d: d["phases"]["move"]["cpu_cores"] * 1000, "ms"),
    ]
    rows = []
    for label, fn, kind in m:
        r = [label]
        for row in ZROWS:
            big, one = runs.get((row, n_big), []), runs.get((row, 1), [])
            vals = []
            for d1, d2 in zip(one, big):
                try:
                    vals.append(fmt((fn(d2) - fn(d1)) / (n_big - 1), kind))
                except (KeyError, TypeError):
                    vals.append("-")
            r.append(" / ".join(vals) or "not run")
        rows.append(r)
    return table(["one more account"] + [ZTITLES[r] for r in ZROWS], rows)


def cycles_of(d, ok_only=True):
    return [c for c in d.get("cycles", []) if not ok_only or not c.get("error")]


def amed(fn, skip_first=False):
    def f(d):
        cs = cycles_of(d)
        if skip_first:
            cs = [c for c in cs if c["cycle"] > 1]
        vals = [fn(c) for c in cs if fn(c) is not None]
        return statistics.median(vals) if vals else None
    return f


def first_cycle(fn):
    def f(d):
        cs = [c for c in d.get("cycles", []) if c["cycle"] == 1 and not c.get("error")]
        return fn(cs[0]) if cs else None
    return f


def attach_table(runs):
    def ms(k):
        return lambda c: c["ms"].get(k)

    def proxy_rss_growth(d):
        cs = d.get("cycles", [])
        if not cs or not d.get("pids"):
            return None
        return cs[-1]["proxy"]["rss_after"] - cs[0]["proxy"]["rss_before"]

    def proxy_field(k, which):
        def f(d):
            cs = d.get("cycles", [])
            if not cs or not d.get("pids"):
                return None
            return (cs[0] if which == "first" else cs[-1])["proxy"][k]
        return f

    def peak(d):
        cs = d.get("cycles", [])
        if not cs or not d.get("pids"):
            return None
        return max(c["proxy"]["rss_peak_attached"] for c in cs)

    def count(pred):
        return lambda d: sum(1 for c in d.get("cycles", []) if pred(c))

    def count_acct(pred):
        # nothing to compare when the client joins as itself
        return lambda d: None if not d.get("account") else sum(1 for c in d.get("cycles", []) if pred(c))

    m = [
        ("cycles without an error (of %s)" % "/".join(str(len(d.get("cycles", []))) for d in next(iter(runs.values()), [])),
         count(lambda c: not c.get("error")), "int"),
        ("connect to in play (game login packet), ms, median", amed(ms("play")), "ms0"),
        ("connect to own position, ms, median", amed(ms("position")), "ms0"),
        ("connect to first chunk, ms, median", amed(ms("first_chunk")), "ms0"),
        ("connect to last chunk of the view, ms, median", amed(ms("last_chunk")), "ms0"),
        ("the same, first cycle only, ms", first_cycle(ms("last_chunk")), "ms0"),
        ("the same, cycles 2 and later, median, ms", amed(ms("last_chunk"), True), "ms0"),
        ("chunks received, median", amed(lambda c: c["chunks"]["unique"]), "int"),
        ("of them in the 15 x 15 square around the player, median", amed(lambda c: c["chunks"]["in_view"]), "int"),
        ("chunks received twice, total", lambda d: sum(c["chunks"]["packets"] - c["chunks"]["unique"] for c in cycles_of(d)), "int"),
        ("KiB received up to the view loaded, median", amed(lambda c: c["bytes"].get("to_view_loaded")), "kib"),
        ("KiB received in login and configuration, median", amed(lambda c: c["bytes"].get("login_config")), "kib"),
        ("position matches the server's (cycles)", count_acct(lambda c: c["position"]["delta"] is not None and c["position"]["delta"] < 0.01), "int"),
        ("inventory slots match (cycles)", count_acct(lambda c: c["inventory"]["ok"] is True), "int"),
        ("account still online 10 s after the client left (cycles)", count_acct(lambda c: c["account_online_after"] is True), "int"),
        ("cycles with a \"world refresh skipped\" notice", count(lambda c: any("refresh skipped" in t for t in c.get("chat", []))), "int"),
        ("proxy CPU while attached, s per cycle, median", amed(lambda c: c["proxy"]["cpu_attached_s"]), "ms"),
        ("proxy CPU in the 10 s after, s per cycle, median", amed(lambda c: c["proxy"]["cpu_after_s"]), "ms"),
        ("proxy RSS before the first attach, MiB", proxy_field("rss_before", "first"), "mib"),
        ("proxy RSS, highest while attached, MiB", peak, "mib"),
        ("proxy RSS after the last detach, MiB", proxy_field("rss_after", "last"), "mib"),
        ("proxy RSS growth over all cycles, MiB", proxy_rss_growth, "mib"),
    ]
    rows = []
    for label, fn, kind in m:
        r = [label]
        for row in AROWS:
            ds = runs.get(row, [])
            if not ds:
                r.append("not run")
                continue
            vals = []
            for d in ds:
                try:
                    v = fn(d)
                except (KeyError, TypeError, statistics.StatisticsError):
                    v = None
                vals.append("-" if v is None else ("%.0f" % v if kind == "ms0" else fmt(v, kind)))
            r.append(" / ".join(vals))
        rows.append(r)
    return table(["measure"] + [ZTITLES[r] for r in AROWS], rows)


def zenith_section(machine):
    runs = load_zenith()
    att = load_attach()
    if not runs and not att:
        return ""
    out = ["## ZenithProxy comparison", ""]
    out.append("One account is the unit. Dripleaf runs every account in one process; ZenithProxy runs one "
               "process per account, so its numbers are summed over its processes. Memory is resident memory "
               "(RSS) of the processes from `/proc`, CPU is user plus system time. Each cell shows both repeats "
               "(`run 1 / run 2`). Every run is in a network namespace that has only loopback.")
    out.append("")
    out.append("- ZenithProxy %s; JVM build on %s with the flags of its launcher (`-Xmx300M`, G1); native "
               "build with `-Xmx225M`" % (machine.get("zenith", "?"), machine.get("java_zenith", "?")))
    out.append("- Dripleaf: the bench binary on the dripleaf tree (`%s`); the proxy row adds Dripleaf's "
               "passthrough proxy (`dripleaf-proxy`) with an attach listener per account" % machine.get("rev_dripleaf", "?"))
    out.append("")
    ns = sorted({n for (_, n) in runs})
    for n in ns:
        out.append("### Steady state, %d account%s" % (n, "" if n == 1 else "s"))
        out.append("")
        out.append(zenith_steady(runs, n))
        out.append("")
    if len(ns) > 1:
        out.append("### Cost of one more account")
        out.append("")
        out.append("(value at %d accounts - value at 1) / %d, per repeat." % (ns[-1], ns[-1] - 1))
        out.append("")
        out.append(zenith_more(runs, ns[-1]))
        out.append("")
    if att:
        out.append("### Passthrough handover (attach)")
        out.append("")
        out.append("A scripted 1.21.4 client joins the proxy while the account stands in the world, waits until "
                   "no new chunk came for 2 s, stays 5 s, and leaves; then 10 s of watching. Times are from the "
                   "start of the TCP connect. Medians over the cycles of each repeat. The first column is the "
                   "same client joining the server itself, as a reference for what vanilla sends.")
        out.append("")
        out.append(attach_table(att))
        out.append("")
        errs = []
        for row, ds in sorted(att.items()):
            for d in ds:
                for c in d.get("cycles", []):
                    if c.get("error"):
                        errs.append("- attach %s, run %d, cycle %d: %s" % (row, d["rep"], c["cycle"], c["error"]))
        if errs:
            out.append("Attach errors:")
            out.append("")
            out += errs
            out.append("")
    fails = []
    for (row, n), ds in sorted(runs.items()):
        for d in ds:
            for f in d.get("failures", []):
                fails.append("- %s, %d accounts, run %d: %s" % (row, n, d["rep"], f))
    if fails:
        out.append("Failures in the comparison runs:")
        out.append("")
        out += fails
        out.append("")
    return "\n".join(out)


def main():
    runs = load_runs()
    n_big = max([n for (_, n) in runs] or [20])
    machine = {}
    mf = os.path.join(res_dir, "machine.txt")
    if os.path.exists(mf):
        for line in open(mf):
            if "=" in line:
                k, v = line.rstrip("\n").split("=", 1)
                machine[k] = v

    out = ["# Benchmark results", ""]
    out.append("Three builds, same bench code, same seed and scenario. Every server cell shows each repeat, "
               "in order (`run 1 / run 2`). Only the bot process is measured, not the server.")
    out.append("")
    out.append("- upstream 0.11 (1.21.4): azalea `%s`, Minecraft 1.21.4" % machine.get("rev_upstream-1.21.4", "?"))
    out.append("- upstream fork point (26.2): azalea `%s`, Minecraft 26.2" % machine.get("rev_upstream-26.2", "?"))
    out.append("- Dripleaf (1.21.4): `%s`, Minecraft 1.21.4" % machine.get("rev_dripleaf", "?"))
    out.append("")
    out.append("## Machine")
    out.append("")
    for k in ["cpu", "cores", "mem", "os", "kernel"]:
        out.append("- %s: %s" % (k, machine.get(k, "?")))
    for b in BUILDS:
        out.append("- rustc for %s: %s" % (b, machine.get("rustc_" + b, "?")))
    out.append("- server java: 1.21.4 on %s; 26.2 on %s" % (machine.get("java_1.21.4", "?"), machine.get("java_26.2", "?")))
    out.append("")

    out.append("## Server run, %d bots" % n_big)
    out.append("")
    out.append("Memory in MiB for the whole bot process. Live heap is what the counting allocator says is allocated "
               "and not freed. CPU is user plus system time of the bot process.")
    out.append("")
    m = [
        ("time until all bots joined (s)", "join_seconds", "s", 1),
        ("idle: live heap (MiB)", "phases.idle.live_end", "mib", 1),
        ("idle: RSS (MiB)", "phases.idle.rss_end", "mib", 1),
        ("idle: CPU (ms per bot per second)", "phases.idle.cpu_ms_per_bot_per_s", "ms", 1),
        ("moving: live heap at end (MiB)", "phases.move.live_end", "mib", 1),
        ("moving: live heap peak (MiB)", "phases.move.live_peak_exact", "mib", 1),
        ("moving: RSS at end (MiB)", "phases.move.rss_end", "mib", 1),
        ("moving: RSS peak (MiB)", "phases.move.rss_max", "mib", 1),
        ("moving: CPU (ms per bot per second)", "phases.move.cpu_ms_per_bot_per_s", "ms", 1),
        ("moving: chunk packets received", "phases.move.chunk_packets", "int", 1),
        ("moving: chunks alive in the shared world at end", "phases.move.world_chunks.alive", "int", 1),
        ("moving: entries in the shared chunk map at end", "phases.move.world_chunks.map_entries", "int", 1),
        ("30 s after moving: live heap (MiB)", "phases.after_move.live_end", "mib", 1),
        ("30 s after moving: RSS (MiB)", "phases.after_move.rss_end", "mib", 1),
        ("reconnect: cycles done", "phases.reconnect.cycles_done", "int", 1),
        ("reconnect: live heap kept per bot per reconnect (KiB)", "phases.reconnect.live_slope_per_bot_reconnect", "kib", 1),
        ("reconnect: joins seen by the server after the first", "phases.reconnect.rejoins", "int", 1),
        ("server disconnected a bot for a bad packet, whole run (times)", "server.bad_packet_kicks", "int", 1),
        ("reconnect: live heap kept per bot per actual rejoin (KiB)", "phases.reconnect.live_per_rejoin_per_bot", "kib", 1),
        ("reconnect: live heap after last cycle (MiB)", "phases.reconnect.live_end", "mib", 1),
        ("reconnect: RSS growth per cycle, all bots (KiB)", "phases.reconnect.rss_slope_per_cycle", "kib", 1),
        ("reconnect: RSS after last cycle (MiB)", "phases.reconnect.rss_end", "mib", 1),
        ("reconnect: seconds per cycle", "phases.reconnect.seconds_per_cycle", "s", 1),
        ("reconnect: Event::Disconnect events per 100 bench kicks (server kicks for bad packets add more)", "phases.reconnect.disconnect_ratio", "s", 1),
        ("reconnect: CPU (ms per bot per second)", "phases.reconnect.cpu_ms_per_bot_per_s", "ms", 1),
        ("threads at end", "phases.after_move.threads", "int", 1),
    ]
    out.append(server_table(runs, n_big, m))
    out.append("")
    out.append(table(["status"] + [TITLES[b] for b in BUILDS], status_rows(runs, n_big)))
    out.append("")

    out.append("## Server run, 1 bot")
    out.append("")
    m1 = [x for x in m if not x[1].startswith("phases.reconnect")]
    out.append(server_table(runs, 1, m1))
    out.append("")
    out.append(table(["status"] + [TITLES[b] for b in BUILDS], status_rows(runs, 1)))
    out.append("")

    out.append("## Cost of one more bot")
    out.append("")
    out.append("Per bot = (value at %d bots - value at 1 bot) / %d, per repeat. Base = what is left at zero bots "
               "(the 1-bot value minus one bot)." % (n_big, n_big - 1))
    out.append("")
    rows = []
    for label, path, kind in [
        ("idle live heap (MiB)", "phases.idle.live_end", "mib"),
        ("idle RSS (MiB)", "phases.idle.rss_end", "mib"),
        ("moving live heap at end (MiB)", "phases.move.live_end", "mib"),
        ("moving live heap peak (MiB)", "phases.move.live_peak_exact", "mib"),
        ("moving RSS at end (MiB)", "phases.move.rss_end", "mib"),
        ("after moving live heap (MiB)", "phases.after_move.live_end", "mib"),
        ("idle CPU (ms of CPU per second)", "phases.idle.cpu_seconds", "ms"),
        ("moving CPU (ms of CPU per second)", "phases.move.cpu_seconds", "ms"),
    ]:
        scale = 1.0
        if path.endswith("cpu_seconds"):
            # cpu seconds over the phase -> ms per second
            phase = path.split(".")[1]
            secs = {"idle": 60.0, "move": 120.0}[phase]
            scale = 1000.0 / secs
        s, i = per_bot(runs, n_big, path, kind, scale)
        rows.append(["per bot: " + label] + s)
        rows.append(["base: " + label] + i)
    out.append(table(["measure"] + [TITLES[b] for b in BUILDS], rows))
    out.append("")

    out.append("## Micro benches, same code in every build")
    out.append("")
    out.append(shared_section())
    out.append("")
    out.append("## Micro benches, each tree's own")
    out.append("")
    out.append(micro_section(trees))
    out.append("")

    fails = []
    for (b, n), ds in sorted(runs.items()):
        for d in ds:
            for f in d.get("failures", []):
                fails.append("- %s, %d bots, run %d: %s" % (b, n, d["rep"], f))
            for k, v in sorted((d.get("server") or {}).get("disconnects", {}).items()):
                if k.startswith("bad packet"):
                    fails.append("- %s, %d bots, run %d: the server disconnected a bot %d times: %s" % (b, n, d["rep"], v, k))
            for f in d.get("library_notes", []):
                fails.append("- %s, %d bots, run %d (library): %s" % (b, n, d["rep"], f))
    z = zenith_section(machine)
    if z:
        out.append(z)

    out.append("## Failures and errors seen")
    out.append("")
    out.append("\n".join(fails) if fails else "None.")
    out.append("")

    notes = os.path.join(res_dir, "notes.md")
    if os.path.exists(notes):
        out.append(open(notes).read())

    with open(os.path.join(res_dir, "RESULTS.md"), "w") as f:
        f.write("\n".join(out) + "\n")
    print("wrote", os.path.join(res_dir, "RESULTS.md"))


main()
