# dripleaf-bench

Compares Dripleaf with azalea main and ZenithProxy. Results: [docs/BENCHMARKS.md](../docs/BENCHMARKS.md).

| Row | Version | Minecraft |
|---|---|---|
| Dripleaf | this repository, `HEAD` | 1.21.4 |
| azalea main | `0fdf1fc7` | 26.4 |
| ZenithProxy | 3.8.3, JVM and native | 1.21.4 |

## Scenario

N offline bots on a local vanilla server (seed `20241203`, view distance 7). Measures the bot process: RSS, live heap (counting allocator), CPU.

1. Idle: 60 s.
2. Moving: 24 teleports of 512 blocks, 5 s apart, then 30 s idle.
3. Reconnect: 100 kicks (N = 20 only).

N = 20 and N = 1, two runs each. ZenithProxy: 1 and 5 accounts, loopback-only network.

## Run

The run has three phases:

1. Idle. All bots stand still for 60 s.
2. Moving. Every 5 s, the server moves each bot 512 blocks (RCON `/tp`),
   24 times. No bot sees a spot twice, so chunks load and unload all the
   time. Then the bots stand still for 30 s.
3. Reconnect. The server kicks all bots 100 times. The bots rejoin after
   1 s with `reconnect_after`. A cycle ends 2 s after RCON `list` shows
   all bots. The bench fits a line to the live heap over cycles 11 to 100.
   The slope divided by N is the memory kept per bot per reconnect.

Each build runs with N = 20 and with N = 1 (no reconnect phase). This
splits the cost of one bot from the fixed cost. Each run occurs two times,
on a new copy of the same world.

Server settings: seed `20241203`, view and simulation distance 7, creative,
peaceful, no whitelist, no spawn protection, no mobs, no day or weather
cycle. The chunks at all spots are generated before the runs.

### ZenithProxy comparison

ZenithProxy runs one account per process, so the unit is one account.

Steady state: the server-run phases with 1 and 5 accounts (`ZENITH_N`),
for four rows:

- `plain`: the Dripleaf bench binary, all accounts in one process.
- `proxy`: the same binary with the Dripleaf attach proxy. Each
  account has an attach listener. No player attaches.
- `zenith-java`: the ZenithProxy JVM build, one process per account, with
  its launcher flags (`-Xmx300M`, G1).
- `zenith-native`: the ZenithProxy GraalVM build, one process per account,
  with `-Xmx225M`.

`scripts/external.py` drives the Zenith rows with the same phases. It reads
RSS and CPU from `/proc` and adds them for all processes. For the JVM build,
it also reads the heap from a GC log. ZenithProxy rejoins by itself after
1 s. The reconnect loop has 100 kicks with 1 account and 30 kicks with more.

Attach: a scripted 1.21.4 client (`src/attach_client.rs`) joins the proxy
10 times while the account is in the world. It records the time to the login
packet, its position, and the first and last chunk. It also records the
bytes it receives and the proxy RSS and CPU. It checks the chunks, its
position and two inventory slots against the server. After it leaves, it
checks that the account is still online. The `direct` row is the same client
on the server, for reference.

`zenith/` holds the ZenithProxy config: offline account, local server, no
Discord, no database, no plugins, no update checks. Modules that act on
their own are off.

Network: each Zenith run is in a new network namespace with only loopback
(`unshare -rn`). Before each run, `scripts/external.py netcheck` tries
outbound connections. The run stops if one succeeds.

### Micro benches

- `benches/shared.rs`: the same code in both builds. One simulated client
  runs 200 ticks. Chunk section decode uses 1.21.4 bytes, so it runs on
  Dripleaf only.
- The Criterion benches of each tree (physics, pathfinder, chunks, crypto,
  packet read, block states). The trees can have different bench sources.
  The results page shows which.

## How to run

You need Linux, git, `rustup`, `curl`, Python 3, Java 21 (1.21.4 server)
and Java 25 or newer (26.4 server). The servers need about 3 GB of memory.
The `zenith` step also needs `unshare` with unprivileged user namespaces,
and `ip` (iproute2).

```sh
./run.sh                       # all steps
./run.sh build server summary  # some steps
RESUME=1 ./run.sh zenith       # keep finished runs
```

Steps: `trees jars build micro worlds server zenith summary`. Settings: environment variables at the top of `run.sh`. Output: `work/results/RESULTS.md`, raw JSON in `work/results/raw`.

Against your own server (offline mode, RCON):

```sh
cd builds/dripleaf && cargo build --release
target/release/dripleaf-bench --server 127.0.0.1:25565 --rcon 127.0.0.1:25575 \
  --rcon-password bench --n 20 --out result.json
```

The server must use offline mode and RCON. Do not use a public server.

## How long it takes

On a 32-thread desktop: a few minutes to build each tree, 5 minutes of world
generation, 50 minutes of server runs, 2 hours 40 minutes for the `zenith`
step and 16 minutes of micro benches. A full run takes about 4 hours.

## Reading the numbers

- Dripleaf plays 1.21.4 and azalea main plays 26.4. The server sends
  different packets, registries and terrain. Some differences come from the
  game version, not the library.
- Both builds use the same nightly compiler and default features. With those,
  Dripleaf runs its systems on one thread and azalea main uses Bevy's
  multi-threaded executor.

## Layout

- `src/main.rs`: scenario, sampling, JSON output
- `src/adapter.rs`: the library-facing code
- `src/proxy.rs`: the attach proxy on the bots (`proxy` feature)
- `src/attach_client.rs`: the scripted client of the attach bench
- `benches/shared.rs`: the shared micro benches
- `builds/<build>/`: one manifest per build, pointing at `trees/<build>`
- `scripts/mc.py`: RCON, server start, world generation
- `scripts/micro.sh`: runs the Criterion benches of a tree
- `scripts/external.py`: the scenario for Zenith, its config, the network check
- `scripts/summarize.py`: writes `RESULTS.md`
- `zenith/`: ZenithProxy config templates
