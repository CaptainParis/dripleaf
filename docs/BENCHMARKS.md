# Benchmarks

Dripleaf `4be52f39` (1.21.4), azalea main `0fdf1fc7` (26.4), ZenithProxy 3.8.3 (1.21.4). Local vanilla server, 2 runs per cell (`run 1 / run 2`). Suite: [`bench/`](../bench).

## Dripleaf vs azalea main

20 bots, one process:

### Pearl pullers

Dripleaf [`pearl_puller`](https://github.com/CaptainParis/pearl-puller) against ZenithProxy with the PearlPlus plugin, on one Paper 1.21.4
server (build 232, same jar and `server.properties` for both, view distance 8, simulation
distance 8, creative, offline mode, flat world, no server plugins). Both bots got the same
chamber (bubble column under two oak trapdoors at 14, -50, 0), the same account name, and
the same start position.

- near: the bot starts 3 blocks from the trapdoor, within reach.
- far: the bot starts 6 blocks away and has to walk.

Each run is a fresh process: join, 5 s, the player throws a pearl and the chamber is
registered, 10 s settle, then 120 s idle (CPU from `/proc/PID/stat` utime plus stime; RSS and
RssAnon from `/proc/PID/status`), then 20 pulls. A pull is a whisper `load` from a second
player (`execute as Tester run msg ...` over RCON) until that player stands in the chamber
(RCON poll, so the resolution is one server tick, 50 ms). Before each pull the pearl and
trapdoor are reset and the bot is home. 3 repeats per row and case, run in turn. Dripleaf
was built with the `dist` profile (fat LTO) and with `release`; ZenithProxy JVM with its
launcher's flags (G1, `-Xmx300M`). The player in both cases is a second Dripleaf process.
ZenithProxy's native build cannot load plugins, so it is only measured idle.

| | Dripleaf (dist) | Dripleaf (release) | ZenithProxy JVM + PearlPlus | ZenithProxy native, idle only |
|---|---|---|---|---|
| Start to in game (s) | 0.20 | 0.20 | 2.7 to 2.9 | 1.2 |
| Idle 120 s: CPU (ms per second), median of 3 | 6.9 / 7.1 | 7.2 / 7.5 | 28.8 / 28.6 | 20.6 |
| Idle: RSS (MiB) | 39 / 40 | 43 / 42 | 301 / 310 | 157 |
| Idle: RssAnon (MiB) | 18 | 19 | 274 / 283 | 80 |
| Threads | 13 | 13 | 63 / 64 | 17 |
| Pulls done | 60 of 60 each case | 60 of 60 | 60 of 60 | - |
| Whisper to teleport, near: median / p90 / max (s) | 0.17 / 0.32 / 0.34 | 0.17 / 0.32 / 0.34 | 0.05 / 0.07 / 0.12 | - |
| Whisper to teleport, far: median / p90 / max (s) | 0.81 / 0.84 / 0.92 | 0.80 / 0.84 / 0.94 | 0.59 / 0.64 / 0.70 | - |
| CPU per pull, near / far (ms) | 29 / 36 | 32 / 38 | 133 / 151 | - |
| CPU in the 4 s pull windows, near / far (ms per second) | 7.2 / 8.9 | 7.9 / 9.5 | 33 / 38 | - |
| Peak RSS during pulls, near / far (MiB) | 39 / 46 | 43 / 49 | 315 / 331 | - |

Cells with two numbers are near / far (separate runs). Latency is pooled over the 3 repeats
(60 pulls per cell). Start to in game is the time from starting the process to the server
listing the player; it does not include the chamber registration. CPU in the pull window is
measured from the whisper for 4 s, or until the bot is home if that takes longer.

Reading it:

- Dripleaf uses about a quarter of the idle CPU and about a seventh of the memory of
  ZenithProxy with PearlPlus. The `dist` and `release` builds do not differ beyond the
  spread between runs (idle CPU 5.8 to 7.8 ms/s for both). `release` uses about 3 MiB more
  RSS.
- ZenithProxy teleports the player faster: 0.05 s against 0.17 s when the bot is in reach,
  0.59 s against 0.81 s when it has to walk 3 blocks. Both times include the whisper
  reaching the bot.
- After this run, chat packets and `block_interact` wake the runner at once, and the puller
  skips the pathfinder when the bot is already in reach. One run of 20 pulls per case with
  the `release` build: near 0.095 / 0.11 / 0.15 s (median / p90 / max), far
  0.80 / 0.83 / 0.85 s, idle CPU 6.0 ms/s. The far case is the walk: ZenithProxy's
  pathing reaches the chamber about 0.2 s sooner.
- An earlier PearlPlus run (bot 5.6 blocks away, view distance 8, Zenith's interactive
  terminal on) gave a 0.97 s median and 473 MiB. It used another setup, so it is not
  comparable.

### Dripleaf against ZenithProxy (bench suite, `zenith` step)

The `zenith` step of [`bench/run.sh`](../bench/run.sh) with `REPS=1`, at the same commit, with
1 and 5 accounts and the attach bench. This is one run per cell, not two as in the older
section below. Two repeats take about 2 h 40 min (see the suite README); one took 78 min. The pearl runs took
2 h, so the total would have gone past 3 h with two. The 100-cycle (1 account) and 30-cycle (5 accounts)
reconnect loops and the 10 handover cycles are unchanged. The world is the one of the
earlier run (seed 20241203, view distance 7). The proxy rows use `dripleaf-proxy`, since
replaced by `azalea-attach`.

| | Dripleaf bot | Dripleaf + proxy | ZenithProxy (JVM) | ZenithProxy (native) |
|---|---|---|---|---|
| 1 account, idle: RSS (MiB) | 35.4 | 37.1 | 317.7 | 184.1 |
| 1 account, highest while moving: RSS (MiB) | 43.3 | 46.7 | 350.0 | 183.2 |
| 1 account, 30 s after moving: RSS (MiB) | 43.5 | 44.7 | 303.3 | 174.8 |
| 1 account, idle: CPU (ms per second) | 9.8 | 10.0 | 34.7 | 22.0 |
| 1 account, moving: CPU (ms per second) | 14.2 | 13.4 | 56.5 | 24.5 |
| 5 accounts, 30 s after moving: RSS (MiB) | 84.1 | 124.7 | 1489.2 | 893.5 |
| Each extra account: RSS (MiB) | 10.2 | 20.0 | 296.5 | 179.7 |
| 5 accounts, moving: CPU (ms per account per second) | 6.8 | 10.1 | 56.3 | 23.7 |
| Rejoin after a kick, 1 account, median (s) | 1.3 | 1.2 | 2.6 | 2.6 |
| Rejoin after a kick, 5 accounts, median (s) | 1.2 | 1.3 | 3.0 | 2.9 |

At 5 accounts Dripleaf runs in one process (44 threads), ZenithProxy in 5 processes (307
threads for the JVM build). The proxy rows have one Bevy app per bot; the plain row shares
one app, so the 5-account gap between them is not the proxy alone.

`azalea-attach` runs all bots in one app. Rerun at 5 accounts (plain / attach): idle RSS
41.9 / 42.2 MiB, 30 s after moving 83.5 / 83.8 MiB, moving CPU 9.1 / 9.0 ms per account per
second, 44 / 45 threads. Handover: 146 ms median to the last chunk, 2.8 s first join, 0.16 s
CPU per join, RSS 37 to 42 MiB.

Passthrough handover, a scripted client joining 10 times:

| | Dripleaf proxy | ZenithProxy (JVM) | ZenithProxy (native) |
|---|---|---|---|
| Connect to the last chunk of the view, median (ms) | 119 | 55 | 52 |
| The same, first join only (ms) | 1986 | 159 | 68 |
| Chunks received (a direct join gets 265) | 265 | 265 | 265 |
| Position, inventory right, account online after leaving | 10 of 10 | 10 of 10 | 10 of 10 |
| Proxy RSS before the first join, then after the last (MiB) | 37 to 42 | 403 to 368 | 175 to 226 |
| Proxy CPU while attached (s per join, median) | 0.10 | 0.32 | 0.21 |

A direct join to the server took 316 ms to the last chunk in the same run. Only the first join refreshed the
world this time (the older run had 3 of 10).

Compared with the older build below: Dripleaf idle RSS for one account is 35 MiB (was 40),
the handover to the last chunk is 119 ms (was 165), and the first join takes 2.0 s (was 2.1
to 2.6 s). ZenithProxy numbers match the older run within a few percent. CPU of the Dripleaf
bot is lower than before at 5 accounts, but one run per cell is not enough to call that a
change.

How the numbers were made, and what is not covered:

- The pearl bench driver is a script in the author's scratch directory and is not in the
  repo. The suite step is in `bench/run.sh`. Raw files of this run are not committed.
- Chambers differ in how they are found. ZenithProxy with PearlPlus keeps a chamber after
  the first pull, Dripleaf forgets it when the pearl is gone and registers the next pearl
  after about 5 s. The bench waits for that before every pull, so it is not in the latency.
- Both bots keep their default behaviour: Dripleaf swings its arm every 60 s and looks at the
  nearest player, ZenithProxy has its anti-AFK module off.
- Creative mode and a flat world were used because the older parity runs used them. A pull in
  survival on a loaded server will add the server's own latency to both.
- ZenithProxy native has no plugin support, so no pearl pulls were measured for it.

## Older results (older builds)

The sections below are from earlier builds of Dripleaf (commit `265ad13f` and before the
2026-12-06 heap changes). They are kept for the upstream comparison.

The suite is in [`bench/`](../bench). It builds the same bot program against:

- Upstream 0.11 (Minecraft 1.21.4)
- The fork point `0d38e0dc` (Minecraft 26.2)
- Dripleaf (Minecraft 1.21.4)

Each played a local vanilla server of its own version, with the same seed and scenario.
Each run was done twice; cells show `run 1 / run 2`.

The Dripleaf numbers are from commit `265ad13f`. They do not include later changes such as
compressed light, freeing old chunks after a far move, and the entity system changes. See
[Live heap after the smaller sections](#live-heap-after-the-smaller-sections) for a newer
comparison.

20 bots in one process:

| | Upstream 0.11 (1.21.4) | Fork point (26.2) | Dripleaf (1.21.4) |
|---|---|---|---|
| Idle: live heap (MiB) | 13.1 / 13.1 | 16.2 / 16.0 | 19.9 / 20.2 |
| Idle: resident memory (MiB) | 122.2 / 132.8 | 50.9 / 52.0 | 57.6 / 57.9 |
| Moving: live heap (MiB) | 156.8 / 157.0 | 154.8 / 155.0 | 220.6 / 221.3 |
| Moving: resident memory (MiB) | 898.4 / 918.2 | 543.5 / 593.4 | 519.3 / 510.1 |
| Idle: CPU (ms per bot per second) | 2.19 / 1.92 | 4.02 / 5.81 | 3.97 / 4.03 |
| Moving: CPU (ms per bot per second) | 15.6 / 15.9 | 9.7 / 11.8 | 9.3 / 10.4 |
| Moving: chunk map entries for 5534 loaded chunks | 10900 / 10900 | 10900 / 10812 | 5534 / 5534 |
| Reconnect: heap kept per bot per cycle (KiB) | 62.7 / 42.8 | 5.1 / 7.6 | 0.4 / 0.8 |
| Reconnect: seconds per cycle | 11.9 / 12.0 | 3.6 / 3.7 | 3.4 / 3.5 |

Reading one 1.21.4 chunk section (Criterion, same code in both; the fork point reads the
26.2 format, so it is not here):

| Palette | Upstream 0.11 | Dripleaf |
|---|---|---|
| Idle: live heap (MiB) | 15.9 / 15.8 | 17.1 / 17.2 |
| Idle: RSS (MiB) | 52.7 / 49.9 | 57.7 / 56.9 |
| Idle: CPU (ms/bot/s) | 1.32 / 1.24 | 3.51 / 3.46 |
| Moving: live heap, peak (MiB) | 159.8 / 159.3 | 190.6 / 188.6 |
| Moving: RSS, peak (MiB) | 193.6 / 192.5 | 688.0 / 667.6 |
| Moving: CPU (ms/bot/s) | 6.29 / 6.07 | 9.39 / 9.17 |
| Threads | 44 | 67 |

1 bot:

| | Dripleaf | azalea main |
|---|---|---|
| Idle: live heap (MiB) | 10.7 / 10.7 | 12.8 / 12.6 |
| Idle: RSS (MiB) | 35.2 / 35.0 | 41.3 / 42.0 |
| Idle: CPU (ms/s) | 9.50 / 9.67 | 46.00 / 43.67 |
| Moving: RSS, peak (MiB) | 42.8 / 43.3 | 99.4 / 93.0 |
| Moving: CPU (ms/s) | 13.75 / 14.16 | 51.23 / 50.90 |

Per extra bot, moving: RSS 7.6 vs 30–31 MiB, CPU 5.7–5.9 vs 7.0–7.2 ms/s.

Client tick, 200 ticks (same bench code): 5.9 ms vs 21.0 ms.

## Dripleaf vs ZenithProxy

ZenithProxy runs one process per account; its numbers are summed.

| | Dripleaf | Dripleaf + proxy | ZenithProxy (JVM) | ZenithProxy (native) |
|---|---|---|---|---|
| 1 account, idle: RSS (MiB) | 35.1 / 35.1 | 36.9 / 37.0 | 295.8 / 296.3 | 201.5 / 205.4 |
| 1 account, idle: CPU (ms/s) | 10.3 / 9.3 | 10.0 / 10.0 | 34.5 / 34.5 | 22.3 / 22.3 |
| 1 account, moving: CPU (ms/s) | 15.2 / 14.3 | 15.1 / 14.4 | 57.2 / 55.2 | 24.7 / 24.7 |
| 5 accounts, moving: RSS peak (MiB) | 86.8 / 90.0 | 129.9 / 123.3 | 1508.6 / 1544.3 | 998.5 / 1000.8 |
| 5 accounts, moving: CPU (ms/account/s) | 7.4 / 7.2 | 11.0 / 11.3 | 62.2 / 60.1 | 24.1 / 24.2 |
| Per extra account: RSS (MiB) | 10.5 / 11.3 | 20.6 / 19.5 | 293.6 / 298.6 | 195.8 / 195.4 |
| Threads, 5 accounts | 44 | 51 | 309 / 303 | 85 |

Pearl puller, idle: Dripleaf 40 MiB RSS, 7 ms/s CPU. ZenithProxy + PearlPlus: 301 MiB, 29 ms/s.
