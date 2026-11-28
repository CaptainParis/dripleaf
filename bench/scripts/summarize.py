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
